//! CPU frame extraction (OpenH264, no ffmpeg) and GIF writing.

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use anyhow::{ensure, Context, Result};
use image::RgbImage;
use openh264::decoder::Decoder;
use openh264::formats::YUVSource;

use crate::h264;
use crate::mp4::{self, VideoTrack};

/// Decode frames from an MP4 (H.264) at the given times, in milliseconds from the first
/// presented frame. For each time the frame on screen at that moment is returned (the last
/// frame at or before it; times past the end give the last frame). Results are in the same
/// order as `at_ms`. Frames larger than `max_side` (longest side, 0 = no limit) are scaled
/// down, keeping the aspect ratio.
///
/// Decoding starts at the keyframe before each requested time and continues forward, so
/// sorted, close-together times are cheap. Files with B-frames (not produced by Android
/// screen encoders) may give a frame a few frames off.
pub fn extract_frames(mp4: &Path, at_ms: &[u64], max_side: u32) -> Result<Vec<RgbImage>> {
    if at_ms.is_empty() {
        return Ok(Vec::new());
    }
    let (mut file, track) = mp4::read_video_track(mp4)?;
    ensure!(!track.samples.is_empty(), "the video has no frames");
    let n = track.samples.len();

    // Presentation order for time lookup.
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|&i| track.samples[i].cts);
    let min_cts = track.samples[order[0]].cts;

    // Last sync sample at or before each sample (decode order).
    let mut prev_sync = vec![0usize; n];
    let mut last = 0usize;
    for (i, s) in track.samples.iter().enumerate() {
        if s.sync {
            last = i;
        }
        prev_sync[i] = last;
    }

    let mut targets: Vec<(usize, usize)> = at_ms
        .iter()
        .enumerate()
        .map(|(k, &ms)| {
            let t = min_cts + (ms as i128 * track.timescale as i128 / 1000) as i64;
            let pos = order.partition_point(|&i| track.samples[i].cts <= t);
            (k, order[pos.saturating_sub(1)])
        })
        .collect();
    targets.sort_by_key(|&(_, si)| si);

    let mut results: Vec<Option<RgbImage>> = vec![None; at_ms.len()];
    let mut decoder: Option<Decoder> = None;
    let mut decoded_upto: Option<usize> = None;
    let mut cache: Option<(usize, RgbImage)> = None;
    let mut sample_buf = Vec::new();
    let mut annexb = Vec::new();

    for (k, si) in targets {
        if let Some((ci, img)) = &cache {
            if *ci == si {
                results[k] = Some(img.clone());
                continue;
            }
        }
        let sync = prev_sync[si];
        let start = match decoded_upto {
            Some(d) if d < si && decoder.is_some() => (d + 1).max(sync),
            _ => sync,
        };
        if decoded_upto.map(|d| d + 1) != Some(start) {
            decoder = Some(Decoder::new().context("creating H.264 decoder")?);
        }
        let dec = decoder.as_mut().unwrap();
        let mut image = None;
        for i in start..=si {
            track.read_sample(&mut file, i, &mut sample_buf)?;
            annexb.clear();
            let s = &track.samples[i];
            if s.sync {
                annexb.extend_from_slice(&track.entries[s.entry].config.annexb());
            }
            let length_size = track.entries[s.entry].config.length_size;
            h264::avcc_to_annexb(&sample_buf, length_size, &mut annexb)?;
            let out = dec
                .decode(&annexb)
                .with_context(|| format!("decoding sample {i}"))?;
            if i == si {
                image = out.map(|yuv| yuv_to_rgb(&yuv));
            }
            decoded_upto = Some(i);
        }
        if image.is_none() {
            image = dec
                .flush_remaining()
                .ok()
                .and_then(|v| v.last().map(yuv_to_rgb));
        }
        let image = image.with_context(|| format!("no picture decoded at {} ms", at_ms[k]))?;
        let image = fit(image, max_side);
        cache = Some((si, image.clone()));
        results[k] = Some(image);
    }
    Ok(results.into_iter().map(|r| r.unwrap()).collect())
}

/// Duration and size of an MP4 video track, without decoding.
pub fn probe_mp4(mp4: &Path) -> Result<(u64, u32, u32, usize)> {
    let (_f, track): (File, VideoTrack) = mp4::read_video_track(mp4)?;
    let e = &track.entries[0];
    Ok((track.duration_us(), e.width, e.height, track.samples.len()))
}

fn yuv_to_rgb(yuv: &openh264::decoder::DecodedYUV<'_>) -> RgbImage {
    let (w, h) = yuv.dimensions();
    let mut buf = vec![0u8; w * h * 3];
    yuv.write_rgb8(&mut buf);
    RgbImage::from_raw(w as u32, h as u32, buf).expect("buffer size matches")
}

fn fit(img: RgbImage, max_side: u32) -> RgbImage {
    let (w, h) = img.dimensions();
    let longest = w.max(h);
    if max_side == 0 || longest <= max_side {
        return img;
    }
    let scale = max_side as f64 / longest as f64;
    let nw = ((w as f64 * scale).round() as u32).max(1);
    let nh = ((h as f64 * scale).round() as u32).max(1);
    image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Triangle)
}

