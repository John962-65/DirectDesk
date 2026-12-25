//! An optional, machine-wide ID directory. Only the public signing key is distributed.
//! The private network and native desktop approval settings are independent of it.
use hbb_common::config::{self, Config};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    net::Ipv4Addr,
    sync::{Once, OnceLock},
};

static MANAGED_SERVER: OnceLock<String> = OnceLock::new();

pub(crate) fn manages(server: &str) -> bool {
    MANAGED_SERVER
        .get()
        .is_some_and(|host| host.eq_ignore_ascii_case(server))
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Directory {
    server: String,
    key: String,
}

const NETWORK_KEYS: [&str; 4] = [
    "custom-rendezvous-server",
    "relay-server",
    "api-server",
    "key",
];

fn valid_server(server: &str) -> bool {
    let Some((host, port)) = server.split_once(':') else {
        return false;
    };
    if !port.bytes().all(|b| b.is_ascii_digit())
        || !matches!(port.parse::<u16>(), Ok(3..=65534))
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
        let pk = crate::decode64(&profile.key).ok()?;
        (valid_server(&profile.server)
            && pk.len() == 32
            && pk.iter().any(|&b| b != 0)
            && crate::encode64(pk) == profile.key)
            .then_some(profile)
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
    NETWORK_KEYS
        .iter()
        .any(|key| options.get(*key).is_some_and(|value| !value.is_empty()))
}

pub(crate) fn load() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let raw = match machine_profile() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Ok(value) => value,
            Err(_) => String::new(),
        };
        // Preserve an operator's existing server, relay, API and key as one set.
        if has_custom_settings(&Config::get_options()) {
            return;
        }
        let (server, key, peers) = match Directory::parse(&raw) {
            Some(profile) => {
                let _ = MANAGED_SERVER.set(profile.server.clone());
                transport_defaults(&mut config::DEFAULT_LOCAL_SETTINGS.write().unwrap());
                let peers = profile.peer_folder();
                (profile.server, profile.key, peers)
            }
            None => {
                hbb_common::log::error!("Invalid DirectDesk ID directory configuration");
                // Keep the ID offline instead of registering with a different authority.
                (
                    "unavailable.invalid:22116".into(),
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
            ("relay-server".into(), crate::increase_port(&server, 1)),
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
        for key in NETWORK_KEYS {
            options.insert(key.into(), "custom".into());
            assert!(has_custom_settings(&options));
            options.remove(key);
        }
    }
}
