use super::CaptureHandle;
use crate::input::InputEvent;
use anyhow::Result;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use tokio::sync::mpsc;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP, MOUSEEVENTF_ABSOLUTE,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
    MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEINPUT, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetSystemMetrics, SetCursorPos, ShowCursor, SM_CXSCREEN, SM_CYSCREEN,
};

pub fn screen_size() -> (u32, u32) {
    unsafe {
        (
            GetSystemMetrics(SM_CXSCREEN) as u32,
            GetSystemMetrics(SM_CYSCREEN) as u32,
        )
    }
}

pub fn start_capture(tx: mpsc::UnboundedSender<InputEvent>) -> Result<CaptureHandle> {
    let running = Arc::new(AtomicBool::new(true));
    let flag = running.clone();
    thread::Builder::new()
        .name("deskcross-capture".into())
        .spawn(move || {
            let mut last = (0, 0);
            while flag.load(Ordering::SeqCst) {
                unsafe {
                    let mut pt = POINT::default();
                    if GetCursorPos(&mut pt).is_ok() && (pt.x, pt.y) != last {
                        last = (pt.x, pt.y);
                        let _ = tx.send(InputEvent::MouseMove { x: pt.x, y: pt.y });
                    }
                }
                thread::sleep(Duration::from_millis(8));
            }
        })?;
    Ok(CaptureHandle::new(move || {
        running.store(false, Ordering::SeqCst);
    }))
}

pub fn inject(event: InputEvent) -> Result<()> {
    unsafe {
        match event {
            InputEvent::MouseMove { x, y } => {
                let (w, h) = screen_size();
                let ax = ((x as i64) * 65535 / w.max(1) as i64) as i32;
                let ay = ((y as i64) * 65535 / h.max(1) as i64) as i32;
                send_mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE, ax, ay, 0)?;
            }
            InputEvent::MouseRel { dx, dy } => {
                send_mouse(MOUSEEVENTF_MOVE, dx, dy, 0)?;
            }
            InputEvent::MouseButton { button, pressed } => {
                let flag = match (button, pressed) {
                    (2, true) => MOUSEEVENTF_RIGHTDOWN,
                    (2, false) => MOUSEEVENTF_RIGHTUP,
                    (3, true) => MOUSEEVENTF_MIDDLEDOWN,
                    (3, false) => MOUSEEVENTF_MIDDLEUP,
                    (_, true) => MOUSEEVENTF_LEFTDOWN,
                    (_, false) => MOUSEEVENTF_LEFTUP,
                };
                send_mouse(flag, 0, 0, 0)?;
            }
            InputEvent::Wheel { dy, .. } => {
                send_mouse(MOUSEEVENTF_WHEEL, 0, 0, dy * 120)?;
            }
            InputEvent::Key { code, pressed } => {
                let mut input = INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(code as u16),
                            wScan: 0,
                            dwFlags: if pressed { Default::default() } else { KEYEVENTF_KEYUP },
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                };
                SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
                let _ = &mut input;
            }
        }
    }
    Ok(())
}

unsafe fn send_mouse(
    flags: windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS,
    dx: i32,
    dy: i32,
    data: i32,
) -> Result<()> {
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
    SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
    Ok(())
}

pub fn warp_cursor(x: i32, y: i32) -> Result<()> {
    unsafe {
        SetCursorPos(x, y)?;
    }
    Ok(())
}

pub fn set_local_cursor_visible(visible: bool) -> Result<()> {
    unsafe {
        ShowCursor(visible);
    }
    Ok(())
}

pub fn grab_local_input(_grab: bool) -> Result<()> {
    Ok(())
}

#[allow(dead_code)]
fn _unused_rect() -> RECT {
    RECT::default()
}
