//! Always-on replay buffer: groups of pictures (GOPs, each starting at a keyframe) covering the
//! last `window` of video plus the GOP that contains the window start, so a save can always
//! start at a keyframe.

use std::collections::VecDeque;

use crate::Packet;

pub(crate) struct Gop {
    pub packets: Vec<Packet>,
    pub bytes: usize,
}

impl Gop {
    fn start_pts(&self) -> u64 {
        self.packets[0].pts_us
    }
}

pub(crate) struct Ring {
    gops: VecDeque<Gop>,
    bytes: usize,
    window_us: u64,
    max_bytes: usize,
    /// Set after a hard eviction emptied the buffer: drop packets until the next keyframe.
    waiting_for_key: bool,
}

/// Numbers describing the buffer contents.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BufferStats {
    pub bytes: usize,
    pub packets: usize,
    pub gops: usize,
    /// Media time covered, from the oldest keyframe to the newest packet.
    pub span_us: u64,
    /// Duration of the newest GOP so far (keyframe distance).
    pub current_gop_us: u64,
}

impl Ring {
    pub fn new(window_us: u64, max_bytes: usize) -> Self {
        Self {
            gops: VecDeque::new(),
            bytes: 0,
            window_us,
            max_bytes,
            waiting_for_key: true,
        }
    }

    /// Add a media (non-config) packet. Returns false if it was dropped because no keyframe
    /// has been seen yet.
    pub fn push(&mut self, pkt: Packet) -> bool {
        debug_assert!(!pkt.config);
        let len = pkt.data.len();
        if pkt.keyframe {
            self.waiting_for_key = false;
            self.gops.push_back(Gop {
                packets: vec![pkt],
                bytes: len,
            });
        } else {
            if self.waiting_for_key {
                return false;
            }
            let Some(gop) = self.gops.back_mut() else {
                return false;
            };
            gop.packets.push(pkt);
            gop.bytes += len;
        }
        self.bytes += len;
        self.evict();
        true
    }

    fn pop_front(&mut self) {
        if let Some(g) = self.gops.pop_front() {
            self.bytes -= g.bytes;
        }
    }

    fn evict(&mut self) {
        let Some(newest) = self.newest_pts() else {
            return;
        };
        let window_start = newest.saturating_sub(self.window_us);
        // Drop the oldest GOP once the next one alone reaches back to the window start.
        while self.gops.len() >= 2 && self.gops[1].start_pts() <= window_start {
            self.pop_front();
        }
        // Hard memory bound (bit rate far above the configured one).
        while self.bytes > self.max_bytes && self.gops.len() >= 2 {
            self.pop_front();
        }
        if self.bytes > self.max_bytes {
            // A single GOP larger than the whole budget: keyframes are missing. Drop it and
            // restart at the next keyframe rather than grow without bound.
            log::warn!(
                "replay buffer: one GOP exceeds {} bytes, dropping it until the next keyframe",
                self.max_bytes
            );
            self.pop_front();
            self.waiting_for_key = true;
        }
    }

    pub fn newest_pts(&self) -> Option<u64> {
        self.gops
            .back()
            .and_then(|g| g.packets.last())
            .map(|p| p.pts_us)
    }

    /// The newest GOP (keyframe first).
    pub fn latest_gop(&self) -> Option<&Gop> {
        self.gops.back()
    }

    /// Packets starting at the last keyframe at or before `target_us` (or at the oldest keyframe
    /// if the buffer does not reach back that far), up to the newest packet.
    pub fn packets_from(&self, target_us: u64) -> Vec<Packet> {
        let idx = self
            .gops
            .iter()
            .rposition(|g| g.start_pts() <= target_us)
            .unwrap_or(0);
        let count = self.gops.iter().skip(idx).map(|g| g.packets.len()).sum();
        let mut out = Vec::with_capacity(count);
        for g in self.gops.iter().skip(idx) {
            out.extend(g.packets.iter().cloned());
        }
        out
    }

