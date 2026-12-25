use crate::protocol::Edge;
use serde::{Deserialize, Serialize};

/// 布局画布上每块屏幕的尺寸，与界面绘制保持一致。
pub const TILE_W: i32 = 184;
pub const TILE_H: i32 = 126;
/// 旧版格子布局的间距，用来把格子坐标换成自由坐标。
const GRID_GAP: i32 = 18;
/// 两块屏幕贴边后留下的缝，以及判定相邻时允许的最大缝隙。
const TOUCH_GAP: i32 = 12;
const NEAR_GAP: i32 = 28;
const MIN_OVERLAP: i32 = 16;
const SNAP: i32 = 28;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Screen {
    pub id: String,
    pub name: String,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub os: String,
    /// 旧版格子坐标，只用于读取旧配置。
    #[serde(default)]
    pub col: i32,
    #[serde(default)]
    pub row: i32,
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Link {
    pub from: String,
    pub edge: Edge,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    pub screens: Vec<Screen>,
    pub links: Vec<Link>,
    /// 为 true 时屏幕使用自由坐标；旧配置没有这个字段。
    #[serde(default)]
    pub free: bool,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            screens: Vec::new(),
            links: Vec::new(),
            free: true,
        }
    }
}

impl Layout {
    pub fn migrate_grid(&mut self) {
        if self.free {
            return;
        }
        let stride_x = TILE_W + GRID_GAP;
        let stride_y = TILE_H + GRID_GAP;
        for screen in &mut self.screens {
            screen.x = screen.col * stride_x;
            screen.y = screen.row * stride_y;
        }
        self.free = true;
        self.rebuild_links();
    }

    /// 鼠标从 `from` 的某条边离开时，按离开位置找到贴着的屏幕，并换算进入坐标。
    pub fn cross(&self, from: &str, edge: Edge, ex: i32, ey: i32) -> Option<(String, i32, i32)> {
        let src = self.screens.iter().find(|s| s.id == from)?;
        let along = match edge {
            Edge::Left | Edge::Right => {
                src.y as f32 + ey as f32 / src.height.max(1) as f32 * TILE_H as f32
            }
            Edge::Up | Edge::Down => {
                src.x as f32 + ex as f32 / src.width.max(1) as f32 * TILE_W as f32
            }
        };
        let mut best: Option<(&Screen, i32)> = None;
        for other in &self.screens {
            if other.id == src.id || !touches(src, other, edge) {
                continue;
            }
            let (start, end) = match edge {
                Edge::Left | Edge::Right => (other.y, other.y + TILE_H),
                Edge::Up | Edge::Down => (other.x, other.x + TILE_W),
            };
            if along < start as f32 || along > end as f32 {
                continue;
            }
            let overlap = overlap_len(src, other, edge);
            if best.map(|(_, old)| overlap > old).unwrap_or(true) {
                best = Some((other, overlap));
            }
        }
        let (dst, _) = best?;
        let tw = dst.width.max(1) as i32;
        let th = dst.height.max(1) as i32;
        let (nx, ny) = match edge {
            Edge::Right | Edge::Left => {
                let t = ((along - dst.y as f32) / TILE_H as f32).clamp(0.0, 1.0);
                let ny = (t * th as f32) as i32;
                let nx = if edge == Edge::Right { 1 } else { tw - 2 };
                (nx, ny)
            }
            Edge::Down | Edge::Up => {
                let t = ((along - dst.x as f32) / TILE_W as f32).clamp(0.0, 1.0);
                let nx = (t * tw as f32) as i32;
                let ny = if edge == Edge::Down { 1 } else { th - 2 };
                (nx, ny)
            }
        };
        Some((
            dst.id.clone(),
            nx.clamp(0, tw - 1),
            ny.clamp(0, th - 1),
        ))
    }

