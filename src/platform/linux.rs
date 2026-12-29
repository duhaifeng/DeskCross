use super::CaptureHandle;
use crate::input::{InputEvent, KEY_LEFTCTRL};
use anyhow::{anyhow, Context, Result};
use evdev::{
    uinput::VirtualDevice, AbsInfo, AbsoluteAxisCode, AttributeSet, Device, EventSummary, EventType,
    InputEvent as Ev, KeyCode, RelativeAxisCode, UinputAbsSetup,
};
use parking_lot::Mutex;
use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const VIRTUAL_PREFIX: &str = "DeskCross Virtual";
/// 手指横向划过整块触控板时，光标大约走过的屏幕宽度倍数
const PAD_SPEED: f32 = 1.5;
/// 双指移动多少像素算滚动一格
const SCROLL_STEP: f32 = 30.0;
/// 多久检查一次新插入的键鼠
const RESCAN: Duration = Duration::from_secs(2);

/// 是否正在控制另一台电脑
static GRAB: AtomicBool = AtomicBool::new(false);
/// 本机光标的估算位置（Wayland 下读不到真实位置）
static CURSOR: Mutex<(i32, i32)> = Mutex::new((0, 0));
/// (虚拟键盘, 虚拟指针)
static VIRT: Mutex<Option<(VirtualDevice, VirtualDevice)>> = Mutex::new(None);
/// 注入时改写输入法切换键；对调选项在创建虚拟键盘时读取一次
static IME_REWRITE: Mutex<SwapImeRewrite> = Mutex::new(SwapImeRewrite {
    swap: false,
    held_ctrl: false,
    rewritten: false,
});

const KEY_SPACE: u32 = 57;
const KEY_LEFTMETA: u32 = 125;

/// 本机若对调了左右 Ctrl/Win，远程 LeftCtrl+Space 会被系统当成 Super+Space，输入法收不到切换键。
struct SwapImeRewrite {
    swap: bool,
    held_ctrl: bool,
    rewritten: bool,
}

impl SwapImeRewrite {
    fn new(swap: bool) -> Self {
        Self { swap, held_ctrl: false, rewritten: false }
    }

    fn feed(&mut self, code: u32, pressed: bool) -> Vec<(u32, bool)> {
        if !self.swap {
            return vec![(code, pressed)];
        }
        match (code, pressed) {
            (KEY_LEFTCTRL, true) => {
                self.held_ctrl = true;
                vec![(code, true)]
            }
            (KEY_LEFTCTRL, false) => {
                self.held_ctrl = false;
                if self.rewritten {
                    self.rewritten = false;
                    vec![(KEY_LEFTMETA, false)]
                } else {
                    vec![(code, false)]
                }
            }
            (KEY_SPACE, true) if self.held_ctrl && !self.rewritten => {
                self.rewritten = true;
                vec![(KEY_LEFTCTRL, false), (KEY_LEFTMETA, true), (KEY_SPACE, true)]
            }
            (KEY_SPACE, false) if self.rewritten => {
                self.rewritten = false;
                vec![(KEY_SPACE, false), (KEY_LEFTMETA, false), (KEY_LEFTCTRL, true)]
            }
            _ => vec![(code, pressed)],
        }
    }
}

fn xkb_swaps_lwin_lctl() -> bool {
    let hit = |text: &str| text.contains("ctrl:swap_lwin_lctl");
    if let Ok(out) = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.input-sources", "xkb-options"])
        .output()
    {
        if hit(&String::from_utf8_lossy(&out.stdout)) {
            return true;
        }
    }
    if fs::read_to_string("/etc/default/keyboard").is_ok_and(|text| hit(&text)) {
        return true;
    }
    std::env::var("XKB_DEFAULT_OPTIONS").is_ok_and(|v| hit(&v))
}

struct Source {
    dev: Device,
    grabbed: bool,
    pad: Option<Pad>,
}

