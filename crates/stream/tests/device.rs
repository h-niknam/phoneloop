//! Integration tests against a real phone or emulator. Ignored by default:
//!
//! ```text
//! cargo test -p phoneloop-stream -- --ignored --nocapture
//! ```
//!
//! The tests share one device, so they take a lock and run one at a time.
//!
//! Env: `PHONELOOP_SERIAL` (default `emulator-5554`), `PHONELOOP_ADB`, `PHONELOOP_SERVER_JAR`,
//! `PHONELOOP_TEST_DIR` (output files), `FFPROBE`. ffprobe is used here only to validate the
//! output files.
//!
//! Screen motion comes from opening/closing the notification shade (`cmd statusbar`), which
//! leaves apps alone.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use phoneloop_stream::{
    extract_frames, write_gif, ControlEvent, KeyAction, Stream, StreamConfig, TouchAction,
};

/// One device test at a time (the rotation test turns the screen).
static DEVICE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn serial() -> String {
    std::env::var("PHONELOOP_SERIAL").unwrap_or_else(|_| "emulator-5554".into())
}

fn adb() -> PathBuf {
    if let Some(p) = std::env::var_os("PHONELOOP_ADB") {
        return p.into();
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    if let Some(home) = home {
        let exe = if cfg!(windows) { "adb.exe" } else { "adb" };
        for sdk in ["Library/Android/sdk", "AppData/Local/Android/Sdk", "Android/Sdk"] {
            let p = PathBuf::from(&home).join(sdk).join("platform-tools").join(exe);
            if p.is_file() {
                return p;
            }
        }
    }
    "adb".into()
}

fn jar() -> PathBuf {
    std::env::var_os("PHONELOOP_SERVER_JAR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../desktop/src-tauri/resources/scrcpy-server-5.0.1.jar")
        })
}