    pub fn stats(&self) -> BufferStats {
        let span_us = match (self.gops.front(), self.newest_pts()) {
            (Some(f), Some(n)) => n.saturating_sub(f.start_pts()),
            _ => 0,
        };
        let current_gop_us = match (self.gops.back(), self.newest_pts()) {
            (Some(g), Some(n)) => n.saturating_sub(g.start_pts()),
            _ => 0,
        };
        BufferStats {
            bytes: self.bytes,
            packets: self.gops.iter().map(|g| g.packets.len()).sum(),
            gops: self.gops.len(),
            span_us,
            current_gop_us,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;

    fn pkt(pts_us: u64, keyframe: bool, size: usize) -> Packet {
        Packet {
            pts_us,
            host_ms: (pts_us / 1000) as i64,
            keyframe,
            config: false,
            data: Bytes::from(vec![0u8; size]),
        }
    }

    /// Feed `secs` of 30 fps video with a keyframe every `gop` frames, continuing after the
    /// newest packet.
    fn feed(ring: &mut Ring, secs: u64, gop: u64, key_size: usize, p_size: usize) {
        let start = ring.newest_pts().map(|p| p + 33_333).unwrap_or(1_000_000);
        let frames = secs * 30;
        for i in 0..frames {
            let key = i % gop == 0;
            ring.push(pkt(start + i * 33_333, key, if key { key_size } else { p_size }));
        }
    }

    #[test]
    fn drops_until_first_keyframe() {
        let mut ring = Ring::new(60_000_000, usize::MAX);
        assert!(!ring.push(pkt(0, false, 10)));
        assert!(ring.push(pkt(33_333, true, 10)));
        assert!(ring.push(pkt(66_666, false, 10)));
        assert_eq!(ring.stats().packets, 2);
    }

    #[test]
    fn keeps_window_from_a_keyframe_and_bounded() {
        let mut ring = Ring::new(60_000_000, usize::MAX);
        // 150 s of video, keyframe every second (30 frames).
        feed(&mut ring, 150, 30, 40_000, 8_000);
        let st = ring.stats();
        // Covers at least the window, and at most window + one GOP.
        assert!(st.span_us >= 60_000_000, "span {}", st.span_us);
        assert!(st.span_us <= 61_000_000 + 33_333, "span {}", st.span_us);
        assert!(ring.gops.iter().all(|g| g.packets[0].keyframe));
        // ~61 GOPs worth of data: bounded memory regardless of how long we stream.
        let gop_bytes = 40_000 + 29 * 8_000;
        assert!(st.bytes <= 62 * gop_bytes);
        assert_eq!(st.bytes, ring.gops.iter().map(|g| g.bytes).sum::<usize>());
        feed(&mut ring, 150, 30, 40_000, 8_000);
        let st = ring.stats();
        assert!(st.bytes <= 62 * gop_bytes);
        assert!(st.span_us >= 60_000_000 && st.span_us <= 61_000_000 + 33_333);
    }

    #[test]
    fn long_gops_keep_previous_keyframe() {
        let mut ring = Ring::new(10_000_000, usize::MAX);
        // Keyframe every 4 s: the buffer must reach back to the keyframe before the window.
        feed(&mut ring, 60, 120, 1000, 100);
        let st = ring.stats();
        assert!(st.span_us >= 10_000_000);
        assert!(st.span_us < 14_000_000 + 33_333);
    }

    #[test]
    fn byte_cap_evicts_old_gops() {
        let gop_bytes = 40_000 + 29 * 8_000;
        let mut ring = Ring::new(60_000_000, 10 * gop_bytes);
        feed(&mut ring, 100, 30, 40_000, 8_000);
        let st = ring.stats();
        assert!(st.bytes <= 10 * gop_bytes);
        assert!(st.gops >= 9);
    }

    #[test]
    fn single_huge_gop_is_dropped() {
        let mut ring = Ring::new(60_000_000, 100_000);
        ring.push(pkt(0, true, 50_000));
        ring.push(pkt(1, false, 40_000));
        ring.push(pkt(2, false, 40_000)); // over budget, no other GOP to drop
        assert_eq!(ring.stats().bytes, 0);
        assert!(!ring.push(pkt(3, false, 10)));
        assert!(ring.push(pkt(4, true, 10)));
    }

    #[test]
    fn packets_from_starts_at_keyframe() {
        let mut ring = Ring::new(60_000_000, usize::MAX);
        feed(&mut ring, 20, 30, 100, 10);
        let newest = ring.newest_pts().unwrap();
        let target = newest - 5_000_000;
        let pkts = ring.packets_from(target);
        assert!(pkts[0].keyframe);
        assert!(pkts[0].pts_us <= target);
        assert!(target - pkts[0].pts_us < 1_000_000);
        assert_eq!(pkts.last().unwrap().pts_us, newest);
        // Asking for more than buffered returns everything.
        let all = ring.packets_from(0);
        assert_eq!(all.len(), ring.stats().packets);
    }
}
