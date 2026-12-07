//! Record the last N seconds from a phone:
//!
//! ```text
//! cargo run -p phoneloop-stream --example record -- <serial> <seconds> <out.mp4>
//! ```
//!
//! Starts a session, waits `seconds` (+1 s), saves the last `seconds` and prints the result.
//! Env: PHONELOOP_ADB, PHONELOOP_SERVER_JAR, RUST_LOG-free (prints to stdout).

#[path = "common/mod.rs"]
mod common;

use std::time::{Duration, Instant};

use phoneloop_stream::{Stream, StreamConfig};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() != 3 {
        eprintln!("usage: record <serial> <seconds> <out.mp4>");
        std::process::exit(2);
    }
    let serial = &args[0];
    let secs: u32 = args[1].parse()?;
    let out = std::path::PathBuf::from(&args[2]);

    let cfg = StreamConfig::new(common::adb_path(), common::server_jar(), serial.as_str());
    let t0 = Instant::now();
    let stream = Stream::start(cfg).await?;
    let info = stream.info();
    println!(
        "started in {} ms: {} {}x{} {}",
        t0.elapsed().as_millis(),
        info.device_name,
        info.width,
        info.height,
        info.codec_string
    );

    let mut rx = stream.subscribe();
    let wait = Duration::from_secs(secs as u64 + 1);
    let deadline = tokio::time::Instant::now() + wait;
    let (mut packets, mut keyframes, mut bytes) = (0u64, 0u64, 0u64);
    let mut key_pts: Vec<u64> = Vec::new();
    loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Err(_) => break,
            Ok(Ok(p)) => {
                if p.config {
                    continue;
                }
                packets += 1;
                bytes += p.data.len() as u64;
                if p.keyframe {
                    keyframes += 1;
                    key_pts.push(p.pts_us);
                }
            }
            Ok(Err(e)) => {
                eprintln!("receiver: {e}");
                if !stream.is_alive() {
                    break;
                }
            }
        }
    }
    let gaps: Vec<String> = key_pts
        .windows(2)
        .map(|w| format!("{:.2}", (w[1] - w[0]) as f64 / 1e6))
        .collect();
    println!(
        "live: {packets} packets, {keyframes} keyframes, {:.1} KB/s; keyframe gaps (s): [{}]",
        bytes as f64 / 1024.0 / wait.as_secs_f64(),
        gaps.join(", ")
    );

    let clip = stream.save_last(secs, &out).await?;
    println!(
        "saved {}: {}x{}, {:.2} s, {} frames, {} bytes",
        clip.path.display(),
        clip.width,
        clip.height,
        clip.duration_ms as f64 / 1000.0,
        clip.frames,
        clip.bytes
    );
    let st = stream.stats();
    println!(
        "buffer: {} bytes, {} GOPs, span {:.2} s; received {} bytes in {:.1} s",
        st.buffer.bytes,
        st.buffer.gops,
        st.buffer.span_us as f64 / 1e6,
        st.bytes_received,
        st.uptime_ms as f64 / 1000.0
    );
    stream.stop().await;
    Ok(())
}
