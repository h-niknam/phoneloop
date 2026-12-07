//! Minimal MP4 (ISO BMFF) muxer and demuxer for H.264 video, in pure Rust.
//!
//! The writer produces a "fast start" file (`ftyp`, `moov`, `mdat`) with one `avc1` sample
//! entry per distinct SPS/PPS set: when the phone rotates inside a clip, the samples after the
//! rotation point to a second sample entry with the new size (ISO 14496-12 allows several
//! entries; ffmpeg, QuickTime and Chrome handle it). The reader parses the files we write and
//! ordinary non-fragmented MP4 files with an `avc1`/`avc3` track.

use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};

use crate::h264::{self, AvcConfig, SpsInfo};
use crate::Packet;

/// Media timescale of the video track (ticks per second).
pub const TIMESCALE: u32 = 90_000;
const MOVIE_TIMESCALE: u32 = 1000;
/// Duration of the last frame when nothing else is known.
const DEFAULT_FRAME_US: u64 = 33_333;
/// Before the requested window start, idle gaps (static screen, no frames) are shortened to
/// this, so the lead before the window stays short even if the last keyframe is old.
const MAX_LEAD_GAP_US: u64 = 100_000;

/// What was written.
#[derive(Debug, Clone, PartialEq)]
pub struct Mp4Summary {
    /// Size of the first sample entry (what players show first).
    pub width: u32,
    pub height: u32,
    pub duration_us: u64,
    pub frames: usize,
    /// PTS of the first frame (input time base, µs).
    pub first_pts_us: u64,
    /// Host wall clock of the first frame's packet.
    pub first_host_ms: i64,
    /// Number of sample entries (1 + number of size/parameter changes).
    pub sample_entries: usize,
    pub bytes: u64,
}

struct Entry {
    sps: Vec<Vec<u8>>,
    pps: Vec<Vec<u8>>,
    info: SpsInfo,
}

struct Sample {
    data: Vec<u8>,
    pts_us: u64,
    sync: bool,
    /// 1-based sample description index.
    entry: u32,
}

