//! 界面配色、控件样式和图标。

use crate::app::{Message, Page};
use iced::widget::canvas::{self, Frame, LineCap, LineJoin, Path, Program, Stroke};
use iced::widget::{button, pick_list, text_input};
use iced::{mouse, Border, Color, Font, Point, Rectangle, Renderer, Size, Theme};

pub const BG: Color = Color::from_rgb8(15, 16, 23);
pub const SIDEBAR: Color = Color::from_rgb8(20, 21, 31);
pub const SURFACE: Color = Color::from_rgb8(26, 28, 40);
pub const SURFACE_HOVER: Color = Color::from_rgb8(35, 37, 53);
pub const FIELD: Color = Color::from_rgb8(18, 19, 28);
pub const BORDER: Color = Color::from_rgb8(42, 45, 62);
pub const BORDER_STRONG: Color = Color::from_rgb8(74, 78, 106);
pub const TEXT: Color = Color::from_rgb8(236, 237, 245);
pub const MUTED: Color = Color::from_rgb8(139, 144, 167);
pub const ACCENT: Color = Color::from_rgb8(109, 106, 248);
pub const ACCENT_HOVER: Color = Color::from_rgb8(130, 127, 255);
pub const ACCENT_TEXT: Color = Color::from_rgb8(176, 174, 255);
pub const SUCCESS: Color = Color::from_rgb8(61, 214, 140);
pub const DANGER: Color = Color::from_rgb8(229, 72, 77);

pub const BOLD: Font = Font {
    weight: iced::font::Weight::Bold,
    ..Font::DEFAULT
};

pub fn theme() -> Theme {
    Theme::custom(
        "DeskCross",
        iced::theme::Palette {
            background: BG,
            text: TEXT,
            primary: ACCENT,
            success: SUCCESS,
            warning: Color::from_rgb8(245, 180, 76),
            danger: DANGER,
        },
    )
}

fn filled(bg: Color, border: Color) -> button::Style {
    button::Style {
        background: Some(bg.into()),
        text_color: TEXT,
        border: Border {
            radius: 9.0.into(),
            width: 1.0,
            color: border,
        },
        ..Default::default()
    }
}

pub fn primary_btn(_theme: &Theme, status: button::Status) -> button::Style {
    let bg = match status {
        button::Status::Hovered | button::Status::Pressed => ACCENT_HOVER,
        _ => ACCENT,
    };
    filled(bg, bg)
}

pub fn ghost_btn(_theme: &Theme, status: button::Status) -> button::Style {
    match status {
        button::Status::Hovered | button::Status::Pressed => filled(SURFACE_HOVER, BORDER_STRONG),
        _ => filled(SURFACE, BORDER),
    }
}

pub fn field(_theme: &Theme, status: text_input::Status) -> text_input::Style {
    let border = match status {
        text_input::Status::Focused { .. } => ACCENT,
        text_input::Status::Hovered => BORDER_STRONG,
        _ => BORDER,
    };
    text_input::Style {
        background: FIELD.into(),
        border: Border {
            radius: 9.0.into(),
            width: 1.0,
            color: border,
        },
        icon: MUTED,
        placeholder: MUTED,
        value: TEXT,
        selection: Color { a: 0.4, ..ACCENT },
    }
}

pub fn select(_theme: &Theme, status: pick_list::Status) -> pick_list::Style {
    let border = match status {
        pick_list::Status::Active => BORDER,
        pick_list::Status::Hovered => BORDER_STRONG,
        pick_list::Status::Opened { .. } => ACCENT,
    };
    pick_list::Style {
        text_color: TEXT,
        placeholder_color: MUTED,
        handle_color: MUTED,
        background: FIELD.into(),
        border: Border {
            radius: 9.0.into(),
            width: 1.0,
            color: border,
        },
    }
}

/// 导航图标；`page` 为 `None` 时绘制应用 Logo。
pub struct Icon {
    pub page: Option<Page>,
    pub color: Color,
}

