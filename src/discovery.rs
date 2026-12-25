use crate::protocol::{DEFAULT_PORT, SERVICE_TYPE};
use anyhow::Result;
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct Discovered {
    pub name: String,
    pub addr: String,
    pub port: u16,
}

pub struct Discovery {
    daemon: ServiceDaemon,
    found: Arc<Mutex<HashMap<String, Discovered>>>,
}

impl Discovery {
    pub fn start(instance: &str, port: u16) -> Result<Self> {
        let daemon = ServiceDaemon::new()?;
        let host = format!("{}.local.", hostname::get()?.to_string_lossy());
        let info = ServiceInfo::new(SERVICE_TYPE, instance, &host, "", port, None)?;
        daemon.register(info)?;
        let found = Arc::new(Mutex::new(HashMap::new()));
        browse_into(&daemon, found.clone())?;
        Ok(Self { daemon, found })
    }

    pub fn browse() -> Result<Self> {
        let daemon = ServiceDaemon::new()?;
        let found = Arc::new(Mutex::new(HashMap::new()));
        browse_into(&daemon, found.clone())?;
        Ok(Self { daemon, found })
    }

    pub fn snapshot(&self) -> Vec<Discovered> {
        self.found.lock().values().cloned().collect()
    }
}

fn browse_into(daemon: &ServiceDaemon, found: Arc<Mutex<HashMap<String, Discovered>>>) -> Result<()> {
    let recv = daemon.browse(SERVICE_TYPE)?;
    std::thread::spawn(move || {
        while let Ok(ev) = recv.recv() {
            if let ServiceEvent::ServiceResolved(info) = ev {
                let addr = info
                    .get_addresses()
                    .iter()
                    .next()
                    .map(|a| a.to_string())
                    .unwrap_or_default();
                if addr.is_empty() {
                    continue;
                }
                let item = Discovered {
                    name: info.get_fullname().to_string(),
                    addr,
                    port: info.get_port(),
                };
                found.lock().insert(item.name.clone(), item);
            }
        }
    });
    Ok(())
}

impl Drop for Discovery {
    fn drop(&mut self) {
        let _ = self.daemon.shutdown();
    }
}

pub fn default_port() -> u16 {
    DEFAULT_PORT
}
