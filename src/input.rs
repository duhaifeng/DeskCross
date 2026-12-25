use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InputEvent {
    MouseMove { x: i32, y: i32 },
    MouseRel { dx: i32, dy: i32 },
    MouseButton { button: u8, pressed: bool },
    Wheel { dx: i32, dy: i32 },
    Key { code: u32, pressed: bool },
}

pub const KEY_ESC: u32 = 1;
pub const KEY_LEFTCTRL: u32 = 29;
pub const KEY_LEFTALT: u32 = 56;
pub const KEY_LEFTSHIFT: u32 = 42;
pub const KEY_RIGHTSHIFT: u32 = 54;

pub fn is_emergency_release(held: &std::collections::HashSet<u32>, code: u32, pressed: bool) -> bool {
    pressed
        && code == KEY_ESC
        && held.contains(&KEY_LEFTCTRL)
        && held.contains(&KEY_LEFTALT)
        && (held.contains(&KEY_LEFTSHIFT) || held.contains(&KEY_RIGHTSHIFT))
}
