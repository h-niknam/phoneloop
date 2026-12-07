//! H.264 bitstream helpers: Annex-B splitting, Annex-B <-> AVCC conversion, SPS parsing,
//! WebCodecs codec strings and `avcC` (AVCDecoderConfigurationRecord) building.

use anyhow::{bail, ensure, Context, Result};

pub const NAL_SLICE: u8 = 1;
pub const NAL_IDR: u8 = 5;
pub const NAL_SEI: u8 = 6;
pub const NAL_SPS: u8 = 7;
pub const NAL_PPS: u8 = 8;
pub const NAL_AUD: u8 = 9;

/// NAL unit type (low 5 bits of the first byte).
#[inline]
pub fn nal_type(nal: &[u8]) -> u8 {
    nal.first().map(|b| b & 0x1f).unwrap_or(0)
}

/// Split an Annex-B buffer into NAL units (start codes removed).
///
/// A buffer without any start code is returned as a single NAL unit.
pub fn split_annexb(data: &[u8]) -> Vec<&[u8]> {
    let mut nals = Vec::new();
    let n = data.len();
    let mut start: Option<usize> = None;
    let mut i = 0;
    while i + 3 <= n {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            if let Some(s) = start {
                push_trimmed(&mut nals, data, s, i);
            }
            i += 3;
            start = Some(i);
        } else if data[i + 2] > 1 {
            // Fast skip: no start code can begin at i, i+1 or i+2.
            i += 3;
        } else {
            i += 1;
        }
    }
    match start {
        Some(s) => push_trimmed(&mut nals, data, s, n),
        None if !data.is_empty() => nals.push(data),
        None => {}
    }
    nals
}

fn push_trimmed<'a>(nals: &mut Vec<&'a [u8]>, data: &'a [u8], s: usize, mut end: usize) {
    // Trailing zero bytes belong to the next 4-byte start code (or are trailing_zero_8bits).
    while end > s && data[end - 1] == 0 {
        end -= 1;
    }
    if end > s {
        nals.push(&data[s..end]);
    }
}

/// True if the Annex-B buffer contains an SPS NAL unit.
pub fn contains_sps(annexb: &[u8]) -> bool {
    split_annexb(annexb).iter().any(|n| nal_type(n) == NAL_SPS)
}

/// Convert an Annex-B access unit to AVCC (4-byte big-endian length prefixes).
///
/// If `skip_parameter_sets` is set, SPS, PPS and AUD NAL units are dropped (they live in the
/// MP4 sample entry instead).
pub fn annexb_to_avcc(data: &[u8], skip_parameter_sets: bool) -> Vec<u8> {
    let nals = split_annexb(data);
    let mut out = Vec::with_capacity(data.len() + 4 * nals.len());
    for nal in nals {
        if skip_parameter_sets && matches!(nal_type(nal), NAL_SPS | NAL_PPS | NAL_AUD) {
            continue;
        }
        out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        out.extend_from_slice(nal);
    }
    out
}

/// Convert an AVCC sample (`length_size`-byte big-endian length prefixes) to Annex-B.
pub fn avcc_to_annexb(data: &[u8], length_size: usize, out: &mut Vec<u8>) -> Result<()> {
    ensure!((1..=4).contains(&length_size), "invalid NAL length size {length_size}");
    let mut i = 0;
    while i < data.len() {
        ensure!(i + length_size <= data.len(), "truncated AVCC length");
        let mut len = 0usize;
        for b in &data[i..i + length_size] {
            len = (len << 8) | *b as usize;
        }
        i += length_size;
        ensure!(i + len <= data.len(), "truncated AVCC NAL ({len} bytes)");
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&data[i..i + len]);
        i += len;
    }
    Ok(())
}

