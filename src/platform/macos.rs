use super::CaptureHandle;
use crate::input::InputEvent;
use crate::keymap;
use anyhow::{anyhow, Result};
use core_foundation::runloop::{kCFRunLoopCommonModes, kCFRunLoopDefaultMode, CFRunLoop};
use core_graphics::display::CGDisplay;
use core_graphics::event::{
    CGEvent, CGEventFlags, CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventType, CGMouseButton, EventField, ScrollEventUnit,
};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use core_graphics::geometry::CGPoint;
use parking_lot::Mutex;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// 是否正在控制另一台电脑
static GRAB: AtomicBool = AtomicBool::new(false);
static TAP_DISABLED: AtomicBool = AtomicBool::new(false);
/// 按下时已被拦下的键；只拦它们的松开，避免本机出现卡键。鼠标键记为 0x1000 + 编号。
static SWALLOWED: Mutex<BTreeSet<u32>> = Mutex::new(BTreeSet::new());
/// 采集端当前按着的修饰键
static MODS_SEEN: Mutex<BTreeSet<u32>> = Mutex::new(BTreeSet::new());
static INJECT: Mutex<InjectState> = Mutex::new(InjectState {
    mods: BTreeSet::new(),
    buttons: BTreeSet::new(),
    click: None,
});

/// 注入端状态：macOS 不会自动为合成事件补修饰键、拖拽类型和连击次数。
struct InjectState {
    mods: BTreeSet<u32>,
    buttons: BTreeSet<u8>,
    /// (键, 时间, 连击次数)
    click: Option<(u8, Instant, i64)>,
}

fn modifier_flag(code: u32) -> Option<CGEventFlags> {
    match code {
        42 | 54 => Some(CGEventFlags::CGEventFlagShift),
        29 | 97 => Some(CGEventFlags::CGEventFlagControl),
        56 | 100 => Some(CGEventFlags::CGEventFlagAlternate),
        125 | 126 => Some(CGEventFlags::CGEventFlagCommand),
        _ => None,
    }
}

pub fn screen_size() -> (u32, u32) {
    if let Ok(infos) = display_info::DisplayInfo::all() {
        if let Some(d) = infos.into_iter().find(|d| d.is_primary) {
            return (d.width, d.height);
        }
    }
    (1440, 900)
}

pub fn prepare() -> Result<()> {
    Ok(())
}

pub fn start_capture(tx: mpsc::UnboundedSender<InputEvent>) -> Result<CaptureHandle> {
    let running = Arc::new(AtomicBool::new(true));
    let flag = running.clone();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    thread::Builder::new()
        .name("deskcross-capture".into())
        .spawn(move || {
            use CGEventType::*;
            let events = vec![
                MouseMoved, LeftMouseDragged, RightMouseDragged, OtherMouseDragged, LeftMouseDown,
                LeftMouseUp, RightMouseDown, RightMouseUp, OtherMouseDown, OtherMouseUp, KeyDown,
                KeyUp, FlagsChanged, ScrollWheel,
            ];
            let tap = CGEventTap::new(
                CGEventTapLocation::HID,
                CGEventTapPlacement::HeadInsertEventTap,
                CGEventTapOptions::Default,
                events,
                move |_, kind, event| {
                    handle(kind, event, &tx);
                    None
                },
            );
            let source = tap.as_ref().ok().and_then(|t| t.mach_port.create_runloop_source(0).ok());
            let (Ok(tap), Some(source)) = (tap, source) else {
                let _ = ready_tx.send(false);
                return;
            };
            unsafe {
                CFRunLoop::get_current().add_source(&source, kCFRunLoopCommonModes);
                tap.enable();
                let _ = ready_tx.send(true);
                while flag.load(Ordering::SeqCst) {
                    CFRunLoop::run_in_mode(kCFRunLoopDefaultMode, Duration::from_millis(100), false);
                    // 回调超时后系统会停掉事件监听，需要重新打开
                    if TAP_DISABLED.swap(false, Ordering::SeqCst) {
                        tap.enable();
                    }
                }
            }
        })?;
    if !ready_rx.recv().unwrap_or(false) {
        return Err(anyhow!("cannot capture input; allow DeskCross under Accessibility and Input Monitoring"));
    }
    Ok(CaptureHandle::new(move || {
        running.store(false, Ordering::SeqCst);
        let _ = grab_local_input(false);
    }))
}

/// 决定这次按下/松开要不要拦住，不让本机收到。
fn swallow(id: u32, pressed: bool) -> bool {
    let mut swallowed = SWALLOWED.lock();
    if !pressed {
        return swallowed.remove(&id);
    }
    let block = GRAB.load(Ordering::SeqCst);
    if block {
        swallowed.insert(id);
    }
    block
}

