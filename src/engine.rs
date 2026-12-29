//! 引擎：监听端口、维护连接、作为主机时采集键鼠并决定光标去哪台电脑。
//! 单条连接的握手和收发在 `engine/session.rs`。

mod session;

use crate::clipboard;
use crate::config::{now_ms, Config, TrustedPeer};
use crate::discovery::Discovery;
use crate::input::{is_emergency_release, InputEvent};
use crate::layout::hit_edge;
use crate::platform;
use crate::protocol::{Message, HEARTBEAT_MS};
use crate::tls::Identity;
use anyhow::Context;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};

/// 引擎最近发生的事，界面负责翻译成文字。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Idle,
    Started,
    Stopped,
    Failed(String),
    ConnectFailed(String),
    PortFailed(String),
    PeerConnected(String),
    PeerDisconnected(String),
    PrimaryChanged,
    Controlling,
    Released,
    BeingControlled,
    RemoteEnded,
}

#[derive(Debug, Clone, Default)]
pub struct EngineStatus {
    pub running: bool,
    /// 在线电脑的 (id, 名称)；名称可能重复，判断在线要用 id
    pub peers: Vec<(String, String)>,
    pub message: Status,
    pub logs: Vec<Status>,
}

pub enum EngineCmd {
    Connect(String),
    SetPrimary(String),
    RemoveComputer(String),
    PushLayout,
}

pub struct EngineHandle {
    stop: watch::Sender<bool>,
    cmd: mpsc::UnboundedSender<EngineCmd>,
    pub status: watch::Receiver<EngineStatus>,
}

impl EngineHandle {
    pub fn stop(&self) {
        let _ = self.stop.send(true);
    }

    pub fn connect(&self, addr: String) {
        let _ = self.cmd.send(EngineCmd::Connect(addr));
    }

    pub fn set_primary(&self, id: String) {
        let _ = self.cmd.send(EngineCmd::SetPrimary(id));
    }

    pub fn remove_computer(&self, id: String) {
        let _ = self.cmd.send(EngineCmd::RemoveComputer(id));
    }

    pub fn push_layout(&self) {
        let _ = self.cmd.send(EngineCmd::PushLayout);
    }
}

struct PeerLink {
    tx: mpsc::UnboundedSender<Message>,
    /// 对方监听的 `ip:port`
    addr: String,
    /// 这条连接发起方的 (id, 端口)，两端看到的值相同
    dialer: (String, u16),
}

struct Shared {
    /// 与界面共用同一份配置，双方都在锁内直接修改并保存
    config: Arc<Mutex<Config>>,
    status: watch::Sender<EngineStatus>,
    identity: Identity,
    /// 需要同时持有两把锁时，先锁 config 再锁 peers
    peers: Mutex<HashMap<String, PeerLink>>,
    /// 待处理的主机声明 (id, 设定时间, 地址)，统一交给 run 处理
    primary_tx: mpsc::UnboundedSender<(String, u64, String)>,
    /// 本机最近一次同步过的剪贴板内容
    last_clip: Mutex<String>,
}

/// 启动引擎：始终监听，任意一方发起连接都可以；谁是主机只看配置里的 primary。
pub fn start(config: Arc<Mutex<Config>>) -> anyhow::Result<EngineHandle> {
    // 在这里就绑定端口，端口被占用时界面能立刻看到错误
    let listener = bind_listener(config.lock().port)?;
    let identity = Identity::load_or_create()?;
    let (status_tx, status_rx) = watch::channel(EngineStatus {
        running: true,
        peers: Vec::new(),
        message: Status::Started,
        logs: vec![Status::Started],
    });
    let (stop_tx, stop_rx) = watch::channel(false);
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (primary_tx, primary_rx) = mpsc::unbounded_channel();
    let shared = Arc::new(Shared {
        config,
        status: status_tx,
        identity,
        peers: Mutex::new(HashMap::new()),
        primary_tx,
        last_clip: Mutex::new(String::new()),
    });
    std::thread::Builder::new()
        .name("deskcross-engine".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("runtime");
            rt.block_on(async move {
                // 调用本文件的 run
                let message = match run(shared.clone(), listener, stop_rx, cmd_rx, primary_rx).await {
                    Ok(()) => Status::Stopped,
                    Err(err) => Status::Failed(format!("{err:#}")),
                };
                let _ = platform::grab_local_input(false);
                update_status(&shared, |s| {
                    s.running = false;
                    s.message = message;
                });
            });
        })?;
    Ok(EngineHandle {
        stop: stop_tx,
        cmd: cmd_tx,
        status: status_rx,
    })
}

fn bind_listener(port: u16) -> anyhow::Result<std::net::TcpListener> {
    let listener = std::net::TcpListener::bind(("::", port))
        .or_else(|_| std::net::TcpListener::bind(("0.0.0.0", port)))
        .with_context(|| format!("cannot listen on port {port}"))?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}