/// Remove emulation prevention bytes (00 00 03 -> 00 00).
pub fn unescape_rbsp(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut zeros = 0;
    for &b in data {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        if b == 0 {
            zeros += 1;
        } else {
            zeros = 0;
        }
        out.push(b);
    }
    out
}

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize, // in bits
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn bit(&mut self) -> Result<u32> {
        let byte = self.pos / 8;
        ensure!(byte < self.data.len(), "SPS truncated");
        let v = (self.data[byte] >> (7 - (self.pos % 8))) & 1;
        self.pos += 1;
        Ok(v as u32)
    }

    fn bits(&mut self, n: u32) -> Result<u32> {
        let mut v = 0;
        for _ in 0..n {
            v = (v << 1) | self.bit()?;
        }
        Ok(v)
    }

    fn ue(&mut self) -> Result<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            ensure!(zeros <= 31, "invalid exp-golomb code");
        }
        if zeros == 0 {
            return Ok(0);
        }
        Ok(((1u64 << zeros) - 1 + self.bits(zeros)? as u64) as u32)
    }

    fn se(&mut self) -> Result<i32> {
        let k = self.ue()? as i64;
        Ok(if k % 2 == 1 { (k + 1) / 2 } else { -(k / 2) } as i32)
    }
}

/// The parts of a sequence parameter set we need.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpsInfo {
    pub profile_idc: u8,
    pub constraint_flags: u8,
    pub level_idc: u8,
    pub chroma_format_idc: u32,
    pub bit_depth_luma: u32,
    pub bit_depth_chroma: u32,
    /// Display width (after cropping).
    pub width: u32,
    /// Display height (after cropping).
    pub height: u32,
}

impl SpsInfo {
    /// WebCodecs / RFC 6381 codec string, e.g. `avc1.42c01f`.
    pub fn codec_string(&self) -> String {
        format!(
            "avc1.{:02x}{:02x}{:02x}",
            self.profile_idc, self.constraint_flags, self.level_idc
        )
    }
}

fn has_chroma_info(profile_idc: u8) -> bool {
    matches!(
        profile_idc,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    )
}

fn skip_scaling_list(r: &mut BitReader, size: usize) -> Result<()> {
    let mut last = 8i32;
    let mut next = 8i32;
    for _ in 0..size {
        if next != 0 {
            let delta = r.se()?;
            next = (last + delta + 256).rem_euclid(256);
        }
        if next != 0 {
            last = next;
        }
    }
    Ok(())
}