/// Write Annex-B H.264 packets as an MP4 file.
///
/// `packets` may contain config packets (SPS/PPS) and keyframes with in-band SPS/PPS; samples
/// before the first keyframe with known parameter sets are skipped.
///
/// * `window_start_us`: start of the wanted window (same time base as `pts_us`). Frames before
///   it (the lead from the keyframe) keep their timing, except idle gaps longer than 100 ms,
///   which are shortened to 100 ms. `None` keeps all timing as is.
/// * `end_pts_us`: presentation end of the last frame (for example "now"); if `None` the last
///   frame lasts as long as the average frame.
///
/// The file is written to `<path>.part` and renamed into place when complete.
pub fn write_mp4(
    packets: &[Packet],
    window_start_us: Option<u64>,
    end_pts_us: Option<u64>,
    path: &Path,
) -> Result<Mp4Summary> {
    let mut entries: Vec<Entry> = Vec::new();
    let mut samples: Vec<Sample> = Vec::new();
    let mut first_host_ms = 0;
    let mut pending_sps: Vec<Vec<u8>> = Vec::new();
    let mut pending_pps: Vec<Vec<u8>> = Vec::new();

    for p in packets {
        let (sps, pps) = h264::parameter_sets(&p.data);
        if !sps.is_empty() {
            pending_sps = sps;
        }
        if !pps.is_empty() {
            pending_pps = pps;
        }
        if p.config {
            continue;
        }
        let changed = match entries.last() {
            None => true,
            Some(e) => e.sps != pending_sps || e.pps != pending_pps,
        };
        if changed && p.keyframe && !pending_sps.is_empty() && !pending_pps.is_empty() {
            let info = h264::parse_sps(&pending_sps[0]).context("invalid SPS")?;
            entries.push(Entry {
                sps: pending_sps.clone(),
                pps: pending_pps.clone(),
                info,
            });
        }
        if entries.is_empty() {
            continue; // waiting for a keyframe with parameter sets
        }
        let data = h264::annexb_to_avcc(&p.data, true);
        if data.is_empty() {
            continue;
        }
        if samples.is_empty() {
            first_host_ms = p.host_ms;
        }
        samples.push(Sample {
            data,
            pts_us: p.pts_us,
            sync: p.keyframe,
            entry: entries.len() as u32,
        });
    }
    ensure!(
        !samples.is_empty(),
        "no decodable video (no keyframe with SPS/PPS)"
    );

    // Clip timeline (µs from the first sample), with idle gaps before the window shortened.
    let base = samples[0].pts_us;
    let adjusted_gap = |from: u64, to: u64| -> u64 {
        let gap = to.saturating_sub(from);
        match window_start_us {
            Some(ws) => {
                let pre = gap.min(ws.saturating_sub(from));
                pre.min(MAX_LEAD_GAP_US) + (gap - pre)
            }
            None => gap,
        }
    };
    let mut times_us: Vec<u64> = Vec::with_capacity(samples.len());
    let mut t = 0u64;
    for (i, s) in samples.iter().enumerate() {
        if i > 0 {
            t += adjusted_gap(samples[i - 1].pts_us, s.pts_us);
        }
        times_us.push(t);
    }
    let last_pts = samples.last().unwrap().pts_us;
    let end_us = end_pts_us
        .filter(|&e| e > last_pts)
        .map(|e| t + adjusted_gap(last_pts, e));

    // To TIMESCALE ticks, strictly increasing.
    let to_ticks = |us: u64| -> u64 { ((us as u128 * TIMESCALE as u128 + 500_000) / 1_000_000) as u64 };
    let mut starts: Vec<u64> = Vec::with_capacity(samples.len());
    for &us in &times_us {
        let t = to_ticks(us);
        let t = match starts.last() {
            Some(&prev) if t <= prev => prev + 1,
            _ => t,
        };
        starts.push(t);
    }
    let mut durations: Vec<u32> = starts.windows(2).map(|w| (w[1] - w[0]) as u32).collect();
    let last_start = *starts.last().unwrap();
    let last = match end_us {
        Some(end) => to_ticks(end).saturating_sub(last_start).max(1),
        None if !durations.is_empty() => {
            (durations.iter().map(|&d| d as u64).sum::<u64>() / durations.len() as u64).max(1)
        }
        None => to_ticks(DEFAULT_FRAME_US),
    };
    durations.push(last.min(u32::MAX as u64) as u32);
    let total_ticks: u64 = durations.iter().map(|&d| d as u64).sum();

    let mdat_payload: u64 = samples.iter().map(|s| s.data.len() as u64).sum();
    let ftyp = build_ftyp();
    let large_mdat = mdat_payload + 8 > u32::MAX as u64;
    let mdat_header_len = if large_mdat { 16 } else { 8 };
    // Chunk offsets are fixed width, so the moov size does not depend on their values:
    // build once to learn the size, then again with the real offsets.
    let probe = build_moov(&entries, &samples, &durations, total_ticks, 0)?;
    let data_start = (ftyp.len() + probe.len() + mdat_header_len) as u64;
    let moov = build_moov(&entries, &samples, &durations, total_ticks, data_start)?;
    debug_assert_eq!(moov.len(), probe.len());

    let tmp = part_path(path);
    let result = (|| -> Result<()> {
        let mut w = BufWriter::with_capacity(1 << 20, File::create(&tmp)?);
        w.write_all(&ftyp)?;
        w.write_all(&moov)?;
        if large_mdat {
            w.write_all(&1u32.to_be_bytes())?;
            w.write_all(b"mdat")?;
            w.write_all(&(mdat_payload + 16).to_be_bytes())?;
        } else {
            w.write_all(&((mdat_payload + 8) as u32).to_be_bytes())?;
            w.write_all(b"mdat")?;
        }
        for s in &samples {
            w.write_all(&s.data)?;
        }
        let f = w.into_inner().map_err(|e| e.into_error())?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.context(format!("writing {}", path.display())));
    }
    std::fs::rename(&tmp, path).with_context(|| format!("renaming to {}", path.display()))?;

    Ok(Mp4Summary {
        width: entries[0].info.width,
        height: entries[0].info.height,
        duration_us: total_ticks * 1_000_000 / TIMESCALE as u64,
        frames: samples.len(),
        first_pts_us: base,
        first_host_ms,
        sample_entries: entries.len(),
        bytes: data_start + mdat_payload,
    })
}

