//! Dev toggles: one-click phone settings that matter when testing an app.

use anyhow::{bail, Result};

use crate::adb::Adb;
use crate::model::Toggles;

const AWAKE_MS: u64 = 30 * 60 * 1000;

pub const ALL: &[(&str, &str)] = &[
    ("dark", "Dark mode"),
    ("font", "Big font"),
    ("taps", "Show taps"),
    ("awake", "Keep screen on"),
    ("no_anim", "Animations off"),
    ("bounds", "Layout bounds"),
];

pub fn label(name: &str) -> &str {
    ALL.iter().find(|(n, _)| *n == name).map(|(_, l)| *l).unwrap_or(name)
}

pub async fn read(adb: &Adb, serial: &str) -> Toggles {
    let script = "echo night=$(cmd uimode night); echo font=$(settings get system font_scale); \
        echo taps=$(settings get system show_touches); echo off=$(settings get system screen_off_timeout); \
        echo anim=$(settings get global animator_duration_scale); echo bounds=$(getprop debug.layout)";
    let out = adb.shell(serial, script).await.unwrap_or_default();
    let get = |k: &str| out.lines().find_map(|l| l.strip_prefix(&format!("{k}="))).unwrap_or("").trim().to_string();
    let reverse = adb
        .run_s(serial, &["reverse", "--list"], 5)
        .await
        .map(|o| o.1)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_whitespace().find(|p| p.starts_with("tcp:")).and_then(|p| p[4..].parse::<u16>().ok()))
        .collect();
    Toggles {
        dark: get("night").to_lowercase().contains("yes"),
        font: get("font").parse::<f32>().map(|f| f > 1.05).unwrap_or(false),
        taps: get("taps") == "1",
        awake: get("off").parse::<u64>().map(|v| v >= AWAKE_MS).unwrap_or(false),
        no_anim: get("anim").parse::<f32>().map(|f| f == 0.0).unwrap_or(false),
        bounds: get("bounds") == "true",
        reverse,
    }
}

/// Applies one toggle. `saved_timeout` keeps the phone's own screen timeout to restore it later.
pub async fn set(adb: &Adb, serial: &str, name: &str, on: bool, saved_timeout: &mut Option<String>) -> Result<String> {
    let cmd: String = match name {
        "dark" => format!("cmd uimode night {}", if on { "yes" } else { "no" }),
        "font" => format!("settings put system font_scale {}", if on { "1.3" } else { "1.0" }),
        "taps" => format!("settings put system show_touches {}", on as u8),
        "awake" => {
            if on {
                let cur = adb.shell(serial, "settings get system screen_off_timeout").await.unwrap_or_default();
                if cur.trim().parse::<u64>().map(|v| v < AWAKE_MS).unwrap_or(true) {
                    *saved_timeout = Some(cur.trim().to_string());
                }
                format!("settings put system screen_off_timeout {AWAKE_MS}")
            } else {
                let back = saved_timeout.take().filter(|s| s.parse::<u64>().is_ok()).unwrap_or_else(|| "60000".into());
                format!("settings put system screen_off_timeout {back}")
            }
        }
        "no_anim" => {
            let v = if on { "0" } else { "1" };
            format!("settings put global window_animation_scale {v}; settings put global transition_animation_scale {v}; settings put global animator_duration_scale {v}")
        }
        "bounds" => format!("setprop debug.layout {on}; service call activity 1599295570 > /dev/null 2>&1"),
        other => bail!("unknown toggle {other}"),
    };
    adb.shell(serial, &cmd).await?;
    Ok(format!("Turned {} {}", label(name).to_lowercase(), if on { "on" } else { "off" }))
}

/// `adb reverse` so the phone's localhost:<port> reaches the computer's localhost:<port>.
pub async fn reverse(adb: &Adb, serial: &str, port: u16, on: bool) -> Result<String> {
    let spec = format!("tcp:{port}");
    let (ok, out) = if on {
        adb.run_s(serial, &["reverse", &spec, &spec], 5).await?
    } else {
        adb.run_s(serial, &["reverse", "--remove", &spec], 5).await?
    };
    if !ok {
        bail!(out.trim().to_string());
    }
    Ok(if on { format!("Phone localhost:{port} now reaches this computer") } else { format!("Stopped forwarding localhost:{port}") })
}