fn update_status(shared: &Shared, f: impl FnOnce(&mut EngineStatus)) {
    shared.status.send_modify(|cur| {
        let previous = cur.message.clone();
        f(cur);
        if cur.message != previous {
            cur.logs.push(cur.message.clone());
            if cur.logs.len() > 200 {
                cur.logs.remove(0);
            }
        }
    });
}

/// 本机当前认定的主机，附带能拨通它的地址。
fn primary_msg(shared: &Shared) -> Message {
    let cfg = shared.config.lock();
    let id = cfg.primary_id.clone();
    let addr = shared
        .peers
        .lock()
        .get(&id)
        .map(|link| link.addr.clone())
        // 调用 src/config.rs 的 TrustedPeer::socket_addr
        .or_else(|| cfg.trusted.iter().find(|p| p.id == id).and_then(TrustedPeer::socket_addr))
        .unwrap_or_default();
    Message::Primary { id, at: cfg.primary_at, addr }
}

/// 当前布局及其版本，发给其他电脑做双向同步。
fn layout_msg(shared: &Shared) -> Message {
    let cfg = shared.config.lock();
    let writer = if cfg.layout_writer.is_empty() {
        cfg.id.clone()
    } else {
        cfg.layout_writer.clone()
    };
    Message::LayoutSync {
        layout: cfg.layout.clone(),
        at: cfg.layout_at,
        writer,
    }
}

/// 对方在线才发送，返回是否发出。
fn send_to(shared: &Shared, id: &str, msg: Message) -> bool {
    shared.peers.lock().get(id).is_some_and(|peer| peer.tx.send(msg).is_ok())
}

/// 发给所有在线电脑，`except` 是不需要再收到的那一台。
fn broadcast(shared: &Shared, msg: Message, except: Option<&str>) {
    for (id, peer) in shared.peers.lock().iter() {
        if except != Some(id.as_str()) {
            let _ = peer.tx.send(msg.clone());
        }
    }
}

/// 移除一台电脑并同步给其他电脑。`from` 是转告本机的那台；为 None 表示由本机发起。
fn remove_computer(shared: &Shared, id: &str, from: Option<&str>) {
    let local_id = shared.config.lock().id.clone();
    if id == local_id {
        return;
    }
    send_to(shared, id, Message::Removed);
    if from.is_none() {
        // 其他在线电脑也要从布局里拿掉，否则下次同步会加回来
        broadcast(shared, Message::DropComputer { id: id.to_string() }, Some(id));
    }
    shared.peers.lock().remove(id);
    let was_primary = {
        let mut cfg = shared.config.lock();
        let was_primary = cfg.primary_id == id;
        // 调用 src/config.rs 的 forget_computer / bump_layout
        cfg.forget_computer(id);
        cfg.bump_layout();
        let _ = cfg.save();
        was_primary
    };
    // 调用本文件的 layout_msg：把删除后的布局同步给剩下的电脑
    broadcast(shared, layout_msg(shared), from);
    if was_primary && from.is_none() {
        claim_primary(shared, local_id);
    }
}

/// 以当前时间声明新主机，由 run 采纳并通知其他电脑。
fn claim_primary(shared: &Shared, id: String) {
    let at = now_ms().max(shared.config.lock().primary_at + 1);
    let _ = shared.primary_tx.send((id, at, String::new()));
}

