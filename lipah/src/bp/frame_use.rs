use std::sync::{
    atomic::{AtomicU8, Ordering},
    OnceLock,
};

use dashmap::DashMap;
use crate::page::PAGE_SIZE;

/// Number of frame IDs in each occupation bucket in one measurement window.
/// The field order is shared with the Zero C ABI.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameUseStats {
    pub unused: u64,
    pub used_once: u64,
    pub reused: u64,
}

impl FrameUseStats {
    pub fn print_cold_start(frame_space: &str, frames_total: u64, resident_at_start: u64) {
        println!(
            "pt_profile_expand_start mode=cold frame_space={frame_space} \
             frames_total={frames_total} resident_at_start={resident_at_start} \
             page_size_bytes={PAGE_SIZE}"
        );
    }

    pub fn print(self, frame_space: &str) {
        let Self {
            unused,
            used_once,
            reused,
        } = self;
        let frames_total = unused + used_once + reused;
        println!(
            "pt_profile_expand frame_space={frame_space} frames_total={frames_total} \
             unused={unused} used_once={used_once} reused={reused} page_size_bytes={PAGE_SIZE}"
        );
    }
}

/// Physical pools have a fixed, compact range of frame IDs.
pub(super) struct FrameUseTracker {
    total: usize,
    counts: OnceLock<Box<[AtomicU8]>>,
}

impl FrameUseTracker {
    pub(super) fn new(total: usize) -> Self {
        Self {
            total,
            counts: OnceLock::new(),
        }
    }

    // Start only after the load/warmup workers have joined.
    pub(super) fn start(&self, residents: impl IntoIterator<Item = usize>) {
        let counts = self
            .counts
            .get_or_init(|| (0..self.total).map(|_| AtomicU8::new(0)).collect());
        for count in counts.iter() {
            count.store(0, Ordering::Relaxed);
        }
        for id in residents {
            counts[id].store(1, Ordering::Relaxed);
        }
    }

    #[inline]
    pub(super) fn record(&self, id: usize) {
        if let Some(counts) = self.counts.get() {
            // Callers serialize occupations of a physical frame with its write latch.
            let count = &counts[id];
            let previous = count.load(Ordering::Relaxed);
            if previous < 2 {
                count.store(previous + 1, Ordering::Relaxed);
            }
        }
    }

    pub(super) fn stats(&self) -> FrameUseStats {
        let mut stats = FrameUseStats {
            unused: self.total as u64,
            ..FrameUseStats::default()
        };
        if let Some(counts) = self.counts.get() {
            for count in counts.iter() {
                match count.load(Ordering::Relaxed) {
                    0 => (),
                    1 => stats.used_once += 1,
                    _ => stats.reused += 1,
                }
            }
            stats.unused -= stats.used_once + stats.reused;
        }
        stats
    }
}

/// VMCache reserves a large VA range. Track only the slots occupied during the window.
pub(super) struct SparseFrameUseTracker {
    total: usize,
    counts: OnceLock<DashMap<usize, u8>>,
}

impl SparseFrameUseTracker {
    pub(super) fn new(total: usize) -> Self {
        Self {
            total,
            counts: OnceLock::new(),
        }
    }

    pub(super) fn start(&self, residents: impl IntoIterator<Item = usize>) {
        let counts = self.counts.get_or_init(DashMap::new);
        counts.clear();
        for id in residents {
            debug_assert!(id < self.total);
            counts.insert(id, 1);
        }
    }

    #[inline]
    pub(super) fn record(&self, id: usize) {
        if let Some(counts) = self.counts.get() {
            debug_assert!(id < self.total);
            counts.entry(id).and_modify(|count| *count = 2).or_insert(1);
        }
    }

    pub(super) fn stats(&self) -> FrameUseStats {
        let mut stats = FrameUseStats {
            unused: self.total as u64,
            ..FrameUseStats::default()
        };
        if let Some(counts) = self.counts.get() {
            for entry in counts {
                if *entry == 1 {
                    stats.used_once += 1;
                } else {
                    stats.reused += 1;
                }
            }
            stats.unused -= stats.used_once + stats.reused;
        }
        stats
    }
}
