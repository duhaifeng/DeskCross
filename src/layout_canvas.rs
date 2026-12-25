use crate::app::Message;
use crate::i18n::{self, Lang};
use crate::layout::Screen;
use crate::style;
use iced::widget::canvas::{self, gradient, Action, Frame, Path, Program, Stroke, Text};
use iced::{mouse, Color, Point, Rectangle, Renderer, Size, Theme, Vector};

const TILE_W: f32 = 184.0;
const TILE_H: f32 = 126.0;
/// 显示器屏幕部分的高度，其余是支架
const SCREEN_H: f32 = 110.0;
const GAP: f32 = 18.0;
const PAD: f32 = 36.0;

#[derive(Clone)]
pub struct Tile {
    pub id: String,
    pub name: String,
    pub os: String,
    pub col: i32,
    pub row: i32,
    pub local: bool,
    pub online: bool,
}

impl Tile {
    pub fn from_screen(screen: &Screen, local_id: &str, online: bool) -> Self {
        Self {
            id: screen.id.clone(),
            name: screen.name.clone(),
            os: screen.os.clone(),
            col: screen.col,
            row: screen.row,
            local: screen.id == local_id,
            online,
        }
    }
}

pub struct LayoutCanvas {
    pub tiles: Vec<Tile>,
    pub lang: Lang,
}

impl LayoutCanvas {
    /// 默认让本机屏幕位于画布中央，再叠加用户的平移量。
    fn view_offset(&self, size: Size, pan: Vector) -> Vector {
        let (col, row) = self
            .tiles
            .iter()
            .find(|t| t.local)
            .map_or((0, 0), |t| (t.col, t.row));
        Vector::new(
            pan.x + (size.width - TILE_W) / 2.0 - PAD - col as f32 * (TILE_W + GAP),
            pan.y + (size.height - TILE_H) / 2.0 - PAD - row as f32 * (TILE_H + GAP),
        )
    }
}

#[derive(Default)]
pub struct DragState {
    dragging: Option<String>,
    grab: Point,
    cursor: Point,
    pan: Vector,
    panning: bool,
    pan_grab: Point,
}

impl Program<Message> for LayoutCanvas {
    type State = DragState;

    fn update(
        &self,
        state: &mut Self::State,
        event: &canvas::Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<Action<Message>> {
        let Some(pos) = cursor.position_in(bounds) else {
            if matches!(
                event,
                canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
            ) {
                if state.dragging.is_some() {
                    state.dragging = None;
                    return Some(Action::request_redraw());
                }
                if state.panning {
                    state.panning = false;
                    return Some(Action::request_redraw());
                }
            }
            return None;
        };
        state.cursor = pos;
        let view = self.view_offset(bounds.size(), state.pan);
        match event {
            canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if let Some(tile) = hit_tile(&self.tiles, pos, view, None) {
                    let origin = tile_origin(tile, view);
                    state.dragging = Some(tile.id.clone());
                    state.grab = Point::new(pos.x - origin.x, pos.y - origin.y);
                    Some(Action::publish(Message::SelectScreen(tile.id.clone())).and_capture())
                } else {
                    state.panning = true;
                    state.pan_grab = Point::new(pos.x - state.pan.x, pos.y - state.pan.y);
                    Some(Action::request_redraw().and_capture())
                }
            }
            canvas::Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                if state.panning {
                    state.pan = Vector::new(pos.x - state.pan_grab.x, pos.y - state.pan_grab.y);
                    Some(Action::request_redraw().and_capture())
                } else if state.dragging.is_some() {
                    Some(Action::request_redraw().and_capture())
                } else {
                    Some(Action::request_redraw())
                }
            }
            canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                if state.panning {
                    state.panning = false;
                    return Some(Action::request_redraw().and_capture());
                }
                let id = state.dragging.take()?;
                let drop = Point::new(
                    pos.x - state.grab.x + TILE_W / 2.0,
                    pos.y - state.grab.y + TILE_H / 2.0,
                );
                let (col, row) = snap_cell(drop, view);
                // 拖动本机屏幕时抵消居中基准的变化，避免整个画面跳动
                if let Some(tile) = self.tiles.iter().find(|t| t.id == id && t.local) {
                    state.pan = state.pan
                        + Vector::new(
                            (col - tile.col) as f32 * (TILE_W + GAP),
                            (row - tile.row) as f32 * (TILE_H + GAP),
                        );
                }
                Some(Action::publish(Message::MoveScreen { id, col, row }).and_capture())
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        draw_grid(&mut frame, bounds.size(), state.pan);
        let view = self.view_offset(bounds.size(), state.pan);
        let hover = cursor
            .position_in(bounds)
            .and_then(|p| hit_tile(&self.tiles, p, view, state.dragging.as_deref()));
        for tile in &self.tiles {
            if state.dragging.as_deref() == Some(tile.id.as_str()) {
                continue;
            }
            let origin = tile_origin(tile, view);
            let hovered = hover.map(|t| t.id.as_str()) == Some(tile.id.as_str());
            draw_tile(&mut frame, tile, origin, hovered, false, self.lang);
        }
        if let Some(id) = &state.dragging {
            if let Some(tile) = self.tiles.iter().find(|t| t.id == *id) {
                let origin = Point::new(state.cursor.x - state.grab.x, state.cursor.y - state.grab.y);
                draw_tile(&mut frame, tile, origin, true, true, self.lang);
            }
        }
        vec![frame.into_geometry()]
    }

