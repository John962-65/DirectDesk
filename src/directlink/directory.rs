//! The selected ID directory overrides the installer default at startup.
//! The private network and native desktop approval settings are independent of it.
use hbb_common::config::{self, Config};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    net::{Ipv4Addr, SocketAddrV6},
    sync::{Once, OnceLock},
};

static MANAGED_SERVER: OnceLock<Directory> = OnceLock::new();

pub(crate) fn manages(server: &str) -> bool {
    MANAGED_SERVER
        .get()
        .is_some_and(|profile| profile.server.eq_ignore_ascii_case(server))
}

const MAX_RELAYS: usize = 6;

fn relays(value: &str) -> Option<Vec<&str>> {
    if value.is_empty() {
        return Some(Vec::new());
    }
    let mut nodes = Vec::new();
    for entry in value.split([',', '，']).map(str::trim) {
        if !valid_endpoint(entry, 1..=65535) {
            return None;
        }
        if !nodes.iter().any(|n: &&str| n.eq_ignore_ascii_case(entry)) {
            nodes.push(entry);
        }
        if nodes.len() > MAX_RELAYS {
            return None;
        }
    }
    Some(nodes)
}

#[cfg(feature = "native")]
fn pool(server: &str) -> Vec<&'static str> {
    MANAGED_SERVER
        .get()
        .filter(|_| manages(server))
        .and_then(|profile| relays(&profile.relay))
        .unwrap_or_default()
}

#[cfg(feature = "native")]
async fn reachable(node: &str) -> bool {
    hbb_common::socket_client::connect_tcp(node.to_owned(), 600)
        .await
        .is_ok()
}

// Resolve the configured default synchronously. Probing belongs in the
// fallback future, so it cannot consume the direct punch window.
#[cfg(feature = "native")]
pub(crate) fn select_relay(server: &str, offered: String) -> String {
    preferred(&pool(server), offered)
}

#[cfg(feature = "native")]
pub(crate) async fn connect_offered<T, Retry>(
    server: &str,
    offered: &str,
    paired: impl std::future::Future<Output = hbb_common::ResultType<T>>,
    coordinate: impl FnOnce(String) -> Retry,
) -> hbb_common::ResultType<T>
where
    Retry: std::future::Future<Output = hbb_common::ResultType<T>>,
{
    let nodes = pool(server);
    if nodes.len() < 2 || Config::is_proxy() || config::use_ws() {
        return paired.await;
    }

    // A UUID already offered by the host is paired on that specific hbbr.
    // Use the real socket once. Only a new hbbs request can move BOTH ends.
    let selected = paired_or_backup(&nodes, offered, paired, reachable).await?;
    match selected {
        Relay::Paired(stream) => Ok(stream),
        Relay::Backup(node) => coordinate(node.to_owned()).await,
    }
}

#[cfg(feature = "native")]
enum Relay<'a, T> {
    Paired(T),
    Backup(&'a str),
}

