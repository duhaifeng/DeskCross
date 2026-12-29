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
pub const KEY_RIGHTCTRL: u32 = 97;
pub const KEY_RIGHTALT: u32 = 100;

pub fn is_emergency_release(held: &std::collections::HashSet<u32>, code: u32, pressed: bool) -> bool {
    pressed
        && code == KEY_ESC
        && (held.contains(&KEY_LEFTCTRL) || held.contains(&KEY_RIGHTCTRL))
        && (held.contains(&KEY_LEFTALT) || held.contains(&KEY_RIGHTALT))
        && (held.contains(&KEY_LEFTSHIFT) || held.contains(&KEY_RIGHTSHIFT))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emergency_release_accepts_either_side() {
        let left = [KEY_LEFTCTRL, KEY_LEFTALT, KEY_LEFTSHIFT].into();
        let right = [KEY_RIGHTCTRL, KEY_RIGHTALT, KEY_RIGHTSHIFT].into();
        assert!(is_emergency_release(&left, KEY_ESC, true));
        assert!(is_emergency_release(&right, KEY_ESC, true));
        assert!(!is_emergency_release(&[KEY_LEFTCTRL, KEY_LEFTSHIFT].into(), KEY_ESC, true));
    }
}
