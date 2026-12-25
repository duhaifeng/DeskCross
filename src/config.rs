use crate::layout::Layout;
use anyhow::Context;
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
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
}

fn default_true() -> bool {
    true
}

impl Config {
    pub fn load_or_create() -> anyhow::Result<Self> {
        let path = config_path()?;
        if path.exists() {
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
            return Ok(cfg);
        }
        let mut cfg = Config {
            id: Uuid::new_v4().to_string(),
            name: hostname::get()
                .ok()
                .and_then(|h| h.into_string().ok())
                .unwrap_or_else(|| "deskcross".into()),
            port: crate::protocol::DEFAULT_PORT,
            clipboard: true,
            discoverable: true,
            layout: Layout::default(),
            trusted: Vec::new(),
            language: crate::i18n::LanguagePref::System,
            primary_id: String::new(),
            primary_at: 0,
            canvas_pan_x: 0.0,
            canvas_pan_y: 0.0,
        };
        cfg.primary_id = cfg.id.clone();
        cfg.ensure_local_screen();
        cfg.ensure_primary();
        cfg.save()?;
        Ok(cfg)
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = config_path()?;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::write(path, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }

    pub fn data_dir() -> anyhow::Result<PathBuf> {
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
        self.layout.upsert_screen(crate::layout::Screen {
            id: self.id.clone(),
            name: self.name.clone(),
            width,
            height,
            os: crate::platform::os_name().into(),
            col: 0,
            row: 0,
            x: 0,
            y: 0,
        });
        self.layout.rebuild_links();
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

fn config_path() -> anyhow::Result<PathBuf> {
    Ok(Config::data_dir()?.join("config.json"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Screen;

    fn sample(primary_id: &str) -> Config {
        let mut cfg = Config {
            id: "local".into(),
            name: "local".into(),
            port: 3333,
            clipboard: true,
            discoverable: true,
            layout: Layout::default(),
            trusted: Vec::new(),
            language: crate::i18n::LanguagePref::System,
            primary_id: primary_id.into(),
            primary_at: 0,
            canvas_pan_x: 0.0,
            canvas_pan_y: 0.0,
        };
        cfg.layout.screens.push(Screen {
            id: "local".into(),
            name: "local".into(),
            width: 100,
            height: 100,
            os: "linux".into(),
            col: 0,
            row: 0,
            x: 0,
            y: 0,
        });
        cfg.layout.screens.push(Screen {
            id: "mac".into(),
            name: "mac".into(),
            width: 100,
            height: 100,
            os: "macos".into(),
            col: 0,
            row: 0,
            x: 200,
            y: 0,
        });
        cfg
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
}
