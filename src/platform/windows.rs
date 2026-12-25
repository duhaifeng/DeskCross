use super::CaptureHandle;
use crate::input::InputEvent;
use crate::keymap;
use anyhow::{anyhow, Result};
use parking_lot::Mutex;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::thread;
use tokio::sync::mpsc;
use windows::Win32::Foundation::{LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSEEVENTF_ABSOLUTE,
    MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, MOUSE_EVENT_FLAGS,
    VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetMessageW, GetSystemMetrics, PeekMessageW, PostThreadMessageW, SetCursorPos,
    SetWindowsHookExW, UnhookWindowsHookEx, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_INJECTED,
    LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, SM_CXSCREEN, SM_CYSCREEN, WH_KEYBOARD_LL,
    WH_MOUSE_LL, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP,
    WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_QUIT, WM_RBUTTONDOWN, WM_RBUTTONUP,
    WM_SYSKEYDOWN, WM_XBUTTONDOWN, WM_XBUTTONUP,
};

static SENDER: Mutex<Option<mpsc::UnboundedSender<InputEvent>>> = Mutex::new(None);
/// 是否正在控制另一台电脑
static GRAB: AtomicBool = AtomicBool::new(false);
/// 刚独占时丢掉第一条移动，它可能是按移动光标之前的位置算的
static SKIP_MOVE: AtomicBool = AtomicBool::new(false);
/// 按下时已被拦下的键；只拦它们的松开，避免本机出现卡键。鼠标键记为 0x1000 + 编号。
static SWALLOWED: Mutex<BTreeSet<u32>> = Mutex::new(BTreeSet::new());
/// 高精度滚轮不足一格的余量 (横, 纵)
static WHEEL_REST: (AtomicI32, AtomicI32) = (AtomicI32::new(0), AtomicI32::new(0));

pub fn screen_size() -> (u32, u32) {
    unsafe {
        (
            GetSystemMetrics(SM_CXSCREEN) as u32,
            GetSystemMetrics(SM_CYSCREEN) as u32,
        )
    }
}

pub fn prepare() -> Result<()> {
    Ok(())
}

