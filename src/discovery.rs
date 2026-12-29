use crate::protocol::SERVICE_TYPE;
use anyhow::Result;
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs};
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
    /// 本机公布的服务全名；只浏览时为 None
    registered: Option<String>,
    found: Arc<Mutex<HashMap<String, Discovered>>>,
}

impl Discovery {
    pub fn start(instance: &str, id: &str, port: u16) -> Result<Self> {
        let daemon = ServiceDaemon::new()?;
        // 调用本文件的 service_host：不用系统主机名，避免和 Avahi 抢 xdd-ubuntu.local
        let host = service_host(id);
        let ips = advertise_ips();
        let txt = [("addrs", txt_addrs_value())];
        // 调用本文件的 advertise_ips / txt_addrs_value：公布物理网卡地址，并写进 TXT 防止 cache-flush 丢地址
        let info = if ips.is_empty() {
            ServiceInfo::new(SERVICE_TYPE, instance, &host, "", port, &txt[..])?.enable_addr_auto()
        } else {
            ServiceInfo::new(SERVICE_TYPE, instance, &host, ips.as_slice(), port, &txt[..])?
        };
        let registered = Some(info.get_fullname().to_string());
        daemon.register(info)?;
        let found = Arc::new(Mutex::new(HashMap::new()));
        browse_into(&daemon, found.clone())?;
        Ok(Self { daemon, registered, found })
    }

    pub fn browse() -> Result<Self> {
        let daemon = ServiceDaemon::new()?;
        let found = Arc::new(Mutex::new(HashMap::new()));
        browse_into(&daemon, found.clone())?;
        Ok(Self { daemon, registered: None, found })
    }

    pub fn snapshot(&self) -> Vec<Discovered> {
        self.found.lock().values().cloned().collect()
    }
}

fn browse_into(daemon: &ServiceDaemon, found: Arc<Mutex<HashMap<String, Discovered>>>) -> Result<()> {
    let recv = daemon.browse(SERVICE_TYPE)?;
    std::thread::spawn(move || {
        while let Ok(ev) = recv.recv() {
            let info = match ev {
                ServiceEvent::ServiceResolved(info) => info,
                ServiceEvent::ServiceRemoved(_, fullname) => {
                    found.lock().remove(&fullname);
                    continue;
                }
                _ => continue,
            };
            let mut addrs: Vec<IpAddr> = info.get_addresses().iter().copied().collect();
            if let Some(txt) = info.get_property_val_str("addrs") {
                for part in txt.split(',') {
                    if let Ok(ip) = part.trim().parse() {
                        addrs.push(ip);
                    }
                }
            }
            // 调用本文件的 pick_peer_addr / local_nets：优先选和本机同一局域网的 IPv4
            let Some(ip) = pick_peer_addr(&addrs, &local_nets()) else {
                continue;
            };
            // 调用本文件的 is_local_target：本机多网卡时每个地址都是自己，附近列表不能出现本机
            if is_local_target(&ip.to_string())
                || addrs.iter().any(|addr| is_local_target(&addr.to_string()))
            {
                continue;
            }
            let item = Discovered {
                name: info.get_fullname().to_string(),
                addr: ip.to_string(),
                port: info.get_port(),
            };
            found.lock().insert(item.name.clone(), item);
        }
    });
    Ok(())
}

