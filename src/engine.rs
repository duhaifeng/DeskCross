use crate::clipboard;
use crate::config::Config;
use crate::input::{is_emergency_release, InputEvent};
use crate::layout::{hit_edge, Screen};
use crate::net::Stream;
use tokio_rustls::TlsStream;
use crate::platform;
use crate::protocol::{Message, PeerInfo, Role, HEARTBEAT_MS, PROTOCOL_VERSION};
use crate::tls::Identity;
use anyhow::Context;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio_rustls::TlsConnector;

#[derive(Debug, Clone)]
pub struct EngineStatus {
    pub running: bool,
    pub role: Option<Role>,
    pub primary_id: String,
    pub local_name: String,
    pub pair_code: String,
    pub peers: Vec<String>,
    pub active: String,
    pub message: String,
    pub logs: Vec<String>,
}

impl Default for EngineStatus {
    fn default() -> Self {
        Self {
            running: false,
            role: None,
            primary_id: String::new(),
            local_name: String::new(),
            pair_code: String::new(),
            peers: Vec::new(),
            active: "status.local".into(),
            message: "status.idle".into(),
            logs: Vec::new(),
        }
    }
}

pub enum EngineCmd {
    SetPrimary(String),
    RemoveComputer(String),
}

enum RunEnd {
    Stopped,
    BecomeServer,
    Follow(String),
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

    pub fn set_primary(&self, id: String) {
        let _ = self.cmd.send(EngineCmd::SetPrimary(id));
    }

    pub fn remove_computer(&self, id: String) {
        let _ = self.cmd.send(EngineCmd::RemoveComputer(id));
    }
}

/// 超过这个时间收不到对方任何数据就断开
const PEER_TIMEOUT: Duration = Duration::from_secs(8);

struct PeerLink {
    tx: mpsc::UnboundedSender<Message>,
    addr: SocketAddr,
    port: u16,
}

type Peers = Arc<Mutex<HashMap<String, PeerLink>>>;

/// 正在被控制的电脑，以及光标在它屏幕上的位置。
struct Remote {
    id: String,
    x: i32,
    y: i32,
}

/// 客户端已经按下、还没松开的键；离开或断线时补发松开。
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
}

pub fn start_server(config: Config) -> anyhow::Result<EngineHandle> {
    start(config, Role::Server, None)
}

pub fn start_client(config: Config, addr: String) -> anyhow::Result<EngineHandle> {
    start(config, Role::Client, Some(addr))
}

