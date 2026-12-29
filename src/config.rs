use crate::layout::{Layout, Screen};
use anyhow::Context;
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustedPeer {
    pub id: String,
    pub name: String,
    pub fingerprint: String,
    #[serde(default)]
    pub addr: String,
    #[serde(default)]
    pub port: u16,
}

impl TrustedPeer {
    /// 可拨号的 `ip:port`；还不知道对方地址时返回 None。
    pub fn socket_addr(&self) -> Option<String> {
        if self.addr.is_empty() {
            return None;
        }
        let port = if self.port == 0 { crate::protocol::DEFAULT_PORT } else { self.port };
        // 调用 src/discovery.rs 的 format_host_port：IPv6 地址需要方括号
        Some(match self.addr.parse() {
            Ok(ip) => crate::discovery::format_host_port(ip, port),
            Err(_) => format!("{}:{port}", self.addr),
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub id: String,
    pub name: String,
    pub port: u16,
    pub clipboard: bool,
    #[serde(default = "default_true")]
    pub discoverable: bool,
    pub layout: Layout,
    pub trusted: Vec<TrustedPeer>,
    #[serde(default)]
    pub language: crate::i18n::LanguagePref,
    #[serde(default)]
    pub primary_id: String,
    /// 主机被设定的时间（毫秒）；0 表示从未设定过。
    #[serde(default)]
    pub primary_at: u64,
    #[serde(default)]
    pub canvas_pan_x: f32,
    #[serde(default)]
    pub canvas_pan_y: f32,
    /// 已从画布移除、但主机布局还没同步掉的电脑。
    #[serde(default)]
    pub removed: Vec<String>,
    /// 布局版本时间；更大的版本覆盖更小的版本。
    #[serde(default)]
    pub layout_at: u64,
    /// 最后一次改布局的电脑 id，时间相同再按 id 定序。
    #[serde(default)]
    pub layout_writer: String,
    /// 连接页上次填写并连接的地址。
    #[serde(default)]
    pub last_server_addr: String,
}

fn default_true() -> bool {
    true
}

impl Config {
    /// 默认配置：主机是本机，画布上只有本机屏幕。
    pub fn new(id: String, name: String) -> Self {
        let mut cfg = Config {
            primary_id: id.clone(),
            id,
            name,
            port: crate::protocol::DEFAULT_PORT,
            clipboard: true,
            discoverable: true,
            layout: Layout::default(),
            trusted: Vec::new(),
            language: crate::i18n::LanguagePref::System,
            primary_at: 0,
            canvas_pan_x: 0.0,
            canvas_pan_y: 0.0,
            removed: Vec::new(),
            layout_at: 0,
            layout_writer: String::new(),
            last_server_addr: String::new(),
        };
        cfg.ensure_local_screen();
        cfg
    }

    pub fn load_or_create() -> anyhow::Result<Self> {
        let path = config_path()?;
        if !path.exists() {
            return Self::create();
        }
        let text = fs::read_to_string(&path)?;
        let mut cfg: Config = serde_json::from_str(&text)?;
        let migrated = !cfg.layout.free;
        cfg.layout.migrate_grid();
        cfg.ensure_local_screen();
        let previous_primary = cfg.primary_id.clone();
        cfg.ensure_primary();
        if migrated || cfg.primary_id != previous_primary {
            cfg.save()?;
        }
        Ok(cfg)
    }

    /// 配置读不出来时，把原文件改名为 `config.json.bak` 再新建，不直接覆盖用户数据。
    pub fn backup_and_create() -> anyhow::Result<Self> {
        let path = config_path()?;
        if path.exists() {
            fs::rename(&path, path.with_extension("json.bak"))?;
        }
        Self::create()
    }

    fn create() -> anyhow::Result<Self> {
        let name = hostname::get()
            .ok()
            .and_then(|h| h.into_string().ok())
            .unwrap_or_else(|| "deskcross".into());
        let cfg = Self::new(Uuid::new_v4().to_string(), name);
        cfg.save()?;
        Ok(cfg)
    }

    /// 先写临时文件再改名，中途崩溃也不会留下半个配置。调用时要持有配置锁。
    pub fn save(&self) -> anyhow::Result<()> {
        let path = config_path()?;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_string_pretty(self)?)?;
        fs::rename(&tmp, &path)?;
        Ok(())
    }

    pub fn data_dir() -> anyhow::Result<PathBuf> {
        // 测试不能碰用户的真实配置；每个线程一个目录，互不影响
        if cfg!(test) {
            return Ok(std::env::temp_dir()
                .join(format!("deskcross-test-{}", std::process::id()))
                .join(format!("{:?}", std::thread::current().id())));
        }
        let dirs = ProjectDirs::from("app", "DeskCross", "DeskCross")
            .context("cannot resolve config directory")?;
        Ok(dirs.config_dir().to_path_buf())
    }

    pub fn trust(&mut self, id: String, name: String, fingerprint: String) {
        let (addr, port) = self
            .trusted
            .iter()
            .find(|p| p.id == id)
            .map(|p| (p.addr.clone(), p.port))
            .unwrap_or_default();
        self.trusted.retain(|p| p.id != id);
        self.trusted.push(TrustedPeer {
            id,
            name,
            fingerprint,
            addr,
            port,
        });
    }

    pub fn remember_peer_addr(&mut self, id: &str, addr: String, port: u16) {
        if let Some(peer) = self.trusted.iter_mut().find(|p| p.id == id) {
            peer.addr = addr;
            peer.port = port;
        }
    }

    pub fn ensure_local_screen(&mut self) {
        let (width, height) = crate::platform::screen_size();
        self.layout.upsert_screen(Screen {
            id: self.id.clone(),
            name: self.name.clone(),
            width,
            height,
            os: crate::platform::os_name().into(),
            ..Screen::default()
        });
    }

    /// 后设定的主机覆盖先设定的，时间相同再按 id 定序，保证各台电脑结论一致。返回是否发生变化。
    pub fn adopt_primary(&mut self, id: &str, at: u64) -> bool {
        if (at, id) <= (self.primary_at, self.primary_id.as_str()) {
            return false;
        }
        self.primary_id = id.to_string();
        self.primary_at = at;
        true
    }

    /// 从画布拿掉这台电脑，并记住这次删除，避免主机旧布局把它加回来。
    pub fn forget_computer(&mut self, id: &str) {
        if id == self.id {
            return;
        }
        // 调用 src/layout.rs 的 remove_screen
        self.layout.remove_screen(id);
        self.trusted.retain(|peer| peer.id != id);
        if !self.removed.iter().any(|old| old == id) {
            self.removed.push(id.to_string());
        }
        // 调用本文件的 ensure_primary：删掉的若是 primary，改回本机
        self.ensure_primary();
    }

    /// 采用主机布局，但丢掉本机已经删除、主机尚未确认去掉的电脑。
    pub fn apply_primary_layout(&mut self, mut layout: Layout) {
        self.removed.retain(|id| layout.screens.iter().any(|screen| screen.id == *id));
        layout.screens.retain(|screen| !self.removed.iter().any(|id| id == &screen.id));
        self.layout = layout;
        // 调用本文件的 ensure_local_screen
        self.ensure_local_screen();
    }

    /// 本机改过布局后抬高版本，之后同步以这次修改为准。
    pub fn bump_layout(&mut self) {
        self.layout_at = now_ms().max(self.layout_at + 1);
        self.layout_writer = self.id.clone();
    }

    /// 只接受更新的布局。返回是否发生了覆盖。
    pub fn adopt_layout(&mut self, layout: Layout, at: u64, writer: &str) -> bool {
        if (at, writer) <= (self.layout_at, self.layout_writer.as_str()) {
            return false;
        }
        // 调用本文件的 apply_primary_layout
        self.apply_primary_layout(layout);
        self.layout_at = at;
        self.layout_writer = writer.to_string();
        true
    }

    /// primary 仍在画布上就继续沿用；被删掉后才改回本机。
    pub fn ensure_primary(&mut self) {
        let still_on_canvas = self
            .layout
            .screens
            .iter()
            .any(|screen| screen.id == self.primary_id);
        if self.primary_id.is_empty() || !still_on_canvas {
            self.primary_id = self.id.clone();
        }
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn config_path() -> anyhow::Result<PathBuf> {
    Ok(Config::data_dir()?.join("config.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(id: &str, x: i32) -> Screen {
        Screen { id: id.into(), name: id.into(), width: 100, height: 100, x, ..Screen::default() }
    }

    fn sample(primary_id: &str) -> Config {
        let mut cfg = Config::new("local".into(), "local".into());
        cfg.primary_id = primary_id.into();
        cfg.layout.screens = vec![screen("local", 0), screen("mac", 200), screen("mac-sim", 0)];
        cfg
    }

    #[test]
    fn unreadable_config_is_kept_as_backup() {
        let path = config_path().unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "{ broken").unwrap();
        assert!(Config::load_or_create().is_err());
        let fresh = Config::backup_and_create().unwrap();
        assert_eq!(fs::read_to_string(path.with_extension("json.bak")).unwrap(), "{ broken");
        assert_eq!(Config::load_or_create().unwrap().id, fresh.id);
    }

    #[test]
    fn keeps_primary_when_it_is_still_on_the_canvas() {
        let mut cfg = sample("mac");
        cfg.ensure_primary();
        assert_eq!(cfg.primary_id, "mac");
    }

    #[test]
    fn latest_primary_setting_wins() {
        let mut cfg = sample("mac");
        cfg.primary_at = 100;
        assert!(!cfg.adopt_primary("local", 99));
        assert_eq!(cfg.primary_id, "mac");
        assert!(!cfg.adopt_primary("mac", 100));
        assert!(cfg.adopt_primary("local", 101));
        assert_eq!((cfg.primary_id.as_str(), cfg.primary_at), ("local", 101));
    }

    #[test]
    fn falls_back_to_local_when_primary_was_removed() {
        let mut cfg = sample("gone");
        cfg.ensure_primary();
        assert_eq!(cfg.primary_id, "local");
    }

    #[test]
    fn primary_layout_does_not_restore_removed_computer() {
        let mut cfg = sample("mac");
        cfg.forget_computer("mac-sim");
        let mut stale = cfg.layout.clone();
        stale.screens.push(screen("mac-sim", 0));
        cfg.apply_primary_layout(stale);
        assert!(!cfg.layout.screens.iter().any(|screen| screen.id == "mac-sim"));
    }

    #[test]
    fn newer_follower_layout_replaces_local_layout() {
        let mut cfg = sample("mac");
        cfg.layout_at = 10;
        cfg.layout_writer = "mac".into();
        let mut incoming = cfg.layout.clone();
        incoming.screens.iter_mut().find(|screen| screen.id == "local").unwrap().x = 40;
        assert!(cfg.adopt_layout(incoming, 11, "local"));
        assert_eq!(cfg.layout.screens.iter().find(|screen| screen.id == "local").unwrap().x, 40);
        assert_eq!((cfg.layout_at, cfg.layout_writer.as_str()), (11, "local"));
    }

    #[test]
    fn older_layout_does_not_overwrite_newer_edit() {
        let mut cfg = sample("mac");
        cfg.layout_at = 20;
        cfg.layout_writer = "local".into();
        cfg.layout.screens.iter_mut().find(|screen| screen.id == "local").unwrap().x = 80;
        let mut stale = cfg.layout.clone();
        stale.screens.iter_mut().find(|screen| screen.id == "local").unwrap().x = 0;
        assert!(!cfg.adopt_layout(stale, 19, "mac"));
        assert_eq!(cfg.layout.screens.iter().find(|screen| screen.id == "local").unwrap().x, 80);
    }

    #[test]
    fn equal_layout_time_prefers_larger_writer_id() {
        let mut cfg = sample("mac");
        cfg.layout_at = 30;
        cfg.layout_writer = "aaa".into();
        let mut incoming = cfg.layout.clone();
        incoming.screens.iter_mut().find(|screen| screen.id == "mac").unwrap().y = 12;
        assert!(cfg.adopt_layout(incoming, 30, "zzz"));
        assert_eq!(cfg.layout.screens.iter().find(|screen| screen.id == "mac").unwrap().y, 12);
        assert_eq!(cfg.layout_writer, "zzz");
    }

    #[test]
    fn missing_last_server_addr_defaults_to_empty() {
        let json = r#"{
            "id":"local","name":"local","port":3333,"clipboard":true,
            "layout":{"screens":[],"links":[]},"trusted":[]
        }"#;
        let cfg: Config = serde_json::from_str(json).unwrap();
        assert!(cfg.last_server_addr.is_empty());
    }

    #[test]
    fn primary_layout_can_add_computer_after_primary_dropped_it() {
        let mut cfg = sample("mac");
        cfg.forget_computer("mac-sim");
        let without = cfg.layout.clone();
        cfg.apply_primary_layout(without);
        let mut added = cfg.layout.clone();
        added.screens.push(screen("mac-sim", 0));
        cfg.apply_primary_layout(added);
        assert!(cfg.layout.screens.iter().any(|screen| screen.id == "mac-sim"));
    }
}