fn part_path(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

/// Big-endian box builder.
struct W {
    buf: Vec<u8>,
    stack: Vec<usize>,
}

impl W {
    fn new() -> Self {
        Self {
            buf: Vec::with_capacity(4096),
            stack: Vec::new(),
        }
    }
    fn begin(&mut self, ty: &[u8; 4]) {
        self.stack.push(self.buf.len());
        self.buf.extend_from_slice(&[0, 0, 0, 0]);
        self.buf.extend_from_slice(ty);
    }
    fn begin_full(&mut self, ty: &[u8; 4], version: u8, flags: u32) {
        self.begin(ty);
        self.u32(((version as u32) << 24) | (flags & 0x00ff_ffff));
    }
    fn end(&mut self) {
        let start = self.stack.pop().expect("unbalanced box");
        let size = (self.buf.len() - start) as u32;
        self.buf[start..start + 4].copy_from_slice(&size.to_be_bytes());
    }
    fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }
    fn bytes(&mut self, b: &[u8]) {
        self.buf.extend_from_slice(b);
    }
    fn zeros(&mut self, n: usize) {
        self.buf.resize(self.buf.len() + n, 0);
    }
    fn matrix(&mut self) {
        for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
            self.u32(v);
        }
    }
}

fn build_ftyp() -> Vec<u8> {
    let mut w = W::new();
    w.begin(b"ftyp");
    w.bytes(b"isom");
    w.u32(0x200);
    for b in [b"isom", b"iso2", b"avc1", b"mp41"] {
        w.bytes(b);
    }
    w.end();
    w.buf
}

