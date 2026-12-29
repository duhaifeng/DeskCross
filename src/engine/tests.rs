use super::*;
use std::time::Instant;

fn config(id: &str, primary_id: &str) -> Config {
    // 故意使用相同的名称，在线状态只能靠 id 区分
    let mut cfg = Config::new(id.into(), "same-name".into());
    cfg.primary_id = primary_id.into();
    cfg.primary_at = 5;
    cfg.discoverable = false;
    cfg.clipboard = false;
    cfg
}

/// 只收发消息、不采集键鼠的节点，返回它监听的端口。
async fn node(cfg: Config) -> (Arc<Shared>, u16) {
    let shared = Arc::new(Shared {
        config: Arc::new(Mutex::new(cfg)),
        status: watch::channel(EngineStatus::default()).0,
        identity: Identity::load_or_create().unwrap(),
        peers: Mutex::new(HashMap::new()),
        primary_tx: mpsc::unbounded_channel().0,
        last_clip: Mutex::new(String::new()),
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    shared.config.lock().port = port;
    let accepting = shared.clone();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            tokio::spawn(session::accept(accepting.clone(), tcp));
        }
    });
    let beating = shared.clone();
    tokio::spawn(async move {
        loop {
            // 代替 run 里的心跳广播
            broadcast(&beating, layout_msg(&beating), None);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    (shared, port)
}

async fn wait_until(what: &str, check: impl Fn() -> bool) {
    let start = Instant::now();
    while !check() {
        assert!(start.elapsed() < Duration::from_secs(10), "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn has_screen(shared: &Shared, id: &str) -> bool {
    shared.config.lock().layout.screens.iter().any(|screen| screen.id == id)
}

#[tokio::test]
async fn removing_a_computer_reaches_every_peer() {
    let (a, _) = node(config("a", "a")).await;
    let (b, b_port) = node(config("b", "a")).await;
    let (c, c_port) = node(config("c", "a")).await;
    for port in [b_port, c_port] {
        tokio::spawn(session::dial(a.clone(), format!("127.0.0.1:{port}")));
    }
    wait_until("layout spreads", || has_screen(&b, "c") && has_screen(&c, "b")).await;
    assert_eq!(a.status.borrow().peers.len(), 2);

    remove_computer(&a, "c", None);
    wait_until("b drops c", || !has_screen(&b, "c")).await;
    wait_until("a sees c offline", || a.status.borrow().peers.len() == 1).await;
    assert_eq!(a.status.borrow().peers[0].0, "b");
    assert!(!has_screen(&a, "c"));
    // 被移除的一方不再自动重连
    wait_until("c forgets the address", || {
        c.config.lock().trusted.iter().any(|p| p.id == "a" && p.addr.is_empty())
    })
    .await;
}

#[tokio::test]
async fn newcomer_with_a_newer_layout_does_not_wipe_online_computers() {
    let (a, _) = node(config("a", "a")).await;
    let (b, b_port) = node(config("b", "a")).await;
    tokio::spawn(session::dial(a.clone(), format!("127.0.0.1:{b_port}")));
    wait_until("b joins", || has_screen(&a, "b") && has_screen(&b, "a")).await;

    // c 的时钟快一分钟，它的布局版本更高，但里面没有 b
    let mut newer = config("c", "a");
    newer.layout_at = now_ms() + 60_000;
    let (c, c_port) = node(newer).await;
    tokio::spawn(session::dial(a.clone(), format!("127.0.0.1:{c_port}")));
    wait_until("everyone shows all three", || {
        [&a, &b, &c].iter().all(|node| ["a", "b", "c"].iter().all(|id| has_screen(node, id)))
    })
    .await;
}

#[tokio::test]
async fn silent_peer_does_not_block_redial() {
    let (a, _) = node(config("a", "b")).await;
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = silent.local_addr().unwrap().to_string();
    let dialing = session::dial(a.clone(), addr);
    tokio::time::timeout(Duration::from_secs(8), dialing).await.expect("dial must give up");
    assert!(matches!(a.status.borrow().message, Status::ConnectFailed(_)));
}

#[tokio::test]
async fn changing_the_port_moves_the_listener_and_tells_peers() {
    let (host, host_port) = node(config("host", "host")).await;
    let free_port = || std::net::TcpListener::bind("[::]:0").unwrap().local_addr().unwrap().port();
    let mut cfg = config("follower", "host");
    cfg.port = free_port();
    cfg.trust("host".into(), "host".into(), String::new());
    cfg.remember_peer_addr("host", "127.0.0.1".into(), host_port);
    let cfg = Arc::new(Mutex::new(cfg));
    let engine = start(cfg.clone()).unwrap();
    let known_port = || host.config.lock().trusted.iter().find(|p| p.id == "follower").map(|p| p.port);
    wait_until("follower connects", || known_port() == Some(cfg.lock().port)).await;

    let new_port = free_port();
    cfg.lock().port = new_port;
    wait_until("host learns the new port", || known_port() == Some(new_port)).await;
    assert!(std::net::TcpStream::connect(("127.0.0.1", new_port)).is_ok());

    // 端口被占用时退回原端口
    let taken = std::net::TcpListener::bind("[::]:0").unwrap();
    cfg.lock().port = taken.local_addr().unwrap().port();
    wait_until("port falls back", || cfg.lock().port == new_port).await;
    assert!(engine.status.borrow().logs.iter().any(|s| matches!(s, Status::PortFailed(_))));
    engine.stop();
}