    /// 远端光标移动 `delta`。越过某条边且那一侧贴着屏幕时，返回那块屏幕和进入坐标；
    /// 否则返回原屏幕和限制在屏幕内的坐标。`locked` 用于按住鼠标键时不允许切屏。
    pub fn travel(&self, from: &str, point: (i32, i32), delta: (i32, i32), locked: bool) -> (String, i32, i32) {
        let Some(screen) = self.screens.iter().find(|s| s.id == from) else {
            return (from.to_string(), point.0, point.1);
        };
        let (w, h) = (screen.width.max(1) as i32, screen.height.max(1) as i32);
        let (x, y) = (point.0 + delta.0, point.1 + delta.1);
        let (cx, cy) = (x.clamp(0, w - 1), y.clamp(0, h - 1));
        let overshoot = [
            (x < 0, Edge::Left),
            (x > w - 1, Edge::Right),
            (y < 0, Edge::Up),
            (y > h - 1, Edge::Down),
        ];
        for (over, edge) in overshoot {
            if over && !locked {
                if let Some(hit) = self.cross(from, edge, cx, cy) {
                    return hit;
                }
            }
        }
        (from.to_string(), cx, cy)
    }

    pub fn upsert_screen(&mut self, screen: Screen) {
        self.migrate_grid();
        if let Some(existing) = self.screens.iter_mut().find(|s| s.id == screen.id) {
            existing.name = screen.name;
            existing.width = screen.width;
            existing.height = screen.height;
            if !screen.os.is_empty() {
                existing.os = screen.os;
            }
        } else {
            let mut screen = screen;
            if self.overlaps_any(&screen, None) {
                let (x, y) = self.next_free_spot();
                screen.x = x;
                screen.y = y;
            }
            self.screens.push(screen);
        }
        self.rebuild_links();
    }

    pub fn move_screen(&mut self, id: &str, x: i32, y: i32) {
        self.migrate_grid();
        let (x, y) = self.snap_position(id, x, y);
        let (x, y) = self.separate(id, x, y);
        let Some(screen) = self.screens.iter_mut().find(|s| s.id == id) else {
            return;
        };
        screen.x = x;
        screen.y = y;
        self.rebuild_links();
    }

    pub fn remove_screen(&mut self, id: &str) {
        self.screens.retain(|screen| screen.id != id);
        self.rebuild_links();
    }

    pub fn rebuild_links(&mut self) {
        self.links.clear();
        let screens = self.screens.clone();
        for a in &screens {
            for b in &screens {
                if a.id == b.id {
                    continue;
                }
                for edge in [Edge::Right, Edge::Left, Edge::Up, Edge::Down] {
                    if touches(a, b, edge) {
                        self.links.push(Link {
                            from: a.id.clone(),
                            edge,
                            to: b.id.clone(),
                        });
                    }
                }
            }
        }
    }

    /// 靠近其他屏幕的边时吸过去，另一轴保持用户放下的位置，因此可以错位摆放。
    pub fn snap_position(&self, id: &str, x: i32, y: i32) -> (i32, i32) {
        let mut x = x;
        let mut y = y;
        let mut best_x: Option<(i32, i32)> = None;
        let mut best_y: Option<(i32, i32)> = None;
        for other in &self.screens {
            if other.id == id {
                continue;
            }
            let candidates_x = [
                other.x + TILE_W + TOUCH_GAP,
                other.x - TILE_W - TOUCH_GAP,
            ];
            let candidates_y = [
                other.y + TILE_H + TOUCH_GAP,
                other.y - TILE_H - TOUCH_GAP,
            ];
            for cand in candidates_x {
                let dist = (x - cand).abs();
                let overlap = range_overlap(y, y + TILE_H, other.y, other.y + TILE_H);
                if dist <= SNAP && overlap >= MIN_OVERLAP && best_x.map(|(_, d)| dist < d).unwrap_or(true)
                {
                    best_x = Some((cand, dist));
                }
            }
            for cand in candidates_y {
                let dist = (y - cand).abs();
                let overlap = range_overlap(x, x + TILE_W, other.x, other.x + TILE_W);
                if dist <= SNAP && overlap >= MIN_OVERLAP && best_y.map(|(_, d)| dist < d).unwrap_or(true)
                {
                    best_y = Some((cand, dist));
                }
            }
            // 边已经大致对齐时，允许把另一侧也吸齐，方便排成一行或一列。
            let near_y = range_overlap(y, y + TILE_H, other.y - SNAP, other.y + TILE_H + SNAP) > 0;
            let near_x = range_overlap(x, x + TILE_W, other.x - SNAP, other.x + TILE_W + SNAP) > 0;
            if near_y
                && (x - other.x).abs() <= SNAP
                && best_x.map(|(_, d)| (x - other.x).abs() < d).unwrap_or(true)
            {
                best_x = Some((other.x, (x - other.x).abs()));
            }
            if near_x
                && (y - other.y).abs() <= SNAP
                && best_y.map(|(_, d)| (y - other.y).abs() < d).unwrap_or(true)
            {
                best_y = Some((other.y, (y - other.y).abs()));
            }
        }
        if let Some((cand, _)) = best_x {
            x = cand;
        }
        if let Some((cand, _)) = best_y {
            y = cand;
        }
        (x, y)
    }

