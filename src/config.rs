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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub id: String,
    pub name: String,
    pub port: u16,
    pub pair_code: String,
    pub clipboard: bool,
    #[serde(default = "default_true")]
    pub discoverable: bool,
    pub layout: Layout,
    pub trusted: Vec<TrustedPeer>,
    #[serde(default)]
    pub language: crate::i18n::LanguagePref,
    #[serde(default)]
    pub primary_id: String,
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
            if cfg.pair_code.len() != 6 {
                cfg.pair_code = new_pair_code();
                cfg.save()?;
            }
            let migrated = !cfg.layout.free;
            cfg.layout.migrate_grid();
            if cfg.primary_id.is_empty() {
                cfg.primary_id = cfg.id.clone();
            }
            cfg.ensure_local_screen();
            if migrated {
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
            pair_code: new_pair_code(),
            clipboard: true,
            discoverable: true,
            layout: Layout::default(),
            trusted: Vec::new(),
            language: crate::i18n::LanguagePref::System,
            primary_id: String::new(),
        };
        cfg.primary_id = cfg.id.clone();
        cfg.ensure_local_screen();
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

    pub fn is_trusted(&self, id: &str, fingerprint: &str) -> bool {
        self.trusted
            .iter()
            .any(|p| p.id == id && p.fingerprint == fingerprint)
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
}

fn config_path() -> anyhow::Result<PathBuf> {
    Ok(Config::data_dir()?.join("config.json"))
}

pub fn new_pair_code() -> String {
    format!("{:06}", rand::random::<u32>() % 1_000_000)
}