/// Parse an SPS NAL unit (including its 1-byte NAL header, without start code).
pub fn parse_sps(nal: &[u8]) -> Result<SpsInfo> {
    ensure!(nal.len() >= 4, "SPS too short");
    ensure!(nal_type(nal) == NAL_SPS, "not an SPS (type {})", nal_type(nal));
    let rbsp = unescape_rbsp(&nal[1..]);
    let mut r = BitReader::new(&rbsp);
    let profile_idc = r.bits(8)? as u8;
    let constraint_flags = r.bits(8)? as u8;
    let level_idc = r.bits(8)? as u8;
    let _sps_id = r.ue()?;
    let mut chroma_format_idc = 1;
    let mut separate_colour_plane = false;
    let mut bit_depth_luma = 8;
    let mut bit_depth_chroma = 8;
    if has_chroma_info(profile_idc) {
        chroma_format_idc = r.ue()?;
        ensure!(chroma_format_idc <= 3, "invalid chroma_format_idc");
        if chroma_format_idc == 3 {
            separate_colour_plane = r.bit()? == 1;
        }
        bit_depth_luma = 8 + r.ue()?;
        bit_depth_chroma = 8 + r.ue()?;
        let _qpprime_y_zero_transform_bypass = r.bit()?;
        if r.bit()? == 1 {
            let count = if chroma_format_idc != 3 { 8 } else { 12 };
            for i in 0..count {
                if r.bit()? == 1 {
                    skip_scaling_list(&mut r, if i < 6 { 16 } else { 64 })?;
                }
            }
        }
    }
    let _log2_max_frame_num = r.ue()?;
    let poc_type = r.ue()?;
    if poc_type == 0 {
        let _log2_max_poc_lsb = r.ue()?;
    } else if poc_type == 1 {
        let _delta_pic_order_always_zero = r.bit()?;
        let _offset_for_non_ref_pic = r.se()?;
        let _offset_for_top_to_bottom_field = r.se()?;
        let n = r.ue()?;
        ensure!(n <= 255, "invalid num_ref_frames_in_pic_order_cnt_cycle");
        for _ in 0..n {
            let _ = r.se()?;
        }
    }
    let _max_num_ref_frames = r.ue()?;
    let _gaps = r.bit()?;
    let width_mbs = r.ue()? + 1;
    let height_map_units = r.ue()? + 1;
    let frame_mbs_only = r.bit()?;
    if frame_mbs_only == 0 {
        let _mb_adaptive_frame_field = r.bit()?;
    }
    let _direct_8x8_inference = r.bit()?;
    let (mut cl, mut cr, mut ct, mut cb) = (0, 0, 0, 0);
    if r.bit()? == 1 {
        cl = r.ue()?;
        cr = r.ue()?;
        ct = r.ue()?;
        cb = r.ue()?;
    }
    let chroma_array_type = if separate_colour_plane { 0 } else { chroma_format_idc };
    let (crop_x, crop_y) = if chroma_array_type == 0 {
        (1, 2 - frame_mbs_only)
    } else {
        let sub_w = if chroma_format_idc == 3 { 1 } else { 2 };
        let sub_h = if chroma_format_idc == 1 { 2 } else { 1 };
        (sub_w, sub_h * (2 - frame_mbs_only))
    };
    let full_w = width_mbs * 16;
    let full_h = (2 - frame_mbs_only) * height_map_units * 16;
    let crop_w = crop_x * (cl + cr);
    let crop_h = crop_y * (ct + cb);
    if crop_w >= full_w || crop_h >= full_h {
        bail!("invalid SPS cropping");
    }
    Ok(SpsInfo {
        profile_idc,
        constraint_flags,
        level_idc,
        chroma_format_idc,
        bit_depth_luma,
        bit_depth_chroma,
        width: full_w - crop_w,
        height: full_h - crop_h,
    })
}

/// Build an AVCDecoderConfigurationRecord (`avcC` payload) from SPS and PPS NAL units.
pub fn build_avcc(sps: &[Vec<u8>], pps: &[Vec<u8>]) -> Result<Vec<u8>> {
    let first = sps.first().context("avcC needs an SPS")?;
    ensure!(!pps.is_empty(), "avcC needs a PPS");
    ensure!(sps.len() <= 31 && pps.len() <= 255, "too many parameter sets");
    let info = parse_sps(first)?;
    let mut out = vec![
        1,
        first[1],
        first[2],
        first[3],
        0xfc | 3, // lengthSizeMinusOne = 3
        0xe0 | sps.len() as u8,
    ];
    for s in sps {
        out.extend_from_slice(&(s.len() as u16).to_be_bytes());
        out.extend_from_slice(s);
    }
    out.push(pps.len() as u8);
    for p in pps {
        out.extend_from_slice(&(p.len() as u16).to_be_bytes());
        out.extend_from_slice(p);
    }
    if matches!(info.profile_idc, 100 | 110 | 122 | 144) {
        out.push(0xfc | (info.chroma_format_idc as u8 & 3));
        out.push(0xf8 | ((info.bit_depth_luma - 8) as u8 & 7));
        out.push(0xf8 | ((info.bit_depth_chroma - 8) as u8 & 7));
        out.push(0); // numOfSequenceParameterSetExt
    }
    Ok(out)
}

/// Parsed AVCDecoderConfigurationRecord.
#[derive(Debug, Clone)]
pub struct AvcConfig {
    pub length_size: usize,
    pub sps: Vec<Vec<u8>>,
    pub pps: Vec<Vec<u8>>,
}