async fn run(
    shared: Arc<Shared>,
    listener: std::net::TcpListener,
    mut stop: watch::Receiver<bool>,
    mut cmd_rx: mpsc::UnboundedReceiver<EngineCmd>,
    mut primary_rx: mpsc::UnboundedReceiver<(String, u64, String)>,
) -> anyhow::Result<()> {
    let mut port = listener.local_addr()?.port();
    let mut listener = TcpListener::from_std(listener)?;
    let local_id = shared.config.lock().id.clone();
    // 正在广播的 (名称, 端口)，任意一项变了就重新广播
    let mut discovery: Option<((String, u16), Discovery)> = None;
    let (input_tx, mut input_rx) = mpsc::unbounded_channel();
    // 调用 src/platform/mod.rs 的 prepare；失败时作为主机只是无法移回光标，作为从机会在注入时报错
    if let Err(err) = platform::prepare() {
        tracing::warn!("{err:#}");
    }
    let mut capture = None;
    let mut control = Control {
        shared: shared.clone(),
        local_id: local_id.clone(),
        size: platform::screen_size(),
        active: None,
        keys: HashSet::new(),
        buttons: HashSet::new(),
    };
    let mut dialing: Option<(String, tokio::task::JoinHandle<()>)> = None;
    let mut tick = tokio::time::interval(Duration::from_millis(HEARTBEAT_MS));

    loop {
        // 只有主机采集键鼠
        let is_primary = shared.config.lock().primary_id == local_id;
        if is_primary && capture.is_none() {
            control.keys.clear();
            control.buttons.clear();
            // 调用 src/platform/mod.rs 的 start_capture
            capture = Some(platform::start_capture(input_tx.clone())?);
        } else if !is_primary && capture.is_some() {
            control.take_back();
            capture = None;
        }
        // 被控电脑掉线时立即收回键鼠
        if control.active.as_ref().is_some_and(|r| !shared.peers.lock().contains_key(&r.id)) {
            control.take_back();
        }
        tokio::select! {
            _ = stop.changed() => {
                if *stop.borrow() { return Ok(()); }
            }
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(EngineCmd::Connect(addr)) => {
                        // 调用 src/engine/session.rs 的 dial
                        tokio::spawn(session::dial(shared.clone(), addr));
                    }
                    Some(EngineCmd::SetPrimary(id)) => claim_primary(&shared, id),
                    Some(EngineCmd::RemoveComputer(id)) => remove_computer(&shared, &id, None),
                    // 界面改完布局后立刻发给所有在线电脑
                    Some(EngineCmd::PushLayout) => broadcast(&shared, layout_msg(&shared), None),
                    None => return Ok(()),
                }
            }
            Some((id, at, addr)) = primary_rx.recv() => {
                {
                    let mut cfg = shared.config.lock();
                    // 调用 src/config.rs 的 adopt_primary：旧的或相同的声明到此为止，不会来回转发
                    if !cfg.adopt_primary(&id, at) {
                        continue;
                    }
                    if let Ok(sock) = addr.parse::<SocketAddr>() {
                        if id != cfg.id && !shared.peers.lock().contains_key(&id) {
                            if !cfg.trusted.iter().any(|p| p.id == id) {
                                cfg.trust(id.clone(), String::new(), String::new());
                            }
                            cfg.remember_peer_addr(&id, sock.ip().to_string(), sock.port());
                        }
                    }
                    let _ = cfg.save();
                }
                // 调用本文件的 primary_msg：把新主机告诉所有已连接的电脑
                broadcast(&shared, primary_msg(&shared), None);
                update_status(&shared, |s| s.message = Status::PrimaryChanged);
            }
            accept = listener.accept() => {
                let (tcp, _) = accept?;
                // 调用 src/engine/session.rs 的 accept
                tokio::spawn(session::accept(shared.clone(), tcp));
            }
            ev = input_rx.recv() => {
                let Some(ev) = ev else { return Ok(()) };
                if capture.is_some() {
                    control.on_input(ev);
                }
            }
            _ = tick.tick() => {
                control.size = platform::screen_size();
                let (name, want_port, discoverable, clipboard_on) = {
                    let cfg = shared.config.lock();
                    (cfg.name.clone(), cfg.port, cfg.discoverable, cfg.clipboard)
                };
                if want_port != port {
                    // 调用本文件的 bind_listener：换端口时已有连接不断开
                    match bind_listener(want_port).and_then(|l| Ok(TcpListener::from_std(l)?)) {
                        Ok(new) => {
                            listener = new;
                            port = want_port;
                            // 重新握手一次，让对方记住新端口；重复的连接会自动合并
                            for peer in shared.peers.lock().values() {
                                tokio::spawn(session::dial(shared.clone(), peer.addr.clone()));
                            }
                        }
                        Err(err) => {
                            let mut cfg = shared.config.lock();
                            cfg.port = port;
                            let _ = cfg.save();
                            drop(cfg);
                            update_status(&shared, |s| s.message = Status::PortFailed(format!("{err:#}")));
                        }
                    }
                }
                let service = (name, port);
                if !discoverable || discovery.as_ref().is_some_and(|(old, _)| *old != service) {
                    discovery = None;
                }
                if discoverable && discovery.is_none() {
                    // 调用 src/discovery.rs 的 Discovery::start
                    discovery = Discovery::start(&service.0, &local_id, port).ok().map(|d| (service, d));
                }
                // 主机和从机都广播当前布局，漏掉的修改会在下一次心跳补齐
                broadcast(&shared, layout_msg(&shared), None);
                if clipboard_on {
                    if let Ok(Some(text)) = clipboard::read_text() {
                        let mut last_clip = shared.last_clip.lock();
                        if text != *last_clip {
                            *last_clip = text.clone();
                            broadcast(&shared, Message::Clipboard { text }, None);
                        }
                    }
                }
                // 本机是从机且还没连上主机时自动拨号
                let target = {
                    let cfg = shared.config.lock();
                    if cfg.primary_id == cfg.id || shared.peers.lock().contains_key(&cfg.primary_id) {
                        None
                    } else {
                        cfg.trusted
                            .iter()
                            .find(|p| p.id == cfg.primary_id)
                            .and_then(|p| Some((p.id.clone(), p.socket_addr()?)))
                    }
                };
                if let Some((id, addr)) = target {
                    if !dialing.as_ref().is_some_and(|(old, task)| *old == id && !task.is_finished()) {
                        dialing = Some((id, tokio::spawn(session::dial(shared.clone(), addr))));
                    }
                }
            }
        }
    }
}