impl Program<Message> for Icon {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        // Logo：与 assets/deskcross.svg 一致，坐标按 256 画布换算
        if self.page.is_none() {
            let k = bounds.width / 256.0;
            let at = |x: f32, y: f32| Point::new(x * k, y * k);
            let screen = Size::new(128.0 * k, 94.0 * k);
            frame.fill(
                &Path::rounded_rectangle(Point::ORIGIN, bounds.size(), (58.0 * k).into()),
                canvas::gradient::Linear::new(Point::ORIGIN, at(256.0, 256.0))
                    .add_stop(0.0, Color::from_rgb8(139, 123, 255))
                    .add_stop(1.0, Color::from_rgb8(69, 52, 201)),
            );
            frame.fill(
                &Path::rounded_rectangle(at(38.0, 52.0), screen, (18.0 * k).into()),
                Color { a: 0.38, ..self.color },
            );
            frame.fill(
                &Path::rounded_rectangle(at(90.0, 108.0), screen, (18.0 * k).into()),
                self.color,
            );
            let pointer = Path::new(|p| {
                p.move_to(at(124.0, 92.0));
                for (x, y) in [
                    (124.0, 184.0),
                    (147.0, 163.0),
                    (163.0, 199.0),
                    (182.0, 191.0),
                    (166.0, 156.0),
                    (197.0, 154.0),
                ] {
                    p.line_to(at(x, y));
                }
                p.close();
            });
            frame.fill(&pointer, Color::from_rgb8(42, 31, 143));
            frame.stroke(
                &pointer,
                Stroke {
                    line_join: LineJoin::Round,
                    ..Stroke::default()
                        .with_width(10.0 * k)
                        .with_color(self.color)
                },
            );
            return vec![frame.into_geometry()];
        }
        let stroke = Stroke {
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default().with_width(1.6).with_color(self.color)
        };
        let path = Path::new(|p| match self.page {
            None => {}
            Some(Page::Layout) => {
                p.rounded_rectangle(Point::new(2.0, 3.0), Size::new(14.0, 9.5), 2.0.into());
                p.move_to(Point::new(9.0, 12.5));
                p.line_to(Point::new(9.0, 15.5));
                p.move_to(Point::new(6.0, 15.5));
                p.line_to(Point::new(12.0, 15.5));
            }
            Some(Page::Connections) => {
                p.circle(Point::new(5.0, 13.0), 2.8);
                p.circle(Point::new(13.0, 5.0), 2.8);
                p.move_to(Point::new(7.2, 10.8));
                p.line_to(Point::new(10.8, 7.2));
            }
            Some(Page::General) => {
                for (y, knob) in [(4.0, 11.5), (9.0, 6.0), (14.0, 10.0)] {
                    p.move_to(Point::new(2.0, y));
                    p.line_to(Point::new(16.0, y));
                    p.circle(Point::new(knob, y), 1.8);
                }
            }
            Some(Page::Log) => {
                for y in [4.5, 9.0, 13.5] {
                    p.move_to(Point::new(2.5, y));
                    p.line_to(Point::new(2.6, y));
                    p.move_to(Point::new(6.0, y));
                    p.line_to(Point::new(15.5, y));
                }
            }
        });
        frame.stroke(&path, stroke);
        vec![frame.into_geometry()]
    }
}

/// 画布右下角“全部居中”按钮上的图标。
pub struct CenterIcon;

impl Program<Message> for CenterIcon {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let stroke = Stroke {
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default().with_width(1.6).with_color(TEXT)
        };
        let path = Path::new(|p| {
            p.move_to(Point::new(3.0, 7.0));
            p.line_to(Point::new(3.0, 3.0));
            p.line_to(Point::new(7.0, 3.0));
            p.move_to(Point::new(11.0, 3.0));
            p.line_to(Point::new(15.0, 3.0));
            p.line_to(Point::new(15.0, 7.0));
            p.move_to(Point::new(15.0, 11.0));
            p.line_to(Point::new(15.0, 15.0));
            p.line_to(Point::new(11.0, 15.0));
            p.move_to(Point::new(7.0, 15.0));
            p.line_to(Point::new(3.0, 15.0));
            p.line_to(Point::new(3.0, 11.0));
        });
        frame.stroke(&path, stroke);
        vec![frame.into_geometry()]
    }
}
