use super::cross;
use crate::{
    backend::{event_data, list, text, Backend},
    theme,
};
use eframe::egui::{self, Context, Ui};
use engine::flutter_ffi as api;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use uuid::Uuid;

pub(crate) fn dropped(ctx: &Context) -> Vec<PathBuf> {
    ctx.input(|i| {
        i.raw
            .dropped_files
            .iter()
            .filter_map(|item| item.path.clone())
            .collect()
    })
}

#[derive(Default)]
pub(super) struct Files {
    pub windows: bool,
    directory: String,
    entries: Vec<Value>,
    selected: Option<Selection>,
    collision: Option<Value>,
    next_job: i32,
    transfers: BTreeMap<i32, String>,
    offered: bool,
    poll: Option<Instant>,
}

struct Selection {
    files: Vec<PathBuf>,
    directory: String,
    round: Value,
    sharing: Option<Uuid>,
    until: Instant,
}

fn valid_name(name: &str, windows: bool) -> bool {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains(['/', '\\'])
        || name.chars().any(char::is_control)
    {
        return false;
    }
    if !windows {
        return true;
    }
    if name.ends_with(['.', ' ']) || name.contains([':', '*', '?', '"', '<', '>', '|']) {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    !matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) && !(stem.len() == 4
        && (stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem.as_bytes()[3].is_ascii_digit())
}

fn join(path: &str, name: &str, windows: bool) -> String {
    let separator = if windows { '\\' } else { '/' };
    format!("{}{}{}", path.trim_end_matches(separator), separator, name)
}

fn as_paths(value: &Value) -> Vec<PathBuf> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(PathBuf::from)
        .collect()
}

impl Files {
    pub fn event(&mut self, id: Uuid, event: &Value) {
        let job = text(event, "id").parse::<i32>().unwrap_or_default();
        match text(event, "name") {
            "file_dir" => {
                let data = event_data(event, "value");
                if data["id"].as_i64().unwrap_or(0) > 0 {
                    return;
                }
                self.directory = text(&data, "path").into();
                self.entries = list(&data, "entries").to_vec();
                self.selected = None;
            }
            "override_file_confirm" => self.collision = Some(event.clone()),
            "job_progress" => {
                let done = text(event, "finished_size");
                self.transfers.insert(job, format!("已传输 {done} 字节"));
            }
            "job_done" => {
                self.transfers.insert(job, "完成".into());
                api::session_read_remote_dir(id, self.directory.clone(), false);
            }
            "job_error" => {
                self.transfers.insert(job, "传输失败".into());
            }
            _ => {}
        }
    }