/// 触控板上报的是手指绝对位置，这里换成相对移动。
#[derive(Default)]
struct Pad {
    /// 每个触控板单位对应的屏幕像素
    scale: f32,
    fingers: u8,
    last: (Option<i32>, Option<i32>),
    /// 不足一个像素或一格滚动的余量
    rest: (f32, f32),
    /// 按下时用的是哪个鼠标键，松开时保持一致
    click: Option<u8>,
}

pub fn screen_size() -> (u32, u32) {
    if let Ok(infos) = display_info::DisplayInfo::all() {
        // Wayland 下没有主屏标记，取第一块
        if let Some(d) = infos.iter().find(|d| d.is_primary).or(infos.first()) {
            return (d.width, d.height);
        }
    }
    (1920, 1080)
}

pub fn start_capture(tx: mpsc::UnboundedSender<InputEvent>) -> Result<CaptureHandle> {
    let running = Arc::new(AtomicBool::new(true));
    let flag = running.clone();
    let size = screen_size();
    GRAB.store(false, Ordering::SeqCst);
    *CURSOR.lock() = (size.0 as i32 / 2, size.1 as i32 / 2);
    thread::Builder::new()
        .name("deskcross-capture".into())
        .spawn(move || capture_loop(tx, flag, size))?;
    Ok(CaptureHandle::new(move || {
        running.store(false, Ordering::SeqCst);
        GRAB.store(false, Ordering::SeqCst);
    }))
}

fn capture_loop(tx: mpsc::UnboundedSender<InputEvent>, running: Arc<AtomicBool>, size: (u32, u32)) {
    let mut sources = Vec::new();
    let mut seen = HashSet::new();
    let mut scanned: Option<Instant> = None;
    while running.load(Ordering::SeqCst) {
        if scanned.is_none_or(|at| at.elapsed() >= RESCAN) {
            // 调用本文件的 open_new_sources：重新插上或重连的键鼠也要接着采集
            open_new_sources(&mut sources, &mut seen, size.0);
            scanned = Some(Instant::now());
        }
        let remote = GRAB.load(Ordering::SeqCst);
        sync_grab(&mut sources, remote);
        let mut any = false;
        sources.retain_mut(|Source { dev, pad, .. }| {
            let events = match dev.fetch_events() {
                Ok(events) => events,
                // 其他错误说明设备已拔掉
                Err(err) => return matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted),
            };
            for ev in events {
                any = true;
                if let Some(out) = map_event(ev, pad.as_mut(), &mut CURSOR.lock(), size, remote) {
                    let _ = tx.send(out);
                }
            }
            true
        });
        if !any {
            thread::sleep(Duration::from_millis(2));
        }
    }
    // sources 在这里释放，内核随之解除独占
}

/// 独占必须用读取事件的同一个句柄，否则读取端会收不到任何事件。
fn sync_grab(sources: &mut [Source], want: bool) {
    // 等按键全部松开再独占，避免本机桌面认为某个键一直按着
    // 触控板的“手指接触”也是 BTN_*，不算按键，否则手指不抬起就无法独占
    let holding = |s: &Source| {
        s.dev.get_key_state().is_ok_and(|keys| {
            keys.iter()
                .any(|k| k.0 < KeyCode::BTN_0.0 || (KeyCode::BTN_LEFT.0..=KeyCode::BTN_EXTRA.0).contains(&k.0))
        })
    };
    if want && sources.iter().any(|s| !s.grabbed) && sources.iter().any(holding) {
        return;
    }
    for source in sources.iter_mut().filter(|s| s.grabbed != want) {
        let done = if want { source.dev.grab() } else { source.dev.ungrab() };
        if done.is_ok() {
            source.grabbed = want;
        }
    }
}

