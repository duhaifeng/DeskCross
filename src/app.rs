use crate::config::{Config, TrustedPeer};
use crate::discovery::{Discovered, Discovery};
use crate::engine::{start, EngineHandle, EngineStatus};
use crate::i18n::{self, Key, Lang, LanguagePref};
use crate::layout_canvas::{LayoutCanvas, Tile};
use crate::platform;
use crate::style::{self, CenterIcon, Icon};
use iced::widget::{
    button, canvas, column, container, mouse_area, opaque, pick_list, pin, row, scrollable, stack,
    text, text_input, toggler, Space,
};
use iced::{Alignment, Border, Color, Element, Length, Subscription, Task};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Layout,
    Connections,
    General,
    Log,
}

pub struct DeskCross {
    config: Config,
    server_addr: String,
    name_input: String,
    port_input: String,
    engine: Option<EngineHandle>,
    status: EngineStatus,
    error: String,
    page: Page,
    selected: Option<String>,
    screen_menu: Option<(String, f32, f32)>,
    browser: Option<Discovery>,
    discovered: Vec<Discovered>,
}

#[derive(Debug, Clone)]
pub enum Message {
    Show(Page),
    StartEngine,
    Connect,
    AddrChanged(String),
    NameChanged(String),
    PortChanged(String),
    ClipboardToggled(bool),
    DiscoverableToggled(bool),
    SaveGeneral,
    ConnectDiscovered(String, u16),
    SelectScreen(String),
    MoveScreen { id: String, x: i32, y: i32 },
    OpenScreenMenu { id: String, x: f32, y: f32 },
    CloseScreenMenu,
    MakePrimary(String),
    RetryConnection(String),
    ComputerPreferences(String),
    RemoveComputer(String),
    LanguageChanged(LanguagePref),
    SetCanvasPan { x: f32, y: f32, save: bool },
    CenterScreens,
    Tick,
}