    fn separate(&self, id: &str, mut x: i32, mut y: i32) -> (i32, i32) {
        for _ in 0..8 {
            let mut moved = false;
            for other in &self.screens {
                if other.id == id {
                    continue;
                }
                let overlap_x = range_overlap(x, x + TILE_W, other.x, other.x + TILE_W);
                let overlap_y = range_overlap(y, y + TILE_H, other.y, other.y + TILE_H);
                if overlap_x <= 0 || overlap_y <= 0 {
                    continue;
                }
                if overlap_x < overlap_y {
                    if x + TILE_W / 2 < other.x + TILE_W / 2 {
                        x = other.x - TILE_W - TOUCH_GAP;
                    } else {
                        x = other.x + TILE_W + TOUCH_GAP;
                    }
                } else if y + TILE_H / 2 < other.y + TILE_H / 2 {
                    y = other.y - TILE_H - TOUCH_GAP;
                } else {
                    y = other.y + TILE_H + TOUCH_GAP;
                }
                moved = true;
            }
            if !moved {
                break;
            }
        }
        (x, y)
    }

    fn overlaps_any(&self, screen: &Screen, skip: Option<&str>) -> bool {
        self.screens.iter().any(|other| {
            skip != Some(other.id.as_str())
                && other.id != screen.id
                && range_overlap(screen.x, screen.x + TILE_W, other.x, other.x + TILE_W) > 0
                && range_overlap(screen.y, screen.y + TILE_H, other.y, other.y + TILE_H) > 0
        })
    }

    fn next_free_spot(&self) -> (i32, i32) {
        let y = self.screens.first().map(|s| s.y).unwrap_or(0);
        let mut x = self
            .screens
            .iter()
            .map(|s| s.x + TILE_W + TOUCH_GAP)
            .max()
            .unwrap_or(0);
        for _ in 0..64 {
            let probe = Screen {
                id: String::new(),
                name: String::new(),
                width: 1,
                height: 1,
                os: String::new(),
                col: 0,
                row: 0,
                x,
                y,
            };
            if !self.overlaps_any(&probe, None) {
                return (x, y);
            }
            x += TILE_W + TOUCH_GAP;
        }
        (x, y)
    }
}

fn touches(a: &Screen, b: &Screen, edge: Edge) -> bool {
    match edge {
        Edge::Right => {
            let gap = b.x - (a.x + TILE_W);
            gap >= -NEAR_GAP && gap <= NEAR_GAP && overlap_len(a, b, edge) >= MIN_OVERLAP
        }
        Edge::Left => touches(b, a, Edge::Right),
        Edge::Down => {
            let gap = b.y - (a.y + TILE_H);
            gap >= -NEAR_GAP && gap <= NEAR_GAP && overlap_len(a, b, edge) >= MIN_OVERLAP
        }
        Edge::Up => touches(b, a, Edge::Down),
    }
}

fn overlap_len(a: &Screen, b: &Screen, edge: Edge) -> i32 {
    match edge {
        Edge::Left | Edge::Right => range_overlap(a.y, a.y + TILE_H, b.y, b.y + TILE_H),
        Edge::Up | Edge::Down => range_overlap(a.x, a.x + TILE_W, b.x, b.x + TILE_W),
    }
}

fn range_overlap(a0: i32, a1: i32, b0: i32, b1: i32) -> i32 {
    (a1.min(b1) - a0.max(b0)).max(0)
}