fn build_moov(
    entries: &[Entry],
    samples: &[Sample],
    durations: &[u32],
    total_ticks: u64,
    data_start: u64,
) -> Result<Vec<u8>> {
    let movie_duration = total_ticks * MOVIE_TIMESCALE as u64 / TIMESCALE as u64;
    ensure!(movie_duration <= u32::MAX as u64, "clip too long");
    let (width, height) = (entries[0].info.width, entries[0].info.height);
    let mut w = W::new();
    w.begin(b"moov");

    w.begin_full(b"mvhd", 0, 0);
    w.u32(0); // creation_time
    w.u32(0); // modification_time
    w.u32(MOVIE_TIMESCALE);
    w.u32(movie_duration as u32);
    w.u32(0x0001_0000); // rate 1.0
    w.u16(0x0100); // volume 1.0
    w.zeros(2 + 8);
    w.matrix();
    w.zeros(24); // pre_defined
    w.u32(2); // next_track_ID
    w.end();

    w.begin(b"trak");
    w.begin_full(b"tkhd", 0, 0x3); // enabled | in movie
    w.u32(0);
    w.u32(0);
    w.u32(1); // track_ID
    w.u32(0);
    w.u32(movie_duration as u32);
    w.zeros(8);
    w.u16(0); // layer
    w.u16(0); // alternate_group
    w.u16(0); // volume (video)
    w.u16(0);
    w.matrix();
    w.u32(width << 16);
    w.u32(height << 16);
    w.end();

    w.begin(b"mdia");
    if total_ticks > u32::MAX as u64 {
        w.begin_full(b"mdhd", 1, 0);
        w.u64(0);
        w.u64(0);
        w.u32(TIMESCALE);
        w.u64(total_ticks);
    } else {
        w.begin_full(b"mdhd", 0, 0);
        w.u32(0);
        w.u32(0);
        w.u32(TIMESCALE);
        w.u32(total_ticks as u32);
    }
    w.u16(0x55c4); // language "und"
    w.u16(0);
    w.end();

    w.begin_full(b"hdlr", 0, 0);
    w.u32(0);
    w.bytes(b"vide");
    w.zeros(12);
    w.bytes(b"PhoneLoop video\0");
    w.end();

    w.begin(b"minf");
    w.begin_full(b"vmhd", 0, 1);
    w.zeros(8);
    w.end();
    w.begin(b"dinf");
    w.begin_full(b"dref", 0, 0);
    w.u32(1);
    w.begin_full(b"url ", 0, 1); // self-contained
    w.end();
    w.end();
    w.end();

    w.begin(b"stbl");
    w.begin_full(b"stsd", 0, 0);
    w.u32(entries.len() as u32);
    for e in entries {
        w.begin(b"avc1");
        w.zeros(6);
        w.u16(1); // data_reference_index
        w.zeros(16);
        w.u16(e.info.width as u16);
        w.u16(e.info.height as u16);
        w.u32(0x0048_0000); // 72 dpi
        w.u32(0x0048_0000);
        w.u32(0);
        w.u16(1); // frame_count
        w.zeros(32); // compressorname
        w.u16(0x0018); // depth
        w.u16(0xffff); // pre_defined = -1
        w.begin(b"avcC");
        w.bytes(&h264::build_avcc(&e.sps, &e.pps)?);
        w.end();
        w.end();
    }
    w.end();

    // stts: run-length encoded sample durations
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for &d in durations {
        match runs.last_mut() {
            Some((count, delta)) if *delta == d => *count += 1,
            _ => runs.push((1, d)),
        }
    }
    w.begin_full(b"stts", 0, 0);
    w.u32(runs.len() as u32);
    for (count, delta) in runs {
        w.u32(count);
        w.u32(delta);
    }
    w.end();

    w.begin_full(b"stss", 0, 0);
    let syncs: Vec<u32> = samples
        .iter()
        .enumerate()
        .filter(|(_, s)| s.sync)
        .map(|(i, _)| i as u32 + 1)
        .collect();
    w.u32(syncs.len() as u32);
    for s in syncs {
        w.u32(s);
    }
    w.end();

    // One chunk per sample; a new stsc entry whenever the sample description changes.
    w.begin_full(b"stsc", 0, 0);
    let mut stsc: Vec<(u32, u32)> = Vec::new();
    for (i, s) in samples.iter().enumerate() {
        if stsc.last().map(|&(_, e)| e) != Some(s.entry) {
            stsc.push((i as u32 + 1, s.entry));
        }
    }
    w.u32(stsc.len() as u32);
    for (first_chunk, entry) in stsc {
        w.u32(first_chunk);
        w.u32(1);
        w.u32(entry);
    }
    w.end();

    w.begin_full(b"stsz", 0, 0);
    w.u32(0);
    w.u32(samples.len() as u32);
    for s in samples {
        w.u32(s.data.len() as u32);
    }
    w.end();

    let end = data_start + samples.iter().map(|s| s.data.len() as u64).sum::<u64>();
    let mut offset = data_start;
    if end > u32::MAX as u64 {
        w.begin_full(b"co64", 0, 0);
        w.u32(samples.len() as u32);
        for s in samples {
            w.u64(offset);
            offset += s.data.len() as u64;
        }
    } else {
        w.begin_full(b"stco", 0, 0);
        w.u32(samples.len() as u32);
        for s in samples {
            w.u32(offset as u32);
            offset += s.data.len() as u64;
        }
    }
    w.end();

    w.end(); // stbl
    w.end(); // minf
    w.end(); // mdia
    w.end(); // trak
    w.end(); // moov
    Ok(w.buf)
}

// ---------------------------------------------------------------------------------------------
// Reader