impl DeskCross {
    pub fn boot() -> (Self, Task<Message>) {
        let mut config = Config::load_or_create().unwrap_or_else(|_| Config {
            id: "local".into(),
            name: "DeskCross".into(),
            port: crate::protocol::DEFAULT_PORT,
            clipboard: true,
            discoverable: true,
            layout: Default::default(),
            trusted: Vec::new(),
            language: LanguagePref::System,
            primary_id: "local".into(),
            primary_at: 0,
            canvas_pan_x: 0.0,
            canvas_pan_y: 0.0,
            removed: Vec::new(),
            layout_at: 0,
            layout_writer: String::new(),
            last_server_addr: String::new(),
        });
        config.ensure_local_screen();
        // 调用 src/config.rs 的 ensure_primary：画布上还在的 primary 继续沿用
        config.ensure_primary();
        let name_input = config.name.clone();
        let port_input = config.port.to_string();
        let server_addr = if config.last_server_addr.is_empty() {
            format!("127.0.0.1:{}", crate::protocol::DEFAULT_PORT)
        } else {
            config.last_server_addr.clone()
        };
        (
            Self {
                config,
                server_addr,
                name_input,
                port_input,
                engine: None,
                status: EngineStatus::default(),
                error: String::new(),
                page: Page::Layout,
                selected: None,
                screen_menu: None,
                browser: Discovery::browse().ok(),
                discovered: Vec::new(),
            },
            Task::done(Message::StartEngine),
        )
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Show(page) => {
                self.page = page;
                self.screen_menu = None;
            }
            Message::StartEngine => {
                self.error.clear();
                if let Some(engine) = self.engine.take() {
                    engine.stop();
                }
                // 调用 src/engine.rs 的 start
                match start(self.config.clone()) {
                    Ok(handle) => {
                        self.status = handle.status.borrow().clone();
                        self.engine = Some(handle);
                    }
                    Err(err) => self.error = err.to_string(),
                }
            }
            Message::Connect => {
                if self.engine.is_none() {
                    let _ = self.update(Message::StartEngine);
                }
                self.error.clear();
                // 调用 src/discovery.rs 的 normalize_server_addr：只填 IP 时补上默认端口
                self.server_addr = crate::discovery::normalize_server_addr(self.server_addr.trim());
                // 调用 src/discovery.rs 的 is_local_target
                if crate::discovery::is_local_target(&self.server_addr) {
                    self.error = i18n::t(self.lang(), Key::ConnectSelf).into();
                } else {
                    if let Some(engine) = &self.engine {
                        // 调用 src/engine.rs 的 EngineHandle::connect
                        engine.connect(self.server_addr.clone());
                    }
                    self.config.last_server_addr = self.server_addr.clone();
                    self.persist();
                }
            }
            Message::AddrChanged(v) => self.server_addr = v,
            Message::NameChanged(v) => self.name_input = v,
            Message::PortChanged(v) => self.port_input = v,
            Message::ClipboardToggled(v) => {
                self.config.clipboard = v;
                self.persist();
            }
            Message::DiscoverableToggled(v) => {
                self.config.discoverable = v;
                self.persist();
            }
            Message::SaveGeneral => {
                let name = self.name_input.trim();
                if !name.is_empty() {
                    self.config.name = name.to_string();
                }
                if let Ok(port) = self.port_input.trim().parse::<u16>() {
                    if port > 0 {
                        self.config.port = port;
                    }
                }
                self.config.ensure_local_screen();
                self.persist();
            }
            Message::ConnectDiscovered(addr, port) => {
                self.server_addr = match addr.parse() {
                    Ok(ip) => crate::discovery::format_host_port(ip, port),
                    Err(_) => format!("{addr}:{port}"),
                };
                self.page = Page::Connections;
            }
            Message::SelectScreen(id) => {
                self.selected = Some(id);
                self.screen_menu = None;
            }
            Message::OpenScreenMenu { id, x, y } => {
                self.selected = Some(id.clone());
                self.screen_menu = Some((id, x, y));
            }
            Message::CloseScreenMenu => self.screen_menu = None,
            Message::MoveScreen { id, x, y } => {
                let previous = self
                    .config
                    .layout
                    .screens
                    .iter()
                    .find(|screen| screen.id == id)
                    .map(|screen| (screen.x, screen.y));
                self.config.layout.move_screen(&id, x, y);
                // 拖动本机屏幕时抵消居中基准的变化，避免整个画面跳动
                if id == self.config.id {
                    if let (Some((old_x, old_y)), Some(screen)) = (
                        previous,
                        self.config.layout.screens.iter().find(|screen| screen.id == id),
                    ) {
                        self.config.canvas_pan_x += (screen.x - old_x) as f32;
                        self.config.canvas_pan_y += (screen.y - old_y) as f32;
                    }
                }
                self.selected = Some(id);
                self.persist();
            }
            Message::RetryConnection(id) => {
                self.selected = Some(id.clone());
                self.screen_menu = None;
                self.error.clear();
                if id == self.config.id {
                    return Task::none();
                }
                let online = self.config.layout.screens.iter().any(|screen| {
                    screen.id == id && self.status.peers.iter().any(|name| name == &screen.name)
                });
                if online {
                    return Task::none();
                }
                // 调用 src/config.rs 的 TrustedPeer::socket_addr
                match self.config.trusted.iter().find(|p| p.id == id).and_then(TrustedPeer::socket_addr) {
                    Some(addr) => {
                        self.server_addr = addr;
                        return self.update(Message::Connect);
                    }
                    None => self.error = i18n::t(self.lang(), Key::NoNearby).into(),
                }
            }
            Message::MakePrimary(id) => {
                self.selected = Some(id.clone());
                self.screen_menu = None;
                self.error.clear();
                let online = self.config.layout.screens.iter().any(|screen| {
                    screen.id == id && self.status.peers.iter().any(|name| name == &screen.name)
                });
                // 本机是主机时只能交给在线的电脑，避免交出去后没人接
                if self.config.primary_id == self.config.id && id != self.config.id && !online {
                    self.error = i18n::t(self.lang(), Key::NoNearby).into();
                    return Task::none();
                }
                if self.engine.is_none() {
                    let _ = self.update(Message::StartEngine);
                }
                if let Some(engine) = &self.engine {
                    // 调用 src/engine.rs 的 EngineHandle::set_primary
                    engine.set_primary(id);
                }
            }
            Message::ComputerPreferences(id) => {
                self.selected = Some(id.clone());
                self.screen_menu = None;
                if id == self.config.id {
                    self.page = Page::General;
                }
            }
            Message::RemoveComputer(id) => {
                self.screen_menu = None;
                if id == self.config.id {
                    return Task::none();
                }
                if let Some(engine) = &self.engine {
                    engine.remove_computer(id.clone());
                }
                // 调用 src/config.rs 的 forget_computer：记下删除，避免主机旧布局加回来
                self.config.forget_computer(&id);
                if self.selected.as_deref() == Some(id.as_str()) {
                    self.selected = None;
                }
                let removed_primary = self.config.primary_id == id;
                self.persist();
                if removed_primary {
                    if let Some(engine) = &self.engine {
                        engine.set_primary(self.config.id.clone());
                    }
                }
            }
            Message::LanguageChanged(pref) => {
                self.config.language = pref;
                self.persist();
            }
            Message::SetCanvasPan { x, y, save } => {
                self.config.canvas_pan_x = x;
                self.config.canvas_pan_y = y;
                if save {
                    self.persist();
                }
            }
            Message::CenterScreens => {
                self.screen_menu = None;
                let tiles: Vec<Tile> = self
                    .config
                    .layout
                    .screens
                    .iter()
                    .map(|screen| {
                        Tile::from_screen(screen, &self.config.id, true, false)
                    })
                    .collect();
                // 调用 src/layout_canvas.rs 的 pan_to_center_tiles：按全部屏幕外框计算平移
                let pan = crate::layout_canvas::pan_to_center_tiles(&tiles);
                self.config.canvas_pan_x = pan.x;
                self.config.canvas_pan_y = pan.y;
                self.persist();
            }
            Message::Tick => {
                if let Some(engine) = &self.engine {
                    self.status = engine.status.borrow().clone();
                    let live = engine.config.lock().clone();
                    self.config.layout = live.layout;
                    self.config.trusted = live.trusted;
                    self.config.primary_id = live.primary_id;
                    self.config.primary_at = live.primary_at;
                    self.config.removed = live.removed;
                    self.config.layout_at = live.layout_at;
                    self.config.layout_writer = live.layout_writer;
                    if !self.status.running {
                        self.engine = None;
                    }
                }
                if let Some(browser) = &self.browser {
                    self.discovered = browser.snapshot();
                }
            }
        }
        Task::none()
    }

    fn lang(&self) -> Lang {
        self.config.language.resolve()
    }

    fn persist(&mut self) {
        // 主机关系和布局版本由引擎维护，界面的旧副本不能覆盖它
        let mut layout_changed = false;
        if let Some(engine) = &self.engine {
            let live = engine.config.lock();
            self.config.primary_id = live.primary_id.clone();
            self.config.primary_at = live.primary_at;
            for id in &live.removed {
                if !self.config.removed.iter().any(|old| old == id) {
                    self.config.removed.push(id.clone());
                }
            }
            if self.config.layout == live.layout {
                self.config.layout_at = live.layout_at;
                self.config.layout_writer = live.layout_writer.clone();
            } else {
                layout_changed = true;
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                // 调用 src/config.rs 的 bump_layout：本机改布局后提高版本
                self.config.layout_at = live.layout_at;
                self.config.layout_writer = live.layout_writer.clone();
                self.config.bump_layout(now);
            }
        }
        if let Err(err) = self.config.save() {
            self.error = err.to_string();
            return;
        }
        if let Some(engine) = &self.engine {
            *engine.config.lock() = self.config.clone();
            if layout_changed {
                engine.push_layout();
            }
        }
    }

    pub fn subscription(&self) -> Subscription<Message> {
        iced::time::every(std::time::Duration::from_millis(300)).map(|_| Message::Tick)
    }

    pub fn view(&self) -> Element<'_, Message> {
        let sidebar = self.sidebar();
        let body = match self.page {
            Page::Layout => self.layout_page(),
            Page::Connections => self.connections_page(),
            Page::General => self.general_page(),
            Page::Log => self.log_page(),
        };
        row![sidebar, body]
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn sidebar(&self) -> Element<'_, Message> {
        let lang = self.lang();
        let brand = row![
            canvas(Icon { page: None, color: Color::WHITE })
                .width(Length::Fixed(40.0))
                .height(Length::Fixed(40.0)),
            column![
                text("DeskCross").size(19).font(style::BOLD),
                text(i18n::t(lang, Key::Tagline)).size(11).color(style::MUTED),
            ]
            .spacing(1),
        ]
        .spacing(10)
        .align_y(Alignment::Center);

        let nav = column![
            nav_item(i18n::t(lang, Key::NavLayout), Page::Layout, self.page),
            nav_item(i18n::t(lang, Key::NavConnections), Page::Connections, self.page),
            nav_item(i18n::t(lang, Key::NavGeneral), Page::General, self.page),
            nav_item(i18n::t(lang, Key::NavLog), Page::Log, self.page),
        ]
        .spacing(4);

        let dot_color = if self.status.running {
            style::SUCCESS
        } else if self.status.message.starts_with("status.stopped_err:") {
            style::DANGER
        } else {
            style::MUTED
        };

        let footer_body = column![
            row![
                container(Space::new())
                    .width(Length::Fixed(8.0))
                    .height(Length::Fixed(8.0))
                    .style(move |_| panel(dot_color, Color::TRANSPARENT, 4.0)),
                text(&self.config.name).size(13).font(style::BOLD),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            text(i18n::status(lang, &self.status.message))
                .size(12)
                .color(style::MUTED),
        ]
        .spacing(9);
        let footer = container(footer_body)
        .padding(12)
        .width(Length::Fill)
        .style(|_| panel(style::SURFACE, style::BORDER, 12.0));

        container(
            column![brand, Space::new().height(22), nav, Space::new().height(Length::Fill), footer]
                .padding(14)
                .height(Length::Fill),
        )
        .width(Length::Fixed(230.0))
        .height(Length::Fill)
        .style(|_| panel(style::SIDEBAR, Color::TRANSPARENT, 0.0))
        .into()
    }

    fn layout_page(&self) -> Element<'_, Message> {
        let lang = self.lang();
        let primary_id = if self.status.primary_id.is_empty() {
            if self.config.primary_id.is_empty() {
                self.config.id.as_str()
            } else {
                self.config.primary_id.as_str()
            }
        } else {
            self.status.primary_id.as_str()
        };
        let tiles: Vec<Tile> = self
            .config
            .layout
            .screens
            .iter()
            .map(|screen| {
                let online = screen.id == self.config.id
                    || self.status.peers.iter().any(|name| name == &screen.name);
                Tile::from_screen(screen, &self.config.id, online, screen.id == primary_id)
            })
            .collect();
        let selected = self
            .selected
            .as_ref()
            .and_then(|id| self.config.layout.screens.iter().find(|s| s.id == *id));
        let detail = if let Some(screen) = selected {
            format!(
                "{}  ·  {}  ·  {}×{}",
                screen.name,
                i18n::os_label(lang, &screen.os),
                screen.width,
                screen.height
            )
        } else {
            format!(
                "{}  {}  ·  {}×{}",
                i18n::t(lang, Key::ThisComputer),
                self.config.name,
                platform::screen_size().0,
                platform::screen_size().1
            )
        };

        let header = row![
            column![
                text(i18n::t(lang, Key::NavLayout)).size(26).font(style::BOLD),
                text(i18n::t(lang, Key::LayoutHint))
                    .size(13)
                    .color(style::MUTED),
            ]
            .spacing(6)
            .width(Length::Fill),
            container(
                toggler(self.config.discoverable)
                    .label(i18n::t(lang, Key::Discoverable))
                    .text_size(13)
                    .on_toggle(Message::DiscoverableToggled),
            )
            .padding([8, 14])
            .style(|_| panel(style::SURFACE, style::BORDER, 20.0)),
        ]
        .align_y(Alignment::Center)
        .spacing(16);

        let canvas_view = canvas(LayoutCanvas {
            tiles: tiles.clone(),
            lang,
            menu_open: self.screen_menu.is_some(),
            pan: iced::Vector::new(self.config.canvas_pan_x, self.config.canvas_pan_y),
        })
        .width(Length::Fill)
        .height(Length::Fill);
        // 画布始终放在 stack 底层，打开菜单时不要换成另一种控件，否则平移状态会被清掉
        let mut board_body = stack![
            canvas_view,
            container(
                button(
                    canvas(CenterIcon)
                        .width(Length::Fixed(18.0))
                        .height(Length::Fixed(18.0)),
                )
                .padding(10)
                .on_press(Message::CenterScreens)
                .style(style::ghost_btn),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::End)
            .align_y(Alignment::End)
            .padding(14),
        ]
            .width(Length::Fill)
            .height(Length::Fill);
        if let Some((id, x, y)) = &self.screen_menu {
            let tile = tiles.iter().find(|tile| tile.id == *id);
            let mut menu = column![].spacing(2).padding(6);
            for key in computer_menu_keys(tile.is_some_and(|tile| tile.local)) {
                let message = match key {
                    Key::MakePrimary => Message::MakePrimary(id.clone()),
                    Key::RetryConnection => Message::RetryConnection(id.clone()),
                    Key::ComputerPreferences => Message::ComputerPreferences(id.clone()),
                    Key::RemoveComputer => Message::RemoveComputer(id.clone()),
                    _ => continue,
                };
                menu = menu.push(menu_item(i18n::t(lang, key), message));
            }
            board_body = board_body
                .push(
                    mouse_area(container(Space::new()).width(Length::Fill).height(Length::Fill))
                        .on_press(Message::CloseScreenMenu),
                )
                .push(
                    pin(opaque(
                        container(menu).style(|_| panel(Color::from_rgb8(32, 33, 40), style::BORDER, 10.0)),
                    ))
                    .x(*x)
                    .y(*y),
                );
        }
        let board = container(board_body)
        .padding(1)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_| panel(style::FIELD, style::BORDER, 14.0));

        let footer = row![
            text(detail).size(13).color(style::MUTED).width(Length::Fill),
            button(text(i18n::t(lang, Key::AddComputer)).size(13))
                .padding([9, 16])
                .on_press(Message::Show(Page::Connections))
                .style(style::primary_btn),
        ]
        .align_y(Alignment::Center);

        container(
            column![header, error_text(lang, &self.error), board, footer]
                .spacing(16)
                .padding(24)
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }

    fn connections_page(&self) -> Element<'_, Message> {
        let lang = self.lang();
        let peers = if self.status.peers.is_empty() {
            i18n::t(lang, Key::NoPeers).to_string()
        } else {
            self.status.peers.join(", ")
        };
        let mut found = column![text(i18n::t(lang, Key::Nearby)).size(13).color(style::MUTED)].spacing(8);
        if self.discovered.is_empty() {
            found = found.push(text(i18n::t(lang, Key::NoNearby)).size(13).color(style::MUTED));
        } else {
            for item in &self.discovered {
                let addr = item.addr.clone();
                let port = item.port;
                found = found.push(
                    container(
                        row![
                            column![
                                text(short_name(&item.name)).size(14),
                                text(format!("{}:{}", item.addr, item.port))
                                    .size(12)
                                    .color(style::MUTED),
                            ]
                            .spacing(2)
                            .width(Length::Fill),
                            button(text(i18n::t(lang, Key::FillAddress)).size(13))
                                .padding([7, 12])
                                .on_press(Message::ConnectDiscovered(addr, port))
                                .style(style::ghost_btn),
                        ]
                        .align_y(Alignment::Center)
                        .spacing(8),
                    )
                    .padding(10)
                    .style(|_| panel(style::FIELD, style::BORDER, 10.0)),
                );
            }
        }

        let local = column![
            labeled(i18n::t(lang, Key::ComputerName), self.config.name.clone()),
            labeled(i18n::t(lang, Key::LanAddr), crate::discovery::lan_labels()),
            labeled(i18n::t(lang, Key::Port), self.config.port.to_string()),
            labeled(i18n::t(lang, Key::Connected), peers),
        ]
        .spacing(10)
        .width(Length::Fill);

        page_shell(
            i18n::t(lang, Key::NavConnections),
            i18n::t(lang, Key::ConnectionsHint),
            column![
                error_text(lang, &self.error),
                info_card(i18n::t(lang, Key::LocalInfo), local),
                info_card(
                    i18n::t(lang, Key::ConnectServer),
                    column![
                        text_input(i18n::t(lang, Key::ServerAddrHint), &self.server_addr)
                            .on_input(Message::AddrChanged)
                            .size(14)
                            .padding(10)
                            .style(style::field),
                        button(text(i18n::t(lang, Key::ConnectServer)).size(13))
                            .padding([9, 16])
                            .on_press(Message::Connect)
                            .style(style::primary_btn),
                    ]
                    .spacing(10),
                ),
                info_card(i18n::t(lang, Key::Discover), found),
            ]
            .spacing(14),
        )
    }

    fn general_page(&self) -> Element<'_, Message> {
        let lang = self.lang();
        page_shell(
            i18n::t(lang, Key::NavGeneral),
            i18n::t(lang, Key::GeneralHint),
            column![
                error_text(lang, &self.error),
                info_card(
                    i18n::t(lang, Key::ThisComputer),
                    column![
                        text(i18n::t(lang, Key::ComputerName)).size(12).color(style::MUTED),
                        text_input(i18n::t(lang, Key::ComputerName), &self.name_input)
                            .on_input(Message::NameChanged)
                            .size(14)
                            .padding(10)
                            .style(style::field),
                        text(i18n::t(lang, Key::Port)).size(12).color(style::MUTED),
                        text_input("3333", &self.port_input)
                            .on_input(Message::PortChanged)
                            .size(14)
                            .padding(10)
                            .style(style::field),
                        text(i18n::t(lang, Key::Language)).size(12).color(style::MUTED),
                        pick_list(
                            &[LanguagePref::System, LanguagePref::Zh, LanguagePref::En][..],
                            Some(self.config.language),
                            Message::LanguageChanged,
                        )
                        .text_size(14)
                        .padding(10)
                        .style(style::select),
                        button(text(i18n::t(lang, Key::Save)).size(13))
                            .padding([9, 20])
                            .on_press(Message::SaveGeneral)
                            .style(style::primary_btn),
                    ]
                    .spacing(8),
                ),
                info_card(
                    i18n::t(lang, Key::ShareClipboard),
                    column![
                        toggler(self.config.clipboard)
                            .label(i18n::t(lang, Key::ClipboardToggle))
                            .text_size(14)
                            .on_toggle(Message::ClipboardToggled),
                        text(i18n::t(lang, Key::ClipboardLimit))
                            .size(13)
                            .color(style::MUTED),
                    ]
                    .spacing(12),
                ),
                info_card(
                    i18n::t(lang, Key::Emergency),
                    column![
                        labeled(i18n::t(lang, Key::Hotkey), "Ctrl + Alt + Shift + Esc".into()),
                        text(i18n::t(lang, Key::EmergencyHelp))
                            .size(13)
                            .color(style::MUTED),
                    ]
                    .spacing(10),
                ),
                info_card(
                    i18n::t(lang, Key::Permissions),
                    column![
                        text(i18n::t(lang, Key::LinuxPerm))
                            .size(13)
                            .color(style::MUTED),
                        text(i18n::t(lang, Key::MacPerm))
                            .size(13)
                            .color(style::MUTED),
                    ]
                    .spacing(8),
                ),
            ]
            .spacing(14),
        )
    }

    fn log_page(&self) -> Element<'_, Message> {
        let lang = self.lang();
        let mut logs = column![].spacing(8);
        if self.status.logs.is_empty() {
            logs = logs.push(text(i18n::t(lang, Key::NoLogs)).size(13).color(style::MUTED));
        } else {
            for line in self.status.logs.iter().rev() {
                logs = logs.push(text(i18n::status(lang, line)).size(13));
            }
        }
        page_shell(
            i18n::t(lang, Key::NavLog),
            i18n::t(lang, Key::LogHint),
            container(logs)
                .padding(18)
                .width(Length::Fill)
                .style(|_| panel(style::SURFACE, style::BORDER, 14.0)),
        )
    }
}

