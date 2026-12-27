//! Per-user desktop login only. Never start an input worker in a system service.
use hbb_common::{anyhow::ensure, ResultType};
#[cfg(unix)]
use std::path::PathBuf;

pub const FLAG: &str = "--lan-screen";

fn executable() -> ResultType<String> {
    let path = std::env::current_exe()?;
    #[cfg(target_os = "linux")]
    let path = std::env::var_os("APPIMAGE")
        .map(PathBuf::from)
        .unwrap_or(path);
    ensure!(
        path.is_absolute() && path.is_file(),
        "invalid application path"
    );
    let text = path
        .into_os_string()
        .into_string()
        .map_err(|_| hbb_common::anyhow::anyhow!("invalid application path"))?;
    ensure!(
        !text.chars().any(char::is_control),
        "invalid application path"
    );
    Ok(text)
}

#[cfg(windows)]
pub fn set(enable: bool) -> ResultType<()> {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    const NAME: &str = "DirectDeskLanScreen";
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run")?;
    if enable {
        let value = format!("\"{}\" {FLAG}", executable()?);
        ensure!(value.encode_utf16().count() < 260, "startup path too long");
        key.set_value(NAME, &value)?;
    } else if let Err(error) = key.delete_value(NAME) {
        if error.kind() != std::io::ErrorKind::NotFound {
            return Err(error.into());
        }
    }
    Ok(())
}

#[cfg(unix)]
fn entry_path() -> ResultType<PathBuf> {
    use hbb_common::anyhow::Context;
    #[cfg(target_os = "linux")]
    let target = dirs_next::config_dir()
        .context("no configuration directory")?
        .join("autostart/directdesk-lan-screen.desktop");
    #[cfg(target_os = "macos")]
    let target = dirs_next::home_dir()
        .context("no home directory")?
        .join("Library/LaunchAgents/org.directdesk.lan-screen.plist");
    Ok(target)
}

#[cfg(target_os = "linux")]
fn entry(path: &str) -> String {
    // Desktop Entry parsing unescapes a string before tokenizing Exec.
    let quoted = path
        .replace('\\', r"\\\\")
        .replace('"', "\\\\\"")
        .replace('$', "\\\\$")
        .replace('`', "\\\\`")
        .replace('%', "%%");
    format!("[Desktop Entry]\nType=Application\nName=DirectDesk LAN mouse sharing\nExec=\"{quoted}\" {FLAG}\nTerminal=false\nX-GNOME-Autostart-enabled=true\n")
}

#[cfg(target_os = "macos")]
fn entry(path: &str) -> String {
    let escaped = path
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>org.directdesk.lan-screen</string>
<key>ProgramArguments</key><array><string>{escaped}</string><string>{FLAG}</string></array>
<key>LimitLoadToSessionType</key><string>Aqua</string>
<key>RunAtLoad</key><true/>
</dict></plist>
"#
    )
}

#[cfg(unix)]
pub fn set(enable: bool) -> ResultType<()> {
    let path = entry_path()?;
    if enable {
        let parent = path.parent().expect("startup path has a parent");
        std::fs::create_dir_all(parent)?;
        directlink_platform::atomic_write(&path, entry(&executable()?).as_bytes())?;
    } else if let Err(error) = std::fs::remove_file(path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            return Err(error.into());
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[test]
    fn command_has_one_executable_and_one_fixed_argument() {
        let line = entry("/Applications/Desk & 100% $mouse/DirectDesk");
        assert_eq!(line.matches(FLAG).count(), 1);
        #[cfg(target_os = "linux")]
        assert!(line
            .contains("Exec=\"/Applications/Desk & 100%% \\\\$mouse/DirectDesk\" --lan-screen\n"));
        #[cfg(target_os = "macos")]
        assert!(line.contains("Desk &amp; 100% $mouse/DirectDesk</string>"));
    }
}
