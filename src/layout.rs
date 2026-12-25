use crate::protocol::Edge;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Screen {
    pub id: String,
    pub name: String,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub os: String,
    #[serde(default)]
    pub col: i32,
    #[serde(default)]
    pub row: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Link {
    pub from: String,
    pub edge: Edge,
    pub to: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Layout {
    pub screens: Vec<Screen>,
    pub links: Vec<Link>,
}

impl Layout {
    pub fn neighbor(&self, from: &str, edge: Edge) -> Option<&str> {
        self.links
            .iter()
            .find(|l| l.from == from && l.edge == edge)
            .map(|l| l.to.as_str())
    }

    pub fn set_neighbor(&mut self, from: &str, edge: Edge, to: Option<&str>) {
        self.links.retain(|l| !(l.from == from && l.edge == edge));
        self.links
            .retain(|l| !(l.from == to.unwrap_or("") && l.edge == edge.opposite() && l.to == from));
        if let Some(to) = to {
            if from == to {
                return;
            }
            self.links.push(Link {
                from: from.to_string(),
                edge,
                to: to.to_string(),
            });
            self.links.push(Link {
                from: to.to_string(),
                edge: edge.opposite(),
                to: from.to_string(),
            });
        }
    }

    pub fn upsert_screen(&mut self, screen: Screen) {
        if let Some(existing) = self.screens.iter_mut().find(|s| s.id == screen.id) {
            existing.name = screen.name;
            existing.width = screen.width;
            existing.height = screen.height;
            if !screen.os.is_empty() {
                existing.os = screen.os;
            }
        } else {
            let mut screen = screen;
            if self.occupied(screen.col, screen.row, None) {
                let (col, row) = self.next_free_cell();
                screen.col = col;
                screen.row = row;
            }
            self.screens.push(screen);
        }
        self.normalize_positions();
        self.rebuild_links();
    }

    pub fn move_screen(&mut self, id: &str, col: i32, row: i32) {
        let Some(index) = self.screens.iter().position(|s| s.id == id) else {
            return;
        };
        if let Some(other) = self
            .screens
            .iter()
            .position(|s| s.id != id && s.col == col && s.row == row)
        {
            let (old_col, old_row) = (self.screens[index].col, self.screens[index].row);
            self.screens[other].col = old_col;
            self.screens[other].row = old_row;
        }
        self.screens[index].col = col;
        self.screens[index].row = row;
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
                if b.col == a.col + 1 && b.row == a.row {
                    self.links.push(Link {
                        from: a.id.clone(),
                        edge: Edge::Right,
                        to: b.id.clone(),
                    });
                } else if b.col == a.col - 1 && b.row == a.row {
                    self.links.push(Link {
                        from: a.id.clone(),
                        edge: Edge::Left,
                        to: b.id.clone(),
                    });
                } else if b.row == a.row - 1 && b.col == a.col {
                    self.links.push(Link {
                        from: a.id.clone(),
                        edge: Edge::Up,
                        to: b.id.clone(),
                    });
                } else if b.row == a.row + 1 && b.col == a.col {
                    self.links.push(Link {
                        from: a.id.clone(),
                        edge: Edge::Down,
                        to: b.id.clone(),
                    });
                }
            }
        }
    }

    pub fn normalize_positions(&mut self) {
        let mut used = HashSet::new();
        let mut pending = Vec::new();
        for (i, screen) in self.screens.iter().enumerate() {
            if !used.insert((screen.col, screen.row)) {
                pending.push(i);
            }
        }
        for i in pending {
            let (col, row) = next_free(&used);
            used.insert((col, row));
            self.screens[i].col = col;
            self.screens[i].row = row;
        }
    }

    fn occupied(&self, col: i32, row: i32, skip: Option<&str>) -> bool {
        self.screens
            .iter()
            .any(|s| s.col == col && s.row == row && skip != Some(s.id.as_str()))
    }

    fn next_free_cell(&self) -> (i32, i32) {
        let used: HashSet<(i32, i32)> = self.screens.iter().map(|s| (s.col, s.row)).collect();
        next_free(&used)
    }
}

fn next_free(used: &HashSet<(i32, i32)>) -> (i32, i32) {
    let mut col = 0;
    loop {
        if !used.contains(&(col, 0)) {
            return (col, 0);
        }
        col += 1;
        if col > 64 {
            return (col, 0);
        }
    }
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

pub fn enter_coords(edge: Edge, x: i32, y: i32, width: u32, height: u32) -> (i32, i32) {
    let w = width.max(1) as i32;
    let h = height.max(1) as i32;
    match edge {
        Edge::Left => (1, y.clamp(0, h - 1)),
        Edge::Right => (w - 2, y.clamp(0, h - 1)),
        Edge::Up => (x.clamp(0, w - 1), 1),
        Edge::Down => (x.clamp(0, w - 1), h - 2),
    }
    .pipe(|(ex, ey)| (ex.clamp(0, w - 1), ey.clamp(0, h - 1)))
}

trait Pipe: Sized {
    fn pipe<T>(self, f: impl FnOnce(Self) -> T) -> T {
        f(self)
    }
}
impl<T> Pipe for T {}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(id: &str, col: i32, row: i32) -> Screen {
        Screen {
            id: id.into(),
            name: id.into(),
            width: 1920,
            height: 1080,
            os: "linux".into(),
            col,
            row,
        }
    }

    #[test]
    fn edge_detects_right_border() {
        assert_eq!(hit_edge(1919, 100, 1920, 1080).unwrap().0, Edge::Right);
        assert!(hit_edge(100, 100, 1920, 1080).is_none());
    }

    #[test]
    fn neighbor_link_is_bidirectional() {
        let mut layout = Layout::default();
        layout.set_neighbor("a", Edge::Right, Some("b"));
        assert_eq!(layout.neighbor("a", Edge::Right), Some("b"));
        assert_eq!(layout.neighbor("b", Edge::Left), Some("a"));
    }

    #[test]
    fn grid_neighbors_rebuild_links() {
        let mut layout = Layout::default();
        layout.upsert_screen(screen("a", 0, 0));
        layout.upsert_screen(screen("b", 1, 0));
        layout.upsert_screen(screen("c", 1, 1));
        assert_eq!(layout.neighbor("a", Edge::Right), Some("b"));
        assert_eq!(layout.neighbor("b", Edge::Down), Some("c"));
        layout.move_screen("c", 0, 1);
        assert_eq!(layout.neighbor("a", Edge::Down), Some("c"));
        assert_eq!(layout.neighbor("b", Edge::Down), None);
    }
}