fn handle(kind: CGEventType, event: &CGEvent, tx: &mpsc::UnboundedSender<InputEvent>) {
    use CGEventType::*;
    let remote = GRAB.load(Ordering::SeqCst);
    let field = |f| event.get_integer_value_field(f) as i32;
    let block = match kind {
        MouseMoved | LeftMouseDragged | RightMouseDragged | OtherMouseDragged => {
            let _ = tx.send(if remote {
                InputEvent::MouseRel {
                    dx: field(EventField::MOUSE_EVENT_DELTA_X),
                    dy: field(EventField::MOUSE_EVENT_DELTA_Y),
                }
            } else {
                let at = event.location();
                InputEvent::MouseMove { x: at.x as i32, y: at.y as i32 }
            });
            remote
        }
        LeftMouseDown | LeftMouseUp | RightMouseDown | RightMouseUp | OtherMouseDown | OtherMouseUp => {
            let button = match kind {
                LeftMouseDown | LeftMouseUp => 1,
                RightMouseDown | RightMouseUp => 2,
                // 系统编号 2 是中键，3、4 是侧键
                _ => field(EventField::MOUSE_EVENT_BUTTON_NUMBER) as u8 + 1,
            };
            let pressed = matches!(kind, LeftMouseDown | RightMouseDown | OtherMouseDown);
            let _ = tx.send(InputEvent::MouseButton { button, pressed });
            swallow(0x1000 + button as u32, pressed)
        }
        KeyDown | KeyUp => {
            let Some(code) = keymap::evdev_from_mac(field(EventField::KEYBOARD_EVENT_KEYCODE) as u16) else {
                return;
            };
            let pressed = matches!(kind, KeyDown);
            let _ = tx.send(InputEvent::Key { code, pressed });
            swallow(code, pressed)
        }
        FlagsChanged => {
            let Some(code) = keymap::evdev_from_mac(field(EventField::KEYBOARD_EVENT_KEYCODE) as u16) else {
                return;
            };
            let Some(flag) = modifier_flag(code) else {
                // Caps Lock 每按一次只来一个事件
                if code == 58 {
                    let _ = tx.send(InputEvent::Key { code, pressed: true });
                    let _ = tx.send(InputEvent::Key { code, pressed: false });
                    if remote {
                        event.set_type(Null);
                    }
                }
                return;
            };
            let mut seen = MODS_SEEN.lock();
            // 左右两个修饰键共用一个标志位，标志仍在且本键已按下时说明这次是松开
            let pressed = event.get_flags().contains(flag) && !seen.contains(&code);
            if pressed {
                seen.insert(code);
            } else {
                seen.remove(&code);
            }
            let _ = tx.send(InputEvent::Key { code, pressed });
            swallow(code, pressed)
        }
        ScrollWheel => {
            let dy = field(EventField::SCROLL_WHEEL_EVENT_DELTA_AXIS_1);
            // macOS 横向正值向左，协议里正值向右
            let dx = -field(EventField::SCROLL_WHEEL_EVENT_DELTA_AXIS_2);
            if (dx, dy) != (0, 0) {
                let _ = tx.send(InputEvent::Wheel { dx, dy });
            }
            remote
        }
        TapDisabledByTimeout | TapDisabledByUserInput => {
            TAP_DISABLED.store(true, Ordering::SeqCst);
            false
        }
        _ => false,
    };
    if block {
        event.set_type(Null);
    }
}

fn source() -> Result<CGEventSource> {
    CGEventSource::new(CGEventSourceStateID::HIDSystemState)
        .map_err(|_| anyhow!("cannot create macOS event source; allow Accessibility in System Settings"))
}