/// 打开还没处理过的键鼠设备。`seen` 带上 inode，同名节点重新创建后会被当成新设备。
fn open_new_sources(sources: &mut Vec<Source>, seen: &mut HashSet<(PathBuf, u64)>, screen_width: u32) {
    let Ok(entries) = fs::read_dir("/dev/input") else {
        return;
    };
    let mut present = HashSet::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.starts_with("event") {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        let node = (path, meta.ino());
        present.insert(node.clone());
        if seen.contains(&node) {
            continue;
        }
        // 刚插上时权限可能还没就绪，打不开就留到下次再试
        let Ok(dev) = Device::open(&node.0) else { continue };
        seen.insert(node);
        // 自己创建的虚拟设备不能读取，也不能独占
        if dev.name().is_some_and(|n| n.starts_with(VIRTUAL_PREFIX)) {
            continue;
        }
        let keys = dev.supported_keys();
        let interesting = keys.is_some_and(|k| k.contains(KeyCode::KEY_A) || k.contains(KeyCode::BTN_LEFT))
            || dev.supported_relative_axes().is_some_and(|r| {
                r.contains(RelativeAxisCode::REL_X) || r.contains(RelativeAxisCode::REL_WHEEL)
            });
        if !interesting {
            continue;
        }
        let touchpad = keys.is_some_and(|k| k.contains(KeyCode::BTN_TOOL_FINGER));
        let pad = dev
            .get_absinfo()
            .ok()
            .filter(|_| touchpad)
            .and_then(|mut axes| axes.find(|(code, _)| *code == AbsoluteAxisCode::ABS_X))
            .map(|(_, info)| Pad {
                scale: screen_width as f32 * PAD_SPEED / (info.maximum() - info.minimum()).max(1) as f32,
                ..Pad::default()
            });
        let _ = dev.set_nonblocking(true);
        sources.push(Source { dev, grabbed: false, pad });
    }
    seen.retain(|node| present.contains(node));
}

fn motion(delta: (i32, i32), cursor: &mut (i32, i32), size: (u32, u32), remote: bool) -> InputEvent {
    if remote {
        return InputEvent::MouseRel { dx: delta.0, dy: delta.1 };
    }
    cursor.0 = (cursor.0 + delta.0).clamp(0, size.0.saturating_sub(1) as i32);
    cursor.1 = (cursor.1 + delta.1).clamp(0, size.1.saturating_sub(1) as i32);
    InputEvent::MouseMove { x: cursor.0, y: cursor.1 }
}

