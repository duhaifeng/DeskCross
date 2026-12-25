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
            local_name: String::new(),
            pair_code: String::new(),
            peers: Vec::new(),
            active: "status.local".into(),
            message: "status.idle".into(),
            logs: Vec::new(),
        }
    }
}

pub struct EngineHandle {
    stop: watch::Sender<bool>,
    pub status: watch::Receiver<EngineStatus>,
    pub config: Arc<Mutex<Config>>,
}

impl EngineHandle {
    pub fn stop(&self) {
        let _ = self.stop.send(true);
    }
}

/// 超过这个时间收不到对方任何数据就断开
const PEER_TIMEOUT: Duration = Duration::from_secs(8);

type Peers = Arc<Mutex<HashMap<String, mpsc::UnboundedSender<Message>>>>;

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
    let identity = Identity::load_or_create()?;
    let (status_tx, status_rx) = watch::channel(EngineStatus {
        running: true,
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
                let result = match role {
                    Role::Server => run_server(shared.clone(), stop_rx).await,
                    Role::Client => {
                        run_client(shared.clone(), server_addr.unwrap_or_default(), stop_rx).await
                    }
                };
                if let Err(err) = result {
                    update_status(&shared, |s| {
                        s.running = false;
                        s.message = format!("status.stopped_err:{err}");
                    });
                } else {
                    update_status(&shared, |s| {
                        s.running = false;
                        s.message = "status.stopped".into();
                    });
                }
                let _ = platform::grab_local_input(false);
            });
        })?;
    Ok(EngineHandle {
        stop: stop_tx,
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
    }
}

async fn run_server(shared: Arc<Shared>, mut stop: watch::Receiver<bool>) -> anyhow::Result<()> {
    let port = shared.config.lock().port;
    let instance = shared.config.lock().name.clone();
    let mut discovery = if shared.config.lock().discoverable {
        crate::discovery::Discovery::start(&instance, port).ok()
    } else {
        None
    };
    let listener = TcpListener::bind(("0.0.0.0", port))
        .await
        .with_context(|| format!("cannot listen on port {port}"))?;
    let acceptor = shared.identity.acceptor()?;
    let (input_tx, mut input_rx) = mpsc::unbounded_channel();
    // 调用 src/platform/mod.rs 的 start_capture / prepare；prepare 失败时只是无法把本机光标移回原处
    let _capture = platform::start_capture(input_tx)?;
    if let Err(err) = platform::prepare() {
        tracing::warn!("{err:#}");
    }
    let peers: Peers = Arc::new(Mutex::new(HashMap::new()));
    let mut active: Option<Remote> = None;
    let mut held = HashSet::new();
    let mut buttons = HashSet::new();
    let mut last_clip = String::new();
    let local_id = shared.config.lock().id.clone();
    let mut tick = tokio::time::interval(Duration::from_millis(HEARTBEAT_MS));

    loop {
        // 被控电脑掉线时立即收回键鼠
        if active.as_ref().is_some_and(|r| !peers.lock().contains_key(&r.id)) {
            release_control(&shared, &mut active, screen_center());
        }
        tokio::select! {
            _ = stop.changed() => {
                if *stop.borrow() { break; }
            }
            accept = listener.accept() => {
                let (tcp, addr) = accept?;
                let shared = shared.clone();
                let peers = peers.clone();
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    if let Err(err) = handle_server_conn(shared, peers, acceptor, tcp, addr).await {
                        tracing::warn!("client disconnected: {err}");
                    }
                });
            }
            ev = input_rx.recv() => {
                let Some(ev) = ev else { break };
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
                    discovery = crate::discovery::Discovery::start(&instance, port).ok();
                } else if !want {
                    discovery = None;
                }
                for tx in peers.lock().values() {
                    let _ = tx.send(Message::Heartbeat { ts_ms: now_ms() });
                }
                if shared.config.lock().clipboard {
                    if let Ok(Some(text)) = clipboard::read_text() {
                        if text != last_clip {
                            last_clip = text.clone();
                            for tx in peers.lock().values() {
                                let _ = tx.send(Message::Clipboard { text: text.clone() });
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn screen_center() -> (i32, i32) {
    let (w, h) = platform::screen_size();
    (w as i32 / 2, h as i32 / 2)
}

/// 对方在线才发送，返回是否发出。
fn send_to(peers: &Peers, id: &str, msg: Message) -> bool {
    peers.lock().get(id).is_some_and(|tx| tx.send(msg).is_ok())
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
    _addr: SocketAddr,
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
    let (tx, mut rx) = mpsc::unbounded_channel();
    peers.lock().insert(peer.id.clone(), tx);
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

async fn run_client(
    shared: Arc<Shared>,
    addr: String,
    mut stop: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let connector: TlsConnector = Identity::connector()?;
    let tcp = TcpStream::connect(&addr)
        .await
        .with_context(|| format!("cannot connect to {addr}"))?;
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
                if *stop.borrow() { break; }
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
    Ok(())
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