/// Write frames as an endlessly looping animated GIF (NeuQuant palette per frame).
///
/// `frame_delay_ms` is rounded to GIF's 10 ms units, with a minimum of 20 ms (browsers slow
/// smaller delays down to 100 ms). Frames of different sizes are drawn at the top-left of a
/// canvas as large as the largest frame. Quantization runs on all CPU cores.
pub fn write_gif(frames: &[RgbImage], frame_delay_ms: u16, path: &Path) -> Result<()> {
    ensure!(!frames.is_empty(), "no frames to write");
    let w = frames.iter().map(|f| f.width()).max().unwrap();
    let h = frames.iter().map(|f| f.height()).max().unwrap();
    ensure!(w <= u16::MAX as u32 && h <= u16::MAX as u32, "frame too large for GIF");
    ensure!(w > 0 && h > 0, "empty frame");
    let delay_cs = ((frame_delay_ms as u32 + 5) / 10).clamp(2, u16::MAX as u32) as u16;

    // Quantize in parallel (the slow part), then write in order.
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(frames.len());
    let chunk = frames.len().div_ceil(threads);
    let mut encoded: Vec<gif::Frame<'static>> = Vec::with_capacity(frames.len());
    std::thread::scope(|scope| {
        let handles: Vec<_> = frames
            .chunks(chunk)
            .map(|part| {
                scope.spawn(move || {
                    part.iter()
                        .map(|f| {
                            let mut fr = gif::Frame::from_rgb_speed(
                                f.width() as u16,
                                f.height() as u16,
                                f.as_raw(),
                                10,
                            );
                            fr.delay = delay_cs;
                            fr
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        for h in handles {
            encoded.extend(h.join().expect("GIF quantization thread panicked"));
        }
    });

    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".part");
    let tmp = std::path::PathBuf::from(tmp);
    let result = (|| -> Result<()> {
        let file = BufWriter::new(File::create(&tmp)?);
        let mut enc = gif::Encoder::new(file, w as u16, h as u16, &[])?;
        enc.set_repeat(gif::Repeat::Infinite)?;
        for fr in &encoded {
            enc.write_frame(fr)?;
        }
        let file = enc.into_inner()?;
        file.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        Ok(())
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.context(format!("writing {}", path.display())));
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mp4::write_mp4;
    use crate::test_util::{encode_test_video, ffprobe_json, scratch_dir};

    #[test]
    fn extracts_frames_at_times() {
        let packets = encode_test_video(320, 240, 90, 30, 0, 7_000_000);
        let dir = scratch_dir("frames");
        let path = dir.join("frames.mp4");
        write_mp4(&packets, None, None, &path).unwrap();
        let frames = extract_frames(&path, &[2500, 0, 1000, 1000, 99_999], 0).unwrap();
        assert_eq!(frames.len(), 5);
        for f in &frames {
            assert_eq!(f.dimensions(), (320, 240));
        }
        // Different times give different pictures (the test pattern moves).
        assert_ne!(frames[0].as_raw(), frames[1].as_raw());
        assert_eq!(frames[2].as_raw(), frames[3].as_raw());
        // Not a blank image.
        let px = frames[0].as_raw();
        let (min, max) = px.iter().fold((255u8, 0u8), |(a, b), &v| (a.min(v), b.max(v)));
        assert!(max - min > 50);

        let small = extract_frames(&path, &[500], 160).unwrap();
        assert_eq!(small[0].dimensions(), (160, 120));
    }

    #[test]
    fn extracted_frame_matches_source_pattern() {
        // Frame i of the test pattern has red = (x + 4i) % 256 (before lossy coding).
        let packets = encode_test_video(320, 240, 60, 30, 0, 0);
        let path = scratch_dir("frames_match").join("m.mp4");
        write_mp4(&packets, None, None, &path).unwrap();
        let f = extract_frames(&path, &[1000], 0).unwrap().remove(0); // frame 30
        let expected: i32 = 100 + 4 * 30; // (x + 4i) % 256 at x = 100, i = 30
        let got = f.get_pixel(100, 120)[0] as i32;
        assert!((got - expected).abs() < 24, "got {got}, expected ~{expected}");
    }

    #[test]
    fn gif_is_readable() {
        let packets = encode_test_video(160, 120, 30, 30, 0, 0);
        let dir = scratch_dir("gif");
        let mp4 = dir.join("g.mp4");
        write_mp4(&packets, None, None, &mp4).unwrap();
        let frames = extract_frames(&mp4, &[0, 200, 400, 600, 800], 0).unwrap();
        let gif_path = dir.join("g.gif");
        write_gif(&frames, 200, &gif_path).unwrap();
        // Decode it back with the gif crate.
        let mut opts = gif::DecodeOptions::new();
        opts.set_color_output(gif::ColorOutput::RGBA);
        let mut dec = opts.read_info(File::open(&gif_path).unwrap()).unwrap();
        assert_eq!((dec.width(), dec.height()), (160, 120));
        let mut count = 0;
        while let Some(fr) = dec.read_next_frame().unwrap() {
            assert_eq!(fr.delay, 20);
            count += 1;
        }
        assert_eq!(count, 5);
        if let Some(v) = ffprobe_json(&gif_path) {
            assert_eq!(v["streams"][0]["codec_name"], "gif");
        }
    }
}