fn map_event(
    ev: Ev,
    pad: Option<&mut Pad>,
    cursor: &mut (i32, i32),
    size: (u32, u32),
    remote: bool,
) -> Option<InputEvent> {
    match ev.destructure() {
        EventSummary::RelativeAxis(_, RelativeAxisCode::REL_X, v) => Some(motion((v, 0), cursor, size, remote)),
        EventSummary::RelativeAxis(_, RelativeAxisCode::REL_Y, v) => Some(motion((0, v), cursor, size, remote)),
        EventSummary::RelativeAxis(_, RelativeAxisCode::REL_WHEEL, v) => Some(InputEvent::Wheel { dx: 0, dy: v }),
        EventSummary::RelativeAxis(_, RelativeAxisCode::REL_HWHEEL, v) => Some(InputEvent::Wheel { dx: v, dy: 0 }),
        EventSummary::AbsoluteAxis(_, axis, v) => {
            let pad = pad?;
            let (dx, dy) = match axis {
                AbsoluteAxisCode::ABS_X => (pad.last.0.replace(v).map_or(0, |last| v - last), 0),
                AbsoluteAxisCode::ABS_Y => (0, pad.last.1.replace(v).map_or(0, |last| v - last)),
                _ => return None,
            };
            pad.rest.0 += dx as f32 * pad.scale;
            pad.rest.1 += dy as f32 * pad.scale;
            if pad.fingers == 1 {
                let step = (pad.rest.0 as i32, pad.rest.1 as i32);
                pad.rest = (pad.rest.0 - step.0 as f32, pad.rest.1 - step.1 as f32);
                return (step != (0, 0)).then(|| motion(step, cursor, size, remote));
            }
            // 双指滚动，方向与 Ubuntu 默认的“自然滚动”一致
            let (x, y) = ((pad.rest.0 / SCROLL_STEP) as i32, (pad.rest.1 / SCROLL_STEP) as i32);
            pad.rest = (pad.rest.0 - x as f32 * SCROLL_STEP, pad.rest.1 - y as f32 * SCROLL_STEP);
            (pad.fingers == 2 && (x, y) != (0, 0)).then_some(InputEvent::Wheel { dx: -x, dy: y })
        }
        EventSummary::Key(_, key, value) => {
            let pressed = value != 0;
            if let Some(pad) = pad {
                let fingers = match key {
                    KeyCode::BTN_TOOL_FINGER => Some(1),
                    KeyCode::BTN_TOOL_DOUBLETAP => Some(2),
                    KeyCode::BTN_TOOL_TRIPLETAP => Some(3),
                    _ => None,
                };
                // 手指数量变化或抬起时丢掉上一个位置，避免光标跳动
                if (fingers.is_some() && pressed) || (key == KeyCode::BTN_TOUCH && !pressed) {
                    pad.fingers = if pressed { fingers.unwrap_or(0) } else { 0 };
                    pad.last = (None, None);
                    pad.rest = (0.0, 0.0);
                }
                if key == KeyCode::BTN_LEFT {
                    let button = pad.click.take().unwrap_or(if pad.fingers >= 2 { 2 } else { 1 });
                    pad.click = pressed.then_some(button);
                    return Some(InputEvent::MouseButton { button, pressed });
                }
            }
            let button = match key {
                KeyCode::BTN_LEFT => 1,
                KeyCode::BTN_RIGHT => 2,
                KeyCode::BTN_MIDDLE => 3,
                KeyCode::BTN_SIDE => 4,
                KeyCode::BTN_EXTRA => 5,
                // 其余 BTN_*（触摸、手柄等）不转发
                _ if key.0 < KeyCode::BTN_0.0 => return Some(InputEvent::Key { code: key.0 as u32, pressed }),
                _ => return None,
            };
            Some(InputEvent::MouseButton { button, pressed })
        }
        _ => None,
    }
}

pub fn prepare() -> Result<()> {
    let mut virt = VIRT.lock();
    if virt.is_some() {
        return Ok(());
    }
    const HINT: &str = "cannot create virtual input device; add this user to the input group and ensure /dev/uinput is accessible";
    // 键盘和指针分开建，混在一起会被系统识别成数位板而忽略移动
    let keys: AttributeSet<KeyCode> = (1..KeyCode::BTN_0.0).map(KeyCode).collect();
    let keyboard = VirtualDevice::builder()
        .context(HINT)?
        .name("DeskCross Virtual Keyboard")
        .with_keys(&keys)?
        .build()
        .context(HINT)?;
    let buttons: AttributeSet<KeyCode> = (KeyCode::BTN_LEFT.0..=KeyCode::BTN_EXTRA.0).map(KeyCode).collect();
    let wheels: AttributeSet<RelativeAxisCode> =
        [RelativeAxisCode::REL_WHEEL, RelativeAxisCode::REL_HWHEEL].into_iter().collect();
    let (w, h) = screen_size();
    let axis = |code, size: u32| UinputAbsSetup::new(code, AbsInfo::new(0, 0, size.saturating_sub(1) as i32, 0, 0, 1));
    let pointer = VirtualDevice::builder()
        .context(HINT)?
        .name("DeskCross Virtual Pointer")
        .with_keys(&buttons)?
        .with_relative_axes(&wheels)?
        .with_absolute_axis(&axis(AbsoluteAxisCode::ABS_X, w))?
        .with_absolute_axis(&axis(AbsoluteAxisCode::ABS_Y, h))?
        .build()
        .context(HINT)?;
    *virt = Some((keyboard, pointer));
    drop(virt);
    *IME_REWRITE.lock() = SwapImeRewrite::new(xkb_swaps_lwin_lctl());
    Ok(())
}

