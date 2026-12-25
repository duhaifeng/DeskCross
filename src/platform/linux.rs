use super::CaptureHandle;
use crate::input::InputEvent;
use anyhow::{anyhow, Context, Result};
use evdev::{
    uinput::VirtualDevice, AbsInfo, AbsoluteAxisCode, AttributeSet, Device, EventType, InputEvent as Ev,
    KeyCode, RelativeAxisCode, UinputAbsSetup,
};
use parking_lot::Mutex;
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use tokio::sync::mpsc;

struct LinuxState {
    virt: Option<VirtualDevice>,
    grabbed: Vec<Device>,
}

static STATE: Mutex<LinuxState> = Mutex::new(LinuxState {
    virt: None,
    grabbed: Vec::new(),
});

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
    let (width, height) = screen_size();
    thread::Builder::new()
        .name("deskcross-capture".into())
        .spawn(move || capture_loop(tx, flag, width, height))?;
    Ok(CaptureHandle::new(move || {
        running.store(false, Ordering::SeqCst);
        let _ = grab_local_input(false);
    }))
}

fn capture_loop(
    tx: mpsc::UnboundedSender<InputEvent>,
    running: Arc<AtomicBool>,
    width: u32,
    height: u32,
) {
    let mut devices = open_input_devices();
    let mut x = (width / 2) as i32;
    let mut y = (height / 2) as i32;
    while running.load(Ordering::SeqCst) {
        if devices.is_empty() {
            thread::sleep(Duration::from_millis(500));
            devices = open_input_devices();
            continue;
        }
        let mut any = false;
        for dev in devices.iter_mut() {
            match dev.fetch_events() {
                Ok(events) => {
                    for ev in events {
                        any = true;
                        if let Some(out) = map_event(ev, &mut x, &mut y, width, height) {
                            let _ = tx.send(out);
                        }
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => {}
            }
        }
        if !any {
            thread::sleep(Duration::from_millis(2));
        }
    }
}

fn open_input_devices() -> Vec<Device> {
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
        if let Ok(dev) = Device::open(&path) {
            let keys = dev.supported_keys();
            let rel = dev.supported_relative_axes();
            let interesting = keys
                .map(|k| k.contains(KeyCode::KEY_A) || k.contains(KeyCode::BTN_LEFT))
                .unwrap_or(false)
                || rel
                    .map(|r| {
                        r.contains(RelativeAxisCode::REL_X) || r.contains(RelativeAxisCode::REL_WHEEL)
                    })
                    .unwrap_or(false);
            if interesting {
                let _ = dev.set_nonblocking(true);
                out.push(dev);
            }
        }
    }
    out
}

fn map_event(
    ev: Ev,
    x: &mut i32,
    y: &mut i32,
    width: u32,
    height: u32,
) -> Option<InputEvent> {
    match ev.destructure() {
        evdev::EventSummary::RelativeAxis(_, RelativeAxisCode::REL_X, v) => {
            *x = (*x + v).clamp(0, width.saturating_sub(1) as i32);
            Some(InputEvent::MouseMove { x: *x, y: *y })
        }
        evdev::EventSummary::RelativeAxis(_, RelativeAxisCode::REL_Y, v) => {
            *y = (*y + v).clamp(0, height.saturating_sub(1) as i32);
            Some(InputEvent::MouseMove { x: *x, y: *y })
        }
        evdev::EventSummary::RelativeAxis(_, RelativeAxisCode::REL_WHEEL, v) => {
            Some(InputEvent::Wheel { dx: 0, dy: v })
        }
        evdev::EventSummary::RelativeAxis(_, RelativeAxisCode::REL_HWHEEL, v) => {
            Some(InputEvent::Wheel { dx: v, dy: 0 })
        }
        evdev::EventSummary::Key(_, key, value) => {
            let pressed = value != 0;
            if key.0 >= KeyCode::BTN_LEFT.0 && key.0 <= KeyCode::BTN_TASK.0 {
                let button = match key {
                    KeyCode::BTN_LEFT => 1,
                    KeyCode::BTN_RIGHT => 2,
                    KeyCode::BTN_MIDDLE => 3,
                    _ => 1,
                };
                Some(InputEvent::MouseButton { button, pressed })
            } else {
                Some(InputEvent::Key {
                    code: key.0 as u32,
                    pressed,
                })
            }
        }
        _ => None,
    }
}

fn ensure_virtual() -> Result<()> {
    let mut state = STATE.lock();
    if state.virt.is_some() {
        return Ok(());
    }
    let mut keys = AttributeSet::<KeyCode>::new();
    for code in 1..0x2ff {
        keys.insert(KeyCode(code));
    }
    let mut rel = AttributeSet::<RelativeAxisCode>::new();
    rel.insert(RelativeAxisCode::REL_X);
    rel.insert(RelativeAxisCode::REL_Y);
    rel.insert(RelativeAxisCode::REL_WHEEL);
    rel.insert(RelativeAxisCode::REL_HWHEEL);
    let (w, h) = screen_size();
    let abs_x = UinputAbsSetup::new(
        AbsoluteAxisCode::ABS_X,
        AbsInfo::new(0, 0, w.saturating_sub(1) as i32, 0, 0, 1),
    );
    let abs_y = UinputAbsSetup::new(
        AbsoluteAxisCode::ABS_Y,
        AbsInfo::new(0, 0, h.saturating_sub(1) as i32, 0, 0, 1),
    );
    let virt = VirtualDevice::builder()
        .context("cannot create virtual input device; add this user to the input group and ensure /dev/uinput is accessible")?
        .name("DeskCross Virtual Input")
        .with_keys(&keys)?
        .with_relative_axes(&rel)?
        .with_absolute_axis(&abs_x)?
        .with_absolute_axis(&abs_y)?
        .build()
        .context("failed to create uinput device")?;
    state.virt = Some(virt);
    Ok(())
}

pub fn inject(event: InputEvent) -> Result<()> {
    ensure_virtual()?;
    let mut state = STATE.lock();
    let virt = state.virt.as_mut().ok_or_else(|| anyhow!("uinput missing"))?;
    match event {
        InputEvent::MouseMove { x, y } => {
            virt.emit(&[
                Ev::new(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_X.0, x),
                Ev::new(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_Y.0, y),
                Ev::new(EventType::SYNCHRONIZATION.0, 0, 0),
            ])?;
        }
        InputEvent::MouseRel { dx, dy } => {
            virt.emit(&[
                Ev::new(EventType::RELATIVE.0, RelativeAxisCode::REL_X.0, dx),
                Ev::new(EventType::RELATIVE.0, RelativeAxisCode::REL_Y.0, dy),
                Ev::new(EventType::SYNCHRONIZATION.0, 0, 0),
            ])?;
        }
        InputEvent::MouseButton { button, pressed } => {
            let key = match button {
                2 => KeyCode::BTN_RIGHT,
                3 => KeyCode::BTN_MIDDLE,
                _ => KeyCode::BTN_LEFT,
            };
            virt.emit(&[
                Ev::new(EventType::KEY.0, key.0, pressed as i32),
                Ev::new(EventType::SYNCHRONIZATION.0, 0, 0),
            ])?;
        }
        InputEvent::Wheel { dx, dy } => {
            if dy != 0 {
                virt.emit(&[
                    Ev::new(EventType::RELATIVE.0, RelativeAxisCode::REL_WHEEL.0, dy),
                    Ev::new(EventType::SYNCHRONIZATION.0, 0, 0),
                ])?;
            }
            if dx != 0 {
                virt.emit(&[
                    Ev::new(EventType::RELATIVE.0, RelativeAxisCode::REL_HWHEEL.0, dx),
                    Ev::new(EventType::SYNCHRONIZATION.0, 0, 0),
                ])?;
            }
        }
        InputEvent::Key { code, pressed } => {
            virt.emit(&[
                Ev::new(EventType::KEY.0, code as u16, pressed as i32),
                Ev::new(EventType::SYNCHRONIZATION.0, 0, 0),
            ])?;
        }
    }
    Ok(())
}

pub fn warp_cursor(x: i32, y: i32) -> Result<()> {
    inject(InputEvent::MouseMove { x, y })
}

pub fn set_local_cursor_visible(_visible: bool) -> Result<()> {
    Ok(())
}

pub fn grab_local_input(grab: bool) -> Result<()> {
    let mut state = STATE.lock();
    if grab {
        if !state.grabbed.is_empty() {
            return Ok(());
        }
        for mut dev in open_input_devices() {
            if dev.grab().is_ok() {
                state.grabbed.push(dev);
            }
        }
        Ok(())
    } else {
        for mut dev in state.grabbed.drain(..) {
            let _ = dev.ungrab();
        }
        Ok(())
    }
}
