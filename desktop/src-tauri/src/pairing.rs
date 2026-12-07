//! First-time Wi-Fi pairing: QR code (Android's "Pair device with QR code") or the 6-digit code.
//!
//! Android's QR pairing is a two-sided handshake: we mint a one-shot service name + password and draw
//! them into `WIFI:T:ADB;S:<name>;P:<password>;;`. The phone scans it and advertises an mDNS service
//! `_adb-tls-pairing._tcp` named <name>. We notice it, run `adb pair ip:port password`, then find the
//! phone's `_adb-tls-connect._tcp` service (a different port) and `adb connect` to it.

use std::net::IpAddr;
use std::time::{Duration, Instant};

use anyhow::Result;
use rand::Rng;

use crate::adb::Adb;

pub const PAIRING_SVC: &str = "_adb-tls-pairing._tcp.local.";
pub const CONNECT_SVC: &str = "_adb-tls-connect._tcp.local.";

pub struct QrTicket {
    pub name: String,
    pub password: String,
    pub svg: String,
}

pub fn new_ticket() -> QrTicket {
    let mut rng = rand::rng();
    let alnum: Vec<char> = "abcdefghijkmnpqrstuvwxyz23456789".chars().collect();
    let pick = |rng: &mut rand::rngs::ThreadRng, n: usize| (0..n).map(|_| alnum[rng.random_range(0..alnum.len())]).collect::<String>();
    let name = format!("phoneloop-{}", pick(&mut rng, 6));
    let password = pick(&mut rng, 10);
    let text = format!("WIFI:T:ADB;S:{name};P:{password};;");
    let code = qrcode::QrCode::new(text.as_bytes()).expect("qr");
    let svg = code
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(220, 220)
        .quiet_zone(true)
        .dark_color(qrcode::render::svg::Color("#111214"))
        .light_color(qrcode::render::svg::Color("#ffffff"))
        .build();
    QrTicket { name, password, svg }
}

/// Browses an mDNS service type for up to `secs` and returns the first (instance name, ip, port)
/// accepted by `want`.
pub async fn browse(service: &str, secs: u64, want: impl Fn(&str, &IpAddr) -> bool + Send + 'static) -> Option<(String, IpAddr, u16)> {
    let service = service.to_string();
    tokio::task::spawn_blocking(move || {
        let daemon = mdns_sd::ServiceDaemon::new().ok()?;
        let rx = daemon.browse(&service).ok()?;
        let deadline = Instant::now() + Duration::from_secs(secs);
        let mut found = None;
        while Instant::now() < deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left.min(Duration::from_millis(500))) {
                Ok(mdns_sd::ServiceEvent::ServiceResolved(info)) => {
                    let instance = info.get_fullname().split("._adb").next().unwrap_or("").to_string();
                    let port = info.get_port();
                    let mut addrs: Vec<IpAddr> = info.get_addresses().iter().copied().collect();
                    addrs.sort_by_key(|a| !a.is_ipv4());
                    if let Some(ip) = addrs.into_iter().find(|a| want(&instance, a)) {
                        found = Some((instance, ip, port));
                        break;
                    }
                }
                Ok(_) => {}
                Err(_) => {}
            }
        }
        let _ = daemon.stop_browse(&service);
        let _ = daemon.shutdown();
        found
    })
    .await
    .ok()
    .flatten()
}

/// Waits for the phone that scanned our QR. Asks Bonjour/mDNS and adb's own mDNS in turns.
pub async fn find_pairing(adb: &Adb, name: &str, secs: u64) -> Option<String> {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(secs) {
        let n = name.to_string();
        if let Some((_, ip, port)) = browse(PAIRING_SVC, 3, move |inst, _| inst == n).await {
            return Some(format!("{}:{}", fmt_ip(&ip), port));
        }
        if let Some((_, _, addr)) = adb.mdns_services().await.into_iter().find(|(n, t, _)| n == name && t.contains("pairing")) {
            return Some(addr);
        }
    }
    None
}

/// Like [browse], but keeps listening for the whole time and returns every match.
pub async fn browse_all(service: &str, secs: u64, want: impl Fn(&str, &IpAddr) -> bool + Send + 'static) -> Vec<(String, IpAddr, u16)> {
    let service = service.to_string();
    tokio::task::spawn_blocking(move || {
        let Ok(daemon) = mdns_sd::ServiceDaemon::new() else { return Vec::new() };
        let Ok(rx) = daemon.browse(&service) else { return Vec::new() };
        let deadline = Instant::now() + Duration::from_secs(secs);
        let mut found = Vec::new();
        while Instant::now() < deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            if let Ok(mdns_sd::ServiceEvent::ServiceResolved(info)) = rx.recv_timeout(left.min(Duration::from_millis(500))) {
                let instance = info.get_fullname().split("._adb").next().unwrap_or("").to_string();
                let port = info.get_port();
                if let Some(ip) = info.get_addresses().iter().copied().find(|a| want(&instance, a)) {
                    found.push((instance, ip, port));
                }
            }
        }
        let _ = daemon.stop_browse(&service);
        let _ = daemon.shutdown();
        found
    })
    .await
    .unwrap_or_default()
}

