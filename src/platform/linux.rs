use super::CaptureHandle;
use crate::input::InputEvent;
use anyhow::{anyhow, Context, Result};
use evdev::{
    uinput::VirtualDevice, AbsInfo, AbsoluteAxisCode, AttributeSet, Device, EventSummary, EventType,
    InputEvent as Ev, KeyCode, RelativeAxisCode, UinputAbsSetup,
};
use parking_lot::Mutex;
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use tokio::sync::mpsc;

const VIRTUAL_PREFIX: &str = "DeskCross Virtual";
/// 手指横向划过整块触控板时，光标大约走过的屏幕宽度倍数
const PAD_SPEED: f32 = 1.5;
/// 双指移动多少像素算滚动一格
const SCROLL_STEP: f32 = 30.0;

/// 是否正在控制另一台电脑
static GRAB: AtomicBool = AtomicBool::new(false);
/// 本机光标的估算位置（Wayland 下读不到真实位置）
static CURSOR: Mutex<(i32, i32)> = Mutex::new((0, 0));
/// (虚拟键盘, 虚拟指针)
static VIRT: Mutex<Option<(VirtualDevice, VirtualDevice)>> = Mutex::new(None);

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
        if let Some(d) = infos.into_iter().find(|d| d.is_primary).or_else(|| {
            display_info::DisplayInfo::all()
                .ok()
                .and_then(|v| v.into_iter().next())
        }) {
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
    let mut sources = open_sources(size.0);
    while running.load(Ordering::SeqCst) {
        if sources.is_empty() {
            thread::sleep(Duration::from_millis(500));
            sources = open_sources(size.0);
            continue;
        }
        let remote = GRAB.load(Ordering::SeqCst);
        sync_grab(&mut sources, remote);
        let mut any = false;
        for Source { dev, pad, .. } in sources.iter_mut() {
            let Ok(events) = dev.fetch_events() else { continue };
            for ev in events {
                any = true;
                if let Some(out) = map_event(ev, pad.as_mut(), &mut CURSOR.lock(), size, remote) {
                    let _ = tx.send(out);
                }
            }
        }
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

fn open_sources(screen_width: u32) -> Vec<Source> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir("/dev/input") else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.starts_with("event") {
            continue;
        }
        let Ok(dev) = Device::open(&path) else { continue };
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
        out.push(Source { dev, grabbed: false, pad });
    }
    out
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
        InputEvent::Key { code, pressed } => keyboard.emit(&[key(code as u16, pressed)])?,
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
}