#[cfg(feature = "native")]
async fn paired_or_backup<'a, T, Probe>(
    nodes: &[&'a str],
    offered: &str,
    paired: impl std::future::Future<Output = hbb_common::ResultType<T>>,
    dial: impl Fn(&'a str) -> Probe,
) -> hbb_common::ResultType<Relay<'a, T>>
where
    Probe: std::future::Future<Output = bool>,
{
    use hbb_common::{anyhow::anyhow, tokio};
    use std::time::Duration;

    let others: Vec<_> = nodes
        .iter()
        .copied()
        .filter(|node| !node.eq_ignore_ascii_case(offered))
        .collect();
    let backups = race(&others, dial);
    tokio::pin!(backups, paired);
    let failure = if others.len() == nodes.len() {
        // Never poll a connection to an endpoint outside the configured pool.
        anyhow!("relay outside the configured pool")
    } else {
        // A fast paired connection costs just one handshake. Start the other
        // probes if it stalls and give it priority while they are in flight.
        match tokio::time::timeout(Duration::from_millis(120), &mut paired).await {
            Ok(Ok(stream)) => return Ok(Relay::Paired(stream)),
            Ok(Err(error)) => error,
            Err(_) => tokio::select! {
                biased;
                result = &mut paired => match result {
                    Ok(stream) => return Ok(Relay::Paired(stream)),
                    Err(error) => error,
                },
                winner = &mut backups => return match winner {
                    Some(node) => Ok(Relay::Backup(node)),
                    None => paired.await.map(Relay::Paired),
                },
            },
        }
    };
    backups.await.map(Relay::Backup).ok_or(failure)
}

#[cfg(feature = "native")]
fn preferred(nodes: &[&str], offered: String) -> String {
    match nodes.first() {
        Some(first) if !nodes.iter().any(|n| n.eq_ignore_ascii_case(&offered)) => first.to_string(),
        _ => offered,
    }
}

#[cfg(feature = "native")]
pub(crate) fn permitted_relay(server: &str, name: &str) -> bool {
    pool(server).iter().any(|n| n.eq_ignore_ascii_case(name))
}

#[cfg(feature = "native")]
async fn race<'a, F, Fut>(nodes: &[&'a str], dial: F) -> Option<&'a str>
where
    F: Fn(&'a str) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    use hbb_common::{
        futures::{stream::FuturesUnordered, StreamExt},
        tokio::time::timeout,
    };
    let mut attempts = FuturesUnordered::new();
    for &node in nodes {
        let probe = dial(node);
        attempts.push(async move { (node, probe.await) });
    }
    timeout(std::time::Duration::from_millis(650), async {
        while let Some((node, ok)) = attempts.next().await {
            if ok {
                return Some(node);
            }
        }
        None
    })
    .await
    .ok()
    .flatten()
}

// Only dial explicitly configured endpoints. No login, keys or peer ID
// are sent by a probe. A short single-flight cache bounds repeated offers.
#[cfg(feature = "native")]
pub(crate) async fn fastest_relay(server: &str, offered: String) -> String {
    use hbb_common::tokio::{sync::Mutex, time::Instant};
    use std::time::Duration;
    static CACHE: Mutex<Option<(Instant, String)>> = Mutex::const_new(None);
    let nodes = pool(server);
    if nodes.len() < 2 || Config::is_proxy() || config::use_ws() {
        return preferred(&nodes, offered);
    }
    let mut cache = CACHE.lock().await;
    if let Some((at, node)) = cache.as_ref() {
        if at.elapsed() < Duration::from_secs(15) && nodes.contains(&node.as_str()) {
            return node.clone();
        }
    }
    let winner = race(&nodes, reachable).await;
    if let Some(node) = winner {
        *cache = Some((Instant::now(), node.to_owned()));
        return node.to_owned();
    }
    preferred(&nodes, offered)
}

// Custom OSS directories otherwise disable UDP and WebRTC by default. The local
// option store takes precedence over these defaults, including an explicit N.
fn transport_defaults(defaults: &mut HashMap<String, String>) {
    use base::config::keys::{
        OPTION_ENABLE_UDP_PUNCH, OPTION_ENABLE_WEBRTC, OPTION_RELAY_FALLBACK_DELAY,
    };
    for (key, value) in [
        (OPTION_ENABLE_UDP_PUNCH, "Y"),
        (OPTION_ENABLE_WEBRTC, "Y"),
        (OPTION_RELAY_FALLBACK_DELAY, "1"),
    ] {
        defaults.entry(key.into()).or_insert_with(|| value.into());
    }
}

const SELECTION: &str = "directdesk-id-directory";

#[derive(Clone, Default, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Directory {
    pub server: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub relay: String,
    pub key: String,
}

fn valid_server(server: &str) -> bool {
    valid_endpoint(server, 3..=65534)
}