impl Drop for Discovery {
    fn drop(&mut self) {
        // shutdown 本身不会通知别人，先注销，对方的附近列表才会马上去掉本机
        if let Some(fullname) = &self.registered {
            let _ = self.daemon.unregister(fullname);
        }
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

pub fn service_host(id: &str) -> String {
    let compact: String = id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(12)
        .collect();
    format!("deskcross-{compact}.local.")
}

pub fn txt_addrs_value() -> String {
    advertise_ips()
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

/// 地址是否指向本机。界面连到这些地址时不能先停掉主机。
pub fn is_local_target(addr: &str) -> bool {
    let normalized = normalize_server_addr(addr);
    let host = if let Ok(sock) = normalized.parse::<SocketAddr>() {
        sock.ip().to_string()
    } else {
        normalized
            .rsplit_once(':')
            .map(|(host, _)| host.trim_matches(|c| c == '[' || c == ']').to_string())
            .unwrap_or_else(|| normalized.clone())
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let mut ips = Vec::new();
    if let Ok(ip) = host.parse::<IpAddr>() {
        ips.push(ip);
    } else if let Ok(iter) = normalized.to_socket_addrs() {
        ips.extend(iter.map(|item| item.ip()));
    }
    let mut local = advertise_ips();
    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        for iface in ifaces {
            local.push(iface.ip());
        }
    }
    ips.into_iter().any(|ip| {
        let ip = match ip {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
            other => other,
        };
        ip.is_loopback()
            || local.iter().any(|item| {
                let item = match *item {
                    IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
                    other => other,
                };
                item == ip
            })
    })
}

pub fn connect_targets(addr: &str) -> Vec<String> {
    let addr = normalize_server_addr(addr);
    if addr.parse::<SocketAddr>().is_ok() {
        return vec![addr];
    }
    let port = addr
        .rsplit_once(':')
        .and_then(|(_, port)| port.parse().ok())
        .unwrap_or(crate::protocol::DEFAULT_PORT);
    let mut ips = Vec::new();
    if let Ok(iter) = addr.to_socket_addrs() {
        for item in iter {
            if !ips.contains(&item.ip()) {
                ips.push(item.ip());
            }
        }
    }
    let local = local_nets();
    let mut ordered = Vec::new();
    // 调用本文件的 pick_peer_addr：主机名若被解析到 Docker/WiFi 地址，仍优先同一网段
    if let Some(best) = pick_peer_addr(&ips, &local) {
        ordered.push(best);
    }
    for ip in ips {
        if !ordered.contains(&ip) && !ip.is_loopback() {
            ordered.push(ip);
        }
    }
    if ordered.is_empty() {
        return vec![addr];
    }
    ordered
        .into_iter()
        .map(|ip| format_host_port(ip, port))
        .collect()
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
        assert_eq!(format_host_port(ip, 3333), "[240f:c0ff::1]:3333");
    }

    #[test]
    fn advertised_ips_are_physical_ipv4() {
        let ips = advertise_ips();
        assert!(ips.iter().all(|ip| ip.is_ipv4() && !ip.is_loopback()));
        assert!(!ips.iter().any(|ip| ip.to_string() == "10.200.0.1"));
        assert!(!ips.iter().any(|ip| ip.to_string() == "192.168.122.1"));
    }

    #[test]
    fn service_host_is_not_system_hostname() {
        let host = service_host("cbc216d1-1114-41a4-a860-df0ba8ec51e6");
        let system = format!(
            "{}.local.",
            hostname::get().unwrap().to_string_lossy().to_lowercase()
        );
        assert_ne!(host.to_lowercase(), system);
        assert!(host.starts_with("deskcross-"));
        assert!(host.ends_with(".local."));
    }

    #[test]
    fn txt_addrs_join_physical_ipv4() {
        let txt = txt_addrs_value();
        let ips = advertise_ips();
        for ip in ips {
            assert!(txt.split(',').any(|item| item == ip.to_string()));
        }
        assert!(!txt.contains("10.200.0.1"));
        assert!(!txt.contains("192.168.122.1"));
    }

    #[test]
    fn connect_targets_keep_literal_lan_ip() {
        let targets = connect_targets("192.168.10.1:3333");
        assert_eq!(targets, vec!["192.168.10.1:3333".to_string()]);
    }

    #[test]
    fn connect_targets_accept_bare_ip() {
        let targets = connect_targets("192.168.10.1");
        assert_eq!(targets, vec!["192.168.10.1:3333".to_string()]);
        assert_eq!(normalize_server_addr("192.168.10.1"), "192.168.10.1:3333");
    }

    #[test]
    fn local_targets_include_loopback_and_own_lan_ips() {
        assert!(is_local_target("127.0.0.1:3333"));
        assert!(is_local_target("127.0.0.1"));
        assert!(is_local_target("localhost:3333"));
        assert!(is_local_target("[::1]:3333"));
        for ip in advertise_ips() {
            assert!(
                is_local_target(&format!("{ip}:3333")),
                "{ip} should be treated as this computer"
            );
        }
        assert!(!is_local_target("203.0.113.20:3333"));
        assert!(!is_local_target("8.8.8.8:3333"));
    }

    #[test]
    fn browse_hides_this_computer_even_with_multiple_lan_ips() {
        let ips: Vec<String> = advertise_ips().into_iter().map(|ip| ip.to_string()).collect();
        if ips.is_empty() {
            return; // 没有可用网卡（如 CI）时无法广播
        }
        let _server = Discovery::start("deskcross-browse-test", "browsetestid01", 24819).unwrap();
        let browser = Discovery::browse().unwrap();
        let daemon = mdns_sd::ServiceDaemon::new().unwrap();
        let recv = daemon.browse(SERVICE_TYPE).unwrap();
        let mut advertised = false;
        let mut host = String::new();
        let mut seen_local = false;
        for _ in 0..25 {
            std::thread::sleep(std::time::Duration::from_millis(200));
            if browser
                .snapshot()
                .into_iter()
                .any(|item| item.name.contains("deskcross-browse-test") || ips.contains(&item.addr))
            {
                seen_local = true;
            }
            if let Ok(mdns_sd::ServiceEvent::ServiceResolved(info)) =
                recv.recv_timeout(std::time::Duration::from_millis(50))
            {
                if info.get_fullname().contains("deskcross-browse-test") {
                    advertised = true;
                    host = info.get_hostname().to_string();
                }
            }
        }
        let _ = daemon.shutdown();
        assert!(advertised, "local service was not advertised");
        assert!(
            host.starts_with("deskcross-"),
            "service host {host} still uses the system hostname"
        );
        assert!(
            !seen_local,
            "nearby discovery listed this computer: {:?}",
            browser.snapshot()
        );
    }
}
