use crate::clipboard;
use crate::config::{Config, TrustedPeer};
use crate::input::{is_emergency_release, InputEvent};
use crate::layout::{hit_edge, Screen};
use crate::net::Stream;
use tokio_rustls::TlsStream;
use crate::platform;
use crate::protocol::{Message, PeerInfo, HEARTBEAT_MS, PROTOCOL_VERSION};
use crate::tls::Identity;
use anyhow::{anyhow, Context};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};

#[derive(Debug, Clone)]
pub struct EngineStatus {
    pub running: bool,
    pub primary_id: String,
    pub local_name: String,
    pub peers: Vec<String>,
    pub active: String,
    pub message: String,
    pub logs: Vec<String>,
}

impl Default for EngineStatus {
    fn default() -> Self {
        Self {
            running: false,
            primary_id: String::new(),
            local_name: String::new(),
            peers: Vec::new(),
            active: "status.local".into(),
            message: "status.idle".into(),
            logs: Vec::new(),
        }
    }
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
    pub config: Arc<Mutex<Config>>,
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

/// 超过这个时间收不到对方任何数据就断开
const PEER_TIMEOUT: Duration = Duration::from_secs(8);
const DIAL_TIMEOUT: Duration = Duration::from_secs(5);

struct PeerLink {
    tx: mpsc::UnboundedSender<Message>,
    /// 对方监听的 `ip:port`
    addr: String,
    /// 这条连接发起方的 (id, 端口)，两端看到的值相同
    dialer: (String, u16),
}

type Peers = Mutex<HashMap<String, PeerLink>>;

/// 正在被控制的电脑，以及光标在它屏幕上的位置。
struct Remote {
    id: String,
    x: i32,
    y: i32,
}

/// 被控端已经按下、还没松开的键；离开或断线时补发松开。
#[derive(Default)]
struct Pressed {
    keys: HashSet<u32>,
    buttons: HashSet<u8>,
}

impl Pressed {
    fn release_all(&mut self) {
        // 调用 src/platform/mod.rs 的 inject
        for code in self.keys.drain() {
            let _ = platform::inject(InputEvent::Key { code, pressed: false });
        }
        for button in self.buttons.drain() {
            let _ = platform::inject(InputEvent::MouseButton { button, pressed: false });
        }
    }
}

impl Drop for Pressed {
    fn drop(&mut self) {
        self.release_all();
    }
}

struct Shared {
    config: Arc<Mutex<Config>>,
    status: watch::Sender<EngineStatus>,
    identity: Identity,
    peers: Peers,
    /// 待处理的主机声明 (id, 设定时间, 地址)，统一交给 run 处理
    primary_tx: mpsc::UnboundedSender<(String, u64, String)>,
    /// 本机最近一次同步过的剪贴板内容
    last_clip: Mutex<String>,
}

/// 启动引擎：始终监听，任意一方发起连接都可以；谁是主机只看配置里的 primary。
pub fn start(config: Config) -> anyhow::Result<EngineHandle> {
    let port = config.port;
    // 先探测端口，避免界面显示已启动、实际却没在听
    std::net::TcpListener::bind(("::", port))
        .or_else(|_| std::net::TcpListener::bind(("0.0.0.0", port)))
        .with_context(|| format!("cannot listen on port {port}"))?;
    let identity = Identity::load_or_create()?;
    let (status_tx, status_rx) = watch::channel(EngineStatus {
        running: true,
        primary_id: config.primary_id.clone(),
        local_name: config.name.clone(),
        peers: Vec::new(),
        active: config.name.clone(),
        message: "status.started".into(),
        logs: vec!["status.started".into()],
    });
    let (stop_tx, stop_rx) = watch::channel(false);
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (primary_tx, primary_rx) = mpsc::unbounded_channel();
    let config = Arc::new(Mutex::new(config));
    let shared = Arc::new(Shared {
        config: config.clone(),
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
                let message = match run(shared.clone(), stop_rx, cmd_rx, primary_rx).await {
                    Ok(()) => "status.stopped".into(),
                    Err(err) => format!("status.stopped_err:{err:#}"),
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
        config,
    })
}

fn update_status(shared: &Shared, f: impl FnOnce(&mut EngineStatus)) {
    let mut cur = shared.status.borrow().clone();
    let previous = cur.message.clone();
    f(&mut cur);
    if cur.message != previous && !cur.message.is_empty() {
        cur.logs.push(cur.message.clone());
        if cur.logs.len() > 200 {
            let extra = cur.logs.len() - 200;
            cur.logs.drain(0..extra);
        }
    }
    let _ = shared.status.send(cur);
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn local_peer(shared: &Shared) -> PeerInfo {
    let cfg = shared.config.lock();
    let (w, h) = platform::screen_size();
    PeerInfo {
        id: cfg.id.clone(),
        name: cfg.name.clone(),
        os: platform::os_name().into(),
        width: w,
        height: h,
        fingerprint: shared.identity.fingerprint.clone(),
        port: cfg.port,
    }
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

async fn run(
    shared: Arc<Shared>,
    mut stop: watch::Receiver<bool>,
    mut cmd_rx: mpsc::UnboundedReceiver<EngineCmd>,
    mut primary_rx: mpsc::UnboundedReceiver<(String, u64, String)>,
) -> anyhow::Result<()> {
    let port = shared.config.lock().port;
    let instance = shared.config.lock().name.clone();
    let local_id = shared.config.lock().id.clone();
    let mut discovery = None;
    let listener = match TcpListener::bind(("::", port)).await {
        Ok(listener) => listener,
        Err(_) => TcpListener::bind(("0.0.0.0", port))
            .await
            .with_context(|| format!("cannot listen on port {port}"))?,
    };
    let (input_tx, mut input_rx) = mpsc::unbounded_channel();
    // 调用 src/platform/mod.rs 的 prepare；失败时作为主机只是无法移回光标，作为从机会在注入时报错
    if let Err(err) = platform::prepare() {
        tracing::warn!("{err:#}");
    }
    let mut capture = None;
    let mut active: Option<Remote> = None;
    let mut held = HashSet::new();
    let mut buttons = HashSet::new();
    let mut dialing: Option<(String, tokio::task::JoinHandle<()>)> = None;
    let mut tick = tokio::time::interval(Duration::from_millis(HEARTBEAT_MS));

    loop {
        // 只有主机采集键鼠
        let primary_id = shared.config.lock().primary_id.clone();
        if primary_id == local_id && capture.is_none() {
            held.clear();
            buttons.clear();
            // 调用 src/platform/mod.rs 的 start_capture
            capture = Some(platform::start_capture(input_tx.clone())?);
        } else if primary_id != local_id && capture.is_some() {
            if let Some(remote) = &active {
                send_to(&shared.peers, &remote.id, Message::Leave);
                release_control(&shared, &mut active, screen_center());
            }
            capture = None;
        }
        if shared.status.borrow().primary_id != primary_id {
            update_status(&shared, |s| s.primary_id = primary_id.clone());
        }
        // 被控电脑掉线时立即收回键鼠
        if active.as_ref().is_some_and(|r| !shared.peers.lock().contains_key(&r.id)) {
            release_control(&shared, &mut active, screen_center());
        }
        tokio::select! {
            _ = stop.changed() => {
                if *stop.borrow() { return Ok(()); }
            }
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(EngineCmd::Connect(addr)) => {
                        // 调用本文件的 dial
                        tokio::spawn(dial(shared.clone(), addr));
                    }
                    Some(EngineCmd::SetPrimary(id)) => {
                        let at = now_ms().max(shared.config.lock().primary_at + 1);
                        let _ = shared.primary_tx.send((id, at, String::new()));
                    }
                    Some(EngineCmd::RemoveComputer(id)) => {
                        if id != local_id {
                            send_to(&shared.peers, &id, Message::Removed);
                            // 其他在线电脑也要从布局里拿掉，否则主机下次同步会加回来
                            for (peer_id, peer) in shared.peers.lock().iter() {
                                if peer_id != &id {
                                    let _ = peer.tx.send(Message::DropComputer { id: id.clone() });
                                }
                            }
                            shared.peers.lock().remove(&id);
                            let mut cfg = shared.config.lock();
                            // 调用 src/config.rs 的 forget_computer
                            cfg.forget_computer(&id);
                            // 调用 src/config.rs 的 bump_layout
                            cfg.bump_layout(now_ms());
                            let _ = cfg.save();
                            drop(cfg);
                            // 调用本文件的 layout_msg：把删除后的布局同步给剩下的电脑
                            let msg = layout_msg(&shared);
                            for peer in shared.peers.lock().values() {
                                let _ = peer.tx.send(msg.clone());
                            }
                        }
                    }
                    Some(EngineCmd::PushLayout) => {
                        // 调用本文件的 layout_msg：界面改完布局后立刻发给所有在线电脑
                        let msg = layout_msg(&shared);
                        for peer in shared.peers.lock().values() {
                            let _ = peer.tx.send(msg.clone());
                        }
                    }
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
                let msg = primary_msg(&shared);
                for peer in shared.peers.lock().values() {
                    let _ = peer.tx.send(msg.clone());
                }
                update_status(&shared, |s| s.message = "status.primary_changed".into());
            }
            accept = listener.accept() => {
                let (tcp, _) = accept?;
                let shared = shared.clone();
                tokio::spawn(async move {
                    // 调用本文件的 handle_conn
                    if let Err(err) = handle_conn(shared, tcp, false).await {
                        tracing::warn!("peer disconnected: {err:#}");
                    }
                });
            }
            ev = input_rx.recv() => {
                let Some(ev) = ev else { return Ok(()) };
                if capture.is_none() {
                    continue;
                }
                match ev {
                    InputEvent::Key { code, pressed } => {
                        if pressed { held.insert(code); } else { held.remove(&code); }
                        if is_emergency_release(&held, code, pressed) {
                            if let Some(remote) = &active {
                                send_to(&shared.peers, &remote.id, Message::Leave);
                                release_control(&shared, &mut active, screen_center());
                            }
                            continue;
                        }
                    }
                    InputEvent::MouseButton { button, pressed } => {
                        if pressed { buttons.insert(button); } else { buttons.remove(&button); }
                    }
                    _ => {}
                }
                match ev {
                    // 光标在本机：贴到屏幕边缘时切到布局里相邻的电脑
                    InputEvent::MouseMove { x, y } => {
                        if active.is_some() || !buttons.is_empty() {
                            continue;
                        }
                        let (w, h) = platform::screen_size();
                        let Some((edge, ex, ey)) = hit_edge(x, y, w, h) else { continue };
                        // 调用 src/layout.rs 的 Layout::cross
                        let hit = shared.config.lock().layout.cross(&local_id, edge, ex, ey);
                        let Some((id, nx, ny)) = hit else { continue };
                        if !send_to(&shared.peers, &id, Message::Enter { x: nx, y: ny, edge: edge.opposite() }) {
                            continue;
                        }
                        let _ = platform::grab_local_input(true);
                        update_status(&shared, |s| {
                            s.active = id.clone();
                            s.message = "status.controlling".into();
                        });
                        active = Some(Remote { id, x: nx, y: ny });
                    }
                    // 光标在对方屏幕：主机按对方的分辨率维护坐标
                    InputEvent::MouseRel { dx, dy } => {
                        let Some(remote) = active.as_mut() else { continue };
                        // 调用 src/layout.rs 的 Layout::travel
                        let (id, x, y) = shared.config.lock().layout.travel(&remote.id, (remote.x, remote.y), (dx, dy), !buttons.is_empty());
                        if id == remote.id {
                            (remote.x, remote.y) = (x, y);
                            send_to(&shared.peers, &id, Message::MouseMove { x, y });
                        } else if id == local_id {
                            send_to(&shared.peers, &remote.id, Message::Leave);
                            release_control(&shared, &mut active, (x, y));
                        // 从机不使用 edge 字段
                        } else if send_to(&shared.peers, &id, Message::Enter { x, y, edge: crate::protocol::Edge::Left }) {
                            send_to(&shared.peers, &remote.id, Message::Leave);
                            update_status(&shared, |s| s.active = id.clone());
                            *remote = Remote { id, x, y };
                        } else {
                            // 那一侧的电脑不在线，停在当前屏幕边缘
                            let (_, x, y) = shared.config.lock().layout.travel(&remote.id, (remote.x, remote.y), (dx, dy), true);
                            (remote.x, remote.y) = (x, y);
                            send_to(&shared.peers, &remote.id, Message::MouseMove { x, y });
                        }
                    }
                    other => {
                        if let Some(remote) = &active {
                            send_to(&shared.peers, &remote.id, input_to_msg(other));
                        }
                    }
                }
            }
            _ = tick.tick() => {
                let want = shared.config.lock().discoverable;
                if want && discovery.is_none() {
                    discovery = crate::discovery::Discovery::start(&instance, &local_id, port).ok();
                } else if !want {
                    discovery = None;
                }
                // 主机和从机都广播当前布局，漏掉的修改会在下一次心跳补齐
                let msg = layout_msg(&shared);
                for peer in shared.peers.lock().values() {
                    let _ = peer.tx.send(msg.clone());
                }
                if shared.config.lock().clipboard {
                    if let Ok(Some(text)) = clipboard::read_text() {
                        let mut last_clip = shared.last_clip.lock();
                        if text != *last_clip {
                            *last_clip = text.clone();
                            for peer in shared.peers.lock().values() {
                                let _ = peer.tx.send(Message::Clipboard { text: text.clone() });
                            }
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
                        dialing = Some((id, tokio::spawn(dial(shared.clone(), addr))));
                    }
                }
            }
        }
    }
}

fn screen_center() -> (i32, i32) {
    let (w, h) = platform::screen_size();
    (w as i32 / 2, h as i32 / 2)
}

/// 对方在线才发送，返回是否发出。
fn send_to(peers: &Peers, id: &str, msg: Message) -> bool {
    peers.lock().get(id).is_some_and(|peer| peer.tx.send(msg).is_ok())
}

/// 收回键鼠，并把本机光标放到 `point`，避免停在边缘上立刻又切出去。
fn release_control(shared: &Shared, active: &mut Option<Remote>, point: (i32, i32)) {
    *active = None;
    // 调用 src/platform/mod.rs 的 grab_local_input / warp_cursor
    let _ = platform::grab_local_input(false);
    let _ = platform::warp_cursor(point.0, point.1);
    update_status(shared, |s| {
        s.active = s.local_name.clone();
        s.message = "status.released".into();
    });
}

/// 主动连接对方，连上后与被连接走同一套处理。
async fn dial(shared: Arc<Shared>, addr: String) {
    let mut result = Err(anyhow!("cannot connect to {addr}"));
    // 调用 src/discovery.rs 的 connect_targets：主机名可能解析到错误网卡，逐个尝试
    for target in crate::discovery::connect_targets(&addr) {
        match tokio::time::timeout(DIAL_TIMEOUT, TcpStream::connect(&target)).await {
            Ok(Ok(tcp)) => {
                // 调用本文件的 handle_conn
                result = handle_conn(shared.clone(), tcp, true).await;
                break;
            }
            Ok(Err(err)) => result = Err(err).with_context(|| format!("cannot connect to {target}")),
            Err(_) => result = Err(anyhow!("cannot connect to {target}: timed out")),
        }
    }
    if let Err(err) = result {
        update_status(&shared, |s| s.message = format!("status.connect_err:{err:#}"));
    }
}

/// 一条已建立的 TCP 连接。`outbound` 只决定握手时谁先开口，与主从无关。
async fn handle_conn(shared: Arc<Shared>, tcp: TcpStream, outbound: bool) -> anyhow::Result<()> {
    tcp.set_nodelay(true)?;
    let addr = tcp.peer_addr()?;
    let dialer_port = if outbound { tcp.local_addr()?.port() } else { addr.port() };
    // 调用本文件的 local_peer、src/net.rs 的 Stream::new
    let (mut stream, peer) = if outbound {
        let server_name = rustls::pki_types::ServerName::try_from("deskcross.local")?.to_owned();
        let tls = Identity::connector()?.connect(server_name, tcp).await?;
        let mut stream = Stream::new(TlsStream::from(tls));
        stream
            .send(&Message::Hello { version: PROTOCOL_VERSION, peer: local_peer(&shared) })
            .await?;
        let Message::HelloAck { peer, accepted, reason } = stream.recv().await? else {
            anyhow::bail!("expected hello ack");
        };
        if !accepted {
            anyhow::bail!(reason);
        }
        (stream, peer)
    } else {
        let tls = shared.identity.acceptor()?.accept(tcp).await?;
        let mut stream = Stream::new(TlsStream::from(tls));
        let Message::Hello { version, peer } = stream.recv().await? else {
            anyhow::bail!("expected hello");
        };
        let accepted = version == PROTOCOL_VERSION;
        let reason = if accepted { String::new() } else { "protocol version mismatch".into() };
        stream
            .send(&Message::HelloAck { peer: local_peer(&shared), accepted, reason })
            .await?;
        if !accepted {
            anyhow::bail!("protocol version mismatch");
        }
        (stream, peer)
    };
    let local_id = shared.config.lock().id.clone();
    if peer.id == local_id {
        anyhow::bail!("cannot connect to this computer");
    }
    let peer_port = if peer.port == 0 { crate::protocol::DEFAULT_PORT } else { peer.port };
    let peer_ip = addr.ip().to_canonical();
    {
        let mut cfg = shared.config.lock();
        cfg.removed.retain(|old| old != &peer.id);
        cfg.trust(peer.id.clone(), peer.name.clone(), peer.fingerprint.clone());
        cfg.remember_peer_addr(&peer.id, peer_ip.to_string(), peer_port);
        // 调用 src/config.rs 的 ensure_local_screen
        cfg.ensure_local_screen();
        let known = cfg.layout.screens.iter().any(|screen| screen.id == peer.id);
        cfg.layout.upsert_screen(Screen {
            id: peer.id.clone(),
            name: peer.name.clone(),
            width: peer.width,
            height: peer.height,
            os: peer.os.clone(),
            col: 0,
            row: 0,
            x: 0,
            y: 0,
        });
        if !known {
            // 调用 src/config.rs 的 bump_layout：新电脑进入画布也算一次布局修改
            cfg.bump_layout(now_ms());
        }
        // 双方都没手动设过主机时，以被连接的一方为准
        if !outbound && cfg.primary_at == 0 {
            cfg.primary_at = 1;
        }
        cfg.save()?;
    }

    let (tx, mut rx) = mpsc::unbounded_channel();
    // 调用本文件的 primary_msg：连上后互报主机，后设定者生效
    let _ = tx.send(primary_msg(&shared));
    // 调用本文件的 layout_msg：连上后立刻交换布局
    let _ = tx.send(layout_msg(&shared));
    {
        let dialer = (if outbound { local_id } else { peer.id.clone() }, dialer_port);
        let mut peers = shared.peers.lock();
        // 同一台电脑出现两条连接时只保留发起方较小的一条，两端结论一致
        if peers.get(&peer.id).is_some_and(|link| link.dialer < dialer) {
            return Ok(());
        }
        // 调用 src/discovery.rs 的 format_host_port
        let addr = crate::discovery::format_host_port(peer_ip, peer_port);
        peers.insert(peer.id.clone(), PeerLink { tx, addr, dialer });
    }
    update_status(&shared, |s| {
        if !s.peers.contains(&peer.name) {
            s.peers.push(peer.name.clone());
        }
        s.message = format!("status.peer_connected:{}", peer.name);
    });

    let mut pressed_keys = Pressed::default();
    let mut tick = tokio::time::interval(Duration::from_millis(HEARTBEAT_MS));
    let mut last_seen = Instant::now();
    let result: anyhow::Result<()> = loop {
        tokio::select! {
            incoming = stream.recv() => {
                let incoming = match incoming {
                    Ok(incoming) => incoming,
                    Err(err) => break Err(err),
                };
                last_seen = Instant::now();
                // 只接受主机发来的键鼠和布局
                let from_primary = shared.config.lock().primary_id == peer.id;
                let done = match incoming {
                    Message::Enter { x, y, .. } if from_primary => {
                        update_status(&shared, |s| {
                            s.active = s.local_name.clone();
                            s.message = "status.being_controlled".into();
                        });
                        platform::warp_cursor(x, y)
                    }
                    Message::Leave | Message::Release => {
                        pressed_keys.release_all();
                        update_status(&shared, |s| s.message = "status.remote_ended".into());
                        Ok(())
                    }
                    Message::MouseMove { x, y } if from_primary => platform::inject(InputEvent::MouseMove { x, y }),
                    Message::MouseButton { button, pressed } if from_primary => {
                        if pressed { pressed_keys.buttons.insert(button); } else { pressed_keys.buttons.remove(&button); }
                        platform::inject(InputEvent::MouseButton { button, pressed })
                    }
                    Message::Wheel { dx, dy } if from_primary => platform::inject(InputEvent::Wheel { dx, dy }),
                    Message::Key { code, pressed } if from_primary => {
                        if pressed { pressed_keys.keys.insert(code); } else { pressed_keys.keys.remove(&code); }
                        platform::inject(InputEvent::Key { code, pressed })
                    }
                    Message::Clipboard { text } => {
                        let _ = clipboard::write_text(&text);
                        // 主机不记录，下一次 tick 会转发给其他电脑
                        if from_primary {
                            *shared.last_clip.lock() = text;
                        }
                        Ok(())
                    }
                    Message::ScreenInfo { width, height } => {
                        let mut cfg = shared.config.lock();
                        if cfg.trusted.iter().any(|p| p.id == peer.id) {
                            cfg.layout.upsert_screen(Screen {
                                id: peer.id.clone(),
                                name: peer.name.clone(),
                                width,
                                height,
                                os: peer.os.clone(),
                                col: 0,
                                row: 0,
                                x: 0,
                                y: 0,
                            });
                            let _ = cfg.save();
                        }
                        Ok(())
                    }
                    Message::Primary { id, at, addr } => {
                        let _ = shared.primary_tx.send((id, at, addr));
                        Ok(())
                    }
                    Message::LayoutSync { layout, at, writer } => {
                        let accepted = {
                            let mut cfg = shared.config.lock();
                            // 调用 src/config.rs 的 adopt_layout：只接受更新的布局版本
                            let accepted = cfg.adopt_layout(layout, at, &writer);
                            if accepted {
                                let _ = cfg.save();
                            }
                            accepted
                        };
                        if accepted {
                            // 调用本文件的 layout_msg：转给其他电脑，主机和从机保持同一份布局
                            let msg = layout_msg(&shared);
                            for (peer_id, link) in shared.peers.lock().iter() {
                                if peer_id != &peer.id {
                                    let _ = link.tx.send(msg.clone());
                                }
                            }
                        }
                        Ok(())
                    }
                    Message::Removed => {
                        let mut cfg = shared.config.lock();
                        cfg.remember_peer_addr(&peer.id, String::new(), 0);
                        let _ = cfg.save();
                        Ok(())
                    }
                    Message::DropComputer { id } => {
                        let local_id = shared.config.lock().id.clone();
                        if id != local_id {
                            send_to(&shared.peers, &id, Message::Removed);
                            shared.peers.lock().remove(&id);
                            let mut cfg = shared.config.lock();
                            // 调用 src/config.rs 的 forget_computer
                            cfg.forget_computer(&id);
                            // 调用 src/config.rs 的 bump_layout
                            cfg.bump_layout(now_ms());
                            let _ = cfg.save();
                            drop(cfg);
                            // 调用本文件的 layout_msg
                            let msg = layout_msg(&shared);
                            for (peer_id, link) in shared.peers.lock().iter() {
                                if peer_id != &peer.id {
                                    let _ = link.tx.send(msg.clone());
                                }
                            }
                        }
                        Ok(())
                    }
                    _ => Ok(()),
                };
                if let Err(err) = done {
                    break Err(err);
                }
            }
            outgoing = rx.recv() => {
                // 通道关闭说明这条连接已被移除或替换
                let Some(msg) = outgoing else { break Ok(()) };
                if let Err(err) = stream.send(&msg).await { break Err(err); }
            }
            _ = tick.tick() => {
                if last_seen.elapsed() > PEER_TIMEOUT { break Err(anyhow!("connection timed out")); }
                let (width, height) = platform::screen_size();
                if let Err(err) = stream.send(&Message::ScreenInfo { width, height }).await { break Err(err); }
            }
        }
    };
    drop(rx);
    let offline = {
        let mut peers = shared.peers.lock();
        if peers.get(&peer.id).is_some_and(|link| link.tx.is_closed()) {
            peers.remove(&peer.id);
        }
        !peers.contains_key(&peer.id)
    };
    // 还有另一条连接时，这条的结束不算掉线
    if !offline {
        return Ok(());
    }
    update_status(&shared, |s| {
        s.peers.retain(|n| n != &peer.name);
        s.message = format!("status.peer_disconnected:{}", peer.name);
    });
    result
}

fn input_to_msg(ev: InputEvent) -> Message {
    match ev {
        InputEvent::MouseMove { x, y } => Message::MouseMove { x, y },
        InputEvent::MouseRel { dx, dy } => Message::MouseRel { dx, dy },
        InputEvent::MouseButton { button, pressed } => Message::MouseButton { button, pressed },
        InputEvent::Wheel { dx, dy } => Message::Wheel { dx, dy },
        InputEvent::Key { code, pressed } => Message::Key { code, pressed },
    }
}