fn valid_endpoint(server: &str, ports: std::ops::RangeInclusive<u16>) -> bool {
    if let Ok(addr) = server.parse::<SocketAddrV6>() {
        return !server.contains('%')
            && ports.contains(&addr.port())
            && !addr.ip().is_unspecified()
            && !addr.ip().is_multicast();
    }
    let Some((host, port)) = server.split_once(':') else {
        return false;
    };
    if !port.bytes().all(|b| b.is_ascii_digit())
        || port.len() > 5
        || !port.parse::<u16>().is_ok_and(|p| ports.contains(&p))
        || host.len() > 253
    {
        return false;
    }
    if host.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return host
            .parse::<Ipv4Addr>()
            .is_ok_and(|ip| !ip.is_unspecified() && !ip.is_broadcast() && !ip.is_multicast());
    }
    host.contains('.')
        && host.split('.').all(|part| {
            (1..=63).contains(&part.len())
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

impl Directory {
    fn parse(raw: &str) -> Option<Self> {
        if raw.len() > 1024 {
            return None;
        }
        let profile: Self = serde_json::from_str(raw).ok()?;
        profile.validate().ok()?;
        Some(profile)
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if !valid_server(&self.server) {
            return Err("请填写有效的 ID 服务器地址和端口（3–65534）");
        }
        if relays(&self.relay).is_none() {
            return Err("请填写有效的中继地址和端口，最多六个，用逗号分隔");
        }
        if serde_json::to_string(self).map_or(true, |raw| raw.len() > 1024) {
            return Err("中继配置过长，请缩短地址或减少节点");
        }
        let bad_key = "请填写 ID 服务器的 32 字节 Base64 公钥";
        let pk = crate::decode64(&self.key).map_err(|_| bad_key)?;
        if pk.len() != 32 || pk.iter().all(|&b| b == 0) || crate::encode64(pk) != self.key {
            return Err(bad_key);
        }
        Ok(())
    }

    fn relay_address(&self) -> String {
        if self.relay.is_empty() {
            crate::increase_port(&self.server, 1)
        } else {
            relays(&self.relay)
                .unwrap_or_default()
                .first()
                .copied()
                .unwrap_or_default()
                .to_owned()
        }
    }

    /// Use the directory loaded for this process, never an unsaved editor
    /// value or a private-network invitation.
    #[cfg(feature = "native")]
    pub fn active() -> Option<&'static Self> {
        MANAGED_SERVER.get()
    }

    /// The phone's ID service dialog accepts a single relay and asks the
    /// user to confirm. Keep this an allowlist independent of profile fields.
    #[cfg(feature = "native")]
    pub fn mobile_setup(&self) -> Option<String> {
        self.validate().ok()?;
        let payload = serde_json::json!({
            "host": self.server,
            "relay": self.relay_address(),
            "key": self.key,
            "api": "",
        });
        Some(format!("config={payload}"))
    }

    // A profile is an indivisible option. A session must never combine a new
    // server with an old public key or saved passwords from another authority.
    #[cfg(feature = "native")]
    pub fn save(profile: Option<Self>) -> hbb_common::ResultType<()> {
        let mut options = crate::ipc::get_options();
        let selected = if let Some(profile) = profile {
            profile
                .validate()
                .map_err(|msg| hbb_common::anyhow::anyhow!(msg))?;
            let raw = serde_json::to_string(&profile)?;
            options.insert(SELECTION.into(), raw.clone());
            raw
        } else {
            options.remove(SELECTION);
            String::new()
        };
        crate::ipc::set_options(options)?;
        hbb_common::anyhow::ensure!(
            crate::ipc::get_options()
                .get(SELECTION)
                .map(String::as_str)
                .unwrap_or_default()
                == selected,
            "Directory setting was not confirmed"
        );
        Ok(())
    }

    #[cfg(feature = "native")]
    pub fn editor() -> (Self, bool) {
        let options = crate::ipc::get_options();
        if let Some(raw) = options.get(SELECTION).filter(|s| !s.is_empty()) {
            return (Self::parse(raw).unwrap_or_default(), true);
        }
        let mut current = Directory::default();
        for (key, field) in [
            ("custom-rendezvous-server", &mut current.server),
            ("relay-server", &mut current.relay),
            ("key", &mut current.key),
        ] {
            if let Some(value) = options.get(key) {
                field.clone_from(value);
            }
        }
        if current.validate().is_err() {
            current = Directory::default();
        } else if current.relay == crate::increase_port(&current.server, 1) {
            current.relay.clear();
        }
        (current, false)
    }

    fn peer_folder(&self) -> String {
        // Identical numeric IDs in two authorities must never share saved passwords.
        format!("peers-{}", hex::encode(Sha256::digest(self.key.as_bytes())))
    }
}

#[cfg(windows)]
fn machine_profile() -> std::io::Result<String> {
    use winreg::{enums::HKEY_LOCAL_MACHINE, RegKey};
    RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"Software\DirectDesk\InstallState\DirectDesk")?
        .get_value("IdDirectory")
}