impl AvcConfig {
    /// Parameter sets as an Annex-B buffer.
    pub fn annexb(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for n in self.sps.iter().chain(self.pps.iter()) {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(n);
        }
        out
    }
}

/// Parse an `avcC` payload.
pub fn parse_avcc(data: &[u8]) -> Result<AvcConfig> {
    ensure!(data.len() >= 7 && data[0] == 1, "invalid avcC");
    let length_size = (data[4] & 3) as usize + 1;
    let mut i = 5;
    let read_sets = |count: usize, i: &mut usize| -> Result<Vec<Vec<u8>>> {
        let mut v = Vec::with_capacity(count);
        for _ in 0..count {
            ensure!(*i + 2 <= data.len(), "truncated avcC");
            let len = u16::from_be_bytes([data[*i], data[*i + 1]]) as usize;
            *i += 2;
            ensure!(*i + len <= data.len(), "truncated avcC");
            v.push(data[*i..*i + len].to_vec());
            *i += len;
        }
        Ok(v)
    };
    let nsps = (data[i] & 0x1f) as usize;
    i += 1;
    let sps = read_sets(nsps, &mut i)?;
    ensure!(i < data.len(), "truncated avcC");
    let npps = data[i] as usize;
    i += 1;
    let pps = read_sets(npps, &mut i)?;
    Ok(AvcConfig { length_size, sps, pps })
}

/// SPS and PPS NAL units found in an Annex-B buffer.
pub fn parameter_sets(annexb: &[u8]) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
    let mut sps = Vec::new();
    let mut pps = Vec::new();
    for nal in split_annexb(annexb) {
        match nal_type(nal) {
            NAL_SPS => sps.push(nal.to_vec()),
            NAL_PPS => pps.push(nal.to_vec()),
            _ => {}
        }
    }
    (sps, pps)
}