pub fn hit_edge(x: i32, y: i32, width: u32, height: u32) -> Option<(Edge, i32, i32)> {
    let w = width as i32;
    let h = height as i32;
    if w <= 1 || h <= 1 {
        return None;
    }
    if x <= 0 {
        Some((Edge::Left, 0, y.clamp(0, h - 1)))
    } else if x >= w - 1 {
        Some((Edge::Right, w - 1, y.clamp(0, h - 1)))
    } else if y <= 0 {
        Some((Edge::Up, x.clamp(0, w - 1), 0))
    } else if y >= h - 1 {
        Some((Edge::Down, x.clamp(0, w - 1), h - 1))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn neighbor<'a>(layout: &'a Layout, from: &str, edge: Edge) -> Option<&'a str> {
        layout
            .links
            .iter()
            .find(|l| l.from == from && l.edge == edge)
            .map(|l| l.to.as_str())
    }

    fn screen(id: &str, x: i32, y: i32) -> Screen {
        Screen {
            id: id.into(),
            name: id.into(),
            width: 1920,
            height: 1080,
            os: "linux".into(),
            col: 0,
            row: 0,
            x,
            y,
        }
    }

    #[test]
    fn edge_detects_right_border() {
        assert_eq!(hit_edge(1919, 100, 1920, 1080).unwrap().0, Edge::Right);
        assert!(hit_edge(100, 100, 1920, 1080).is_none());
    }

    #[test]
    fn offset_screens_cross_only_where_edges_overlap() {
        let mut layout = Layout::default();
        layout.upsert_screen(screen("left", 0, 0));
        layout.upsert_screen(screen("right", TILE_W + TOUCH_GAP, 0));
        // 下方屏幕只和右边那块部分重叠，对应截图里错位的摆法。
        layout.upsert_screen(screen(
            "below",
            TILE_W + TOUCH_GAP + 40,
            TILE_H + TOUCH_GAP,
        ));
        assert_eq!(neighbor(&layout, "left", Edge::Right), Some("right"));
        assert_eq!(neighbor(&layout, "right", Edge::Down), Some("below"));
        assert_eq!(neighbor(&layout, "left", Edge::Down), None);

        let (target, _, _) = layout.cross("right", Edge::Down, 960, 1079).unwrap();
        assert_eq!(target, "below");
        // 从右边屏幕靠左离开时，下方屏幕没有贴住这一段。
        assert!(layout.cross("right", Edge::Down, 10, 1079).is_none());
    }

    #[test]
    fn remote_cursor_moves_in_target_pixels_and_returns() {
        let mut layout = Layout::default();
        layout.upsert_screen(screen("host", 0, 0));
        let mut big = screen("big", TILE_W + TOUCH_GAP, 0);
        (big.width, big.height) = (2560, 1600);
        layout.upsert_screen(big);
        // 能走到超出主机分辨率的位置
        assert_eq!(layout.travel("big", (1, 100), (2400, 1400), false), ("big".into(), 2401, 1500));
        // 从进入的那条边推回去就回到主机
        let (target, x, _) = layout.travel("big", (1, 800), (-5, 0), false);
        assert_eq!((target.as_str(), x), ("host", 1918));
        // 按住鼠标键拖动时不切屏
        assert_eq!(layout.travel("big", (1, 800), (-5, 0), true), ("big".into(), 0, 800));
    }

    #[test]
    fn remove_screen_drops_links() {
        let mut layout = Layout::default();
        layout.upsert_screen(screen("left", 0, 0));
        layout.upsert_screen(screen("right", TILE_W + TOUCH_GAP, 0));
        layout.remove_screen("right");
        assert_eq!(layout.screens.len(), 1);
        assert_eq!(layout.screens[0].id, "left");
        assert!(layout.links.is_empty());
    }

    #[test]
    fn grid_config_migrates_to_free_positions() {
        let mut layout = Layout {
            screens: vec![Screen {
                col: 1,
                row: 0,
                x: 0,
                y: 0,
                ..screen("b", 0, 0)
            }],
            links: Vec::new(),
            free: false,
        };
        layout.migrate_grid();
        assert!(layout.free);
        assert_eq!(layout.screens[0].x, TILE_W + GRID_GAP);
        assert_eq!(layout.screens[0].y, 0);
    }
}
