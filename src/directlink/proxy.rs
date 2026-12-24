//! A per-login helper can reach the user's controller and keyring while the tunnel lives in the service.
use super::{
    service::{rpc, Native, Wire},
    worker,
};
use directlink_core::{config::DEFAULT_SUBNET, WakeClock};
use directlink_platform::{network::Network, proxy_guard};
use hbb_common::{
    config::{use_ws, Config},
    tokio,
    webrtc::WebRTCStream,
};
use std::{
    collections::BTreeSet,
    fs::OpenOptions,
    net::IpAddr,
    time::{Duration, Instant},
};

pub(crate) fn start_tray() {
    if std::thread::Builder::new()
        .name("directdesk-proxy".into())
        .spawn(|| {
            if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                rt.block_on(watch());
            }
        })
        .is_err()
    {
        hbb_common::log::warn!("DirectDesk user proxy monitor unavailable");
    }
}
// A tun DIRECT decision still terminates TCP in userspace. The two
// rendezvous ports need the original source port to classify the NAT.
fn public_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(addr) => {
            let [first, second, ..] = addr.octets();
            !addr.is_private()
                && !addr.is_loopback()
                && !addr.is_link_local()
                && !addr.is_documentation()
                && first > 0
                && first < 224
                && !(first == 100 && (64..128).contains(&second))
                && !(first == 198 && (18..=19).contains(&second))
        }
        IpAddr::V6(addr) => {
            addr.segments()[0] & 0xe000 == 0x2000 && addr.segments()[..2] != [0x2001, 0xdb8]
        }
    }
}

fn endpoints() -> Vec<String> {
    let mut endpoints = vec![Config::get_rendezvous_server()];
    let relay = Config::get_option("relay-server");
    if !relay.is_empty() {
        endpoints.push(crate::check_port(&relay, hbb_common::config::RELAY_PORT));
    }
    if crate::get_webrtc_enabled() && Config::get_option("ice-servers").is_empty() {
        endpoints.extend(WebRTCStream::default_stun_servers());
    }
    endpoints
}

async fn resolve(endpoints: Vec<String>) -> BTreeSet<IpAddr> {
    let mut queries = tokio::task::JoinSet::new();
    for endpoint in endpoints {
        queries.spawn(async move {
            let Ok(addrs) = tokio::net::lookup_host(endpoint).await else {
                return Vec::new();
            };
            addrs
                .map(|addr| addr.ip())
                .filter(|ip| public_address(*ip))
                .take(8)
                .collect::<Vec<_>>()
        });
    }
    let mut ips = BTreeSet::new();
    let _ = tokio::time::timeout(Duration::from_millis(900), async {
        while let Some(query) = queries.join_next().await {
            if let Ok(addresses) = query {
                ips.extend(addresses);
            }
        }
    })
    .await;
    ips
}

async fn review(plan: serde_json::Value) {
    // A disabled guard returns null. Never derive exclusions from an
    // unauthenticated caller, a received SDP, or a directory's relay offer.
    let Ok(mut targets) = serde_json::from_value::<Vec<_>>(plan) else {
        return;
    };
    if !Config::is_proxy() && !use_ws() {
        for ip in resolve(endpoints()).await {
            targets.push(ip.into());
        }
    }
    let _ = tokio::task::spawn_blocking(move || proxy_guard::review(&targets)).await;
}

async fn local_request(request: Native) -> Option<serde_json::Value> {
    if worker::running() {
        worker::native(request).await.ok()
    } else {
        rpc(Wire::Native(request)).await.ok()
    }
}

// A local desktop can opt in without creating a private network. An
// authenticated guest can supply candidates, never an interface or a route.
#[cfg(any(windows, target_os = "linux"))]
fn id_uplink_enabled() -> bool {
    // The local user may toggle this in a GUI separate from the server.
    hbb_common::config::LocalConfig::get_option_from_file("allow-directdesk-id-uplink") == "Y"
}

#[cfg(windows)]
pub(crate) async fn ice_uplink() -> Option<u32> {
    if Config::is_proxy() || use_ws() || !id_uplink_enabled() {
        return None;
    }
    let interfaces = tokio::task::spawn_blocking(default_net::get_interfaces);
    let interfaces = tokio::time::timeout(Duration::from_millis(600), interfaces)
        .await
        .ok()?
        .ok()?;
    single_ipv4_gateway(interfaces)
}

#[cfg(any(windows, test))]
fn single_ipv4_gateway(interfaces: Vec<default_net::Interface>) -> Option<u32> {
    use default_net::interface::InterfaceType;
    let mut choices = interfaces.into_iter().filter(|iface| {
        matches!(
            iface.if_type,
            InterfaceType::Ethernet | InterfaceType::Wireless80211
        ) && iface.is_up()
            && iface.index != 0
            && !iface.ipv4.is_empty()
            && iface.gateway.as_ref().is_some_and(|gateway| {
                gateway.ip_addr.is_ipv4() && !gateway.ip_addr.is_unspecified()
            })
    });
    // Multiple live gateways are ambiguous. Keep the system route in that case.
    let index = choices.next()?.index;
    choices.next().is_none().then_some(index)
}