/// Build an Annex-B buffer containing the given NAL units, each with a 4-byte start code.
pub fn to_annexb(nals: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    for n in nals {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(n);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_handles_3_and_4_byte_start_codes() {
        let data = [
            0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 4, 5, 6,
        ];
        let nals = split_annexb(&data);
        assert_eq!(nals.len(), 3);
        assert_eq!(nals[0], &[0x67, 1, 2]);
        assert_eq!(nals[1], &[0x68, 3]);
        assert_eq!(nals[2], &[0x65, 4, 5, 6]);
        assert!(contains_sps(&data));
        assert_eq!(nal_type(nals[2]), NAL_IDR);
    }

    #[test]
    fn split_without_start_code_is_one_nal() {
        let data = [0x41, 1, 2, 3];
        assert_eq!(split_annexb(&data), vec![&data[..]]);
        assert!(split_annexb(&[]).is_empty());
    }

    #[test]
    fn annexb_to_avcc_and_back() {
        let data = [
            0, 0, 0, 1, 0x09, 0xf0, 0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 1, 0x65, 4,
            5, 6,
        ];
        let all = annexb_to_avcc(&data, false);
        assert_eq!(
            all,
            vec![
                0, 0, 0, 2, 0x09, 0xf0, 0, 0, 0, 3, 0x67, 1, 2, 0, 0, 0, 2, 0x68, 3, 0, 0, 0, 4,
                0x65, 4, 5, 6
            ]
        );
        let slices = annexb_to_avcc(&data, true);
        assert_eq!(slices, vec![0, 0, 0, 4, 0x65, 4, 5, 6]);
        let mut back = Vec::new();
        avcc_to_annexb(&slices, 4, &mut back).unwrap();
        assert_eq!(back, vec![0, 0, 0, 1, 0x65, 4, 5, 6]);
        assert!(avcc_to_annexb(&[0, 0, 0, 9, 1], 4, &mut back).is_err());
    }

    #[test]
    fn rbsp_unescape() {
        assert_eq!(unescape_rbsp(&[0, 0, 3, 1, 0, 0, 3, 0]), vec![0, 0, 1, 0, 0, 0]);
    }

    // SPS produced by libx264, checked with ffprobe (profile=High level=32 720x1600):
    // ffmpeg -f lavfi -i testsrc=size=720x1600 -pix_fmt yuv420p -c:v libx264 -profile:v high -level 3.2 -f h264
    const SPS_X264_HIGH_720X1600: [u8; 26] = [
        0x67, 0x64, 0x00, 0x20, 0xac, 0xd9, 0x40, 0xb4, 0x0c, 0x9b, 0x01, 0x10, 0x00, 0x00,
        0x03, 0x00, 0x10, 0x00, 0x00, 0x03, 0x03, 0xc0, 0xf1, 0x83, 0x19, 0x60,
    ];
    const PPS_X264_HIGH_720X1600: [u8; 6] = [0x68, 0xeb, 0xe3, 0xcb, 0x22, 0xc0];

    // libx264 Main profile 1080x2340 (needs right and bottom cropping), ffprobe: Main, level 50.
    const SPS_X264_MAIN_1080X2340: [u8; 27] = [
        0x67, 0x4d, 0x40, 0x32, 0xec, 0xa0, 0x22, 0x00, 0x93, 0xf2, 0xcf, 0x80, 0x88, 0x00,
        0x00, 0x03, 0x00, 0x08, 0x00, 0x00, 0x03, 0x01, 0xe0, 0x78, 0xc1, 0x8c, 0xb0,
    ];

    #[test]
    fn sps_main_profile_with_cropping() {
        let info = parse_sps(&SPS_X264_MAIN_1080X2340).unwrap();
        assert_eq!(info.profile_idc, 77);
        assert_eq!((info.width, info.height), (1080, 2340));
        assert_eq!(info.codec_string(), "avc1.4d4032");
    }

    #[test]
    fn sps_high_profile() {
        let info = parse_sps(&SPS_X264_HIGH_720X1600).unwrap();
        assert_eq!(info.profile_idc, 100);
        assert_eq!(info.level_idc, 0x20);
        assert_eq!(info.chroma_format_idc, 1);
        assert_eq!((info.width, info.height), (720, 1600));
        assert_eq!(info.codec_string(), "avc1.640020");
    }

    #[test]
    fn sps_with_cropping_from_openh264() {
        use openh264::encoder::Encoder;
        use openh264::formats::{RgbSliceU8, YUVBuffer};
        // 360x200: 200 is not a multiple of 16, so the encoder must signal cropping.
        let (w, h) = (360usize, 200usize);
        let rgb = vec![128u8; w * h * 3];
        let yuv = YUVBuffer::from_rgb_source(RgbSliceU8::new(&rgb, (w, h)));
        let mut enc = Encoder::new().unwrap();
        let bs = enc.encode(&yuv).unwrap().to_vec();
        let (sps, pps) = parameter_sets(&bs);
        assert_eq!(sps.len(), 1);
        assert_eq!(pps.len(), 1);
        let info = parse_sps(&sps[0]).unwrap();
        assert_eq!((info.width, info.height), (360, 200));
        assert!(info.codec_string().starts_with("avc1.42"));
        let avcc = build_avcc(&sps, &pps).unwrap();
        let parsed = parse_avcc(&avcc).unwrap();
        assert_eq!(parsed.length_size, 4);
        assert_eq!(parsed.sps, sps);
        assert_eq!(parsed.pps, pps);
    }

    #[test]
    fn avcc_high_profile_has_extension() {
        let sps = vec![SPS_X264_HIGH_720X1600.to_vec()];
        let pps = vec![PPS_X264_HIGH_720X1600.to_vec()];
        let avcc = build_avcc(&sps, &pps).unwrap();
        assert_eq!(&avcc[..6], &[1, 0x64, 0x00, 0x20, 0xff, 0xe1]);
        assert_eq!(&avcc[avcc.len() - 4..], &[0xfd, 0xf8, 0xf8, 0]);
    }
}
