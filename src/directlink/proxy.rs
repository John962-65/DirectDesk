//! A per-login helper can reach the user's controller and keyring while the tunnel lives in the service.
use super::service::{rpc, Native, Wire};
use directlink_core::{config::DEFAULT_SUBNET, WakeClock};
use directlink_platform::{network::Network, proxy_guard};
use hbb_common::{config::Config, tokio};
use std::{
    fs::OpenOptions,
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
            if !super::service::present().await {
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
        let Ok(plan) = rpc(Wire::Native(Native::ProxyTargets)).await else {
            due = Instant::now() + Duration::from_secs(3);
            continue;
        };
        if let Ok(targets) = serde_json::from_value::<Vec<_>>(plan) {
            let _ = tokio::task::spawn_blocking(move || proxy_guard::review(&targets)).await;
        }
    }
}