pub fn inject(event: InputEvent) -> Result<()> {
    let src = source()?;
    let mut state = INJECT.lock();
    let ev = match event {
        InputEvent::MouseMove { x, y } => {
            let (kind, button) = match state.buttons.first() {
                Some(1) => (CGEventType::LeftMouseDragged, CGMouseButton::Left),
                Some(2) => (CGEventType::RightMouseDragged, CGMouseButton::Right),
                Some(_) => (CGEventType::OtherMouseDragged, CGMouseButton::Center),
                None => (CGEventType::MouseMoved, CGMouseButton::Left),
            };
            CGEvent::new_mouse_event(src, kind, CGPoint::new(x as f64, y as f64), button)
                .map_err(|_| anyhow!("mouse event"))?
        }
        InputEvent::MouseRel { .. } => return Ok(()),
        InputEvent::MouseButton { button, pressed } => {
            let (kind, btn) = match (button, pressed) {
                (1, true) => (CGEventType::LeftMouseDown, CGMouseButton::Left),
                (1, false) => (CGEventType::LeftMouseUp, CGMouseButton::Left),
                (2, true) => (CGEventType::RightMouseDown, CGMouseButton::Right),
                (2, false) => (CGEventType::RightMouseUp, CGMouseButton::Right),
                (_, true) => (CGEventType::OtherMouseDown, CGMouseButton::Center),
                (_, false) => (CGEventType::OtherMouseUp, CGMouseButton::Center),
            };
            if pressed {
                state.buttons.insert(button);
                let count = match state.click {
                    Some((last, at, n)) if last == button && at.elapsed() < Duration::from_millis(500) => n + 1,
                    _ => 1,
                };
                state.click = Some((button, Instant::now(), count));
            } else {
                state.buttons.remove(&button);
            }
            let ev = CGEvent::new_mouse_event(src, kind, current_location(), btn).map_err(|_| anyhow!("button"))?;
            ev.set_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER, button as i64 - 1);
            ev.set_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE, state.click.map_or(1, |c| c.2));
            ev
        }
        InputEvent::Wheel { dx, dy } => CGEvent::new_scroll_event(src, ScrollEventUnit::LINE, 2, dy, -dx, 0)
            .map_err(|_| anyhow!("wheel"))?,
        InputEvent::Key { code, pressed } => {
            let Some(key) = keymap::mac_from_evdev(code) else {
                return Ok(());
            };
            if modifier_flag(code).is_some() {
                if pressed {
                    state.mods.insert(code);
                } else {
                    state.mods.remove(&code);
                }
            }
            CGEvent::new_keyboard_event(src, key, pressed).map_err(|_| anyhow!("key"))?
        }
    };
    let held = state.mods.iter().filter_map(|c| modifier_flag(*c)).fold(CGEventFlags::CGEventFlagNull, |a, b| a | b);
    let is_modifier = matches!(event, InputEvent::Key { code, .. } if modifier_flag(code).is_some());
    if !is_modifier {
        ev.set_flags(ev.get_flags() | held);
    }
    ev.post(CGEventTapLocation::HID);
    Ok(())
}

fn current_location() -> CGPoint {
    if let Ok(src) = CGEventSource::new(CGEventSourceStateID::CombinedSessionState) {
        if let Ok(ev) = CGEvent::new(src) {
            return ev.location();
        }
    }
    CGPoint::new(0.0, 0.0)
}

pub fn warp_cursor(x: i32, y: i32) -> Result<()> {
    CGDisplay::warp_mouse_cursor_position(CGPoint::new(x as f64, y as f64))
        .map_err(|e| anyhow!("cannot move cursor: {e}"))?;
    // 否则系统会在移动光标后短暂忽略鼠标输入
    let _ = CGDisplay::associate_mouse_and_mouse_cursor_position(!GRAB.load(Ordering::SeqCst));
    Ok(())
}

/// 控制对方时关掉本机全局快捷键，否则 Control+Space、Command+Space 会被输入法和聚焦搜索吃掉。
fn set_system_hotkeys(grab: bool) {
    unsafe {
        let conn = dlsym_first(&[b"_CGSDefaultConnection\0", b"CGSDefaultConnection\0"]);
        let set = dlsym_first(&[b"CGSSetGlobalHotKeyOperatingMode\0"]);
        if conn.is_null() || set.is_null() {
            return;
        }
        let cid = std::mem::transmute::<*mut libc::c_void, unsafe extern "C" fn() -> i32>(conn)();
        let mode = if grab { 1 } else { 0 };
        let _ = std::mem::transmute::<*mut libc::c_void, unsafe extern "C" fn(i32, i32) -> i32>(set)(cid, mode);
    }
}

fn dlsym_first(names: &[&[u8]]) -> *mut libc::c_void {
    for name in names {
        let ptr = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr() as *const _) };
        if !ptr.is_null() {
            return ptr;
        }
    }
    std::ptr::null_mut()
}

pub fn grab_local_input(grab: bool) -> Result<()> {
    GRAB.store(grab, Ordering::SeqCst);
    // 调用本文件的 set_system_hotkeys：接管期间把系统快捷键交给事件监听
    set_system_hotkeys(grab);
    // 控制对方时让本机光标停住，移动量仍能从事件里读到
    CGDisplay::associate_mouse_and_mouse_cursor_position(!grab).map_err(|e| anyhow!("cannot lock cursor: {e}"))
}
