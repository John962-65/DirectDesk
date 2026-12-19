use super::*;
use service::{Native, Wire};

/// Only request network operations from the service. User-selected paths, clipboard and
/// external programs always stay in the interactive process.
pub(super) struct Attached {
    home: PathBuf,
    clipboard: Option<clipboard::Lease>,
}
impl Attached {
    pub fn new(home: PathBuf) -> Self {
        Self {
            home,
            clipboard: None,
        }
    }
    pub async fn execute(&mut self, command: Command) -> ResultType<Value> {
        match command {
            Command::Shutdown => {
                self.clipboard.take();
                // The service owns the runtime. Closing the GUI only releases this attachment.
                return Ok(Value::Null);
            }
            Command::CopyPairCode => {
                let code = service::rpc(Wire::Command(Command::PairCode)).await?;
                self.clipboard.take();
                self.clipboard = Some(clipboard::Lease::copy(PairingCode::from_input(
                    serde_json::from_value(code)?,
                ))?);
            }
            Command::ExportDiagnostics { path } => {
                use directlink_core::diagnostics::Format;
                let format = Format::for_path(&path)?;
                let data = service::rpc(Wire::Native(Native::Report {
                    markdown: matches!(format, Format::Markdown),
                }))
                .await?;
                directlink_platform::write_new(
                    &std::path::absolute(path)?,
                    data.as_str().context("report unavailable")?.as_bytes(),
                )?;
            }
            Command::Ssh { peer } => {
                let client =
                    launcher::detect(Client::Ssh, None).context("SSH client unavailable")?;
                let user: Option<String> = serde_json::from_value(
                    service::rpc(Wire::Command(Command::SshUsername { peer })).await?,
                )?;
                let addr = serde_json::from_value(
                    service::rpc(Wire::Native(Native::Forward {
                        peer,
                        service: "ssh".into(),
                    }))
                    .await?,
                )?;
                let profile = directlink_platform::private_dir(&self.home)?;
                client.launch_with_ssh_username(addr, peer, &profile, user.as_deref())?;
            }
            Command::Connect {
                peer,
                in_main_window: false,
            } => {
                let alias = service::rpc(Wire::Command(Command::Connect {
                    peer,
                    in_main_window: true,
                }))
                .await?;
                let event = json!({"name":"on_url_scheme_received","url":format!("{}connect/{}",crate::get_uri_prefix(),alias.as_str().context("peer unavailable")?)});
                ensure!(
                    crate::flutter::push_global_event(
                        crate::flutter::APP_TYPE_MAIN,
                        event.to_string()
                    ) == Some(true),
                    "main window unavailable"
                );
            }
            Command::SetSignaling { .. } => {
                let result = service::rpc(Wire::Command(command)).await?;
                self.clipboard.take();
                return Ok(result);
            }
            Command::LeaveNetwork => {
                self.clipboard.take();
                return service::rpc(Wire::Command(command)).await;
            }
            _ => return service::rpc(Wire::Command(command)).await,
        }
        Ok(Value::Null)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_an_attached_gui_does_not_contact_or_stop_the_service() {
        let dir = std::env::temp_dir().join(format!("directdesk-attached-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut attached = Attached::new(dir.clone());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let result = runtime.block_on(attached.execute(Command::Shutdown));
        assert!(result.is_ok());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
