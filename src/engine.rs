use crate::clipboard;
use crate::config::Config;
use crate::input::{is_emergency_release, InputEvent};
use crate::layout::{enter_coords, hit_edge, Screen};
use crate::net::Stream;
use crate::platform;
use crate::protocol::{Message, PeerInfo, Role, HEARTBEAT_MS, PROTOCOL_VERSION};
use crate::tls::Identity;
use anyhow::Context;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio_rustls::TlsConnector;

#[derive(Debug, Clone)]
pub struct EngineStatus {
    pub running: bool,
    pub role: Option<Role>,
    pub local_name: String,
    pub pair_code: String,
    pub fingerprint: String,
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
            local_name: String::new(),
            pair_code: String::new(),
            fingerprint: String::new(),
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
        role: Some(role),
        local_name: config.name.clone(),
        pair_code: config.pair_code.clone(),
        fingerprint: identity.fingerprint.clone(),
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
    let _capture = platform::start_capture(input_tx)?;
    let peers: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<Message>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let mut active: Option<String> = None;
    let mut held = HashSet::new();
    let mut last_clip = String::new();
    let local_id = shared.config.lock().id.clone();

    loop {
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
                if let InputEvent::Key { code, pressed } = ev {
                    if pressed { held.insert(code); } else { held.remove(&code); }
                    if is_emergency_release(&held, code, pressed) {
                        if let Some(id) = active.take() {
                            if let Some(tx) = peers.lock().get(&id) {
                                let _ = tx.send(Message::Leave);
                            }
                            let _ = platform::grab_local_input(false);
                            update_status(&shared, |s| {
                                s.active = s.local_name.clone();
                                s.message = "status.released".into();
                            });
                        }
                        continue;
                    }
                }
                match ev {
                    InputEvent::MouseMove { x, y } => {
                        if active.is_none() {
                            let (w, h) = platform::screen_size();
                            if let Some((edge, ex, ey)) = hit_edge(x, y, w, h) {
                                let cfg = shared.config.lock();
                                if let Some(target) = cfg.layout.neighbor(&local_id, edge).map(|s| s.to_string()) {
                                    drop(cfg);
                                    if let Some(tx) = peers.lock().get(&target) {
                                        let screen = shared.config.lock().layout.screens.iter().find(|s| s.id == target).cloned();
                                        let (tw, th) = screen.map(|s| (s.width, s.height)).unwrap_or(platform::screen_size());
                                        let (nx, ny) = enter_coords(edge.opposite(), ex, ey, tw, th);
                                        let _ = tx.send(Message::Enter { x: nx, y: ny, edge: edge.opposite() });
                                        active = Some(target.clone());
                                        let _ = platform::grab_local_input(true);
                                        update_status(&shared, |s| {
                                            s.active = target;
                                            s.message = "status.controlling".into();
                                        });
                                    }
                                }
                            }
                        } else if let Some(id) = &active {
                            if let Some(tx) = peers.lock().get(id) {
                                let _ = tx.send(Message::MouseMove { x, y });
                            }
                        }
                    }
                    other => {
                        if let Some(id) = &active {
                            if let Some(tx) = peers.lock().get(id) {
                                let _ = tx.send(input_to_msg(other));
                            }
                        }
                    }
                }
            }
            _ = tokio::time::sleep(std::time::Duration::from_millis(HEARTBEAT_MS)) => {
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

async fn handle_server_conn(
    shared: Arc<Shared>,
    peers: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<Message>>>>,
    acceptor: tokio_rustls::TlsAcceptor,
    tcp: TcpStream,
    _addr: SocketAddr,
) -> anyhow::Result<()> {
    let tls = acceptor.accept(tcp).await?;
    let mut stream = Stream::Server(tls);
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
            col: 1,
            row: 0,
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
    loop {
        tokio::select! {
            incoming = stream.recv() => {
                match incoming? {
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
                        });
                        let _ = cfg.save();
                    }
                    _ => {}
                }
            }
            outgoing = rx.recv() => {
                let Some(msg) = outgoing else { break };
                stream.send(&msg).await?;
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
    let server_name = rustls::pki_types::ServerName::try_from("deskcross.local")?.to_owned();
    let tls = connector.connect(server_name, tcp).await?;
    let mut stream = Stream::Client(tls);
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
            });
            cfg.layout.upsert_screen(Screen {
                id: peer.id.clone(),
                name: peer.name.clone(),
                width: peer.width,
                height: peer.height,
                os: peer.os.clone(),
                col: 1,
                row: 0,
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
    let mut last_clip = String::new();
    loop {
        tokio::select! {
            _ = stop.changed() => {
                if *stop.borrow() { break; }
            }
            incoming = stream.recv() => {
                match incoming? {
                    Message::Enter { x, y, .. } => {
                        platform::warp_cursor(x, y)?;
                        update_status(&shared, |s| {
                            s.active = s.local_name.clone();
                            s.message = "status.being_controlled".into();
                        });
                    }
                    Message::Leave | Message::Release => {
                        update_status(&shared, |s| s.message = "status.remote_ended".into());
                    }
                    Message::MouseMove { x, y } => platform::inject(InputEvent::MouseMove { x, y })?,
                    Message::MouseRel { dx, dy } => platform::inject(InputEvent::MouseRel { dx, dy })?,
                    Message::MouseButton { button, pressed } => {
                        platform::inject(InputEvent::MouseButton { button, pressed })?
                    }
                    Message::Wheel { dx, dy } => platform::inject(InputEvent::Wheel { dx, dy })?,
                    Message::Key { code, pressed } => platform::inject(InputEvent::Key { code, pressed })?,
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
            _ = tokio::time::sleep(std::time::Duration::from_millis(HEARTBEAT_MS)) => {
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