    fn mouse_interaction(
        &self,
        state: &Self::State,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        if state.dragging.is_some() || state.panning {
            return mouse::Interaction::Grabbing;
        }
        if cursor
            .position_in(bounds)
            .and_then(|p| hit_tile(&self.tiles, p, self.view_offset(bounds.size(), state.pan), None))
            .is_some()
        {
            mouse::Interaction::Grab
        } else {
            mouse::Interaction::default()
        }
    }
}

pub fn tile_origin(tile: &Tile, pan: Vector) -> Point {
    Point::new(
        PAD + tile.col as f32 * (TILE_W + GAP) + pan.x,
        PAD + tile.row as f32 * (TILE_H + GAP) + pan.y,
    )
}

fn hit_tile<'a>(tiles: &'a [Tile], pos: Point, pan: Vector, skip: Option<&str>) -> Option<&'a Tile> {
    tiles.iter().rev().find(|tile| {
        if skip == Some(tile.id.as_str()) {
            return false;
        }
        let origin = tile_origin(tile, pan);
        pos.x >= origin.x
            && pos.x <= origin.x + TILE_W
            && pos.y >= origin.y
            && pos.y <= origin.y + TILE_H
    })
}

pub fn snap_cell(center: Point, pan: Vector) -> (i32, i32) {
    let col = ((center.x - pan.x - PAD) / (TILE_W + GAP)).round() as i32;
    let row = ((center.y - pan.y - PAD) / (TILE_H + GAP)).round() as i32;
    (col, row)
}

fn draw_grid(frame: &mut Frame, size: Size, pan: Vector) {
    let color = Color::from_rgba(1.0, 1.0, 1.0, 0.08);
    let mut x = 16.0 + pan.x.rem_euclid(22.0);
    while x < size.width {
        let mut y = 16.0 + pan.y.rem_euclid(22.0);
        while y < size.height {
            frame.fill(&Path::circle(Point::new(x, y), 1.1), color);
            y += 22.0;
        }
        x += 22.0;
    }
}