pub fn inject(event: InputEvent) -> Result<()> {
    prepare()?;
    let mut virt = VIRT.lock();
    let (keyboard, pointer) = virt.as_mut().ok_or_else(|| anyhow!("uinput missing"))?;
    let key = |code: u16, pressed: bool| Ev::new(EventType::KEY.0, code, pressed as i32);
    let rel = |code: RelativeAxisCode, value: i32| Ev::new(EventType::RELATIVE.0, code.0, value);
    // emit 会自动追加 SYN_REPORT
    match event {
        InputEvent::MouseMove { x, y } => pointer.emit(&[
            Ev::new(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_X.0, x),
            Ev::new(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_Y.0, y),
        ])?,
        InputEvent::MouseRel { .. } => {}
        InputEvent::MouseButton { button, pressed } => {
            let code = match button {
                1 => KeyCode::BTN_LEFT,
                2 => KeyCode::BTN_RIGHT,
                3 => KeyCode::BTN_MIDDLE,
                4 => KeyCode::BTN_SIDE,
                5 => KeyCode::BTN_EXTRA,
                _ => return Ok(()),
            };
            pointer.emit(&[key(code.0, pressed)])?;
        }
        InputEvent::Wheel { dx, dy } => {
            pointer.emit(&[rel(RelativeAxisCode::REL_WHEEL, dy), rel(RelativeAxisCode::REL_HWHEEL, dx)])?
        }
        InputEvent::Key { code, pressed } => {
            // 调用本文件的 SwapImeRewrite::feed：对调 Ctrl/Win 时把输入法切换键改注回去
            let seq = IME_REWRITE.lock().feed(code, pressed);
            for (c, p) in seq {
                keyboard.emit(&[key(c as u16, p)])?;
            }
        }
    }
    Ok(())
}

pub fn warp_cursor(x: i32, y: i32) -> Result<()> {
    *CURSOR.lock() = (x, y);
    // 内核会丢掉与上次相同的绝对坐标，先偏一个像素保证这次能生效
    inject(InputEvent::MouseMove { x: if x > 0 { x - 1 } else { x + 1 }, y })?;
    inject(InputEvent::MouseMove { x, y })
}