    fn select(
        &mut self,
        id: Uuid,
        files: Vec<PathBuf>,
        sharing: Option<Uuid>,
        backend: &mut Backend,
    ) {
        if files.is_empty() {
            return;
        }
        if self.directory.is_empty()
            || files.len() > 128
            || files.iter().any(|p| {
                !p.is_absolute()
                    || !p.symlink_metadata().is_ok_and(|m| m.is_file())
                    || !p
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|name| valid_name(name, self.windows))
            })
        {
            backend.error = Some("请选择目标文件夹和最多 128 个普通文件");
            return;
        }
        let Ok(status) = cross(id, json!({"action":"check_files","sharing":sharing})) else {
            backend.error = Some("文件传输会话已失效");
            return;
        };
        self.selected = Some(Selection {
            files,
            directory: self.directory.clone(),
            round: status["round"].clone(),
            sharing,
            until: Instant::now() + Duration::from_secs(90),
        });
    }

    fn send(&mut self, id: Uuid, backend: &mut Backend) {
        let Some(selection) = self.selected.take() else {
            return;
        };
        let status = cross(
            id,
            json!({"action":"check_files","sharing":selection.sharing}),
        );
        if selection.until <= Instant::now()
            || self.directory != selection.directory
            || !status.is_ok_and(|s| s["round"] == selection.round)
        {
            backend.error = Some("会话或目标目录发生变化，请重新选择文件");
            return;
        }
        for path in selection.files {
            let Some(name) = path.file_name().and_then(|f| f.to_str()) else {
                continue;
            };
            if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
                backend.error = Some("部分文件已变更，请重新选择");
                continue;
            }
            self.next_job += 1;
            self.transfers.insert(self.next_job, "正在发送".into());
            api::session_send_files(
                id,
                self.next_job,
                path.to_string_lossy().into_owned(),
                join(&self.directory, name, self.windows),
                0,
                false,
                false,
                false,
            );
        }
    }

    fn download(&mut self, id: Uuid, name: &str, backend: &mut Backend) {
        if !valid_name(name, cfg!(windows)) {
            backend.error = Some("对端文件名无效");
            return;
        }
        let Some(folder) = rfd::FileDialog::new().pick_folder() else {
            return;
        };
        let target = folder.join(name);
        if target.symlink_metadata().is_ok_and(|m| !m.is_file())
            || !Path::new(&target).starts_with(folder)
        {
            backend.error = Some("请选择其他保存位置");
            return;
        }
        self.next_job += 1;
        self.transfers.insert(self.next_job, "正在下载".into());
        api::session_send_files(
            id,
            self.next_job,
            join(&self.directory, name, self.windows),
            target.to_string_lossy().into_owned(),
            0,
            false,
            true,
            false,
        );
    }

    pub fn show(&mut self, ui: &mut Ui, id: Uuid, peer: &str, backend: &mut Backend) {
        if self.poll.is_none_or(|due| Instant::now() >= due) {
            self.poll = Some(Instant::now() + Duration::from_secs(1));
            self.offered = cross(id, json!({"action":"check_files"}))
                .is_ok_and(|v| v["count"].as_u64().unwrap_or_default() > 0);
        }
        ui.ctx().request_repaint_after(Duration::from_secs(1));
        let mut paths = dropped(ui.ctx());
        let mut sharing = None;
        let mut download = None;
        ui.horizontal_wrapped(|ui| {
            if ui.button("主目录").clicked() {
                api::session_read_remote_dir(id, String::new(), false);
            }
            if ui.button("上级目录").clicked() {
                let path = self.directory.trim_end_matches(['/', '\\']);
                if let Some((parent, _)) = path.rsplit_once(['/', '\\']) {
                    let separator = if self.windows { "\\" } else { "/" };
                    api::session_read_remote_dir(id, format!("{parent}{separator}"), false);
                }
            }
            ui.label(&self.directory);
            if ui.button("选择文件").clicked() {
                paths = rfd::FileDialog::new().pick_files().unwrap_or_default();
            }
            if ui.button("粘贴文件").clicked() {
                match cross(id, json!({"action":"copied_files"})) {
                    Ok(value) => paths = as_paths(&value),
                    Err(_) => backend.error = Some("剪贴板没有可用文件"),
                }
            }
            if self.offered && theme::primary(ui, "发送拖入的文件").clicked() {
                // The engine consumes the pending offer exactly once.
                self.offered = false;
                if let Ok(data) = cross(id, json!({"action":"dropped_files"})) {
                    if let Ok(source) = Uuid::parse_str(text(&data, "sharing")) {
                        paths = as_paths(&data["paths"]);
                        sharing = Some(source);
                    }
                }
            }
        });
        self.select(id, paths, sharing, backend);
        if self
            .selected
            .as_ref()
            .is_some_and(|s| Instant::now() >= s.until)
        {
            self.selected = None;
        }
        if let Some(selection) = &self.selected {
            theme::label(ui, &format!("发送至 {peer} · {}", selection.directory));
            egui::ScrollArea::vertical()
                .id_salt("selected")
                .max_height(120.)
                .show(ui, |ui| {
                    for path in &selection.files {
                        ui.label(
                            path.file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .as_ref(),
                        );
                    }
                });
            ui.horizontal(|ui| {
                if theme::primary(ui, "确认发送").clicked() {
                    self.send(id, backend);
                }
                if ui.button("取消").clicked() {
                    self.selected = None;
                }
            });
        }
        if let Some(collision) = &self.collision {
            let collision = collision.clone();
            ui.label("目标已有同名文件，是否覆盖？");
            ui.label(text(&collision, "read_path"));
            for (label, replace) in [("跳过", false), ("覆盖", true)] {
                if ui.button(label).clicked() {
                    api::session_set_confirm_override_file(
                        id,
                        text(&collision, "id").parse().unwrap_or_default(),
                        text(&collision, "file_num").parse().unwrap_or_default(),
                        replace,
                        false,
                        text(&collision, "is_upload") == "true",
                    );
                    self.collision = None;
                }
            }
        }
        for (job, status) in self.transfers.iter().rev().take(3) {
            ui.horizontal(|ui| {
                ui.label(format!("任务 {job} · {status}"));
                if !matches!(status.as_str(), "完成" | "传输失败")
                    && ui.small_button("取消").clicked()
                {
                    api::session_cancel_job(id, *job);
                }
            });
        }
        ui.separator();
        egui::ScrollArea::vertical()
            .id_salt("files")
            .show(ui, |ui| {
                for entry in &self.entries {
                    let name = text(entry, "name");
                    let kind = entry["entry_type"].as_i64();
                    ui.horizontal(|ui| {
                        if matches!(kind, Some(0 | 2 | 3)) {
                            if ui.button(format!("[文件夹]  {name}")).clicked() {
                                let path = if kind == Some(3) {
                                    name.into()
                                } else {
                                    join(&self.directory, name, self.windows)
                                };
                                api::session_read_remote_dir(id, path, false);
                            }
                        } else if kind == Some(4) {
                            if ui.button("下载").clicked() {
                                download = Some(name.to_owned());
                            }
                            ui.label(name);
                            theme::note(ui, format!("{} 字节", entry["size"]));
                        }
                    });
                }
            });
        if let Some(name) = download {
            self.download(id, &name, backend);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn received_file_must_be_an_individual_safe_basename() {
        for name in [
            "..",
            "../outside",
            "a\\b",
            "x/y",
            "CON.log",
            "LPT1",
            "test:stream",
            "foo.",
            "",
        ] {
            assert!(!valid_name(name, true), "{name}");
        }
        assert!(valid_name("测试文件.txt", true));
        assert_eq!(join("/", "document", false), "/document");
        assert_eq!(join("D:\\", "文档", true), "D:\\文档");
    }
}