pub fn start_capture(tx: mpsc::UnboundedSender<InputEvent>) -> Result<CaptureHandle> {
    *SENDER.lock() = Some(tx);
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    thread::Builder::new()
        .name("deskcross-capture".into())
        .spawn(move || unsafe {
            let mut msg = MSG::default();
            // 先建立消息队列，保证停止时的 WM_QUIT 能投递到
            let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
            let keyboard = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), None, 0);
            let mouse = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), None, 0);
            let ok = keyboard.is_ok() && mouse.is_ok();
            let _ = ready_tx.send(ok.then(|| GetCurrentThreadId()));
            if ok {
                // 低级钩子靠本线程的消息循环触发
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {}
            }
            for hook in [keyboard, mouse].into_iter().flatten() {
                let _ = UnhookWindowsHookEx(hook);
            }
        })?;
    let Ok(Some(thread_id)) = ready_rx.recv() else {
        return Err(anyhow!("cannot install keyboard and mouse hooks"));
    };
    Ok(CaptureHandle::new(move || {
        GRAB.store(false, Ordering::SeqCst);
        unsafe {
            let _ = PostThreadMessageW(thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }))
}

fn emit(event: InputEvent) {
    if let Some(tx) = SENDER.lock().as_ref() {
        let _ = tx.send(event);
    }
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

unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let info = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        // 超过 0xFF 的扫描码是 AltGr 附带的假 Ctrl
        if !info.flags.contains(LLKHF_INJECTED) && info.scanCode <= 0xFF {
            let extended = info.flags.contains(LLKHF_EXTENDED);
            if let Some(key) = keymap::evdev_from_win(info.scanCode as u16, extended) {
                let pressed = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
                emit(InputEvent::Key { code: key, pressed });
                if swallow(key, pressed) {
                    return LRESULT(1);
                }
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

unsafe extern "system" fn mouse_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
        if info.flags & LLMHF_INJECTED == 0 {
            let message = wparam.0 as u32;
            let high = (info.mouseData >> 16) as i16;
            let remote = GRAB.load(Ordering::SeqCst);
            let block = match message {
                WM_MOUSEMOVE => {
                    let (w, h) = screen_size();
                    let (w, h) = (w as i32, h as i32);
                    if !remote {
                        emit(InputEvent::MouseMove {
                            x: info.pt.x.clamp(0, w - 1),
                            y: info.pt.y.clamp(0, h - 1),
                        });
                    } else if !SKIP_MOVE.swap(false, Ordering::SeqCst) {
                        // 光标被锁在屏幕中心，事件位置减去中心就是这次的移动量
                        emit(InputEvent::MouseRel { dx: info.pt.x - w / 2, dy: info.pt.y - h / 2 });
                    }
                    remote
                }
                WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                    let horizontal = message == WM_MOUSEHWHEEL;
                    let rest = if horizontal { &WHEEL_REST.0 } else { &WHEEL_REST.1 };
                    let total = rest.load(Ordering::SeqCst) + high as i32;
                    rest.store(total % 120, Ordering::SeqCst);
                    let steps = total / 120;
                    if steps != 0 {
                        let (dx, dy) = if horizontal { (steps, 0) } else { (0, steps) };
                        emit(InputEvent::Wheel { dx, dy });
                    }
                    remote
                }
                _ => {
                    let side = if high == 1 { 4 } else { 5 };
                    let button = match message {
                        WM_LBUTTONDOWN | WM_LBUTTONUP => Some(1),
                        WM_RBUTTONDOWN | WM_RBUTTONUP => Some(2),
                        WM_MBUTTONDOWN | WM_MBUTTONUP => Some(3),
                        WM_XBUTTONDOWN | WM_XBUTTONUP => Some(side),
                        _ => None,
                    };
                    button.is_some_and(|button| {
                        let pressed = matches!(
                            message,
                            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
                        );
                        emit(InputEvent::MouseButton { button, pressed });
                        swallow(0x1000 + button as u32, pressed)
                    })
                }
            };
            if block {
                return LRESULT(1);
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

pub fn inject(event: InputEvent) -> Result<()> {
    match event {
        InputEvent::MouseMove { x, y } => {
            let (w, h) = screen_size();
            let ax = (x as i64 * 65535 / (w.max(2) - 1) as i64) as i32;
            let ay = (y as i64 * 65535 / (h.max(2) - 1) as i64) as i32;
            send_mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE, ax, ay, 0);
        }
        InputEvent::MouseRel { .. } => {}
        InputEvent::MouseButton { button, pressed } => {
            let (down, up, data) = match button {
                1 => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
                2 => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
                3 => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
                4 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 1),
                5 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 2),
                _ => return Ok(()),
            };
            send_mouse(if pressed { down } else { up }, 0, 0, data);
        }
        InputEvent::Wheel { dx, dy } => {
            if dy != 0 {
                send_mouse(MOUSEEVENTF_WHEEL, 0, 0, dy * 120);
            }
            if dx != 0 {
                send_mouse(MOUSEEVENTF_HWHEEL, 0, 0, dx * 120);
            }
        }
        InputEvent::Key { code, pressed } => {
            let Some((scan, extended)) = keymap::win_from_evdev(code) else {
                return Ok(());
            };
            let mut flags = KEYEVENTF_SCANCODE;
            if extended {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            if !pressed {
                flags |= KEYEVENTF_KEYUP;
            }
            send_key(scan, flags);
        }
    }
    Ok(())
}

fn send_key(scan: u16, flags: KEYBD_EVENT_FLAGS) {
    let input = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    unsafe {
        SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
    }
}

fn send_mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data as u32,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    unsafe {
        SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
    }
}

pub fn warp_cursor(x: i32, y: i32) -> Result<()> {
    let point = POINT { x, y };
    unsafe {
        SetCursorPos(point.x, point.y)?;
    }
    Ok(())
}

pub fn grab_local_input(grab: bool) -> Result<()> {
    if grab {
        let (w, h) = screen_size();
        warp_cursor(w as i32 / 2, h as i32 / 2)?;
        SKIP_MOVE.store(true, Ordering::SeqCst);
    }
    GRAB.store(grab, Ordering::SeqCst);
    Ok(())
}