fn page_shell<'a>(
    title: &'a str,
    subtitle: &'a str,
    body: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    column![
        column![
            text(title).size(26).font(style::BOLD),
            text(subtitle).size(13).color(style::MUTED),
        ]
        .spacing(6),
        // 内容超出窗口高度时可滚动，右侧留白给滚动条
        scrollable(container(body).padding(iced::Padding::ZERO.right(14.0).bottom(8.0)))
            .direction(scrollable::Direction::Vertical(
                scrollable::Scrollbar::new().width(6).scroller_width(6),
            ))
            .width(Length::Fill)
            .height(Length::Fill),
    ]
    .spacing(18)
    .padding(iced::Padding::new(24.0).right(10.0).bottom(12.0))
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

fn info_card<'a>(title: &'a str, body: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    container(
        column![text(title).size(15).font(style::BOLD), body.into()]
            .spacing(14)
            .padding(18),
    )
    .width(Length::Fill)
    .style(|_| panel(style::SURFACE, style::BORDER, 14.0))
    .into()
}

fn panel(background: Color, border: Color, radius: f32) -> container::Style {
    container::Style {
        background: Some(background.into()),
        border: Border {
            radius: radius.into(),
            width: 1.0,
            color: border,
        },
        ..Default::default()
    }
}

fn labeled<'a>(label: &'a str, value: String) -> Element<'a, Message> {
    row![
        text(label).size(13).color(style::MUTED).width(Length::Fixed(130.0)),
        text(value).size(14),
    ]
    .spacing(8)
    .align_y(Alignment::Center)
    .into()
}