#[cfg(target_os = "linux")]
pub(crate) async fn ice_uplink() -> Option<String> {
    if Config::is_proxy() || use_ws() {
        return None;
    }
    if !id_uplink_enabled() {
        let flag = tokio::time::timeout(
            Duration::from_millis(400),
            local_request(Native::IceBinding),
        )
        .await
        .ok()??;
        if flag.as_bool() != Some(true) {
            return None;
        }
    }
    let routes = std::fs::read_to_string("/proc/net/route").ok()?;
    default_uplink(&routes, |name| {
        let device = std::path::Path::new("/sys/class/net").join(name);
        !device.join("tun_flags").exists()
            && !std::fs::read_to_string(device.join("carrier")).is_ok_and(|s| s.trim() == "0")
    })
}

#[cfg(target_os = "linux")]
fn default_uplink(routes: &str, usable: impl Fn(&str) -> bool) -> Option<String> {
    routes
        .lines()
        .filter_map(|row| {
            let mut fields = row.split_ascii_whitespace();
            let name = fields.next()?;
            if matches!(name, "lo" | "." | "..")
                || name.contains('/')
                || fields.next()? != "00000000"
                || fields.next()? == "00000000"
            {
                return None;
            }
            let flags = u16::from_str_radix(fields.next()?, 16).ok()?;
            let metric = fields.nth(2)?.parse::<u32>().ok()?;
            // A valid default gateway is up, has a next hop, and is not a reject route.
            (flags & 0x203 == 3 && fields.next()? == "00000000" && usable(name))
                .then_some((metric, name))
        })
        .min()
        .map(|(_, name)| name.to_owned())
}

pub(crate) async fn before_nat_test() {
    if Config::is_proxy() || use_ws() {
        return;
    }
    let _ = tokio::time::timeout(Duration::from_millis(1600), async {
        if let Some(plan) = local_request(Native::ProxyTargets).await {
            review(plan).await;
        }
    })
    .await;
}

pub(super) async fn watch() {
    let Ok(subnet) = DEFAULT_SUBNET.parse() else {
        return;
    };
    let mut clock = WakeClock::default();
    let mut previous = None;
    let mut due = Instant::now();
    let mut lease = None;
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        if lease.is_none() {
            if !worker::running() && !super::service::present().await {
                continue;
            }
            let Ok(dir) = directlink_platform::private_dir(&Config::path("DirectDesk")) else {
                continue;
            };
            let Ok(f) = OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(dir.join("proxy.lock"))
            else {
                continue;
            };
            if f.try_lock().is_err() {
                continue;
            }
            lease = Some(f);
        }
        let current = Network::read(subnet);
        if !clock.changed() && previous.as_ref() == Some(&current) && Instant::now() < due {
            continue;
        }
        previous = Some(current);
        due = Instant::now() + Duration::from_secs(30);
        let Some(plan) = local_request(Native::ProxyTargets).await else {
            due = Instant::now() + Duration::from_secs(3);
            continue;
        };
        review(plan).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_binding_requires_one_live_lan_gateway() {
        use default_net::{interface::InterfaceType, ip::Ipv4Net, Gateway, Interface};
        let mut wifi = Interface::dummy();
        wifi.index = 7;
        wifi.flags = 1;
        wifi.if_type = InterfaceType::Wireless80211;
        wifi.ipv4.push(Ipv4Net::new([192, 0, 2, 8].into(), 24));
        wifi.gateway = Some(Gateway {
            ip_addr: IpAddr::from([192, 0, 2, 1]),
            ..Gateway::new()
        });
        let mut second = wifi.clone();
        second.index = 12;
        second.if_type = InterfaceType::Ethernet;
        assert_eq!(
            single_ipv4_gateway(vec![wifi.clone(), second.clone()]),
            None
        );
        second.flags = 0;
        assert_eq!(single_ipv4_gateway(vec![wifi.clone(), second]), Some(7));
        wifi.gateway = None;
        assert_eq!(single_ipv4_gateway(vec![wifi]), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn ice_uses_the_lowest_metric_live_default_gateway() {
        let routes = "tun0 00000000 01000000 0003 0 0 1 00000000
wifi 00000000 01000000 0003 0 0 600 00000000
lan 00000000 01000000 0003 0 0 100 00000000
down 00000000 01000000 0203 0 0 5 00000000
split 00000000 01000000 0003 0 0 5 00000080
lo 00000000 01000000 0003 0 0 1 00000000";
        assert_eq!(
            default_uplink(routes, |n| n != "tun0").as_deref(),
            Some("lan")
        );
        assert_eq!(
            default_uplink(routes, |n| n == "wifi").as_deref(),
            Some("wifi")
        );
        assert!(default_uplink(routes, |_| false).is_none());
    }

    #[tokio::test]
    async fn local_private_documentation_and_synthetic_targets_stay_out() {
        let reserved = [
            "127.0.0.1:1234",
            "0.0.0.0:1",
            "10.0.0.1:8",
            "100.64.0.1:10",
            "198.18.0.22:10",
            "192.0.2.5:10",
            "[::1]:10",
            "[2001:db8::1]:10",
            "[fe80::2]:10",
            "[fd00::1]:10",
        ];
        assert!(resolve(reserved.into_iter().map(String::from).collect())
            .await
            .is_empty());
        // A disabled profile must do no DNS or controller I/O.
        review(serde_json::Value::Null).await;
    }
}