/// 只记状态，实际独占由读取线程在自己的句柄上完成。
pub fn grab_local_input(grab: bool) -> Result<()> {
    GRAB.store(grab, Ordering::SeqCst);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: (u32, u32) = (1920, 1080);

    fn key(code: KeyCode, value: i32) -> Ev {
        Ev::new(EventType::KEY.0, code.0, value)
    }

    fn abs(code: AbsoluteAxisCode, value: i32) -> Ev {
        Ev::new(EventType::ABSOLUTE.0, code.0, value)
    }

    fn feed_all(swap: bool, keys: &[(u32, bool)]) -> Vec<(u32, bool)> {
        let mut rewrite = SwapImeRewrite::new(swap);
        keys.iter().flat_map(|&(code, pressed)| rewrite.feed(code, pressed)).collect()
    }

    #[test]
    fn swapped_ctrl_space_is_injected_as_meta_space() {
        // 本机 xkb 对调左右 Ctrl/Win 后，LeftCtrl+Space 必须改注成 LeftMeta+Space，Fcitx 才能收到 Ctrl+Space
        assert_eq!(
            feed_all(true, &[(29, true), (57, true), (57, false), (29, false)]),
            vec![
                (29, true),
                (29, false),
                (125, true),
                (57, true),
                (57, false),
                (125, false),
                (29, true),
                (29, false),
            ]
        );
    }

    #[test]
    fn swapped_ctrl_letter_and_meta_space_stay_unchanged() {
        assert_eq!(
            feed_all(true, &[(29, true), (46, true), (46, false), (29, false)]),
            vec![(29, true), (46, true), (46, false), (29, false)]
        );
        assert_eq!(
            feed_all(true, &[(125, true), (57, true), (57, false), (125, false)]),
            vec![(125, true), (57, true), (57, false), (125, false)]
        );
        assert_eq!(
            feed_all(false, &[(29, true), (57, true), (57, false), (29, false)]),
            vec![(29, true), (57, true), (57, false), (29, false)]
        );
    }

    #[test]
    fn touchpad_moves_scrolls_and_clicks() {
        let mut pad = Pad { scale: 1.0, ..Pad::default() };
        let mut cursor = (100, 100);
        let mut run = |ev| map_event(ev, Some(&mut pad), &mut cursor, SIZE, true);
        assert_eq!(run(key(KeyCode::BTN_TOOL_FINGER, 1)), None);
        assert_eq!(run(abs(AbsoluteAxisCode::ABS_X, 500)), None);
        assert_eq!(run(abs(AbsoluteAxisCode::ABS_X, 540)), Some(InputEvent::MouseRel { dx: 40, dy: 0 }));
        run(key(KeyCode::BTN_TOOL_DOUBLETAP, 1));
        run(abs(AbsoluteAxisCode::ABS_Y, 200));
        assert_eq!(run(abs(AbsoluteAxisCode::ABS_Y, 240)), Some(InputEvent::Wheel { dx: 0, dy: 1 }));
        assert_eq!(run(key(KeyCode::BTN_LEFT, 1)), Some(InputEvent::MouseButton { button: 2, pressed: true }));
        run(key(KeyCode::BTN_TOOL_FINGER, 1));
        assert_eq!(run(key(KeyCode::BTN_LEFT, 0)), Some(InputEvent::MouseButton { button: 2, pressed: false }));
    }

    /// 需要 /dev/uinput 权限：`cargo test -- --ignored`。只用不会产生任何动作的临时设备。
    #[test]
    #[ignore]
    fn grabbed_reader_still_receives_events() {
        let mut codes = AttributeSet::<evdev::MiscCode>::new();
        codes.insert(evdev::MiscCode::MSC_SCAN);
        let mut virt = VirtualDevice::builder().unwrap().name("dc-test").with_msc(&codes).unwrap().build().unwrap();
        thread::sleep(Duration::from_millis(500));
        let node = virt.enumerate_dev_nodes_blocking().unwrap().next().unwrap().unwrap();
        let dev = Device::open(node).unwrap();
        dev.set_nonblocking(true).unwrap();
        let mut sources = [Source { dev, grabbed: false, pad: None }];
        for (round, want) in [true, false].into_iter().enumerate() {
            sync_grab(&mut sources, want);
            assert_eq!(sources[0].grabbed, want);
            virt.emit(&[Ev::new(EventType::MISC.0, evdev::MiscCode::MSC_SCAN.0, round as i32 + 1)]).unwrap();
            thread::sleep(Duration::from_millis(100));
            assert!(sources[0].dev.fetch_events().unwrap().count() > 0);
        }
    }

    /// 需要 /dev/uinput 权限：`cargo test -- --ignored`。拔掉再插上的键盘要能重新被采集。
    #[test]
    #[ignore]
    fn replugged_keyboard_is_picked_up_again() {
        let plug = || {
            let keys: AttributeSet<KeyCode> = [KeyCode::KEY_A].into_iter().collect();
            let virt = VirtualDevice::builder().unwrap().name("dc-replug").with_keys(&keys).unwrap().build().unwrap();
            thread::sleep(Duration::from_millis(500));
            virt
        };
        let count = |sources: &[Source]| sources.iter().filter(|s| s.dev.name() == Some("dc-replug")).count();
        let (mut sources, mut seen) = (Vec::new(), HashSet::new());
        let first = plug();
        open_new_sources(&mut sources, &mut seen, 1920);
        open_new_sources(&mut sources, &mut seen, 1920);
        assert_eq!(count(&sources), 1);
        drop(first);
        thread::sleep(Duration::from_millis(500));
        sources.retain_mut(|s| s.dev.fetch_events().is_ok() || s.dev.name() != Some("dc-replug"));
        assert_eq!(count(&sources), 0);
        let _second = plug();
        open_new_sources(&mut sources, &mut seen, 1920);
        assert_eq!(count(&sources), 1);
    }
}