fn menu_item(label: &'static str, message: Message) -> Element<'static, Message> {
    button(text(label).size(13).width(Length::Fill))
        .width(Length::Fixed(196.0))
        .padding([8, 12])
        .on_press(message)
        .style(style::ghost_btn)
        .into()
}

fn nav_item(label: &'static str, page: Page, current: Page) -> Element<'static, Message> {
    let selected = page == current;
    let color = if selected { style::ACCENT_TEXT } else { style::MUTED };
    button(
        row![
            canvas(Icon { page: Some(page), color })
                .width(Length::Fixed(18.0))
                .height(Length::Fixed(18.0)),
            text(label)
                .size(14)
                .color(if selected { Color::WHITE } else { style::TEXT }),
        ]
        .spacing(12)
        .align_y(Alignment::Center),
    )
    .width(Length::Fill)
    .padding([10, 12])
    .on_press(Message::Show(page))
    .style(move |_, status| {
        let bg = if selected {
            Color { a: 0.20, ..style::ACCENT }
        } else if matches!(status, button::Status::Hovered) {
            style::SURFACE_HOVER
        } else {
            Color::TRANSPARENT
        };
        button::Style {
            background: Some(bg.into()),
            text_color: style::TEXT,
            border: Border {
                radius: 9.0.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    })
    .into()
}

fn error_text(lang: Lang, error: &str) -> Element<'_, Message> {
    if error.is_empty() {
        Space::new().into()
    } else {
        container(
            text(format!("{}: {error}", i18n::t(lang, Key::Error)))
                .size(13)
                .color(style::DANGER),
        )
        .padding(12)
        .width(Length::Fill)
        .style(|_| panel(
            Color { a: 0.12, ..style::DANGER },
            Color { a: 0.45, ..style::DANGER },
            10.0,
        ))
        .into()
    }
}

fn computer_menu_keys(local: bool) -> Vec<Key> {
    let mut keys = vec![Key::MakePrimary];
    if !local {
        keys.push(Key::RetryConnection);
    }
    keys.push(Key::ComputerPreferences);
    if !local {
        keys.push(Key::RemoveComputer);
    }
    keys
}

fn short_name(name: &str) -> String {
    name.split('.').next().unwrap_or(name).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computer_menu_always_offers_make_primary() {
        let local = computer_menu_keys(true);
        let remote = computer_menu_keys(false);
        assert!(matches!(local.first(), Some(Key::MakePrimary)));
        assert!(matches!(remote.first(), Some(Key::MakePrimary)));
        assert!(local.iter().any(|key| matches!(key, Key::ComputerPreferences)));
        assert!(!local.iter().any(|key| matches!(key, Key::RetryConnection)));
        assert!(remote.iter().any(|key| matches!(key, Key::RetryConnection)));
        assert!(!local.iter().any(|key| matches!(key, Key::RemoveComputer)));
        assert!(remote.iter().any(|key| matches!(key, Key::RemoveComputer)));
    }
}