/// After pairing: every debug port the phone (by its IP) is advertised at. There can be more than one:
/// an old one that is still remembered after wireless debugging restarted, and the live one.
pub async fn connect_candidates(adb: &Adb, ip: &str) -> Vec<String> {
    let want_ip = ip.to_string();
    let mut out: Vec<String> = adb.mdns_services().await.into_iter().filter(|(_, t, a)| t.contains("connect") && a.starts_with(ip)).map(|(_, _, a)| a).collect();
    for (_, a, port) in browse_all(CONNECT_SVC, 2, move |_, a| fmt_ip(a) == want_ip).await {
        let addr = format!("{}:{}", fmt_ip(&a), port);
        if !out.contains(&addr) {
            out.push(addr);
        }
    }
    out
}

pub fn fmt_ip(ip: &IpAddr) -> String {
    match ip {
        IpAddr::V6(v6) if v6.segments()[0] != 0xfe80 => format!("[{v6}]"),
        _ => ip.to_string(),
    }
}

/// pair → find connect port → connect. Returns the connected address.
pub async fn pair_and_connect(adb: &Adb, pair_addr: &str, code: &str, mut stage: impl FnMut(&str, &str)) -> Result<String> {
    stage("pairing", "Pairing with the phone…");
    let before: Vec<String> = adb.devices().await.unwrap_or_default().into_iter().filter(|d| d.state == "device").map(|d| d.serial).collect();
    let (ok, out) = adb.pair(pair_addr, code).await;
    if !ok {
        let last = out.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("Pairing failed").trim().to_string();
        anyhow::bail!(last);
    }
    stage("connecting", "Paired. Connecting…");
    let ip = pair_addr.rsplit_once(':').map(|(h, _)| h.to_string()).unwrap_or_default();
    // adb usually connects by itself right after pairing, under its mDNS name
    // ("adb-<serial>-<id>._adb-tls-connect._tcp"), not ip:port. Connecting again would add the same
    // phone a second time, so give it a moment and look for any phone that wasn't there before.
    let new_phone = |list: Vec<crate::adb::ListedDevice>| {
        list.into_iter().find(|d| d.state == "device" && !before.contains(&d.serial) && (d.serial.starts_with(&ip) || is_mdns_serial(&d.serial))).map(|d| d.serial)
    };
    for _ in 0..6 {
        if let Some(serial) = new_phone(adb.devices().await.unwrap_or_default()) {
            return Ok(serial);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    // Then connect ourselves. An old port can still be advertised (it refuses), so try each one,
    // and keep checking whether adb got there first.
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut tried: Vec<String> = Vec::new();
    let mut last_err = None;
    while Instant::now() < deadline {
        for addr in connect_candidates(adb, &ip).await {
            if let Some(serial) = new_phone(adb.devices().await.unwrap_or_default()) {
                return Ok(serial);
            }
            if tried.contains(&addr) {
                continue;
            }
            tried.push(addr.clone());
            let (ok, out) = adb.connect(&addr).await;
            if ok {
                return Ok(addr);
            }
            last_err = Some(out.trim().to_string());
        }
        if let Some(serial) = new_phone(adb.devices().await.unwrap_or_default()) {
            return Ok(serial);
        }
        tokio::time::sleep(Duration::from_millis(800)).await;
    }
    match last_err {
        Some(e) => anyhow::bail!("Paired, but couldn't connect ({e}). Turn wireless debugging off and on, then try again."),
        None => anyhow::bail!("Paired, but the phone's debug port did not show up. Turn wireless debugging off and on."),
    }
}

/// adb's own name for a phone it found over Wi-Fi: "adb-<serial>-<id>._adb-tls-connect._tcp".
pub fn is_mdns_serial(serial: &str) -> bool {
    serial.starts_with("adb-") && serial.contains("._adb-tls-connect.")
}

/// The phone's hardware serial, when adb's name already carries it (USB or mDNS); None for ip:port.
pub fn hw_serial_from_name(serial: &str) -> Option<String> {
    if is_mdns_serial(serial) {
        let name = serial.split("._adb-tls-connect.").next()?.strip_prefix("adb-")?;
        return name.rsplit_once('-').map(|(hw, _)| hw.to_string());
    }
    if serial.contains(':') { None } else { Some(serial.to_string()) }
}

/// Which connection to keep when one phone shows up more than once: USB, then mDNS, then ip:port.
pub fn connection_rank(serial: &str) -> u8 {
    if is_mdns_serial(serial) {
        1
    } else if serial.contains(':') {
        2
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(hw_serial_from_name("adb-R5CX12AB34Z-Q7tLm2._adb-tls-connect._tcp").as_deref(), Some("R5CX12AB34Z"));
        assert_eq!(hw_serial_from_name("R5CX12AB34Z").as_deref(), Some("R5CX12AB34Z"));
        assert_eq!(hw_serial_from_name("192.168.1.20:34247"), None);
        assert!(connection_rank("R5CX12AB34Z") < connection_rank("adb-R5CX12AB34Z-Q7tLm2._adb-tls-connect._tcp"));
        assert!(connection_rank("adb-R5CX12AB34Z-Q7tLm2._adb-tls-connect._tcp") < connection_rank("192.168.1.20:34247"));
    }
}
