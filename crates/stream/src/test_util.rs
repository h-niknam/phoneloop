//! Helpers for unit tests: synthetic H.264 video (OpenH264 encoder) and ffprobe validation.

use std::path::{Path, PathBuf};

use bytes::Bytes;
use openh264::encoder::{Encoder, EncoderConfig, FrameType, IntraFramePeriod};
use openh264::formats::{RgbSliceU8, YUVBuffer};
use openh264::OpenH264API;

use crate::h264;
use crate::Packet;

/// Encode `frames` frames of a moving test pattern (30 fps, keyframe every `gop` frames).
///
/// Returns packets shaped like the engine's output: a config packet (SPS/PPS) first, then one
/// packet per frame; keyframes contain SPS/PPS in-band. Frame `i` has red = (x + 4i + 50 seed) % 256.
pub fn encode_test_video(
    w: usize,
    h: usize,
    frames: usize,
    gop: u32,
    seed: usize,
    start_pts_us: u64,
) -> Vec<Packet> {
    let cfg = EncoderConfig::new()
        .intra_frame_period(IntraFramePeriod::from_num_frames(gop))
        .skip_frames(false)
        .scene_change_detect(false);
    let mut enc = Encoder::with_api_config(OpenH264API::from_source(), cfg).unwrap();
    let mut out = Vec::new();
    let mut rgb = vec![0u8; w * h * 3];
    for i in 0..frames {
        for y in 0..h {
            for x in 0..w {
                let o = (y * w + x) * 3;
                rgb[o] = ((x + 4 * i + 50 * seed) % 256) as u8;
                rgb[o + 1] = ((y + 2 * i) % 256) as u8;
                rgb[o + 2] = 128;
            }
        }
        if (i as u32).is_multiple_of(gop) {
            enc.force_intra_frame();
        }
        let yuv = YUVBuffer::from_rgb_source(RgbSliceU8::new(&rgb, (w, h)));
        let bs = enc.encode(&yuv).unwrap();
        let key = matches!(bs.frame_type(), FrameType::IDR | FrameType::I);
        let data = bs.to_vec();
        assert!(!data.is_empty(), "encoder skipped frame {i}");
        let pts_us = start_pts_us + i as u64 * 33_333;
        if i == 0 {
            let (sps, pps) = h264::parameter_sets(&data);
            let mut nals = sps;
            nals.extend(pps);
            out.push(Packet {
                pts_us,
                host_ms: 0,
                keyframe: false,
                config: true,
                data: Bytes::from(h264::to_annexb(&nals)),
            });
        }
        out.push(Packet {
            pts_us,
            host_ms: 1_700_000_000_000 + (pts_us / 1000) as i64,
            keyframe: key,
            config: false,
            data: Bytes::from(data),
        });
    }
    out
}

/// A fresh directory for a test's output files.
pub fn scratch_dir(name: &str) -> PathBuf {
    let base = std::env::var_os("PHONELOOP_TEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("phoneloop-stream-tests"));
    let dir = base.join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// `ffprobe -show_streams -show_format` as JSON, or `None` if ffprobe is not installed.
/// (ffprobe is only used by tests, never by the crate.)
pub fn ffprobe_json(path: &Path) -> Option<serde_json::Value> {
    let out = std::process::Command::new(ffprobe_path())
        .args(["-v", "error", "-show_streams", "-show_format", "-of", "json"])
        .arg(path)
        .output();
    match out {
        Ok(o) if o.status.success() => Some(serde_json::from_slice(&o.stdout).unwrap()),
        Ok(o) => panic!(
            "ffprobe rejected {}: {}",
            path.display(),
            String::from_utf8_lossy(&o.stderr)
        ),
        Err(_) => {
            eprintln!("ffprobe not found: skipping container validation");
            None
        }
    }
}

fn ffprobe_path() -> PathBuf {
    std::env::var_os("FFPROBE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("ffprobe"))
}
