//! 按键码转换。网络上统一传 Linux evdev 键码，macOS 和 Windows 在各自的收发两端转换。
#![cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]

/// (evdev, macOS 虚拟键码)。Win/Super 键对应 Command。
const MAC: &[(u32, u16)] = &[
    // Esc、数字行
    (1, 53), (2, 18), (3, 19), (4, 20), (5, 21), (6, 23), (7, 22), (8, 26), (9, 28), (10, 25),
    (11, 29), (12, 27), (13, 24), (14, 51),
    // Tab 行
    (15, 48), (16, 12), (17, 13), (18, 14), (19, 15), (20, 17), (21, 16), (22, 32), (23, 34),
    (24, 31), (25, 35), (26, 33), (27, 30), (28, 36),
    // Ctrl、主行
    (29, 59), (30, 0), (31, 1), (32, 2), (33, 3), (34, 5), (35, 4), (36, 38), (37, 40), (38, 37),
    (39, 41), (40, 39), (41, 50),
    // Shift 行
    (42, 56), (43, 42), (44, 6), (45, 7), (46, 8), (47, 9), (48, 11), (49, 45), (50, 46),
    (51, 43), (52, 47), (53, 44), (54, 60), (55, 67), (56, 58), (57, 49), (58, 57),
    // F1-F10
    (59, 122), (60, 120), (61, 99), (62, 118), (63, 96), (64, 97), (65, 98), (66, 100),
    (67, 101), (68, 109),
    // 小键盘、F11、F12
    (69, 71), (71, 89), (72, 91), (73, 92), (74, 78), (75, 86), (76, 87), (77, 88), (78, 69),
    (79, 83), (80, 84), (81, 85), (82, 82), (83, 65), (86, 10), (87, 103), (88, 111),
    // 右侧修饰键、导航区、媒体键
    (96, 76), (97, 62), (98, 75), (99, 105), (100, 61), (102, 115), (103, 126), (104, 116),
    (105, 123), (106, 124), (107, 119), (108, 125), (109, 121), (110, 114), (111, 117),
    (113, 74), (114, 73), (115, 72), (117, 81), (125, 55), (126, 54), (127, 110),
];

/// (evdev, Windows 扩展键扫描码)。其余 1..=88 的扫描码与 evdev 键码相同。
const WIN_EXTENDED: &[(u32, u16)] = &[
    (69, 0x45), (96, 0x1C), (97, 0x1D), (98, 0x35), (99, 0x37), (100, 0x38), (102, 0x47),
    (103, 0x48), (104, 0x49), (105, 0x4B), (106, 0x4D), (107, 0x4F), (108, 0x50), (109, 0x51),
    (110, 0x52), (111, 0x53), (113, 0x20), (114, 0x2E), (115, 0x30), (125, 0x5B), (126, 0x5C),
    (127, 0x5D),
];

pub fn mac_from_evdev(code: u32) -> Option<u16> {
    MAC.iter().find(|(e, _)| *e == code).map(|(_, m)| *m)
}

pub fn evdev_from_mac(key: u16) -> Option<u32> {
    MAC.iter().find(|(_, m)| *m == key).map(|(e, _)| *e)
}

/// 返回 (扫描码, 是否扩展键)
pub fn win_from_evdev(code: u32) -> Option<(u16, bool)> {
    if let Some((_, scan)) = WIN_EXTENDED.iter().find(|(e, _)| *e == code) {
        return Some((*scan, true));
    }
    (1..=88).contains(&code).then_some((code as u16, false))
}

pub fn evdev_from_win(scan: u16, extended: bool) -> Option<u32> {
    match (scan, extended) {
        // 右 Shift 有时带扩展标记；不带扩展标记的 0x45 是 Pause
        (0x36, _) => Some(54),
        (0x45, false) => Some(119),
        (_, true) => WIN_EXTENDED.iter().find(|(_, s)| *s == scan).map(|(e, _)| *e),
        (1..=88, false) => Some(scan as u32),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn letter_a_maps_per_system() {
        assert_eq!(mac_from_evdev(30), Some(0));
        assert_eq!(win_from_evdev(30), Some((0x1E, false)));
    }

    #[test]
    fn tables_round_trip_without_duplicates() {
        let evdev: HashSet<u32> = MAC.iter().map(|p| p.0).collect();
        let mac: HashSet<u16> = MAC.iter().map(|p| p.1).collect();
        assert_eq!(evdev.len(), MAC.len());
        assert_eq!(mac.len(), MAC.len());
        for (code, key) in MAC {
            assert_eq!(evdev_from_mac(*key), Some(*code));
            if let Some((scan, ext)) = win_from_evdev(*code) {
                assert_eq!(evdev_from_win(scan, ext), Some(*code));
            }
        }
    }
}
