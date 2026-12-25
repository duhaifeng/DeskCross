use crate::input::InputEvent;
use anyhow::Result;
use tokio::sync::mpsc;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
use linux as sys;
#[cfg(target_os = "macos")]
use macos as sys;
#[cfg(windows)]
use windows as sys;

pub fn os_name() -> &'static str {
    std::env::consts::OS
}

pub fn screen_size() -> (u32, u32) {
    sys::screen_size()
}

pub fn start_capture(tx: mpsc::UnboundedSender<InputEvent>) -> Result<CaptureHandle> {
    sys::start_capture(tx)
}

pub fn inject(event: InputEvent) -> Result<()> {
    sys::inject(event)
}

pub fn warp_cursor(x: i32, y: i32) -> Result<()> {
    sys::warp_cursor(x, y)
}

pub fn set_local_cursor_visible(visible: bool) -> Result<()> {
    sys::set_local_cursor_visible(visible)
}

pub fn grab_local_input(grab: bool) -> Result<()> {
    sys::grab_local_input(grab)
}

pub struct CaptureHandle {
    stop: Option<Box<dyn FnOnce() + Send>>,
}

impl CaptureHandle {
    pub fn new(stop: impl FnOnce() + Send + 'static) -> Self {
        Self {
            stop: Some(Box::new(stop)),
        }
    }
}

impl Drop for CaptureHandle {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            stop();
        }
    }
}
