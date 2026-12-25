use crate::protocol::SERVICE_TYPE;
use anyhow::Result;
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct Discovered {
    pub name: String,
    pub addr: String,
    pub port: u16,
}

#[derive(Debug, Clone, Copy)]
pub struct LocalNet {
    pub ip: Ipv4Addr,
    pub mask: Ipv4Addr,
}

pub struct Discovery {
    daemon: ServiceDaemon,
    found: Arc<Mutex<HashMap<String, Discovered>>>,
}

impl Discovery {
    pub fn start(instance: &str, port: u16) -> Result<Self> {
        let daemon = ServiceDaemon::new()?;
        let host = format!("{}.local.", hostname::get()?.to_string_lossy());
        let ips = advertise_ips();
        // 调用本文件的 advertise_ips：只公布物理网卡地址，避免解析到 docker/virbr
        let info = if ips.is_empty() {
            ServiceInfo::new(SERVICE_TYPE, instance, &host, "", port, None)?.enable_addr_auto()
        } else {
            ServiceInfo::new(SERVICE_TYPE, instance, &host, ips.as_slice(), port, None)?
        };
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
                let addrs: Vec<IpAddr> = info.get_addresses().iter().copied().collect();
                // 调用本文件的 pick_peer_addr / local_nets：优先选和本机同一局域网的 IPv4
                let Some(ip) = pick_peer_addr(&addrs, &local_nets()) else {
                    continue;
                };
                let item = Discovered {
                    name: info.get_fullname().to_string(),
                    addr: ip.to_string(),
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

pub fn skip_iface(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name == "lo"
        || name.starts_with("lo")
        || name.starts_with("docker")
        || name.starts_with("br-")
        || name.starts_with("virbr")
        || name.starts_with("veth")
        || name.starts_with("tun")
        || name.starts_with("tap")
        || name.starts_with("wg")
        || name.starts_with("tailscale")
        || name.starts_with("zt")
}

pub fn advertise_ips() -> Vec<IpAddr> {
    let mut ips = Vec::new();
    let Ok(ifaces) = if_addrs::get_if_addrs() else {
        return ips;
    };
    for iface in ifaces {
        if skip_iface(&iface.name) || iface.is_loopback() || iface.is_link_local() {
            continue;
        }
        if iface.ip().is_ipv4() {
            ips.push(iface.ip());
        }
    }
    ips.sort();
    ips.dedup();
    ips
}

pub fn local_nets() -> Vec<LocalNet> {
    let mut nets = Vec::new();
    let Ok(ifaces) = if_addrs::get_if_addrs() else {
        return nets;
    };
    for iface in ifaces {
        if skip_iface(&iface.name) || iface.is_loopback() || iface.is_link_local() {
            continue;
        }
        if let if_addrs::IfAddr::V4(v4) = iface.addr {
            nets.push(LocalNet {
                ip: v4.ip,
                mask: v4.netmask,
            });
        }
    }
    nets
}

pub fn pick_peer_addr(addrs: &[IpAddr], local: &[LocalNet]) -> Option<IpAddr> {
    let ipv4: Vec<Ipv4Addr> = addrs
        .iter()
        .filter_map(|addr| match addr {
            IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_link_local() => Some(*ip),
            _ => None,
        })
        .collect();
    for peer in &ipv4 {
        if local.iter().any(|net| same_subnet(*peer, net.ip, net.mask)) {
            return Some(IpAddr::V4(*peer));
        }
    }
    if let Some(peer) = ipv4.first() {
        return Some(IpAddr::V4(*peer));
    }
    addrs.iter().copied().find(|addr| !addr.is_loopback())
}

fn same_subnet(peer: Ipv4Addr, local: Ipv4Addr, mask: Ipv4Addr) -> bool {
    u32::from(peer) & u32::from(mask) == u32::from(local) & u32::from(mask)
}

pub fn format_host_port(ip: IpAddr, port: u16) -> String {
    match ip {
        IpAddr::V4(ip) => format!("{ip}:{port}"),
        IpAddr::V6(ip) => format!("[{ip}]:{port}"),
    }
}

pub fn normalize_server_addr(addr: &str) -> String {
    let addr = addr.trim();
    if addr.parse::<SocketAddr>().is_ok() {
        return addr.to_string();
    }
    if let Ok(ip) = addr.parse::<IpAddr>() {
        return format_host_port(ip, crate::protocol::DEFAULT_PORT);
    }
    if !addr.is_empty() && !addr.contains(':') {
        return format!("{addr}:{}", crate::protocol::DEFAULT_PORT);
    }
    addr.to_string()
}

pub fn lan_labels() -> String {
    advertise_ips()
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};

    #[test]
    fn skip_virtual_interfaces() {
        assert!(skip_iface("docker0"));
        assert!(skip_iface("virbr0"));
        assert!(skip_iface("veth0"));
        assert!(!skip_iface("eno1"));
        assert!(!skip_iface("wlp2s0"));
    }

    #[test]
    fn pick_address_on_same_lan() {
        let local = vec![LocalNet {
            ip: Ipv4Addr::new(192, 168, 10, 20),
            mask: Ipv4Addr::new(255, 255, 255, 0),
        }];
        let addrs: Vec<IpAddr> = vec![
            "10.200.0.1".parse().unwrap(),
            "192.168.10.1".parse().unwrap(),
            "240f:c0ff::1".parse().unwrap(),
        ];
        assert_eq!(
            pick_peer_addr(&addrs, &local).unwrap().to_string(),
            "192.168.10.1"
        );
    }

    #[test]
    fn format_ipv6_socket_addr() {
        let ip: IpAddr = "240f:c0ff::1".parse().unwrap();
        assert_eq!(format_host_port(ip, 24801), "[240f:c0ff::1]:24801");
    }

    #[test]
    fn advertised_ips_are_physical_ipv4() {
        let ips = advertise_ips();
        assert!(!ips.is_empty());
        assert!(ips.iter().all(|ip| ip.is_ipv4() && !ip.is_loopback()));
        assert!(!ips.iter().any(|ip| ip.to_string() == "10.200.0.1"));
        assert!(!ips.iter().any(|ip| ip.to_string() == "192.168.122.1"));
    }

    #[test]
    fn browse_sees_advertised_lan_ip() {
        let _server = Discovery::start("deskcross-browse-test", 24819).unwrap();
        let browser = Discovery::browse().unwrap();
        let mut found = None;
        for _ in 0..25 {
            std::thread::sleep(std::time::Duration::from_millis(200));
            if let Some(item) = browser
                .snapshot()
                .into_iter()
                .find(|item| item.name.contains("deskcross-browse-test"))
            {
                found = Some(item);
                break;
            }
        }
        let item = found.expect("service not discovered");
        let ips: Vec<String> = advertise_ips().into_iter().map(|ip| ip.to_string()).collect();
        assert!(
            ips.contains(&item.addr),
            "discovered {} not in {:?}",
            item.addr,
            ips
        );
    }
}