/// One sample of the video track.
#[derive(Debug, Clone, Copy)]
pub struct SampleRef {
    pub offset: u64,
    pub size: u32,
    /// Decode time in track timescale ticks.
    pub dts: u64,
    /// Composition (presentation) time in track timescale ticks.
    pub cts: i64,
    pub sync: bool,
    /// 0-based index into [`VideoTrack::entries`].
    pub entry: usize,
}

/// A sample entry (`avc1`/`avc3`).
#[derive(Debug, Clone)]
pub struct TrackEntry {
    pub width: u32,
    pub height: u32,
    pub config: AvcConfig,
}

/// The H.264 video track of an MP4 file.
#[derive(Debug, Clone)]
pub struct VideoTrack {
    pub timescale: u32,
    pub entries: Vec<TrackEntry>,
    pub samples: Vec<SampleRef>,
}

impl VideoTrack {
    /// Read one sample's bytes.
    pub fn read_sample(&self, file: &mut File, i: usize, buf: &mut Vec<u8>) -> Result<()> {
        let s = &self.samples[i];
        buf.resize(s.size as usize, 0);
        file.seek(SeekFrom::Start(s.offset))?;
        file.read_exact(buf)?;
        Ok(())
    }

    /// Duration in microseconds (presentation span).
    pub fn duration_us(&self) -> u64 {
        let Some(last) = self.samples.last() else {
            return 0;
        };
        let first = self.samples.iter().map(|s| s.cts).min().unwrap_or(0);
        let end = self.samples.iter().map(|s| s.cts).max().unwrap_or(0);
        let _ = last;
        ((end - first).max(0) as u64) * 1_000_000 / self.timescale.max(1) as u64
    }
}

fn rd_u16(d: &[u8], i: usize) -> Result<u16> {
    d.get(i..i + 2)
        .map(|b| u16::from_be_bytes([b[0], b[1]]))
        .context("truncated box")
}
fn rd_u32(d: &[u8], i: usize) -> Result<u32> {
    d.get(i..i + 4)
        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
        .context("truncated box")
}
fn rd_u64(d: &[u8], i: usize) -> Result<u64> {
    d.get(i..i + 8)
        .map(|b| u64::from_be_bytes(b.try_into().unwrap()))
        .context("truncated box")
}

/// Child boxes of an in-memory box payload.
fn children(data: &[u8]) -> Result<Vec<([u8; 4], &[u8])>> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i + 8 <= data.len() {
        let size32 = rd_u32(data, i)? as u64;
        let ty: [u8; 4] = data[i + 4..i + 8].try_into().unwrap();
        let (header, size) = match size32 {
            1 => (16u64, rd_u64(data, i + 8)?),
            0 => (8, (data.len() - i) as u64),
            s => (8, s),
        };
        ensure!(size >= header, "invalid box size");
        let end = i as u64 + size;
        ensure!(end <= data.len() as u64, "box {} overflows its parent", fourcc(&ty));
        out.push((ty, &data[i + header as usize..end as usize]));
        i = end as usize;
    }
    Ok(out)
}

fn child<'a>(data: &'a [u8], ty: &[u8; 4]) -> Result<Option<&'a [u8]>> {
    Ok(children(data)?.into_iter().find(|(t, _)| t == ty).map(|(_, d)| d))
}

fn need<'a>(data: &'a [u8], ty: &[u8; 4]) -> Result<&'a [u8]> {
    child(data, ty)?.with_context(|| format!("missing '{}' box", fourcc(ty)))
}

fn fourcc(t: &[u8; 4]) -> String {
    String::from_utf8_lossy(t).into_owned()
}