/// 正在被控制的电脑，以及光标在它屏幕上的位置。
struct Remote {
    id: String,
    x: i32,
    y: i32,
}

/// 主机端的键鼠去向：光标在本机还是在某台电脑上。
struct Control {
    shared: Arc<Shared>,
    local_id: String,
    /// 本机屏幕尺寸；查询较慢，每次心跳刷新，不在鼠标事件里查
    size: (u32, u32),
    active: Option<Remote>,
    keys: HashSet<u32>,
    buttons: HashSet<u8>,
}

impl Control {
    fn on_input(&mut self, ev: InputEvent) {
        match ev {
            InputEvent::Key { code, pressed } => {
                if pressed { self.keys.insert(code); } else { self.keys.remove(&code); }
                if is_emergency_release(&self.keys, code, pressed) {
                    self.take_back();
                    return;
                }
            }
            InputEvent::MouseButton { button, pressed } => {
                if pressed { self.buttons.insert(button); } else { self.buttons.remove(&button); }
            }
            _ => {}
        }
        match (ev, &self.active) {
            (InputEvent::MouseMove { x, y }, None) => self.leave_local(x, y),
            (InputEvent::MouseRel { dx, dy }, Some(_)) => self.move_remote(dx, dy),
            (InputEvent::MouseMove { .. } | InputEvent::MouseRel { .. }, _) | (_, None) => {}
            (other, Some(remote)) => {
                send_to(&self.shared, &remote.id, Message::Input(other));
            }
        }
    }

    /// 光标在本机：贴到屏幕边缘时切到布局里相邻的电脑。
    fn leave_local(&mut self, x: i32, y: i32) {
        if !self.buttons.is_empty() {
            return;
        }
        let Some((edge, ex, ey)) = hit_edge(x, y, self.size.0, self.size.1) else { return };
        // 调用 src/layout.rs 的 Layout::cross
        let hit = self.shared.config.lock().layout.cross(&self.local_id, edge, ex, ey);
        let Some((id, x, y)) = hit else { return };
        if !send_to(&self.shared, &id, Message::Enter { x, y }) {
            return;
        }
        let _ = platform::grab_local_input(true);
        update_status(&self.shared, |s| s.message = Status::Controlling);
        self.active = Some(Remote { id, x, y });
    }

    /// 光标在对方屏幕：主机按对方的分辨率维护坐标。
    fn move_remote(&mut self, dx: i32, dy: i32) {
        let Some(remote) = self.active.as_mut() else { return };
        let shared = &self.shared;
        let from = (remote.x, remote.y);
        // 调用 src/layout.rs 的 Layout::travel
        let (id, x, y) =
            shared.config.lock().layout.travel(&remote.id, from, (dx, dy), !self.buttons.is_empty());
        if id == self.local_id {
            send_to(shared, &remote.id, Message::Leave);
            self.release((x, y));
        } else if id != remote.id && send_to(shared, &id, Message::Enter { x, y }) {
            send_to(shared, &remote.id, Message::Leave);
            *remote = Remote { id, x, y };
        } else {
            // 没有切屏；或那一侧的电脑不在线，停在当前屏幕边缘
            let (_, x, y) = shared.config.lock().layout.travel(&remote.id, from, (dx, dy), true);
            (remote.x, remote.y) = (x, y);
            send_to(shared, &remote.id, Message::Input(InputEvent::MouseMove { x, y }));
        }
    }

    /// 主动收回键鼠，光标放回本机屏幕中央。
    fn take_back(&mut self) {
        if let Some(remote) = &self.active {
            send_to(&self.shared, &remote.id, Message::Leave);
            self.release((self.size.0 as i32 / 2, self.size.1 as i32 / 2));
        }
    }

    /// 结束控制，并把本机光标放到 `point`，避免停在边缘上立刻又切出去。
    fn release(&mut self, point: (i32, i32)) {
        self.active = None;
        // 调用 src/platform/mod.rs 的 grab_local_input / warp_cursor
        let _ = platform::grab_local_input(false);
        let _ = platform::warp_cursor(point.0, point.1);
        update_status(&self.shared, |s| s.message = Status::Released);
    }
}

#[cfg(test)]
#[path = "engine/tests.rs"]
mod tests;
