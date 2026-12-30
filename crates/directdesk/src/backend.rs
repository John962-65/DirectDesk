//! Network and service work never runs on the window's event thread.
use eframe::egui;
use engine::{flutter_ffi as api, native::StreamSink};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    sync::mpsc::{self, Receiver, SyncSender},
    thread,
};
use zeroize::Zeroizing;

pub enum Action {
    Network(Value),
    Lan(Value),
    SetPassword(Zeroizing<String>),
    Options(Vec<(String, String)>),
    AccessSettings,
    ReadDirectory,
    SaveDirectory(Option<engine::native::Directory>),
    Refresh,
}

impl Action {
    fn execute(self) -> anyhow::Result<Value> {
        let request = match self {
            Self::Network(request) => request,
            Self::Lan(request) => json!({"lan_screen":request}),
            Self::SetPassword(password) => {
                anyhow::ensure!(
                    api::main_set_permanent_password_with_result(password.to_string()),
                    "password"
                );
                return Ok(Value::Null);
            }
            Self::Options(options) => {
                for (key, value) in options {
                    api::main_set_option(key, value)?;
                }
                return Ok(Value::Null);
            }
            Self::ReadDirectory => return Ok(json!(engine::native::Directory::editor())),
            Self::SaveDirectory(profile) => {
                engine::native::Directory::save(profile)?;
                return Ok(Value::Null);
            }
            Self::AccessSettings => {
                let mut options = json!({});
                for key in ["approve-mode", "verification-method"]
                    .into_iter()
                    .chain(crate::settings::PERMISSIONS.map(|(key, _)| key))
                {
                    options[key] = json!({
                        "value":api::main_get_option(key.into()),
                        "fixed":api::main_is_option_fixed(key.into()).0,
                    });
                }
                return Ok(options);
            }
            Self::Refresh => {
                let status = serde_json::from_str::<Value>(&api::main_get_connect_status())
                    .unwrap_or_default();
                return Ok(json!({
                    "id": api::main_get_my_id(),
                    "status": status["status_num"],
                }));
            }
        };
        Ok(serde_json::from_str(&api::directlink_request(
            request.to_string(),
        )?)?)
    }
}

pub struct Reply {
    pub key: &'static str,
    pub data: Option<Value>,
}

pub struct Backend {
    jobs: SyncSender<(&'static str, Action)>,
    replies: Receiver<Reply>,
    pending: HashSet<&'static str>,
    pub error: Option<&'static str>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Backend {
    pub fn start(ctx: &egui::Context) -> anyhow::Result<Self> {
        let (jobs, queue) = mpsc::sync_channel::<(&'static str, Action)>(24);
        let (sender, replies) = mpsc::channel();
        let ctx = ctx.clone();
        let worker = thread::Builder::new()
            .name("directdesk-actions".into())
            .spawn(move || {
                let ui = ctx.clone();
                let event_sender = sender.clone();
                let sink = StreamSink::new(move |event: String| {
                    let Ok(status) = serde_json::from_str(&event) else {
                        return true;
                    };
                    let active = event_sender
                        .send(Reply {
                            key: "snapshot",
                            data: Some(status),
                        })
                        .is_ok();
                    ui.request_repaint();
                    active
                });
                // Polling remains available when the service is starting up.
                let _subscription = api::directlink_events(sink);
                api::main_load_recent_peers();
                while let Ok((key, job)) = queue.recv() {
                    let reply = Reply {
                        key,
                        data: job.execute().ok(),
                    };
                    if sender.send(reply).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
            })?;
        Ok(Self {
            jobs,
            replies,
            pending: HashSet::new(),
            error: None,
            worker: Some(worker),
        })
    }

    pub fn busy(&self, key: &'static str) -> bool {
        self.pending.contains(key)
    }

    pub fn submit(&mut self, key: &'static str, action: Action) -> bool {
        if self.busy(key) {
            return false;
        }
        if self.jobs.try_send((key, action)).is_err() {
            self.error = Some("正在处理其他请求，请稍后重试");
            return false;
        }
        self.pending.insert(key);
        true
    }

    pub fn network(&mut self, key: &'static str, mut fields: Value) -> bool {
        fields["op"] = Value::from(key);
        self.submit(key, Action::Network(fields))
    }

    pub fn lan(&mut self, key: &'static str, mut fields: Value) -> bool {
        fields["action"] = Value::from(key.strip_prefix("lan_").unwrap_or(key));
        self.submit(key, Action::Lan(fields))
    }

    pub fn receive(&mut self) -> Option<Reply> {
        let reply = self.replies.try_recv().ok()?;
        self.pending.remove(reply.key);
        Some(reply)
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        let (closed, _) = mpsc::sync_channel(0);
        self.jobs = closed;
        if let Some(thread) = self.worker.take() {
            let _ = thread.join();
        }
    }
}

pub fn text<'a>(json: &'a Value, key: &str) -> &'a str {
    json[key].as_str().unwrap_or_default()
}

pub fn list<'a>(json: &'a Value, key: &str) -> &'a [Value] {
    json[key].as_array().map(Vec::as_slice).unwrap_or_default()
}

pub fn event_data(event: &Value, key: &str) -> Value {
    match &event[key] {
        Value::String(data) => serde_json::from_str(data).unwrap_or_default(),
        value => value.clone(),
    }
}

pub fn device_id(input: &str) -> Option<String> {
    let input = input.trim();
    let digits: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    if (1..=16).contains(&digits.len()) && digits.bytes().all(|c| c.is_ascii_digit()) {
        return Some(digits);
    }
    ((6..=16).contains(&input.len())
        && input.as_bytes()[0].is_ascii_alphabetic()
        && input
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        && !input.to_ascii_lowercase().starts_with("directlink-"))
    .then(|| input.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_id_cannot_select_a_private_alias_or_another_directory() {
        assert_eq!(device_id(" 123 456 "), Some("123456".to_owned()));
        assert_eq!(device_id("desk-12"), Some("desk-12".to_owned()));
        for invalid in [
            "",
            "d",
            "12345678901234567",
            "DIRECTLINK-a",
            "123@host",
            "abc:def",
            "desk\nname",
            "localhost/",
        ] {
            assert!(device_id(invalid).is_none());
        }
    }
}