/// Open an MP4 file and parse its first H.264 video track.
pub fn read_video_track(path: &Path) -> Result<(File, VideoTrack)> {
    let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let len = file.metadata()?.len();
    let mut pos = 0u64;
    let mut moov: Option<Vec<u8>> = None;
    while pos + 8 <= len {
        file.seek(SeekFrom::Start(pos))?;
        let mut hdr = [0u8; 16];
        file.read_exact(&mut hdr[..8])?;
        let size32 = u32::from_be_bytes(hdr[..4].try_into().unwrap()) as u64;
        let ty: [u8; 4] = hdr[4..8].try_into().unwrap();
        let (header, size) = match size32 {
            1 => {
                file.read_exact(&mut hdr[8..16])?;
                (16, u64::from_be_bytes(hdr[8..16].try_into().unwrap()))
            }
            0 => (8, len - pos),
            s => (8, s),
        };
        ensure!(size >= header && pos + size <= len, "invalid top-level box");
        if &ty == b"moov" {
            ensure!(size < (256 << 20), "moov box too large");
            let mut buf = vec![0u8; (size - header) as usize];
            file.read_exact(&mut buf)?;
            moov = Some(buf);
            break;
        }
        pos += size;
    }
    let moov = moov.context("no 'moov' box (not an MP4 file, or fragmented)")?;
    for (ty, trak) in children(&moov)? {
        if &ty != b"trak" {
            continue;
        }
        if let Some(track) = parse_trak(trak)? {
            return Ok((file, track));
        }
    }
    bail!("no H.264 video track in {}", path.display())
}

