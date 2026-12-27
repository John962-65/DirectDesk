use crate::{
    backend::{list, text, Backend},
    devices::metrics,
    theme,
};
use eframe::egui::{self, Ui};
use serde_json::{json, Value};

#[derive(Default)]
pub struct Diagnostics {
    pub report: Option<Value>,
}

fn number(data: &Value, key: &str) -> String {
    data[key]
        .as_f64()
        .map(|value| {
            format!("{value:.2}")
                .trim_end_matches('0')
                .trim_end_matches('.')
                .to_owned()
        })
        .unwrap_or_else(|| "—".into())
}

fn timing(data: &Value) -> String {
    if data.is_null() {
        return "无响应".into();
    }
    format!(
        "应答 {}/{}  ·  平均 {} ms  ·  抖动 {} ms",
        data["received"],
        data["sent"],
        number(data, "avg_ms"),
        number(data, "jitter_ms")
    )
}

impl Diagnostics {
    pub fn show(&mut self, ui: &mut Ui, backend: &mut Backend) {
        let busy = backend.busy("diagnose");
        ui.horizontal_wrapped(|ui| {
            if busy {
                ui.spinner();
                ui.label("正在检测网关、代理、节点和隧道…");
            } else if theme::primary(ui, "开始体检").clicked() {
                backend.network("diagnose", json!({}));
            }
            if self.report.is_some() && !busy {
                for (name, ext) in [("Markdown", "md"), ("JSON", "json")] {
                    if ui
                        .add_enabled(
                            !backend.busy("export_diagnostics"),
                            egui::Button::new(format!("导出脱敏报告 · {name}")),
                        )
                        .clicked()
                    {
                        if let Some(mut path) = rfd::FileDialog::new()
                            .add_filter(name, &[ext])
                            .set_file_name(format!("DirectDesk-report.{ext}"))
                            .save_file()
                        {
                            if path.extension().is_none() {
                                path.set_extension(ext);
                            }
                            backend.network("export_diagnostics", json!({"path":path}));
                        }
                    }
                }
            }
        });
        let Some(report) = &self.report else {
            theme::note(ui, "体检结果仅在本机查看，导出时会隐去设备和网络标识。");
            return;
        };
        let local = &report["local"];
        theme::card(ui, |ui| {
            theme::label(ui, "第一跳与 Wi-Fi");
            ui.label(if local["gateway_found"] == true {
                timing(&local["gateway_ping"])
            } else {
                "未检测到默认网关".into()
            });
            let wifi = &local["wifi"];
            if !wifi.is_null() {
                ui.label(format!(
                    "频段 {}  ·  RSSI {} dBm  ·  信号 {}%",
                    text(wifi, "band"),
                    number(wifi, "signal_dbm"),
                    number(wifi, "signal_percent")
                ));
                ui.label(format!(
                    "发送 {} Mbps  ·  接收 {} Mbps",
                    number(wifi, "tx_mbps"),
                    number(wifi, "rx_mbps")
                ));
            }
            for (flag, warning) in [
                ("low_band", "当前使用 2.4 GHz Wi-Fi"),
                ("high_jitter", "第一跳抖动超过 50 ms"),
                ("low_tx_rate", "发送协商速率较低"),
            ] {
                if local[flag] == true {
                    ui.colored_label(theme::ERROR, warning);
                }
            }
        });
        theme::card(ui, |ui| {
            theme::label(ui, "代理与路由出口");
            let proxy = &report["proxy"];
            let counts = &proxy["outbounds"];
            ui.label(format!("控制器 {}", text(proxy, "controller")));
            if counts["proxied"].as_u64().unwrap_or_default() > 0 {
                ui.colored_label(
                    theme::ERROR,
                    format!("代理节点命中 · {}", counts["proxied"]),
                );
            }
            if !counts.is_null() {
                ui.label(format!(
                    "TUN DIRECT 直出 · {}   出口未确认 · {}",
                    counts["direct"], counts["unknown"]
                ));
            }
            for route in list(proxy, "routes") {
                ui.label(format!(
                    "中继 {}  ·  {}",
                    route["relay"],
                    list(route, "egress")
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("、")
                ));
            }
        });
        theme::card(ui, |ui| {
            theme::label(ui, "中继连通性");
            if list(report, "relays").is_empty() {
                theme::note(ui, "未配置中继");
            }
            for relay in list(report, "relays") {
                let status = if relay["dns_resolved"] == true {
                    timing(&relay["timing"])
                } else {
                    "地址解析失败".into()
                };
                ui.label(format!(
                    "中继 {}  ·  {}  ·  {status}",
                    relay["relay"],
                    text(relay, "method").to_uppercase()
                ));
            }
        });
        theme::card(ui, |ui| {
            theme::label(ui, "EasyTier 隧道");
            if list(report, "tunnel").is_empty() {
                theme::note(ui, "当前没有可测节点");
            }
            for node in list(report, "tunnel") {
                ui.label(format!("节点 {}  ·  {}", node["node"], metrics(node)));
            }
        });
    }
}