fn out_dir(name: &str) -> PathBuf {
    let base = std::env::var_os("PHONELOOP_TEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("phoneloop-stream-tests"));
    let d = base.join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn adb_shell(args: &[&str]) -> String {
    let out = Command::new(adb())
        .arg("-s")
        .arg(serial())
        .arg("shell")
        .args(args)
        .output()
        .expect("adb");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn ffprobe(path: &Path) -> serde_json::Value {
    let ffprobe = std::env::var("FFPROBE").unwrap_or_else(|_| "ffprobe".into());
    let out = Command::new(ffprobe)
        .args(["-v", "error", "-count_frames", "-show_streams", "-show_format", "-of", "json"])
        .arg(path)
        .output()
        .expect("ffprobe must be installed for the device tests");
    assert!(
        out.status.success(),
        "ffprobe failed on {}: {}",
        path.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// Toggle the notification shade until `secs` have passed (screen motion without touching apps).
fn spawn_motion(secs: u64) -> tokio::task::JoinHandle<()> {
    tokio::task::spawn_blocking(move || {
        let end = Instant::now() + Duration::from_secs(secs);
        let mut open = false;
        while Instant::now() < end {
            let cmd = if open { "collapse" } else { "expand-notifications" };
            adb_shell(&["cmd", "statusbar", cmd]);
            open = !open;
            std::thread::sleep(Duration::from_millis(600));
        }
        adb_shell(&["cmd", "statusbar", "collapse"]);
    })
}

fn config() -> StreamConfig {
    StreamConfig::new(adb(), jar(), serial())
}

fn leftovers(scid_hint: &str) -> (String, String) {
    let forwards = Command::new(adb())
        .args(["-s", &serial(), "forward", "--list"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let procs = adb_shell(&["ps", "-A", "-o", "PID,ARGS"]);
    let procs = procs
        .lines()
        .filter(|l| l.contains("com.genymobile.scrcpy") && l.contains(scid_hint))
        .collect::<Vec<_>>()
        .join("\n");
    let forwards = forwards
        .lines()
        .filter(|l| l.contains(&format!("scrcpy_{}", scid_hint.trim_start_matches("scid="))))
        .collect::<Vec<_>>()
        .join("\n");
    (forwards, procs)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a device or emulator (PHONELOOP_SERIAL, default emulator-5554)"]
async fn stream_save_control_frames_gif() {
    let _device = DEVICE.lock().await;
    let dir = out_dir("device_main");
    let t0 = Instant::now();
    let stream = Stream::start(config()).await.expect("start");
    let start_ms = t0.elapsed().as_millis();
    let info = stream.info();
    println!("started in {start_ms} ms: {info:?}");
    assert!(info.codec_string.starts_with("avc1."), "{}", info.codec_string);
    assert!(info.width > 0 && info.height > 0);
    assert!(info.width.max(info.height) <= 720);
    assert!(!info.device_name.is_empty());
    assert!(stream.is_alive());

    // Stream >= 6 s with motion, counting packets as a viewer would.
    let mut rx = stream.subscribe();
    let motion = spawn_motion(7);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(7);
    let (mut frames, mut keys, mut bytes) = (0u32, 0u32, 0u64);
    let mut key_pts = Vec::new();
    let mut last_pts = 0u64;
    while let Ok(r) = tokio::time::timeout_at(deadline, rx.recv()).await {
        let p = r.expect("receiver lagged");
        if p.config {
            continue;
        }
        assert!(p.pts_us > last_pts, "PTS must increase");
        last_pts = p.pts_us;
        frames += 1;
        bytes += p.data.len() as u64;
        if p.keyframe {
            keys += 1;
            key_pts.push(p.pts_us);
            // Keyframes are self-contained for WebCodecs: SPS + PPS + IDR.
            assert!(phoneloop_stream::h264::contains_sps(&p.data));
        }
    }
    motion.await.unwrap();
    let gaps: Vec<f64> = key_pts.windows(2).map(|w| (w[1] - w[0]) as f64 / 1e6).collect();
    println!("7 s live: {frames} frames, {keys} keyframes, {bytes} bytes, keyframe gaps {gaps:?}");
    assert!(frames > 20, "too few frames: {frames}");

    // New viewer snapshot: config, then a keyframe.
    let snap = stream.snapshot_for_new_viewer();
    assert!(snap.len() >= 2);
    assert!(snap[0].config);
    assert!(snap[1].keyframe);

    // save_last(5): valid H.264 MP4 of ~5 s with the right size.
    let clip_path = dir.join("last5.mp4");
    let clip = stream.save_last(5, &clip_path).await.expect("save_last");
    println!("clip: {clip:?}");
    let v = ffprobe(&clip_path);
    let s = &v["streams"][0];
    assert_eq!(s["codec_name"], "h264");
    assert_eq!(s["width"], info.width);
    assert_eq!(s["height"], info.height);
    let dur: f64 = v["format"]["duration"].as_str().unwrap().parse().unwrap();
    println!(
        "ffprobe: duration {dur:.3} s, frames {} (read {}), {}",
        s["nb_frames"], s["nb_read_frames"], s["profile"]
    );
    assert!((dur - 5.0).abs() <= 1.5, "duration {dur}");
    assert_eq!(s["nb_frames"], s["nb_read_frames"], "every frame decodes");
    assert!((clip.end_host_ms - clip.start_host_ms - (dur * 1000.0) as i64).abs() < 50);

    // Control: a tap on the status bar (harmless), clipboard, and text.
    let (w, h) = (info.width, info.height);
    for action in [TouchAction::Down, TouchAction::Up] {
        stream
            .control(ControlEvent::Touch { action, x: w / 2, y: h / 100, frame_w: w, frame_h: h })
            .await
            .expect("tap");
    }
    // Same tap given in a 2x larger view: scaled to the video size.
    for action in [TouchAction::Down, TouchAction::Up] {
        stream
            .control(ControlEvent::Touch { action, x: w, y: h / 50, frame_w: w * 2, frame_h: h * 2 })
            .await
            .expect("scaled tap");
    }
    // Wrong orientation is refused.
    assert!(stream
        .control(ControlEvent::Touch { action: TouchAction::Down, x: 1, y: 1, frame_w: h, frame_h: w })
        .await
        .is_err());
    stream
        .control(ControlEvent::SetClipboard { text: "phoneloop test".into(), paste: false })
        .await
        .expect("clipboard (acknowledged by the device)");
    stream.control(ControlEvent::Text("ok".into())).await.expect("text");
    stream
        .control(ControlEvent::Key { keycode: 0, action: KeyAction::Up, repeat: 0, meta: 0 })
        .await
        .expect("key");
    stream
        .control(ControlEvent::Scroll { x: w / 2, y: h / 100, frame_w: w, frame_h: h, h: 0.0, v: 0.0 })
        .await
        .expect("scroll");

    // Frames for AI and a GIF.
    let t = Instant::now();
    let times: Vec<u64> = (0..10).map(|i| i * 500).collect();
    let images = extract_frames(&clip_path, &times, 360).expect("extract_frames");
    println!("extract_frames: {} frames in {} ms", images.len(), t.elapsed().as_millis());
    assert_eq!(images.len(), times.len());
    for img in &images {
        assert!(img.width() > 0 && img.height() > 0);
        assert!(img.width().max(img.height()) <= 360);
        let px = img.as_raw();
        let (min, max) = px.iter().fold((255u8, 0u8), |(a, b), &v| (a.min(v), b.max(v)));
        assert!(max > min, "blank frame");
    }
    images[0].save_with_format(dir.join("frame0.png"), image::ImageFormat::Png).ok();
    let gif_path = dir.join("last5.gif");
    let t = Instant::now();
    write_gif(&images, 500, &gif_path).expect("write_gif");
    println!("write_gif: {} ms", t.elapsed().as_millis());
    let g = ffprobe(&gif_path);
    assert_eq!(g["streams"][0]["codec_name"], "gif");
    assert_eq!(g["streams"][0]["nb_read_frames"], "10");

    // Clean shutdown: no forward, no server process left (only this session's id: other
    // PhoneLoop sessions may be running on the same device).
    let st = stream.stats();
    println!("stats: {st:?}");
    let scid = format!("scid={}", stream.session_id());
    let (_, procs) = leftovers(&scid);
    assert!(!procs.is_empty(), "the server process should be running before stop");
    let t = Instant::now();
    stream.stop().await;
    println!("stop took {} ms", t.elapsed().as_millis());
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (forwards, procs) = leftovers(&scid);
    assert!(forwards.is_empty(), "leftover forwards: {forwards}");
    assert!(procs.is_empty(), "leftover server processes: {procs}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a device or emulator; takes ~75 s"]
async fn ring_buffer_holds_a_minute() {
    let _device = DEVICE.lock().await;
    let dir = out_dir("device_ring");
    let stream = Stream::start(config()).await.expect("start");
    let info = stream.info();
    let motion = spawn_motion(72);
    let mut rx = stream.subscribe();
    let mut key_pts = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(72);
    let mut lagged = 0u64;
    while let Ok(r) = tokio::time::timeout_at(deadline, rx.recv()).await {
        match r {
            Ok(p) if p.keyframe => key_pts.push(p.pts_us),
            Ok(_) => {}
            Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => lagged += n,
            Err(e) => panic!("{e}"),
        }
    }
    motion.await.unwrap();
    let st = stream.stats();
    let gaps: Vec<f64> = key_pts.windows(2).map(|w| (w[1] - w[0]) as f64 / 1e6).collect();
    let max_gap = gaps.iter().cloned().fold(0.0, f64::max);
    let avg_gap = gaps.iter().sum::<f64>() / gaps.len().max(1) as f64;
    println!(
        "after 72 s: buffer {:.1} MB, {} GOPs, {} packets, span {:.2} s; received {} bytes in {:.1} s \
         ({:.0} KB/min); keyframe gap avg {avg_gap:.2} s max {max_gap:.2} s; lagged {lagged}",
        st.buffer.bytes as f64 / 1e6,
        st.buffer.gops,
        st.buffer.packets,
        st.buffer.span_us as f64 / 1e6,
        st.bytes_received,
        st.uptime_ms as f64 / 1000.0,
        st.bytes_received as f64 / 1024.0 / (st.uptime_ms as f64 / 60_000.0),
    );
    assert!(st.buffer.span_us >= 59_000_000, "span {}", st.buffer.span_us);
    assert!(
        st.buffer.span_us <= 60_000_000 + (max_gap * 1e6) as u64 + 500_000,
        "span {} too long",
        st.buffer.span_us
    );
    let path = dir.join("last60.mp4");
    let clip = stream.save_last(60, &path).await.expect("save_last(60)");
    let v = ffprobe(&path);
    let dur: f64 = v["format"]["duration"].as_str().unwrap().parse().unwrap();
    println!("save_last(60): {clip:?}, ffprobe duration {dur:.2}");
    assert_eq!(v["streams"][0]["codec_name"], "h264");
    assert_eq!(v["streams"][0]["width"], info.width);
    assert!((60.0..=60.0 + max_gap + 0.5).contains(&dur), "duration {dur}");
    stream.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a device or emulator; opens Settings and rotates the screen"]
async fn rotation_changes_size_and_clip_keeps_both() {
    let _device = DEVICE.lock().await;
    let dir = out_dir("device_rotate");

    /// Puts rotation settings back and returns to the home screen, even if the test fails.
    struct Restore {
        auto_rotate: String,
        user_rotation: String,
    }
    impl Drop for Restore {
        fn drop(&mut self) {
            adb_shell(&["settings", "put", "system", "user_rotation", &self.user_rotation]);
            adb_shell(&["settings", "put", "system", "accelerometer_rotation", &self.auto_rotate]);
            adb_shell(&["input", "keyevent", "KEYCODE_HOME"]);
        }
    }
    let restore = Restore {
        auto_rotate: adb_shell(&["settings", "get", "system", "accelerometer_rotation"]).trim().to_string(),
        user_rotation: adb_shell(&["settings", "get", "system", "user_rotation"]).trim().to_string(),
    };

    // An app that follows rotation (the launcher is portrait-only on phones).
    adb_shell(&["am", "start", "-a", "android.settings.SETTINGS"]);
    tokio::time::sleep(Duration::from_secs(2)).await;
    let stream = Stream::start(config()).await.expect("start");
    let before = stream.info();
    adb_shell(&["settings", "put", "system", "accelerometer_rotation", "0"]);
    adb_shell(&["settings", "put", "system", "user_rotation", "1"]);
    let wait_for_size = |want: (u32, u32)| {
        let stream = &stream;
        async move {
            for _ in 0..80 {
                let i = stream.info();
                if (i.width, i.height) == want {
                    return Some(i);
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            None
        }
    };
    let rotated = wait_for_size((before.height, before.width))
        .await
        .expect("video size did not change after rotation");
    println!(
        "before {}x{} {}, after {}x{} {}",
        before.width, before.height, before.codec_string, rotated.width, rotated.height,
        rotated.codec_string
    );
    tokio::time::sleep(Duration::from_millis(1500)).await;

    // A clip across the rotation keeps both parts (two sample entries).
    let path = dir.join("rotate.mp4");
    let clip = stream.save_last(4, &path).await.expect("save");
    let (dur, w, h, n) = phoneloop_stream::probe_mp4(&path).unwrap();
    println!("clip {clip:?}, first entry {w}x{h}, {n} frames, {:.2} s", dur as f64 / 1e6);
    let v = ffprobe(&path);
    assert_eq!(v["streams"][0]["codec_name"], "h264");
    assert_eq!(v["streams"][0]["nb_frames"], v["streams"][0]["nb_read_frames"]);
    let frames = extract_frames(&path, &[0, 60_000], 0).unwrap();
    println!("first frame {:?}, last frame {:?}", frames[0].dimensions(), frames[1].dimensions());
    assert_eq!(frames[0].dimensions(), (before.width, before.height));
    assert_eq!(frames[1].dimensions(), (rotated.width, rotated.height));

    // Rotating back is tracked too.
    drop(restore);
    let back = wait_for_size((before.width, before.height)).await;
    assert!(back.is_some(), "video size did not return after restoring the rotation");
    stream.stop().await;
}
