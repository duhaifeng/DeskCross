//! 与一台电脑的连接：握手、登记，然后持续收发消息。

use super::{
    broadcast, layout_msg, primary_msg, remove_computer, update_status, PeerLink, Shared, Status,
};
use crate::clipboard;
use crate::input::InputEvent;
use crate::layout::Screen;
use crate::net::Stream;
use crate::platform;
use crate::protocol::{Message, PeerInfo, DEFAULT_PORT, HEARTBEAT_MS, PROTOCOL_VERSION};
use crate::tls::Identity;
use anyhow::{anyhow, Context};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_rustls::TlsStream;

/// 超过这个时间收不到对方任何数据就断开
const PEER_TIMEOUT: Duration = Duration::from_secs(8);
const DIAL_TIMEOUT: Duration = Duration::from_secs(5);
/// 对方接受了连接却不说话时放弃，避免自动重连一直等下去
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// 握手成功的连接。
struct Session {
    stream: Stream,
    peer: PeerInfo,
    /// 对方监听的 `ip:port`
    addr: String,
    /// 发起方的 (id, 端口)
    dialer: (String, u16),
}

/// 被控端已经按下、还没松开的键；离开或断线时补发松开。
#[derive(Default)]
struct Pressed {
    keys: HashSet<u32>,
    buttons: HashSet<u8>,
}