fn parse_trak(trak: &[u8]) -> Result<Option<VideoTrack>> {
    let mdia = need(trak, b"mdia")?;
    let hdlr = need(mdia, b"hdlr")?;
    if hdlr.get(8..12) != Some(b"vide") {
        return Ok(None);
    }
    let mdhd = need(mdia, b"mdhd")?;
    let timescale = if mdhd.first() == Some(&1) {
        rd_u32(mdhd, 20)?
    } else {
        rd_u32(mdhd, 12)?
    };
    ensure!(timescale > 0, "zero timescale");
    let stbl = need(need(mdia, b"minf")?, b"stbl")?;

    // stsd
    let stsd = need(stbl, b"stsd")?;
    let mut entries = Vec::new();
    for (ty, e) in children(stsd.get(8..).context("truncated stsd")?)? {
        if &ty != b"avc1" && &ty != b"avc3" {
            return Ok(None); // not H.264
        }
        let width = rd_u16(e, 24)? as u32;
        let height = rd_u16(e, 26)? as u32;
        let avcc = need(e.get(78..).context("truncated avc1")?, b"avcC")?;
        entries.push(TrackEntry {
            width,
            height,
            config: h264::parse_avcc(avcc)?,
        });
    }
    if entries.is_empty() {
        return Ok(None);
    }

    // stsz
    let stsz = need(stbl, b"stsz")?;
    let fixed = rd_u32(stsz, 4)?;
    let count = rd_u32(stsz, 8)? as usize;
    ensure!(count < 50_000_000, "too many samples");
    let sizes: Vec<u32> = if fixed != 0 {
        vec![fixed; count]
    } else {
        (0..count)
            .map(|i| rd_u32(stsz, 12 + 4 * i))
            .collect::<Result<_>>()?
    };

    // chunk offsets
    let offsets: Vec<u64> = if let Some(stco) = child(stbl, b"stco")? {
        let n = rd_u32(stco, 4)? as usize;
        (0..n)
            .map(|i| rd_u32(stco, 8 + 4 * i).map(|v| v as u64))
            .collect::<Result<_>>()?
    } else {
        let co64 = need(stbl, b"co64")?;
        let n = rd_u32(co64, 4)? as usize;
        (0..n)
            .map(|i| rd_u64(co64, 8 + 8 * i))
            .collect::<Result<_>>()?
    };

    // stsc
    let stsc = need(stbl, b"stsc")?;
    let n = rd_u32(stsc, 4)? as usize;
    let mut stsc_entries = Vec::with_capacity(n);
    for i in 0..n {
        let b = 8 + 12 * i;
        stsc_entries.push((rd_u32(stsc, b)?, rd_u32(stsc, b + 4)?, rd_u32(stsc, b + 8)?));
    }
    ensure!(!stsc_entries.is_empty() || count == 0, "empty stsc");

    // stts
    let stts = need(stbl, b"stts")?;
    let n = rd_u32(stts, 4)? as usize;
    let mut deltas = Vec::with_capacity(count);
    for i in 0..n {
        let c = rd_u32(stts, 8 + 8 * i)?;
        let d = rd_u32(stts, 12 + 8 * i)?;
        for _ in 0..c {
            if deltas.len() < count {
                deltas.push(d);
            }
        }
    }
    deltas.resize(count, *deltas.last().unwrap_or(&0));

    // ctts (optional)
    let mut cts_offsets = vec![0i64; count];
    if let Some(ctts) = child(stbl, b"ctts")? {
        let version = ctts[0];
        let n = rd_u32(ctts, 4)? as usize;
        let mut k = 0;
        for i in 0..n {
            let c = rd_u32(ctts, 8 + 8 * i)?;
            let raw = rd_u32(ctts, 12 + 8 * i)?;
            let off = if version == 1 { raw as i32 as i64 } else { raw as i64 };
            for _ in 0..c {
                if k < count {
                    cts_offsets[k] = off;
                    k += 1;
                }
            }
        }
    }

    // stss (optional: absent means every sample is a sync sample)
    let mut sync = vec![true; count];
    if let Some(stss) = child(stbl, b"stss")? {
        sync = vec![false; count];
        let n = rd_u32(stss, 4)? as usize;
        for i in 0..n {
            let s = rd_u32(stss, 8 + 4 * i)? as usize;
            if s >= 1 && s <= count {
                sync[s - 1] = true;
            }
        }
    }

    let mut samples = Vec::with_capacity(count);
    let mut dts = 0u64;
    let mut si = 0usize;
    'chunks: for (c, &chunk_offset) in offsets.iter().enumerate() {
        let chunk_no = c as u32 + 1;
        let Some(&(_, per_chunk, desc)) = stsc_entries.iter().rev().find(|e| e.0 <= chunk_no) else {
            bail!("stsc does not cover chunk {chunk_no}");
        };
        let mut off = chunk_offset;
        for _ in 0..per_chunk {
            if si >= count {
                break 'chunks;
            }
            let entry = (desc as usize).saturating_sub(1).min(entries.len() - 1);
            samples.push(SampleRef {
                offset: off,
                size: sizes[si],
                dts,
                cts: dts as i64 + cts_offsets[si],
                sync: sync[si],
                entry,
            });
            off += sizes[si] as u64;
            dts += deltas[si] as u64;
            si += 1;
        }
    }
    ensure!(samples.len() == count, "sample table inconsistent ({} of {count})", samples.len());
    Ok(Some(VideoTrack {
        timescale,
        entries,
        samples,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::{encode_test_video, ffprobe_json, scratch_dir};

    #[test]
    fn writes_valid_mp4_and_reads_it_back() {
        // 3 s at 30 fps, keyframe every 30 frames, 320x240.
        let packets = encode_test_video(320, 240, 90, 30, 0, 1_000_000_000);
        let dir = scratch_dir("mp4_basic");
        let path = dir.join("basic.mp4");
        let end = packets.last().unwrap().pts_us + 33_333;
        let sum = write_mp4(&packets, None, Some(end), &path).unwrap();
        assert_eq!((sum.width, sum.height), (320, 240));
        assert_eq!(sum.frames, 90);
        assert_eq!(sum.sample_entries, 1);
        assert!((sum.duration_us as i64 - 3_000_000).abs() < 2_000, "{}", sum.duration_us);
        assert!(!part_path(&path).exists());

        let (_f, track) = read_video_track(&path).unwrap();
        assert_eq!(track.timescale, TIMESCALE);
        assert_eq!(track.samples.len(), 90);
        assert_eq!(track.samples.iter().filter(|s| s.sync).count(), 3);
        assert_eq!((track.entries[0].width, track.entries[0].height), (320, 240));

        if let Some(v) = ffprobe_json(&path) {
            let s = &v["streams"][0];
            assert_eq!(s["codec_name"], "h264");
            assert_eq!(s["width"], 320);
            assert_eq!(s["height"], 240);
            let dur: f64 = v["format"]["duration"].as_str().unwrap().parse().unwrap();
            assert!((dur - 3.0).abs() < 0.05, "ffprobe duration {dur}");
            assert_eq!(s["nb_frames"], "90");
        }
    }

    #[test]
    fn size_change_creates_second_sample_entry() {
        let mut packets = encode_test_video(320, 240, 30, 30, 0, 5_000_000);
        // "Rotation": a new stream with another size continues the timeline.
        let next = packets.last().unwrap().pts_us + 33_333;
        packets.extend(encode_test_video(240, 320, 30, 30, 1, next));
        let dir = scratch_dir("mp4_rotate");
        let path = dir.join("rotate.mp4");
        let sum = write_mp4(&packets, None, None, &path).unwrap();
        assert_eq!(sum.sample_entries, 2);
        assert_eq!(sum.frames, 60);
        let (_f, track) = read_video_track(&path).unwrap();
        assert_eq!(track.entries.len(), 2);
        assert_eq!(track.samples[29].entry, 0);
        assert_eq!(track.samples[30].entry, 1);
        assert_eq!((track.entries[1].width, track.entries[1].height), (240, 320));
        if let Some(v) = ffprobe_json(&path) {
            assert_eq!(v["streams"][0]["codec_name"], "h264");
            assert_eq!(v["streams"][0]["nb_frames"], "60");
        }
    }

    #[test]
    fn idle_gaps_before_the_window_are_shortened() {
        // A keyframe + 10 repeats 100 ms apart, then 30 s without frames (static screen),
        // then nothing until "now". Ask for the last 5 s.
        let mut packets = encode_test_video(160, 120, 11, 30, 0, 0);
        for (i, p) in packets.iter_mut().enumerate().skip(1) {
            p.pts_us = (i as u64 - 1) * 100_000;
        }
        let last = packets.last().unwrap().pts_us; // 1.0 s
        let now = last + 30_000_000;
        let dir = scratch_dir("mp4_idle");
        let sum = write_mp4(&packets, Some(now - 5_000_000), Some(now), &dir.join("idle.mp4")).unwrap();
        // 1.0 s of lead (10 x 100 ms) + 100 ms of the idle gap + the 5 s window.
        assert!((sum.duration_us as i64 - 6_100_000).abs() < 2_000, "{}", sum.duration_us);
        // Without a window start the real timing is kept.
        let sum = write_mp4(&packets, None, Some(now), &dir.join("real.mp4")).unwrap();
        assert!((sum.duration_us as i64 - 31_000_000).abs() < 2_000, "{}", sum.duration_us);
        // Busy screen: 33 ms frames are never shortened.
        let packets = encode_test_video(160, 120, 90, 30, 0, 0);
        let end = packets.last().unwrap().pts_us + 33_333;
        let sum = write_mp4(&packets, Some(end - 2_000_000), Some(end), &dir.join("busy.mp4")).unwrap();
        assert!((sum.duration_us as i64 - 3_000_000).abs() < 2_000, "{}", sum.duration_us);
    }

    #[test]
    fn skips_until_keyframe_and_handles_config_packets() {
        let packets = encode_test_video(160, 120, 40, 20, 0, 0);
        // Start in the middle of the first GOP: frames before the 2nd keyframe are dropped.
        let dir = scratch_dir("mp4_skip");
        let sum = write_mp4(&packets[5..], None, None, &dir.join("skip.mp4")).unwrap();
        assert_eq!(sum.frames, 20);
        // No keyframe at all is an error.
        let only_p: Vec<Packet> = packets[2..20].to_vec();
        assert!(only_p.iter().all(|p| !p.keyframe && !p.config));
        assert!(write_mp4(&only_p, None, None, &dir.join("none.mp4")).is_err());
    }
}