fn draw_tile(frame: &mut Frame, tile: &Tile, origin: Point, hovered: bool, dragging: bool, lang: Lang) {
    let screen_size = Size::new(TILE_W, SCREEN_H);
    let rect = Path::rounded_rectangle(origin, screen_size, 12.0.into());
    let center_x = origin.x + TILE_W / 2.0;
    if dragging {
        frame.fill(
            &Path::rounded_rectangle(origin + Vector::new(0.0, 8.0), screen_size, 12.0.into()),
            Color::from_rgba(0.0, 0.0, 0.0, 0.35),
        );
    }

    let (top, bottom, border) = if tile.local {
        (Color::from_rgb8(52, 49, 108), Color::from_rgb8(33, 33, 70), style::ACCENT)
    } else if hovered || dragging {
        (style::SURFACE_HOVER, style::SURFACE, style::BORDER_STRONG)
    } else {
        (style::SURFACE_HOVER, style::SURFACE, style::BORDER)
    };
    // 支架和底座
    frame.fill(
        &Path::rectangle(Point::new(center_x - 7.0, origin.y + SCREEN_H), Size::new(14.0, 11.0)),
        style::BORDER,
    );
    frame.fill(
        &Path::rounded_rectangle(
            Point::new(center_x - 30.0, origin.y + TILE_H - 6.0),
            Size::new(60.0, 6.0),
            3.0.into(),
        ),
        style::BORDER_STRONG,
    );
    frame.fill(
        &rect,
        gradient::Linear::new(origin, Point::new(origin.x, origin.y + SCREEN_H))
            .add_stop(0.0, top)
            .add_stop(1.0, bottom),
    );
    frame.stroke(
        &rect,
        Stroke::default()
            .with_width(if tile.local || hovered { 2.0 } else { 1.2 })
            .with_color(border),
    );

    frame.fill_text(Text {
        content: i18n::os_label(lang, &tile.os).to_string(),
        position: Point::new(center_x, origin.y + 52.0),
        color: Color::WHITE,
        size: 22.0.into(),
        font: style::BOLD,
        align_x: iced::alignment::Horizontal::Center.into(),
        align_y: iced::alignment::Vertical::Center,
        ..Text::default()
    });
    let name = if tile.name.chars().count() > 16 {
        format!("{}…", tile.name.chars().take(15).collect::<String>())
    } else {
        tile.name.clone()
    };
    frame.fill_text(Text {
        content: name,
        position: Point::new(center_x, origin.y + 80.0),
        color: style::MUTED,
        size: 13.0.into(),
        align_x: iced::alignment::Horizontal::Center.into(),
        align_y: iced::alignment::Vertical::Center,
        ..Text::default()
    });
    let status_color = if tile.online || tile.local {
        style::SUCCESS
    } else {
        style::BORDER_STRONG
    };
    frame.fill(
        &Path::circle(Point::new(origin.x + TILE_W - 16.0, origin.y + 18.0), 4.5),
        status_color,
    );
    if tile.local {
        frame.fill_text(Text {
            content: i18n::t(lang, i18n::Key::ThisComputer).into(),
            position: Point::new(origin.x + 12.0, origin.y + 11.0),
            color: style::ACCENT_TEXT,
            size: 11.0.into(),
            ..Text::default()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tile(col: i32, row: i32) -> Tile {
        Tile {
            id: "a".into(),
            name: "a".into(),
            os: "linux".into(),
            col,
            row,
            local: true,
            online: true,
        }
    }

    #[test]
    fn moved_screen_keeps_absolute_canvas_position() {
        let origin = tile_origin(&tile(0, 0), Vector::ZERO);
        let moved = tile_origin(&tile(2, 2), Vector::ZERO);
        assert!(moved.x > origin.x);
        assert!(moved.y > origin.y);
    }

    #[test]
    fn snap_uses_absolute_grid() {
        let origin = tile_origin(&tile(2, 1), Vector::ZERO);
        let center = Point::new(origin.x + TILE_W / 2.0, origin.y + TILE_H / 2.0);
        assert_eq!(snap_cell(center, Vector::ZERO), (2, 1));
    }
}
