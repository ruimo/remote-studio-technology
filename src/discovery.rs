use std::collections::BTreeMap;
use std::error::Error;
use std::net::{SocketAddr, SocketAddrV6};
use std::time::{Duration, Instant};

use mdns_sd::{instance_name_unescaped, ResolvedService, ScopedIp, ServiceDaemon, ServiceEvent};

const SERVICE_TYPE: &str = "_remote-studio._tcp.local.";
const DISCOVERY_TIME: Duration = Duration::from_secs(3);

pub(super) struct Discovery(ServiceDaemon);

impl Discovery {
    #[cfg(all(target_os = "macos", feature = "audio"))]
    pub(super) fn advertise(
        address: SocketAddr,
        name: Option<&str>,
    ) -> Result<Self, Box<dyn Error>> {
        use mdns_sd::{IfKind, ServiceInfo};

        let hostname = hostname::get()?;
        let label: String = hostname
            .to_string_lossy()
            .split('.')
            .next()
            .unwrap_or_default()
            .chars()
            .take(36)
            .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
            .collect();
        let port = address.port();
        let default_name = format!("Remote Studio ({label}:{port})");
        let name = name.unwrap_or(&default_name);
        let host = format!("rst-{label}-{}.local.", std::process::id());

        let ip = address.ip();
        let wildcard = ip.is_unspecified();
        let mut service = ServiceInfo::new(
            SERVICE_TYPE,
            name,
            &host,
            if wildcard {
                String::new()
            } else {
                ip.to_string()
            },
            port,
            &[("name", name)][..],
        )?;
        service.set_other_ttl(120)?;
        if wildcard {
            service = service.enable_addr_auto();
        } else {
            let interface = match address {
                SocketAddr::V6(v6) if v6.scope_id() != 0 => IfKind::IndexV6(v6.scope_id()),
                _ => IfKind::Addr(ip),
            };
            service.set_interfaces(vec![interface]);
        }

        let discovery = Self(ServiceDaemon::new()?);
        discovery.0.disable_interface(vec![
            IfKind::LoopbackV4,
            IfKind::LoopbackV6,
            if ip.is_ipv4() {
                IfKind::IPv6
            } else {
                IfKind::IPv4
            },
        ])?;
        discovery.0.register(service)?;
        Ok(discovery)
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        if let Ok(status) = self.0.shutdown() {
            let _ = status.recv_timeout(Duration::from_secs(1));
        }
    }
}

fn browse() -> Result<Vec<ResolvedService>, Box<dyn Error>> {
    let discovery = Discovery(ServiceDaemon::new()?);
    let events = discovery.0.browse(SERVICE_TYPE)?;
    let deadline = Instant::now() + DISCOVERY_TIME;
    let mut services = BTreeMap::new();
    while Instant::now() < deadline {
        let Ok(event) = events.recv_deadline(deadline) else {
            break;
        };
        match event {
            ServiceEvent::ServiceResolved(service) => {
                services.insert(service.fullname.clone(), *service);
            }
            ServiceEvent::ServiceRemoved(_, name) => {
                services.remove(&name);
            }
            _ => {}
        }
    }
    Ok(services.into_values().collect())
}

pub(super) fn list() -> Result<(), Box<dyn Error>> {
    let services = browse()?;
    if services.is_empty() {
        println!("No Remote Studio receivers found on the local network.");
    }
    for service in services {
        let name = instance_name_unescaped(&service.fullname);
        for endpoint in endpoints(&service) {
            println!("{endpoint}\t{}", name.escape_debug());
        }
    }
    Ok(())
}

pub(super) fn find_receiver() -> Result<Vec<SocketAddr>, Box<dyn Error>> {
    match browse()?.as_slice() {
        [service] => Ok(endpoints(service)),
        [] => Err(
            "No Remote Studio receivers found on the local network. Start serve or specify an address."
                .into(),
        ),
        _ => Err(
            "Multiple Remote Studio receivers found. Run remote-studio discover and specify an address."
                .into(),
        ),
    }
}

fn endpoints(service: &ResolvedService) -> Vec<SocketAddr> {
    let mut endpoints: Vec<_> = service
        .addresses
        .iter()
        .map(|ip| match ip {
            ScopedIp::V6(v6) if v6.addr().is_unicast_link_local() => {
                SocketAddrV6::new(*v6.addr(), service.port, 0, v6.scope_id().index).into()
            }
            _ => SocketAddr::new(ip.to_ip_addr(), service.port),
        })
        .collect();
    endpoints.sort_unstable();
    endpoints.dedup();
    endpoints
}
