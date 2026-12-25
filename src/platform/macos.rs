use super::CaptureHandle;
use crate::input::InputEvent;
use anyhow::{anyhow, Result};
use core_graphics::event::{
    CGEvent, CGEventTapLocation, CGEventType, CGMouseButton, EventField,
};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use tokio::sync::mpsc;

static GRAB: Mutex<bool> = Mutex::new(false);

pub fn screen_size() -> (u32, u32) {
    if let Ok(infos) = display_info::DisplayInfo::all() {
        if let Some(d) = infos.into_iter().find(|d| d.is_primary) {
            return (d.width, d.height);
        }
    }
    (1440, 900)
}

pub fn start_capture(tx: mpsc::UnboundedSender<InputEvent>) -> Result<CaptureHandle> {
    let running = Arc::new(AtomicBool::new(true));
    let flag = running.clone();
    thread::Builder::new()
        .name("deskcross-capture".into())
        .spawn(move || {
            let (w, h) = screen_size();
            let mut last = (w as i32 / 2, h as i32 / 2);
            while flag.load(Ordering::SeqCst) {
                if let Ok(src) = CGEventSource::new(CGEventSourceStateID::CombinedSessionState) {
                    if let Ok(ev) = CGEvent::new(src) {
                        let loc = ev.location();
                        let x = loc.x as i32;
                        let y = loc.y as i32;
                        if (x, y) != last {
                            last = (x, y);
                            let _ = tx.send(InputEvent::MouseMove { x, y });
                        }
                    }
                }
                thread::sleep(Duration::from_millis(8));
            }
        })?;
    Ok(CaptureHandle::new(move || {
        running.store(false, Ordering::SeqCst);
    }))
}

fn source() -> Result<CGEventSource> {
    CGEventSource::new(CGEventSourceStateID::HIDSystemState)
        .map_err(|_| anyhow!("cannot create macOS event source; allow Accessibility in System Settings"))
}

pub fn inject(event: InputEvent) -> Result<()> {
    let src = source()?;
    match event {
        InputEvent::MouseMove { x, y } | InputEvent::MouseRel { dx: x, dy: y } => {
            let point = core_graphics::geometry::CGPoint::new(x as f64, y as f64);
            let ev = CGEvent::new_mouse_event(src, CGEventType::MouseMoved, point, CGMouseButton::Left)
                .map_err(|_| anyhow!("mouse event"))?;
            ev.post(CGEventTapLocation::HID);
        }
        InputEvent::MouseButton { button, pressed } => {
            let loc = current_location();
            let (ty, btn) = match (button, pressed) {
                (2, true) => (CGEventType::RightMouseDown, CGMouseButton::Right),
                (2, false) => (CGEventType::RightMouseUp, CGMouseButton::Right),
                (3, true) => (CGEventType::OtherMouseDown, CGMouseButton::Center),
                (3, false) => (CGEventType::OtherMouseUp, CGMouseButton::Center),
                (_, true) => (CGEventType::LeftMouseDown, CGMouseButton::Left),
                (_, false) => (CGEventType::LeftMouseUp, CGMouseButton::Left),
            };
            let ev = CGEvent::new_mouse_event(src, ty, loc, btn).map_err(|_| anyhow!("button"))?;
            ev.post(CGEventTapLocation::HID);
        }
        InputEvent::Wheel { dy, .. } => {
            let ev = CGEvent::new_scroll_event(src, 0, 1, dy, 0, 0).map_err(|_| anyhow!("wheel"))?;
            ev.post(CGEventTapLocation::HID);
        }
        InputEvent::Key { code, pressed } => {
            let ev = CGEvent::new_keyboard_event(src, code as u16, pressed)
                .map_err(|_| anyhow!("key"))?;
            ev.post(CGEventTapLocation::HID);
        }
    }
    Ok(())
}

fn current_location() -> core_graphics::geometry::CGPoint {
    if let Ok(src) = CGEventSource::new(CGEventSourceStateID::CombinedSessionState) {
        if let Ok(ev) = CGEvent::new(src) {
            return ev.location();
        }
    }
    core_graphics::geometry::CGPoint::new(0.0, 0.0)
}

pub fn warp_cursor(x: i32, y: i32) -> Result<()> {
    inject(InputEvent::MouseMove { x, y })
}

pub fn set_local_cursor_visible(_visible: bool) -> Result<()> {
    Ok(())
}

pub fn grab_local_input(grab: bool) -> Result<()> {
    *GRAB.lock() = grab;
    Ok(())
}

#[allow(dead_code)]
fn _keep_event_field() {
    let _ = EventField::MOUSE_EVENT_DELTA_X;
}
