use super::{startup, Edge};
use directlink_platform as platform;
use hbb_common::{anyhow::ensure, config::Config, ResultType};
use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf};
use uuid::Uuid;
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Os {
    Windows,
    Linux,
    Mac,
}

impl Os {
    pub fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::Mac
        } else {
            Self::Linux
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Device {
    pub id: Uuid,
    pub os: Os,
}

impl Device {
    pub fn label(self) -> String {
        let os = match self.os {
            Os::Windows => "Windows",
            Os::Mac => "macOS",
            Os::Linux => "Linux",
        };
        format!("{os} · {:06X}", self.id.as_fields().0 >> 8)
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pair {
    pub peer: Device,
    pub fingerprint: [u8; 32],
    pub link: Uuid,
    // Only the computer with a configured edge may initiate and send input.
    pub edge: Option<Edge>,
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub id: Option<Uuid>,
    pub pair: Option<Pair>,
    pub enabled: bool,
    pub login: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clipboard: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keyboard: bool,
}

impl Settings {
    pub fn local(self) -> Option<Device> {
        self.id.map(|id| Device {
            id,
            os: Os::current(),
        })
    }
}

pub struct Store {
    dir: PathBuf,
    _lock: fs::File,
    pub settings: Settings,
}

impl Store {
    pub fn configured() -> bool {
        Config::path("LanScreen/settings.json")
            .try_exists()
            .unwrap_or(true)
    }

    pub fn open() -> ResultType<Self> {
        Self::open_in(Config::path("LanScreen"))
    }

    fn open_in(path: PathBuf) -> ResultType<Self> {
        let dir = platform::private_dir(&path)?;
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("owner.lock"))?;
        lock.try_lock()?;
        let path = dir.join("settings.json");
        let settings: Settings = if path.try_exists()? {
            serde_json::from_slice(&platform::read_private(&path)?)?
        } else {
            Settings::default()
        };
        ensure!(
            !(settings.enabled || settings.login || settings.pair.is_some())
                || settings.id.is_some(),
            "missing device"
        );
        ensure!(
            !(settings.clipboard || settings.keyboard) || settings.pair.is_some(),
            "sharing requires pairing"
        );
        Ok(Self {
            dir,
            _lock: lock,
            settings,
        })
    }

    pub fn save(&mut self, next: Settings) -> ResultType<()> {
        let change = self.settings.login != next.login;
        if change {
            startup::set(next.login)?;
        }
        let result =
            platform::atomic_write(&self.dir.join("settings.json"), &serde_json::to_vec(&next)?);
        if result.is_err() && change {
            let _ = startup::set(self.settings.login);
        }
        result?;
        self.settings = next;
        Ok(())
    }

    pub fn forget(&mut self) -> ResultType<()> {
        // Remove the pin and login preference first. If the keyring is locked,
        // the now-inactive identity can still be removed by retrying Forget.
        let id = self.settings.id;
        self.save(Settings {
            id,
            ..Settings::default()
        })?;
        if let Some(id) = id {
            platform::remove_credential(&account(id))?;
        }
        self.save(Settings::default())
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = self._lock.unlock();
    }
}

fn account(id: Uuid) -> String {
    format!("directdesk-lan-screen-{id}")
}

pub async fn identity(settings: Settings) -> ResultType<Zeroizing<Vec<u8>>> {
    let id = settings
        .id
        .ok_or_else(|| hbb_common::anyhow::anyhow!("device unavailable"))?;
    let bytes = hbb_common::tokio::task::spawn_blocking(move || {
        platform::device_seed(&account(id), settings.pair.is_none(), || {
            hbb_common::sodiumoxide::randombytes::randombytes(32)
        })
    })
    .await??;
    ensure!(bytes.len() == 32, "invalid identity");
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_git_placeholder_allows_discovery_and_profile_reopen() -> ResultType<()> {
        let home = tempfile::tempdir()?;
        let marker = home.path().join(".git");
        fs::create_dir(&marker)?;
        let path = home.path().join(".config/directdesk/LanScreen");
        let mut store = Store::open_in(path.clone())?;
        store.save(Settings {
            id: Some(Uuid::new_v4()),
            enabled: true,
            ..Settings::default()
        })?;
        drop(store);
        assert!(Store::open_in(path)?.settings.enabled);
        assert!(fs::read_dir(marker)?.next().is_none());
        Ok(())
    }

    #[test]
    fn reject_repository_and_worktree_before_creating_a_profile() -> ResultType<()> {
        let home = tempfile::tempdir()?;
        let marker = home.path().join(".git");
        let path = home.path().join(".config/directdesk/LanScreen");
        fs::create_dir(&marker)?;
        fs::write(marker.join("HEAD"), "ref: refs/heads/main")?;
        assert!(Store::open_in(path.clone()).is_err());
        assert!(!path.exists());
        fs::remove_file(marker.join("HEAD"))?;
        fs::remove_dir(&marker)?;
        fs::write(marker, "gitdir: ../worktrees/desk")?;
        assert!(Store::open_in(path.clone()).is_err());
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn old_profiles_keep_keyboard_and_clipboard_disabled() {
        let settings: Settings =
            serde_json::from_str(r#"{"id":null,"pair":null,"enabled":false,"login":false}"#)
                .unwrap();
        assert!(!settings.clipboard && !settings.keyboard);
        assert!(serde_json::to_value(settings)
            .unwrap()
            .get("keyboard")
            .is_none());
        assert!(serde_json::to_value(settings)
            .unwrap()
            .get("clipboard")
            .is_none());
    }

    #[test]
    fn restart_restores_direction_and_pin_but_no_address_or_private_key() -> ResultType<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("lan");
        let mut store = Store::open_in(dir.clone())?;
        assert!(!store.settings.enabled && !store.settings.login);
        assert!(Store::open_in(dir.clone()).is_err());
        let peer = Device {
            id: Uuid::new_v4(),
            os: Os::Mac,
        };
        let pair = Pair {
            peer,
            fingerprint: [7; 32],
            link: Uuid::new_v4(),
            edge: Some(Edge::Left),
        };
        store.save(Settings {
            id: Some(Uuid::new_v4()),
            pair: Some(pair),
            enabled: true,
            login: false,
            clipboard: true,
            keyboard: true,
        })?;
        drop(store);
        let bytes = platform::read_private(&dir.join("settings.json"))?;
        let text = String::from_utf8(bytes)?;
        for key in ["address", "ip", "secret", "private", "code", "password"] {
            assert!(!text.contains(&format!("\"{key}\"")));
        }
        let store = Store::open_in(dir)?;
        assert!(store.settings.clipboard && store.settings.keyboard);
        let pair = store.settings.pair.unwrap();
        assert_eq!(pair.edge, Some(Edge::Left));
        assert_eq!(pair.peer, peer);
        assert_eq!(pair.fingerprint, [7; 32]);
        Ok(())
    }
}