fn start(config: Config, role: Role, server_addr: Option<String>) -> anyhow::Result<EngineHandle> {
    if role == Role::Server {
        let port = config.port;
        // 先探测端口，避免界面显示已启动、实际却没在听
        std::net::TcpListener::bind(("::", port))
            .or_else(|_| std::net::TcpListener::bind(("0.0.0.0", port)))
            .with_context(|| format!("cannot listen on port {port}"))?;
    }
    let identity = Identity::load_or_create()?;
    let local_id = config.id.clone();
    let (status_tx, status_rx) = watch::channel(EngineStatus {
        running: true,
        role: Some(role),
        primary_id: match role {
            Role::Server => local_id.clone(),
            Role::Client => String::new(),
        },
        local_name: config.name.clone(),
        pair_code: config.pair_code.clone(),
        peers: Vec::new(),
        active: config.name.clone(),
        message: match role {
            Role::Server => "status.server_started".into(),
            Role::Client => "status.connecting".into(),
        },
        logs: vec![match role {
            Role::Server => "status.server_started".into(),
            Role::Client => "status.connecting".into(),
        }],
    });
    let (stop_tx, stop_rx) = watch::channel(false);
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
    let config = Arc::new(Mutex::new(config));
    let shared = Arc::new(Shared {
        config: config.clone(),
        status: status_tx,
        identity,
    });
    std::thread::Builder::new()
        .name("deskcross-engine".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("runtime");
            rt.block_on(async move {
                let mut role = role;
                let mut server_addr = server_addr;
                loop {
                    if *stop_rx.borrow() {
                        break;
                    }
                    update_status(&shared, |s| {
                        s.running = true;
                        s.role = Some(role);
                        if role == Role::Server {
                            s.primary_id = shared.config.lock().id.clone();
                        }
                    });
                    // 调用本文件的 run_server / run_client，角色切换后在同一线程里接着跑
                    let result = match role {
                        Role::Server => run_server(shared.clone(), stop_rx.clone(), &mut cmd_rx).await,
                        Role::Client => {
                            // 调用 src/discovery.rs 的 normalize_server_addr：补上默认端口
                            run_client(
                                shared.clone(),
                                crate::discovery::normalize_server_addr(
                                    &server_addr.clone().unwrap_or_default(),
                                ),
                                stop_rx.clone(),
                                &mut cmd_rx,
                            )
                            .await
                        }
                    };
                    let _ = platform::grab_local_input(false);
                    match result {
                        Ok(RunEnd::Stopped) => break,
                        Ok(RunEnd::BecomeServer) => {
                            role = Role::Server;
                            server_addr = None;
                            update_status(&shared, |s| s.message = "status.switching_primary".into());
                        }
                        Ok(RunEnd::Follow(addr)) => {
                            role = Role::Client;
                            server_addr = Some(addr);
                            update_status(&shared, |s| s.message = "status.switching_primary".into());
                        }
                        Err(err) => {
                            update_status(&shared, |s| {
                                s.running = false;
                                s.role = None;
                                s.message = format!("status.stopped_err:{err}");
                            });
                            return;
                        }
                    }
                }
                update_status(&shared, |s| {
                    s.running = false;
                    s.role = None;
                    s.message = "status.stopped".into();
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

async fn run_server(
    shared: Arc<Shared>,
    mut stop: watch::Receiver<bool>,
    cmd_rx: &mut mpsc::UnboundedReceiver<EngineCmd>,
) -> anyhow::Result<RunEnd> {
    let port = shared.config.lock().port;
    let instance = shared.config.lock().name.clone();
    let local_id = shared.config.lock().id.clone();
    let mut discovery = if shared.config.lock().discoverable {
        crate::discovery::Discovery::start(&instance, &local_id, port).ok()
    } else {
        None
    };
    let listener = match TcpListener::bind(("::", port)).await {
        Ok(listener) => listener,
        Err(_) => TcpListener::bind(("0.0.0.0", port))
            .await
            .with_context(|| format!("cannot listen on port {port}"))?,
    };
    let acceptor = shared.identity.acceptor()?;
    let (input_tx, mut input_rx) = mpsc::unbounded_channel();
    // 调用 src/platform/mod.rs 的 start_capture / prepare；prepare 失败时只是无法把本机光标移回原处
    let _capture = platform::start_capture(input_tx)?;
    if let Err(err) = platform::prepare() {
        tracing::warn!("{err:#}");
    }
    let peers: Peers = Arc::new(Mutex::new(HashMap::new()));
    let (req_tx, mut req_rx) = mpsc::unbounded_channel::<String>();
    let mut active: Option<Remote> = None;
    let mut held = HashSet::new();
    let mut buttons = HashSet::new();
    let mut last_clip = String::new();
    let mut tick = tokio::time::interval(Duration::from_millis(HEARTBEAT_MS));
    {
        let mut cfg = shared.config.lock();
        cfg.primary_id = local_id.clone();
        let _ = cfg.save();
    }

    loop {
        // 被控电脑掉线时立即收回键鼠
        if active.as_ref().is_some_and(|r| !peers.lock().contains_key(&r.id)) {
            release_control(&shared, &mut active, screen_center());
        }
        tokio::select! {
            _ = stop.changed() => {
                if *stop.borrow() { return Ok(RunEnd::Stopped); }
            }
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(EngineCmd::SetPrimary(id)) => {
                        if let Some(addr) = begin_handoff(&shared, &peers, &local_id, &id) {
                            tokio::time::sleep(Duration::from_millis(250)).await;
                            return Ok(RunEnd::Follow(addr));
                        }
                    }
                    Some(EngineCmd::RemoveComputer(id)) => {
                        remove_computer(&shared, &peers, &local_id, &id);
                    }
                    None => return Ok(RunEnd::Stopped),
                }
            }
            req = req_rx.recv() => {
                if let Some(id) = req {
                    if let Some(addr) = begin_handoff(&shared, &peers, &local_id, &id) {
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        return Ok(RunEnd::Follow(addr));
                    }
                }
            }
            accept = listener.accept() => {
                let (tcp, addr) = accept?;
                let shared = shared.clone();
                let peers = peers.clone();
                let acceptor = acceptor.clone();
                let req_tx = req_tx.clone();
                tokio::spawn(async move {
                    // 调用本文件的 handle_server_conn
                    if let Err(err) = handle_server_conn(shared, peers, acceptor, tcp, addr, req_tx).await {
                        tracing::warn!("client disconnected: {err}");
                    }
                });
            }
            ev = input_rx.recv() => {
                let Some(ev) = ev else { return Ok(RunEnd::Stopped) };
                match ev {
                    InputEvent::Key { code, pressed } => {
                        if pressed { held.insert(code); } else { held.remove(&code); }
                        if is_emergency_release(&held, code, pressed) {
                            if let Some(remote) = &active {
                                send_to(&peers, &remote.id, Message::Leave);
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
                        if !send_to(&peers, &id, Message::Enter { x: nx, y: ny, edge: edge.opposite() }) {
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
                            send_to(&peers, &id, Message::MouseMove { x, y });
                        } else if id == local_id {
                            send_to(&peers, &remote.id, Message::Leave);
                            release_control(&shared, &mut active, (x, y));
                        // 客户端不使用 edge 字段
                        } else if send_to(&peers, &id, Message::Enter { x, y, edge: crate::protocol::Edge::Left }) {
                            send_to(&peers, &remote.id, Message::Leave);
                            update_status(&shared, |s| s.active = id.clone());
                            *remote = Remote { id, x, y };
                        } else {
                            // 那一侧的电脑不在线，停在当前屏幕边缘
                            let (_, x, y) = shared.config.lock().layout.travel(&remote.id, (remote.x, remote.y), (dx, dy), true);
                            (remote.x, remote.y) = (x, y);
                            send_to(&peers, &remote.id, Message::MouseMove { x, y });
                        }
                    }
                    other => {
                        if let Some(remote) = &active {
                            send_to(&peers, &remote.id, input_to_msg(other));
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
                let layout = shared.config.lock().layout.clone();
                for peer in peers.lock().values() {
                    let _ = peer.tx.send(Message::Heartbeat { ts_ms: now_ms() });
                    let _ = peer.tx.send(Message::LayoutSync { layout: layout.clone() });
                }
                if shared.config.lock().clipboard {
                    if let Ok(Some(text)) = clipboard::read_text() {
                        if text != last_clip {
                            last_clip = text.clone();
                            for peer in peers.lock().values() {
                                let _ = peer.tx.send(Message::Clipboard { text: text.clone() });
                            }
                        }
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

fn peer_addr(addr: SocketAddr, port: u16) -> String {
    match addr.ip() {
        std::net::IpAddr::V4(ip) => format!("{ip}:{port}"),
        std::net::IpAddr::V6(ip) => format!("[{ip}]:{port}"),
    }
}

/// 当前主机把 primary 交给 `target_id`，并通知其他电脑改连新主机。
fn begin_handoff(shared: &Shared, peers: &Peers, local_id: &str, target_id: &str) -> Option<String> {
    if target_id == local_id {
        return None;
    }
    let follow = {
        let guard = peers.lock();
        let target = guard.get(target_id)?;
        let port = if target.port == 0 {
            crate::protocol::DEFAULT_PORT
        } else {
            target.port
        };
        let follow = peer_addr(target.addr, port);
        let _ = target.tx.send(Message::BecomePrimary);
        for (id, peer) in guard.iter() {
            if id != target_id {
                let _ = peer.tx.send(Message::FollowPrimary { addr: follow.clone() });
            }
        }
        follow
    };
    update_status(shared, |s| {
        s.primary_id = target_id.to_string();
        s.message = "status.switching_primary".into();
    });
    Some(follow)
}

fn remove_computer(shared: &Shared, peers: &Peers, local_id: &str, id: &str) {
    if id == local_id {
        return;
    }
    peers.lock().remove(id);
    let mut cfg = shared.config.lock();
    cfg.layout.remove_screen(id);
    cfg.trusted.retain(|peer| peer.id != id);
    let _ = cfg.save();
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

async fn handle_server_conn(
    shared: Arc<Shared>,
    peers: Peers,
    acceptor: tokio_rustls::TlsAcceptor,
    tcp: TcpStream,
    addr: SocketAddr,
    req_tx: mpsc::UnboundedSender<String>,
) -> anyhow::Result<()> {
    tcp.set_nodelay(true)?;
    let tls = acceptor.accept(tcp).await?;
    // 调用 src/net.rs 的 Stream::new
    let mut stream = Stream::new(TlsStream::from(tls));
    let hello = stream.recv().await?;
    let Message::Hello { version, peer, pair_code } = hello else {
        anyhow::bail!("expected hello");
    };
    if version != PROTOCOL_VERSION {
        stream
            .send(&Message::HelloAck {
                peer: local_peer(&shared),
                accepted: false,
                reason: "protocol version mismatch".into(),
            })
            .await?;
        anyhow::bail!("protocol mismatch");
    }
    let trusted = {
        let cfg = shared.config.lock();
        cfg.is_trusted(&peer.id, &peer.fingerprint) || cfg.pair_code == pair_code
    };
    if !trusted {
        stream
            .send(&Message::HelloAck {
                peer: local_peer(&shared),
                accepted: false,
                reason: "pairing code rejected".into(),
            })
            .await?;
        anyhow::bail!("pair rejected");
    }
    {
        let mut cfg = shared.config.lock();
        cfg.trust(peer.id.clone(), peer.name.clone(), peer.fingerprint.clone());
        let peer_port = if peer.port == 0 {
            crate::protocol::DEFAULT_PORT
        } else {
            peer.port
        };
        cfg.remember_peer_addr(&peer.id, addr.ip().to_string(), peer_port);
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
        let local_id = cfg.id.clone();
        let local_name = cfg.name.clone();
        let (lw, lh) = platform::screen_size();
        cfg.layout.upsert_screen(Screen {
            id: local_id.clone(),
            name: local_name,
            width: lw,
            height: lh,
            os: platform::os_name().into(),
            col: 0,
            row: 0,
            x: 0,
            y: 0,
        });
        cfg.layout.rebuild_links();
        cfg.save()?;
    }
    stream
        .send(&Message::HelloAck {
            peer: local_peer(&shared),
            accepted: true,
            reason: String::new(),
        })
        .await?;
    let layout = shared.config.lock().layout.clone();
    stream.send(&Message::LayoutSync { layout }).await?;
    let (tx, mut rx) = mpsc::unbounded_channel();
    let peer_port = if peer.port == 0 {
        crate::protocol::DEFAULT_PORT
    } else {
        peer.port
    };
    peers.lock().insert(
        peer.id.clone(),
        PeerLink {
            tx,
            addr,
            port: peer_port,
        },
    );
    update_status(&shared, |s| {
        if !s.peers.contains(&peer.name) {
            s.peers.push(peer.name.clone());
        }
        s.message = format!("status.peer_connected:{}", peer.name);
    });
    let mut tick = tokio::time::interval(Duration::from_millis(HEARTBEAT_MS));
    let mut last_seen = Instant::now();
    loop {
        tokio::select! {
            incoming = stream.recv() => {
                let Ok(incoming) = incoming else { break };
                last_seen = Instant::now();
                match incoming {
                    Message::Clipboard { text } => {
                        let _ = clipboard::write_text(&text);
                    }
                    Message::Leave | Message::Release => {}
                    Message::Heartbeat { .. } => {}
                    Message::ScreenInfo { width, height } => {
                        let mut cfg = shared.config.lock();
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
                    Message::SetPrimary { id } => {
                        let _ = req_tx.send(id);
                    }
                    _ => {}
                }
            }
            outgoing = rx.recv() => {
                let Some(msg) = outgoing else { break };
                if stream.send(&msg).await.is_err() { break; }
            }
            _ = tick.tick() => {
                if last_seen.elapsed() > PEER_TIMEOUT { break; }
            }
        }
    }
    peers.lock().remove(&peer.id);
    update_status(&shared, |s| {
        s.peers.retain(|n| n != &peer.name);
        s.message = format!("status.peer_disconnected:{}", peer.name);
    });
    Ok(())
}

async fn connect_with_retry(addr: &str, stop: &mut watch::Receiver<bool>) -> anyhow::Result<TcpStream> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match TcpStream::connect(addr).await {
            Ok(tcp) => return Ok(tcp),
            Err(err) => {
                if Instant::now() >= deadline || *stop.borrow() {
                    return Err(err).with_context(|| format!("cannot connect to {addr}"));
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
}

async fn run_client(
    shared: Arc<Shared>,
    addr: String,
    mut stop: watch::Receiver<bool>,
    cmd_rx: &mut mpsc::UnboundedReceiver<EngineCmd>,
) -> anyhow::Result<RunEnd> {
    let connector: TlsConnector = Identity::connector()?;
    // 调用 src/discovery.rs 的 connect_targets：主机名可能解析到错误网卡，逐个尝试
    let targets = crate::discovery::connect_targets(&addr);
    let mut tcp = None;
    let mut last_err = None;
    for target in &targets {
        // 调用本文件的 connect_with_retry：切换主机时对方可能还没开始监听
        match connect_with_retry(target, &mut stop).await {
            Ok(stream) => {
                tcp = Some((stream, target.clone()));
                break;
            }
            Err(err) => last_err = Some(err),
        }
    }
    let (tcp, addr) = match tcp {
        Some(pair) => pair,
        None => {
            return Err(last_err.unwrap_or_else(|| anyhow::anyhow!("cannot connect to {addr}")));
        }
    };
    tcp.set_nodelay(true)?;
    let server_name = rustls::pki_types::ServerName::try_from("deskcross.local")?.to_owned();
    let tls = connector.connect(server_name, tcp).await?;
    // 调用 src/net.rs 的 Stream::new
    let mut stream = Stream::new(TlsStream::from(tls));
    let pair_code = shared.config.lock().pair_code.clone();
    stream
        .send(&Message::Hello {
            version: PROTOCOL_VERSION,
            peer: local_peer(&shared),
            pair_code,
        })
        .await?;
    match stream.recv().await? {
        Message::HelloAck { peer, accepted, reason } => {
            if !accepted {
                anyhow::bail!(reason);
            }
            let mut cfg = shared.config.lock();
            cfg.trust(peer.id.clone(), peer.name.clone(), peer.fingerprint.clone());
            let server_port = if peer.port == 0 {
                crate::protocol::DEFAULT_PORT
            } else {
                peer.port
            };
            let host = addr.rsplit_once(':').map(|(h, _)| h.trim_matches(|c| c == '[' || c == ']')).unwrap_or(addr.as_str());
            cfg.remember_peer_addr(&peer.id, host.to_string(), server_port);
            cfg.primary_id = peer.id.clone();
            let (lw, lh) = platform::screen_size();
            let local_id = cfg.id.clone();
            let local_name = cfg.name.clone();
            cfg.layout.upsert_screen(Screen {
                id: local_id,
                name: local_name,
                width: lw,
                height: lh,
                os: platform::os_name().into(),
                col: 0,
                row: 0,
                x: 0,
                y: 0,
            });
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
            cfg.layout.rebuild_links();
            cfg.save()?;
            update_status(&shared, |s| {
                s.peers = vec![peer.name];
                s.primary_id = peer.id;
                s.message = "status.connected".into();
            });
        }
        _ => anyhow::bail!("expected hello ack"),
    }
    // 调用 src/platform/mod.rs 的 prepare：提前建好虚拟设备，权限不足时直接报错
    platform::prepare()?;
    let mut last_clip = String::new();
    let mut pressed_keys = Pressed::default();
    let mut tick = tokio::time::interval(Duration::from_millis(HEARTBEAT_MS));
    let mut last_seen = Instant::now();
    loop {
        tokio::select! {
            _ = stop.changed() => {
                if *stop.borrow() { return Ok(RunEnd::Stopped); }
            }
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(EngineCmd::SetPrimary(id)) => {
                        stream.send(&Message::SetPrimary { id }).await?;
                    }
                    Some(EngineCmd::RemoveComputer(id)) => {
                        let local_id = shared.config.lock().id.clone();
                        if id != local_id {
                            let mut cfg = shared.config.lock();
                            cfg.layout.remove_screen(&id);
                            cfg.trusted.retain(|peer| peer.id != id);
                            let _ = cfg.save();
                        }
                    }
                    None => return Ok(RunEnd::Stopped),
                }
            }
            incoming = stream.recv() => {
                let incoming = incoming?;
                last_seen = Instant::now();
                match incoming {
                    Message::Enter { x, y, .. } => {
                        platform::warp_cursor(x, y)?;
                        update_status(&shared, |s| {
                            s.active = s.local_name.clone();
                            s.message = "status.being_controlled".into();
                        });
                    }
                    Message::Leave | Message::Release => {
                        pressed_keys.release_all();
                        update_status(&shared, |s| s.message = "status.remote_ended".into());
                    }
                    Message::MouseMove { x, y } => platform::inject(InputEvent::MouseMove { x, y })?,
                    Message::MouseButton { button, pressed } => {
                        if pressed { pressed_keys.buttons.insert(button); } else { pressed_keys.buttons.remove(&button); }
                        platform::inject(InputEvent::MouseButton { button, pressed })?
                    }
                    Message::Wheel { dx, dy } => platform::inject(InputEvent::Wheel { dx, dy })?,
                    Message::Key { code, pressed } => {
                        if pressed { pressed_keys.keys.insert(code); } else { pressed_keys.keys.remove(&code); }
                        platform::inject(InputEvent::Key { code, pressed })?
                    }
                    Message::Clipboard { text } => {
                        last_clip = text.clone();
                        let _ = clipboard::write_text(&text);
                    }
                    Message::Heartbeat { .. } => {
                        stream.send(&Message::Heartbeat { ts_ms: now_ms() }).await?;
                    }
                    Message::LayoutSync { layout } => {
                        let mut cfg = shared.config.lock();
                        cfg.layout = layout;
                        cfg.ensure_local_screen();
                        let _ = cfg.save();
                    }
                    Message::BecomePrimary => return Ok(RunEnd::BecomeServer),
                    Message::FollowPrimary { addr } => return Ok(RunEnd::Follow(addr)),
                    _ => {}
                }
            }
            _ = tick.tick() => {
                if last_seen.elapsed() > PEER_TIMEOUT {
                    anyhow::bail!("connection timed out");
                }
                let (w, h) = platform::screen_size();
                stream.send(&Message::ScreenInfo { width: w, height: h }).await?;
                if shared.config.lock().clipboard {
                    if let Ok(Some(text)) = clipboard::read_text() {
                        if text != last_clip {
                            last_clip = text.clone();
                            stream.send(&Message::Clipboard { text }).await?;
                        }
                    }
                }
            }
        }
    }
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
