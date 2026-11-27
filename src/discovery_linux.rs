//! Linux DNS-SD discovery implemented in-process with `mdns-sd`.
//! No Avahi daemon or vendor runtime is required.
use crate::advertisement::Advertisement;
use base64::{Engine, engine::general_purpose::STANDARD};
use mdns_sd::ServiceEvent;
use serde::Serialize;
use std::{
    collections::HashSet,
    net::{IpAddr, SocketAddr, ToSocketAddrs, UdpSocket},
    path::PathBuf,
    time::{Duration, Instant},
};

const SERVICE: &str = "_lyra-mdns._udp.local.";

#[derive(Clone, Serialize)]
pub struct Endpoint {
    pub host: String,
    pub interface: u32,
    pub kcp_port: u16,
    pub device_type: u8,
    pub model: Option<String>,
    #[serde(default)]
    pub addresses: Vec<SocketAddr>,
}

impl Endpoint {
    pub fn remote_addresses(&self) -> impl Iterator<Item = SocketAddr> + '_ {
        let mut addresses: Vec<SocketAddr> = self
            .addresses
            .iter()
            .copied()
            .filter(|address| !is_local_address(*address))
            .collect();
        if addresses.is_empty() {
            if let Ok(found) = (self.host.as_str(), self.kcp_port).to_socket_addrs() {
                addresses.extend(found.filter(|address| !is_local_address(*address)));
            }
        }
        // Prefer IPv4, matching the macOS client, but retain IPv6 as a fallback.
        addresses.sort_by_key(|address| !address.is_ipv4());
        addresses.into_iter()
    }
}

pub fn is_local_address(mut address: SocketAddr) -> bool {
    if address.ip().is_loopback() || address.ip().is_unspecified() {
        return true;
    }
    address.set_port(0);
    UdpSocket::bind(address).is_ok()
}

fn preference_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))?;
    Some(base.join("mi-clip/lan-discovery"))
}

pub fn enabled() -> bool {
    preference_path()
        .and_then(|path| std::fs::read(path).ok())
        // Linux has no menu-bar toggle, so discovery defaults to on.
        .is_none_or(|value| value.as_slice() != &b"off\n"[..])
}

pub fn set_enabled(enabled: bool) -> anyhow::Result<()> {
    let path = preference_path().ok_or_else(|| anyhow::anyhow!("Home directory unavailable"))?;
    crate::private::save(&path, if enabled { b"on\n" } else { b"off\n" })
}

pub fn discover(timeout: Duration) -> anyhow::Result<Vec<Endpoint>> {
    discover_while(timeout, &|| true)
}

/// The caller can cancel its current scan without changing the saved preference.
pub fn discover_while(
    timeout: Duration,
    current: &dyn Fn() -> bool,
) -> anyhow::Result<Vec<Endpoint>> {
    let active = || current() && enabled();
    anyhow::ensure!(active(), "LAN discovery is disabled");
    anyhow::ensure!(
        timeout <= Duration::from_secs(30),
        "Discovery timeout exceeds limit"
    );
    let daemon = mdns_sd::ServiceDaemon::new()
        .map_err(|error| anyhow::anyhow!("mDNS initialization failed: {error}"))?;
    let receiver = daemon
        .browse(SERVICE)
        .map_err(|error| anyhow::anyhow!("mDNS browse failed: {error}"))?;
    let deadline = Instant::now() + timeout;
    let mut endpoints: Vec<Endpoint> = Vec::new();
    let mut seen = HashSet::new();
    while active() && Instant::now() < deadline {
        let wait = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(200));
        match receiver.recv_timeout(wait) {
            Ok(ServiceEvent::ServiceResolved(info)) => {
                if endpoints.len() >= 64 {
                    continue;
                }
                let properties = info.get_properties();
                let encoded = properties
                    .get_property_val_str("AppData")
                    .or_else(|| properties.get_property_val_str("appdata"));
                let Some(encoded) = encoded else {
                    continue;
                };
                let Ok(bytes) = STANDARD.decode(encoded) else {
                    continue;
                };
                let Ok(ad) = Advertisement::parse(&bytes) else {
                    continue;
                };
                let Some(port) = ad.kcp_port.filter(|&p| p != 0) else {
                    continue;
                };
                let host = info.get_hostname().trim_end_matches('.').to_string();
                if host.is_empty() || host.len() > 255 {
                    continue;
                }
                let mut addresses: Vec<SocketAddr> = info
                    .get_addresses()
                    .iter()
                    .map(|ip| SocketAddr::new(*ip, port))
                    .filter(|address| !is_local_address(*address))
                    .collect();
                addresses.sort_by_key(|address| !address.is_ipv4());
                let key = (ad.device_id, port);
                if !seen.insert(key) {
                    continue;
                }
                let model = ad
                    .model
                    .filter(|s| !s.chars().any(char::is_control))
                    .map(str::to_owned);
                endpoints.push(Endpoint {
                    host,
                    interface: 0,
                    kcp_port: port,
                    device_type: ad.device_type,
                    model,
                    addresses,
                });
            }
            Ok(_) => (),
            Err(_) => {
                if receiver.is_disconnected() {
                    break;
                }
            }
        }
    }
    let _ = daemon.stop_browse(SERVICE);
    let _ = daemon.shutdown();
    anyhow::ensure!(active(), "LAN discovery stopped");
    Ok(endpoints)
}

/// Used by tests and diagnostics to turn a raw AppData payload into an endpoint.
#[allow(dead_code)]
pub(crate) fn endpoint_from_advertisement(
    host: &str,
    address: IpAddr,
    bytes: &[u8],
) -> Option<Endpoint> {
    let ad = Advertisement::parse(bytes).ok()?;
    let port = ad.kcp_port.filter(|&p| p != 0)?;
    Some(Endpoint {
        host: host.to_owned(),
        interface: 0,
        kcp_port: port,
        device_type: ad.device_type,
        model: ad.model.map(str::to_owned),
        addresses: vec![SocketAddr::new(address, port)],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excludes_local_addresses_without_excluding_lan_hosts() {
        for address in ["127.0.0.1:1234", "[::1]:1234", "0.0.0.0:1234"] {
            assert!(is_local_address(address.parse().unwrap()));
        }
        assert!(!is_local_address("192.0.2.1:1234".parse().unwrap()));
    }

    #[test]
    fn decodes_the_txt_advertisement_payload() {
        let value = [
            0, 0, 1, 1, 2, 3, 4, 10, 3, 1, 0x12, 0x34, 2, 4, b'T', b'e', b's', b't',
        ];
        let endpoint = endpoint_from_advertisement("phone.local", "192.0.2.9".parse().unwrap(), &value)
            .unwrap();
        assert_eq!(endpoint.kcp_port, 0x1234);
        assert_eq!(endpoint.device_type, 1);
        assert_eq!(endpoint.model.as_deref(), Some("Test"));
        assert_eq!(
            endpoint.addresses,
            vec!["192.0.2.9:4660".parse().unwrap()]
        );
    }
}