impl Pressed {
    fn track(&mut self, ev: InputEvent) {
        match ev {
            InputEvent::Key { code, pressed: true } => { self.keys.insert(code); }
            InputEvent::Key { code, pressed: false } => { self.keys.remove(&code); }
            InputEvent::MouseButton { button, pressed: true } => { self.buttons.insert(button); }
            InputEvent::MouseButton { button, pressed: false } => { self.buttons.remove(&button); }
            _ => {}
        }
    }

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

/// 主动连接对方，连上后与被连接走同一套处理。
pub(super) async fn dial(shared: Arc<Shared>, addr: String) {
    let mut error = anyhow!("cannot connect to {addr}");
    // 调用 src/discovery.rs 的 connect_targets：主机名可能解析到错误网卡，逐个尝试
    for target in crate::discovery::connect_targets(&addr) {
        let attempt = async {
            let tcp = timeout(DIAL_TIMEOUT, TcpStream::connect(&target)).await.context("timed out")??;
            // 调用本文件的 handshake
            timeout(HANDSHAKE_TIMEOUT, handshake(&shared, tcp, true)).await.context("handshake timed out")?
        };
        match attempt.await {
            Ok(session) => return serve(&shared, session).await,
            Err(err) => error = err.context(format!("cannot connect to {target}")),
        }
    }
    update_status(&shared, |s| s.message = Status::ConnectFailed(format!("{error:#}")));
}

/// 处理对方发起的连接。
pub(super) async fn accept(shared: Arc<Shared>, tcp: TcpStream) {
    // 调用本文件的 handshake
    match timeout(HANDSHAKE_TIMEOUT, handshake(&shared, tcp, false)).await {
        Ok(Ok(session)) => serve(&shared, session).await,
        Ok(Err(err)) => tracing::warn!("handshake failed: {err:#}"),
        Err(_) => tracing::warn!("handshake timed out"),
    }
}

/// `outbound` 只决定握手时谁先开口，与主从无关。
async fn handshake(shared: &Shared, tcp: TcpStream, outbound: bool) -> anyhow::Result<Session> {
    tcp.set_nodelay(true)?;
    let remote = tcp.peer_addr()?;
    let dialer_port = if outbound { tcp.local_addr()?.port() } else { remote.port() };
    let (width, height) = platform::screen_size();
    let local = {
        let cfg = shared.config.lock();
        PeerInfo {
            id: cfg.id.clone(),
            name: cfg.name.clone(),
            os: platform::os_name().into(),
            width,
            height,
            fingerprint: shared.identity.fingerprint.clone(),
            port: cfg.port,
        }
    };
    let local_id = local.id.clone();
    let (stream, peer) = if outbound {
        let server_name = rustls::pki_types::ServerName::try_from("deskcross.local")?.to_owned();
        let tls = Identity::connector()?.connect(server_name, tcp).await?;
        let mut stream = Stream::new(TlsStream::from(tls));
        stream.send(&Message::Hello { version: PROTOCOL_VERSION, peer: local }).await?;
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
        stream.send(&Message::HelloAck { peer: local, accepted, reason }).await?;
        if !accepted {
            anyhow::bail!("protocol version mismatch");
        }
        (stream, peer)
    };
    if peer.id == local_id {
        anyhow::bail!("cannot connect to this computer");
    }
    let peer_ip = remote.ip().to_canonical();
    let peer_port = if peer.port == 0 { DEFAULT_PORT } else { peer.port };
    {
        let mut cfg = shared.config.lock();
        cfg.removed.retain(|old| old != &peer.id);
        cfg.trust(peer.id.clone(), peer.name.clone(), peer.fingerprint.clone());
        cfg.remember_peer_addr(&peer.id, peer_ip.to_string(), peer_port);
        // 调用 src/config.rs 的 ensure_local_screen
        cfg.ensure_local_screen();
        let known = cfg.layout.screens.iter().any(|screen| screen.id == peer.id);
        cfg.layout.upsert_screen(peer_screen(&peer, peer.width, peer.height));
        if !known {
            // 调用 src/config.rs 的 bump_layout：新电脑进入画布也算一次布局修改
            cfg.bump_layout();
        }
        // 双方都没手动设过主机时，以被连接的一方为准
        if !outbound && cfg.primary_at == 0 {
            cfg.primary_at = 1;
        }
        cfg.save()?;
    }
    Ok(Session {
        stream,
        // 调用 src/discovery.rs 的 format_host_port
        addr: crate::discovery::format_host_port(peer_ip, peer_port),
        dialer: (if outbound { local_id } else { peer.id.clone() }, dialer_port),
        peer,
    })
}

fn peer_screen(peer: &PeerInfo, width: u32, height: u32) -> Screen {
    Screen {
        id: peer.id.clone(),
        name: peer.name.clone(),
        width,
        height,
        os: peer.os.clone(),
        ..Screen::default()
    }
}

/// 登记连接并收发消息，直到断开。
async fn serve(shared: &Shared, session: Session) {
    let Session { mut stream, peer, addr, dialer } = session;
    let (tx, mut rx) = mpsc::unbounded_channel();
    // 调用 src/engine.rs 的 primary_msg / layout_msg：连上后互报主机并交换布局
    let _ = tx.send(primary_msg(shared));
    let _ = tx.send(layout_msg(shared));
    {
        let mut peers = shared.peers.lock();
        // 同一台电脑出现两条连接时只保留发起方较小的一条，两端结论一致
        if peers.get(&peer.id).is_some_and(|link| link.dialer < dialer) {
            return;
        }
        peers.insert(peer.id.clone(), PeerLink { tx, addr, dialer });
    }
    update_status(shared, |s| {
        s.peers.retain(|(id, _)| id != &peer.id);
        s.peers.push((peer.id.clone(), peer.name.clone()));
        s.message = Status::PeerConnected(peer.name.clone());
    });

    // 调用本文件的 exchange
    if let Err(err) = exchange(shared, &peer, &mut stream, &mut rx).await {
        tracing::warn!("{} disconnected: {err:#}", peer.name);
    }
    drop(rx);
    {
        let mut peers = shared.peers.lock();
        if peers.get(&peer.id).is_some_and(|link| link.tx.is_closed()) {
            peers.remove(&peer.id);
        }
        // 还有另一条连接时，这条的结束不算掉线
        if peers.contains_key(&peer.id) {
            return;
        }
    }
    update_status(shared, |s| {
        s.peers.retain(|(id, _)| id != &peer.id);
        s.message = Status::PeerDisconnected(peer.name.clone());
    });
}

async fn exchange(
    shared: &Shared,
    peer: &PeerInfo,
    stream: &mut Stream,
    rx: &mut mpsc::UnboundedReceiver<Message>,
) -> anyhow::Result<()> {
    let mut pressed = Pressed::default();
    let mut tick = tokio::time::interval(Duration::from_millis(HEARTBEAT_MS));
    let mut last_seen = Instant::now();
    loop {
        tokio::select! {
            incoming = stream.recv() => {
                last_seen = Instant::now();
                // 调用本文件的 on_message
                on_message(shared, peer, &mut pressed, incoming?)?;
            }
            outgoing = rx.recv() => {
                // 通道关闭说明这条连接已被移除或替换
                let Some(msg) = outgoing else { return Ok(()) };
                stream.send(&msg).await?;
            }
            _ = tick.tick() => {
                if last_seen.elapsed() > PEER_TIMEOUT {
                    anyhow::bail!("connection timed out");
                }
                let (width, height) = platform::screen_size();
                stream.send(&Message::ScreenInfo { width, height }).await?;
            }
        }
    }
}

fn on_message(shared: &Shared, peer: &PeerInfo, pressed: &mut Pressed, msg: Message) -> anyhow::Result<()> {
    // 只接受主机发来的键鼠
    let from_primary = shared.config.lock().primary_id == peer.id;
    match msg {
        Message::Enter { x, y } if from_primary => {
            update_status(shared, |s| s.message = Status::BeingControlled);
            platform::warp_cursor(x, y)?;
        }
        Message::Input(ev) if from_primary => {
            pressed.track(ev);
            platform::inject(ev)?;
        }
        Message::Leave => {
            pressed.release_all();
            update_status(shared, |s| s.message = Status::RemoteEnded);
        }
        Message::Clipboard { text } => {
            if !shared.config.lock().clipboard {
                return Ok(());
            }
            let _ = clipboard::write_text(&text);
            // 主机不记录，下一次 tick 会转发给其他电脑
            if from_primary {
                *shared.last_clip.lock() = text;
            }
        }
        Message::ScreenInfo { width, height } => {
            let mut cfg = shared.config.lock();
            if cfg.trusted.iter().any(|p| p.id == peer.id) {
                cfg.layout.upsert_screen(peer_screen(peer, width, height));
                let _ = cfg.save();
            }
        }
        Message::Primary { id, at, addr } => {
            let _ = shared.primary_tx.send((id, at, addr));
        }
        Message::LayoutSync { layout, at, writer } => {
            let merged = {
                let mut cfg = shared.config.lock();
                let mut missing = cfg.layout.screens.clone();
                missing.retain(|old| !layout.screens.iter().any(|new| new.id == old.id));
                // 调用 src/config.rs 的 adopt_layout：只接受更新的布局版本
                if !cfg.adopt_layout(layout, at, &writer) {
                    return Ok(());
                }
                // 对方可能刚加入、还不认识其他电脑；仍与本机连着的不能因此从画布消失
                missing.retain(|screen| shared.peers.lock().contains_key(&screen.id));
                let merged = !missing.is_empty();
                for screen in missing {
                    cfg.layout.upsert_screen(screen);
                }
                if merged {
                    cfg.bump_layout();
                }
                let _ = cfg.save();
                merged
            };
            // 调用 src/engine.rs 的 broadcast：转给其他电脑；补过屏幕时发送方也要更新
            broadcast(shared, layout_msg(shared), (!merged).then_some(peer.id.as_str()));
        }
        Message::Removed => {
            let mut cfg = shared.config.lock();
            cfg.remember_peer_addr(&peer.id, String::new(), 0);
            let _ = cfg.save();
        }
        // 调用 src/engine.rs 的 remove_computer
        Message::DropComputer { id } => remove_computer(shared, &id, Some(&peer.id)),
        _ => {}
    }
    Ok(())
}
