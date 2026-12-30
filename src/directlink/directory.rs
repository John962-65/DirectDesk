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

// Only the selected authority may override its relay offer. An empty
// override leaves the peer's announced relay (possibly regional) intact.
#[cfg(feature = "native")]
pub(crate) fn select_relay(server: &str, offered: String) -> String {
    match MANAGED_SERVER.get() {
        Some(profile) if manages(server) && !profile.relay.is_empty() => profile.relay.clone(),
        _ => offered,
    }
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
        if !self.relay.is_empty() && !valid_endpoint(&self.relay, 1..=65535) {
            return Err("请填写有效的中继地址和端口，或留空");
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
            self.relay.clone()
        }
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