#[cfg(unix)]
fn machine_profile() -> std::io::Result<String> {
    use std::{fs, io, os::unix::fs::MetadataExt, path::Path};
    let dir = Path::new("/etc/directdesk");
    let path = dir.join("id.json");
    let parent = fs::symlink_metadata(dir)?;
    let file = fs::symlink_metadata(&path)?;
    if !parent.is_dir()
        || !file.is_file()
        || file.len() > 1024
        || [file, parent]
            .iter()
            .any(|m| m.uid() != 0 || m.mode() & 0o022 != 0)
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    fs::read_to_string(path)
}

fn has_custom_settings(options: &HashMap<String, String>) -> bool {
    config::DIRECTORY_KEYS
        .iter()
        .any(|key| options.get(*key).is_some_and(|value| !value.is_empty()))
}

pub(crate) fn load() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let options = Config::get_options();
        let raw = match options.get(SELECTION).filter(|s| !s.is_empty()) {
            Some(selected) => selected.to_owned(),
            // Preserve previously configured server, relay, API and key as one set.
            None if has_custom_settings(&options) => return,
            None => match machine_profile() {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
                Ok(value) => value,
                Err(_) => String::new(),
            },
        };
        let (server, relay, key, peers) = match Directory::parse(&raw) {
            Some(profile) => {
                let _ = MANAGED_SERVER.set(profile.clone());
                transport_defaults(&mut config::DEFAULT_LOCAL_SETTINGS.write().unwrap());
                let peers = profile.peer_folder();
                let relay = profile.relay_address();
                (profile.server, relay, profile.key, peers)
            }
            None => {
                hbb_common::log::error!("Invalid DirectDesk ID directory configuration");
                // Keep the ID offline instead of registering with a different authority.
                (
                    "unavailable.invalid:22116".into(),
                    "unavailable.invalid:22117".into(),
                    String::new(),
                    "peers-disabled".into(),
                )
            }
        };
        let _ = config::DIRECTDESK_PEERS.set(peers);
        // Keep cached public account tokens out of the OSS directory.
        config::OVERWRITE_LOCAL_SETTINGS.write().unwrap().extend([
            ("access_token".into(), String::new()),
            ("user_info".into(), String::new()),
        ]);
        config::BUILTIN_SETTINGS
            .write()
            .unwrap()
            .insert(config::keys::OPTION_REGISTER_DEVICE.into(), "N".into());
        config::OVERWRITE_SETTINGS.write().unwrap().extend([
            ("relay-server".into(), relay),
            ("custom-rendezvous-server".into(), server),
            ("api-server".into(), String::new()),
            ("key".into(), key),
        ]);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "native")]
    use hbb_common::tokio;
    use serde_json::json;

    #[test]
    fn only_a_directory_and_canonical_public_key_are_accepted() {
        let mut profile = json!({"server":"id.example.org:22116","key":crate::encode64([1; 32])});
        let a = Directory::parse(&profile.to_string()).unwrap();
        assert!(a.peer_folder().starts_with("peers-"));
        profile["key"] = crate::encode64([2; 32]).into();
        let b = Directory::parse(&profile.to_string()).unwrap();
        assert_ne!(a.peer_folder(), b.peer_folder());
        for key in [vec![0; 32], vec![1; 31], vec![2; 64]] {
            profile["key"] = crate::encode64(key).into();
            assert!(Directory::parse(&profile.to_string()).is_none());
        }
        profile["key"] = crate::encode64([1; 32]).into();
        profile["password"] = true.into();
        assert!(Directory::parse(&profile.to_string()).is_none());
    }

    #[test]
    fn explicit_relay_roundtrips_and_default_follows_the_directory() {
        let mut profile = Directory {
            server: "id.example.org:22020".into(),
            key: crate::encode64([1; 32]),
            ..Default::default()
        };
        assert_eq!(profile.relay_address(), "id.example.org:22021");
        let peers = profile.peer_folder();
        for endpoint in [
            "relay.example.org:443",
            "[2001:db8::5]:443",
            "192.0.2.2:65535",
        ] {
            profile.relay = endpoint.into();
            let read = Directory::parse(&serde_json::to_string(&profile).unwrap()).unwrap();
            assert_eq!(read.relay_address(), endpoint);
            assert_eq!(read.peer_folder(), peers);
        }
        for invalid in [
            "relay.example.org:0",
            "unused",
            "[::]:22117",
            "user@relay.example:1",
            "relay.example:12/path",
            "https://relay.example:443",
            "224.0.0.1:123",
        ] {
            profile.relay = invalid.into();
            assert!(Directory::parse(&serde_json::to_string(&profile).unwrap()).is_none());
        }
        profile.server = "[2001:db8::6]:22020".into();
        profile.relay.clear();
        assert!(profile.validate().is_ok());
        assert_eq!(profile.relay_address(), "[2001:db8::6]:22021");
    }

    #[cfg(feature = "native")]
    #[test]
    fn mobile_setup_only_shares_the_effective_directory_and_first_relay() {
        let mut profile = Directory {
            server: "id.example.org:22020".into(),
            key: crate::encode64([5; 32]),
            ..Default::default()
        };
        for (relays, expected) in [
            ("", "id.example.org:22021"),
            ("a.example.org:443,b.example.org:8443", "a.example.org:443"),
        ] {
            profile.relay = relays.into();
            let code = profile.mobile_setup().unwrap();
            let payload: serde_json::Value =
                serde_json::from_str(code.strip_prefix("config=").unwrap()).unwrap();
            assert_eq!(
                payload,
                json!({
                    "host": profile.server, "relay": expected, "key": profile.key, "api": ""
                })
            );
        }
        profile.relay = "user@relay.example:443".into();
        assert!(profile.mobile_setup().is_none());
        profile.relay.clear();
        profile.key = crate::encode64([2; 64]);
        assert!(profile.mobile_setup().is_none());
    }

    #[test]
    fn relay_pool_preserves_order_deduplicates_and_rejects_partial_lists() {
        assert_eq!(
            relays("a.test:1, A.TEST:1， [::1]:2").unwrap(),
            ["a.test:1", "[::1]:2"]
        );
        assert_eq!(relays("").unwrap().len(), 0);
        for bad in [
            "a.test:1,",
            "a.test:1,login@b.test:2",
            "a.test:1,b.test:0",
            "a.test:1,a.test:2,a.test:3,a.test:4,a.test:5,a.test:6,a.test:7",
        ] {
            assert!(relays(bad).is_none());
        }
    }

    #[cfg(feature = "native")]
    #[tokio::test]
    async fn relay_race_skips_refusal_and_cancels_slow_nodes() {
        let winner = race(&["dead", "slow", "fast"], |node| async move {
            if node == "slow" {
                std::future::pending::<()>().await;
            }
            node == "fast"
        })
        .await;
        assert_eq!(winner, Some("fast"));
        assert_eq!(race(&["dead"], |_| async { false }).await, None);
    }

    #[cfg(feature = "native")]
    #[tokio::test(start_paused = true)]
    async fn offered_socket_is_reused_and_stays_available_if_probes_fail() {
        use tokio::time::{sleep, Duration};

        let nodes = ["one.test:1", "two.test:2"];
        let connected = paired_or_backup(&nodes, "ONE.TEST:1", async { Ok(9) }, |_| async {
            panic!("healthy session should not start probes")
        })
        .await
        .unwrap();
        assert!(matches!(connected, Relay::Paired(9)));

        let slow = async {
            sleep(Duration::from_millis(900)).await;
            Ok(11)
        };
        let result = paired_or_backup(&nodes, nodes[0], slow, |_| std::future::pending())
            .await
            .unwrap();
        assert!(matches!(result, Relay::Paired(11)));
    }

    #[cfg(feature = "native")]
    #[tokio::test(start_paused = true)]
    async fn only_a_new_relay_can_replace_a_failed_or_stalled_pairing() {
        use tokio::time::{Duration, Instant};

        let nodes = ["one.test:1", "two.test:2", "three.test:3"];
        let dial = |node| {
            assert_ne!(node, nodes[0]);
            std::future::ready(node == nodes[2])
        };
        let failure = async { Err::<(), _>(hbb_common::anyhow::anyhow!("refused")) };
        let result = paired_or_backup(&nodes, nodes[0], failure, dial)
            .await
            .unwrap();
        assert!(matches!(result, Relay::Backup("three.test:3")));

        let before = Instant::now();
        let stalled = std::future::pending::<hbb_common::ResultType<()>>();
        let result = paired_or_backup(&nodes, nodes[0], stalled, dial)
            .await
            .unwrap();
        assert!(matches!(result, Relay::Backup("three.test:3")));
        assert_eq!(before.elapsed(), Duration::from_millis(120));

        let blocked = async { panic!("unlisted relay was contacted") };
        let result: Relay<'_, ()> = paired_or_backup(&nodes, "unlisted.test:4", blocked, |node| {
            std::future::ready(node == nodes[2])
        })
        .await
        .unwrap();
        assert!(matches!(result, Relay::Backup("three.test:3")));
    }

    #[test]
    fn rejects_urls_credentials_and_port_overflow() {
        assert!(valid_server("192.0.2.5:22116"));
        for bad in [
            "",
            ":22116",
            "bad..host:45",
            "host.invalid:0",
            "id.example:65535",
            "https://id.example:123",
            "user@host.example:123",
            "id.example:33\n",
            "999.0.0.1:222",
            "id.invalid:44/path",
        ] {
            assert!(!valid_server(bad));
        }
    }

    #[test]
    fn managed_transport_defaults_preserve_overrides() {
        use base::config::keys::{
            OPTION_ENABLE_UDP_PUNCH, OPTION_ENABLE_WEBRTC, OPTION_RELAY_FALLBACK_DELAY,
        };
        let mut defaults = HashMap::new();
        transport_defaults(&mut defaults);
        assert_eq!(defaults[OPTION_ENABLE_UDP_PUNCH], "Y");
        assert_eq!(defaults[OPTION_ENABLE_WEBRTC], "Y");
        assert_eq!(defaults[OPTION_RELAY_FALLBACK_DELAY], "1");
        defaults.insert(OPTION_ENABLE_WEBRTC.into(), "N".into());
        defaults.insert(OPTION_RELAY_FALLBACK_DELAY.into(), "3".into());
        transport_defaults(&mut defaults);
        assert_eq!(defaults[OPTION_ENABLE_WEBRTC], "N");
        assert_eq!(defaults[OPTION_RELAY_FALLBACK_DELAY], "3");
    }

    #[test]
    fn preserves_existing_deployment_as_a_unit() {
        let mut options = HashMap::from([("approve-mode".to_owned(), "click".into())]);
        assert!(!has_custom_settings(&options));
        for &key in config::DIRECTORY_KEYS {
            options.insert(key.into(), "custom".into());
            assert!(has_custom_settings(&options));
            options.remove(key);
        }
    }
}
