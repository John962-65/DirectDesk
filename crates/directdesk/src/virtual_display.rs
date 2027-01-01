//! Linux session on a private, cookie-protected display. The X server and
//! session bus are scoped to this launch, independent of a physical seat.
use std::{env, os::unix::process::CommandExt, process::Command};

const SESSION: &str = r#"
set -eu
mode=$1
shift
xrandr --newmode "$mode" "$@" -hsync +vsync
xrandr --addmode screen "$mode"
xrandr --output screen --mode "$mode"
if [ "$DD_CHECK_DISPLAY" = 1 ]; then
    xrandr --current
    exit 0
fi
# Start only our session server. Its normal authentication and desktop
# permission checks also apply on the virtual seat.
"$DD_EXECUTABLE" --server &
server=$!
x-session-manager &
desktop=$!
finish() {
    kill "$desktop" "$server" 2>/dev/null || true
    wait "$desktop" 2>/dev/null || true
    wait "$server" 2>/dev/null || true
}
trap finish EXIT
trap 'exit 1' HUP TERM INT
wait -n "$desktop" "$server"
"#;

// CVT timings. The modeline advertises the requested refresh to XRandR;
// the viewer and encoder still negotiate their frame budget independently.
fn timings(mode: &str) -> Option<&'static str> {
    Some(match mode {
        "1280x720@60" => "74.50 1280 1344 1472 1664 720 723 728 748",
        "1920x1080@60" => "173.00 1920 2048 2248 2576 1080 1083 1088 1120",
        "1920x1080@120" => "369.50 1920 2080 2288 2656 1080 1083 1088 1160",
        "2560x1440@60" => "312.25 2560 2752 3024 3488 1440 1443 1448 1493",
        "2560x1440@120" => "661.25 2560 2784 3064 3568 1440 1443 1448 1545",
        "3840x2160@60" => "712.75 3840 4160 4576 5312 2160 2163 2168 2237",
        _ => return None,
    })
}

pub fn launch(args: &[String]) -> anyhow::Result<()> {
    let mode = args.get(1).map(String::as_str).unwrap_or("1920x1080@60");
    let Some(timing) = timings(mode) else {
        anyhow::bail!("可用模式为 1280x720@60、1920x1080@60/120、2560x1440@60/120、3840x2160@60");
    };
    let check = args
        .first()
        .is_some_and(|arg| arg == "--check-virtual-display");
    anyhow::ensure!(args.len() <= 2, "仅接受一个虚拟屏模式");
    if !check {
        anyhow::ensure!(
            engine::native::virtual_seat_available(),
            "此账号已运行 DirectDesk 服务，虚拟桌面需要独立的空闲账号。"
        );
    }
    let resolution = mode.split_once('@').unwrap().0;
    let error = Command::new("xvfb-run")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("SESSION_MANAGER")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env("XDG_SESSION_TYPE", "x11")
        .env("GDK_BACKEND", "x11")
        .env("DIRECTDESK_VIRTUAL_SEAT", "1")
        .env("DD_CHECK_DISPLAY", if check { "1" } else { "0" })
        .env("DD_EXECUTABLE", env::current_exe()?)
        .args(["-a", "-s"])
        .arg(format!("-screen 0 {resolution}x24 -noreset -nolisten tcp"))
        .args([
            "dbus-run-session",
            "--",
            "bash",
            "-c",
            SESSION,
            "directdesk",
            mode,
        ])
        .args(timing.split_ascii_whitespace())
        .exec();
    Err(anyhow::anyhow!(
        "虚拟桌面启动失败，请检查 xvfb、xauth、xrandr 和桌面会话组件。{error}"
    ))
}

#[test]
fn virtual_modes_have_a_bounded_canvas_and_matching_refresh() {
    for mode in [
        "1280x720@60",
        "1920x1080@60",
        "1920x1080@120",
        "2560x1440@60",
        "2560x1440@120",
        "3840x2160@60",
    ] {
        let v: Vec<f64> = timings(mode)
            .unwrap()
            .split_ascii_whitespace()
            .map(|value| value.parse().unwrap())
            .collect();
        let actual = v[0] * 1_000_000. / v[4] / v[8];
        let (size, rate) = mode.split_once('@').unwrap();
        assert_eq!(size, format!("{}x{}", v[1], v[5]));
        assert!((actual - rate.parse::<f64>().unwrap()).abs() < 0.5);
    }
    assert_eq!(timings("1920x1080@120 -ac"), None);
    assert_eq!(timings("8192x8192@999"), None);
}
