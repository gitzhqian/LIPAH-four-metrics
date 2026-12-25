//! Shared frame-management core for buffer-pool variants.
//!
//! **Status: shadow implementation** — not yet wired into any BP. The existing
//! `BufferPoolClock`, `PrediCache`, and `TlbBP` continue to own
//! their own frame-management code. This module exists so we can migrate one
//! BP at a time and verify behavioral parity.
//!
//! ## What lives here
//!
//! Translator-agnostic frame management:
//! - Frame array ownership (pages, metas)
//! - Free-frame hint queue (a MPMC queue of "recently empty" frame indices)
//! - Clock hand + `evict_batch` (with a translator hook for cleaning up
//!   page→frame mappings as frames are freed)
//! - `ensure_free_frames` (95% threshold, triggers eviction)
//! - `choose_victim` (pop hint, latch, validate empty; skips stale entries)
//! - Latch primitives (`try_get_read_guard`, `try_get_write_guard`)
//! - Flush primitives (`flush_all`, `flush_all_and_reset`)
//! - BP-level stats (read/write/new-page counters)
//!
//! ## What does NOT live here
//!
//! Anything that reads or mutates the PageKey→frame translation. That lives
//! in each BP variant because:
//! - LIPAH uses `DashMap<PageKey, usize>` (partitioned RwLocks)
//! - PT uses a custom chained hash table with ArcSwap per bucket
//! - TLB-BP uses a per-thread TLB + `CongeeRawU32` ART tree
//!
//! Each translator has distinct concurrency semantics, so the caller owns
//! lookup / insert / remove. `FrameManager` exposes a hook during eviction
//! so the translator can remove entries for frames being freed.

#[allow(unused_imports)]
use crate::log;

use super::{
    eviction_policy::EvictionPolicy,
    frame_guards::{FrameMeta, FrameReadGuard, FrameWriteGuard},
    mem_pool_trait::{MemPoolStatus, PageKey},
    mmap_array::{co_located_chunk_elements, HugepageRequest, MmapArray, MmapOptions, NumaPolicy},
};
use crate::{container::ContainerManager, log_debug, log_warn, page::Page};
#[cfg(feature = "pt_page_access")]
use crate::page_access_profile::{life, Life, PageId as ProfilePageId};

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

use concurrent_queue::ConcurrentQueue;
use rayon::iter::{IntoParallelIterator, ParallelIterator};

#[cfg(feature = "pt_profile_expand")]
use super::{frame_use::FrameUseTracker, FrameUseStats};

// ---------------------------------------------------------------------------
// FrameManagerOptions
// ---------------------------------------------------------------------------

/// Shared mmap policy for the page and meta arrays.
///
/// When multiple stripes fit, the page and metadata arrays share one
/// frame-index chunk size to co-locate `page[i]` and `meta[i]`.
#[derive(Clone, Copy, Debug)]
pub struct FrameManagerOptions {
    pub hugepages: HugepageRequest,
    pub prefault: bool,
}

impl Default for FrameManagerOptions {
    fn default() -> Self {
        Self {
            hugepages: HugepageRequest::Transparent,
            prefault: true,
        }
    }
}


// ---------------------------------------------------------------------------
// FrameManager
// ---------------------------------------------------------------------------

/// Translator-agnostic core used by all buffer-pool variants.
pub struct FrameManager<E: EvictionPolicy> {
    num_frames: usize,
    gate: super::ClockGate,
    used_frames: AtomicUsize,
    clock_hand: AtomicUsize,

    /// Free-frame hint queue. Callers may observe stale entries (e.g. a frame
    /// that was in the queue but has been reused by a direct-index code path
    /// such as promotion). `choose_victim` skips those.
    free_list: ConcurrentQueue<u32>,

    /// The actual page data for each frame. Single mmap region; zero-filled
    /// at construction (MAP_ANONYMOUS gives zero pages).
    pub pages: MmapArray<Page>,

    /// Per-frame metadata (latch, dirty bit, eviction info, page key). Single
    /// mmap region; constructed in place from `FrameMeta::new(i)`.
    pub metas: MmapArray<FrameMeta<E>>,

    container_manager: Arc<ContainerManager>,
    #[cfg(feature = "pt_profile_expand")]
    frame_use: FrameUseTracker,
}

// SAFETY: synchronisation is done via per-frame latches.
unsafe impl<E: EvictionPolicy> Sync for FrameManager<E> {}
unsafe impl<E: EvictionPolicy> Send for FrameManager<E> {}

impl<E: EvictionPolicy> FrameManager<E> {
    // ------------------------------------------------------------------
    // Construction
    // ------------------------------------------------------------------

    pub fn new(
        num_frames: usize,
        container_manager: Arc<ContainerManager>,
    ) -> Result<Self, MemPoolStatus> {
        Self::new_with_opts(num_frames, container_manager, FrameManagerOptions::default())
    }

    pub fn new_with_opts(
        num_frames: usize,
        container_manager: Arc<ContainerManager>,
        opts: FrameManagerOptions,
    ) -> Result<Self, MemPoolStatus> {
        log_debug!(
            "FrameManager created: num_frames={}, hugepages={:?}, prefault={}",
            num_frames,
            opts.hugepages,
            opts.prefault,
        );

        debug_assert!(
            num_frames <= u32::MAX as usize,
            "num_frames must fit in u32 (frame ids are u32)"
        );

        let free_list = ConcurrentQueue::bounded(num_frames);
        for i in 0..num_frames {
            free_list.push(i as u32).unwrap();
        }

        let epc = co_located_chunk_elements(
            num_frames,
            &[
                std::mem::size_of::<Page>(),
                std::mem::size_of::<FrameMeta<E>>(),
            ],
        );
        let numa = if epc < num_frames {
            NumaPolicy::Striped { elements_per_chunk: epc }
        } else {
            // A single stripe adds no placement control and a small metadata
            // array may be shorter than one OS page.
            NumaPolicy::Default
        };
        let mmap_opts = MmapOptions {
            hugepages: opts.hugepages,
            numa,
            prefault: opts.prefault,
        };

        let pages = MmapArray::<Page>::zeroed(num_frames, mmap_opts)?;
        let metas = MmapArray::<FrameMeta<E>>::new_with(num_frames, mmap_opts, |i| {
            FrameMeta::new(i as u32)
        })?;

        Ok(Self {
            num_frames,
            gate: Default::default(),
            used_frames: AtomicUsize::new(0),
            clock_hand: AtomicUsize::new(0),
            free_list,
            pages,
            metas,
            container_manager,
            #[cfg(feature = "pt_profile_expand")]
            frame_use: FrameUseTracker::new(num_frames),
        })
    }

    // ------------------------------------------------------------------
    // Accessors
    // ------------------------------------------------------------------

    #[inline]
#[cfg(feature="pt_page_access")]
    pub(crate) fn space_base(&self) -> crate::page_access_profile::Space {
        // concurrent-queue 2.5.0 bounded slot: stamp and a u32 frame id.
        let slot = std::mem::size_of::<(std::sync::atomic::AtomicUsize,u32)>();
        crate::page_access_profile::Space {
            desc:self.metas.mapped_bytes(),
            aux:self.num_frames*slot,..Default::default()
        }
    }
    pub fn num_frames(&self) -> usize {
        self.num_frames
    }

    #[inline]
    pub fn used_frames(&self) -> usize {
        self.used_frames.load(Ordering::Acquire)
    }

    #[cfg(feature = "pt_page_access")]
    pub(super) fn snapshot_page_access_residency(&self, kind: Life) {
        for idx in 0..self.num_frames as u32 {
            if let Some(pk) = self.meta(idx).key() {
                life(kind, ProfilePageId::native(pk), idx, 0);
            }
        }
    }

    #[cfg(feature = "pt_profile_expand")]
    pub(super) fn start_frame_use_profile(&self) {
        self.frame_use.start(
            (0..self.num_frames).filter(|&id| self.meta(id as u32).key().is_some()),
        );
    }

    #[cfg(feature = "pt_profile_expand")]
    pub(super) fn frame_use_profile(&self) -> FrameUseStats {
        self.frame_use.stats()
    }

    #[cfg(feature = "pt_profile_expand")]
    #[inline]
    pub(super) fn record_frame_admission(&self, id: u32) {
        self.frame_use.record(id as usize);
    }

    #[inline]
    pub fn container_manager(&self) -> &Arc<ContainerManager> {
        &self.container_manager
    }

    /// Read-only access to frame metadata by index. Callers must be careful:
    /// the returned reference is not synchronised with frame mutations.
    #[inline]
    pub fn meta(&self, idx: u32) -> &FrameMeta<E> {
        unsafe { &*self.metas.get_ptr(idx as usize) }
    }

    /// Issue CPU cache prefetch hints for a frame's meta + page. Best-effort:
    /// silently no-ops if `idx` is out of range.
    #[inline]
    pub fn prefetch_frame(&self, idx: u32) {
        let idx = idx as usize;
        if idx >= self.num_frames {
            return;
        }
        let meta_ptr = self.metas.get_ptr(idx) as *const u8;
        let page_ptr = self.pages.get_ptr(idx) as *const u8;
        unsafe {
            #[cfg(target_arch = "x86_64")]
            {
                std::arch::x86_64::_mm_prefetch(
                    meta_ptr as *const i8,
                    std::arch::x86_64::_MM_HINT_T0,
                );
                std::arch::x86_64::_mm_prefetch(
                    page_ptr as *const i8,
                    std::arch::x86_64::_MM_HINT_T0,
                );
            }
            #[cfg(not(target_arch = "x86_64"))]
            {
                std::ptr::read_volatile(meta_ptr);
                std::ptr::read_volatile(page_ptr);
            }
        }
    }

    // ------------------------------------------------------------------
    // Latch primitives
    // ------------------------------------------------------------------

    #[inline]
    pub fn try_get_read_guard(&self, idx: u32) -> Option<FrameReadGuard<E>> {
        self.resolve_read::<false>(idx)
    }

    #[inline]
    pub(super) fn resolve_read<const SPLIT_LATCH: bool>(
        &self,
        idx: u32,
    ) -> Option<FrameReadGuard<E>> {
        let (meta,page) = {
            let _addr=(
                SPLIT_LATCH || cfg!(feature="lean_backend")
            ).then(||
                crate::page_access_profile::time_phase(
                    crate::page_access_profile::Phase::Address
                )
            );

            (
                self.metas.get_ptr(idx as usize),
                self.pages.get_ptr(idx as usize)
            )
        };

        let _latch = SPLIT_LATCH.then(||
            crate::page_access_profile::time_phase(
                crate::page_access_profile::Phase::Latch
            )
        );

        FrameReadGuard::try_new(meta, page)
    }

    #[inline]
    pub fn try_get_write_guard(&self, idx: u32, make_dirty: bool) -> Option<FrameWriteGuard<E>> {
        self.resolve_write::<false>(idx, make_dirty)
    }

    #[inline]
    pub(super) fn resolve_write<const SPLIT_LATCH: bool>(
        &self,
        idx: u32,
        make_dirty: bool,
    ) -> Option<FrameWriteGuard<E>> {
        let (meta,page) = {
            let _addr=(
                SPLIT_LATCH || cfg!(feature="lean_backend")
            ).then(||
                crate::page_access_profile::time_phase(
                    crate::page_access_profile::Phase::Address
                )
            );

            (
                self.metas.get_ptr(idx as usize),
                self.pages.get_ptr(idx as usize)
            )
        };

        let _latch = SPLIT_LATCH.then(||
            crate::page_access_profile::time_phase(
                crate::page_access_profile::Phase::Latch
            )
        );

        FrameWriteGuard::try_new(meta, page, make_dirty)
    }

    /// Check if a frame is likely free (no key set, not latched). This is a
    /// hint only — by the time the caller tries to latch, the answer may have
    /// changed. Used by PT's promotion to prefer already-free frames.
    #[inline]
    pub fn frame_is_free(&self, idx: u32) -> bool {
        let meta = self.meta(idx);
        meta.key().is_none() && !meta.latch.is_locked()
    }

    // ------------------------------------------------------------------
    // Free-list management
    // ------------------------------------------------------------------

    #[inline]
    pub fn enqueue_free_frame(&self, idx: u32) {
        // .ok() — the queue is bounded; lost pushes are safe (the clock scan
        // will re-discover the frame on the next eviction).
        self.free_list.push(idx).ok();
    }

    #[cfg(feature = "lean_backend")]
    pub(super) fn pop_lean_free_hint(&self) -> Option<u32> {
        self.free_list.pop().ok()
    }

    /// Pop from the free-list hint, latch, validate the frame is actually
    /// empty. Skips latch failures and stale entries silently.
    pub fn choose_victim(&self) -> Option<FrameWriteGuard<E>> {
        let _cost_allocinit = crate::page_access_profile::time_phase(crate::page_access_profile::Phase::Common);
        while let Ok(idx) = self.free_list.pop() {
            if let Some(guard) = self.try_get_write_guard(idx, false) {
                if guard.page_key().is_none() {
                    return Some(guard);
                }
                // else: stale entry — frame was repurposed (e.g., by promotion)
                // without popping the hint. Skip.
            }
            // else: latch unavailable. Skip.
        }
        None
    }

    // ------------------------------------------------------------------
    // Used-frame accounting
    // ------------------------------------------------------------------

    #[inline]
    pub fn increment_used(&self) -> usize {
        self.used_frames.fetch_add(1, Ordering::AcqRel)
    }

    #[inline]
    pub fn decrement_used(&self) {
        self.used_frames.fetch_sub(1, Ordering::AcqRel);
    }

    #[inline]
    pub(super) fn fetch_add_clock_hand(&self, increment: usize) -> usize {
        self.clock_hand
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                Some((cur + increment) % self.num_frames)
            })
            .expect("clock hand update should not fail")
    }

    // ------------------------------------------------------------------
    // Eviction
    // ------------------------------------------------------------------

    pub(super) fn clock_turn(&self) -> Option<std::sync::MutexGuard<'_, ()>> {
        self.gate.enter(self.num_frames, || {
            // Unpublished split reservations can exhaust a small pool.
            if cfg!(feature="lean_backend") && self.free_list.is_empty() {
                self.num_frames
            } else {
                self.used_frames()
            }
        })
    }

    /// Called by callers when the BP may be near full. Triggers a clock-scan
    /// eviction batch when used frames exceed 95% of capacity. The `on_evict`
    /// hook is called for each (page_key, frame_idx) pair being freed so the
    /// translator can remove its mapping.
    pub fn ensure_free_frames<F>(&self, batch_size: usize, on_evict: F) -> Result<(), MemPoolStatus>
    where
        F: Fn(&PageKey, u32),
    {
        let used = self.used_frames.load(Ordering::Acquire);
        let ratio = used as f64 / self.num_frames as f64;
        if let Some(_turn) = self.clock_turn() {
            log_warn!(
                "[FrameMgr-EVICT] Used frames: {}/{} ({:.1}%). Evicting...",
                used,
                self.num_frames,
                ratio * 100.0,
            );
            self.evict_batch(batch_size, on_evict)
        } else {
            Ok(())
        }
    }

    /// Collect candidates via clock scan, flush dirty, latch clean, finalize.
    /// Always returns `Ok(())` when the scan found candidates (even if none
    /// could be freed due to latch contention); `Err(CannotEvictPage)` only
    /// when the scan failed to find any candidate in two full passes.
    pub fn evict_batch<F>(&self, batch_size: usize, on_evict: F) -> Result<(), MemPoolStatus>
    where
        F: Fn(&PageKey, u32),
    {
        let _cost_other = crate::page_access_profile::time_phase(crate::page_access_profile::Phase::Common);
        let batch = std::cmp::min(self.num_frames, batch_size.max(1));
        let limit = 2 * self.num_frames;

        let mut clean_pages: Vec<(u32, *mut FrameMeta<E>)> = Vec::new();
        let mut dirty_pages: Vec<(u32, FrameReadGuard<E>)> = Vec::new();
        let mut to_evict: Vec<(u32, FrameWriteGuard<E>)> = Vec::new();

        // ─── 1. Collect candidates via clock scan ──────────────────────
        let mut iters = 0;
        while clean_pages.len() + dirty_pages.len() < batch {
            if iters >= limit {
                if clean_pages.is_empty() && dirty_pages.is_empty() {
                    crate::page_access_profile::batch_done(0);
                    return Err(MemPoolStatus::CannotEvictPage);
                }
                break;
            }
            let take = (batch - clean_pages.len() - dirty_pages.len()).min(limit - iters);
            let start = self.fetch_add_clock_hand(take);
            for offset in 0..take {
                let idx = ((start + offset) % self.num_frames) as u32;
                self.classify_frame(idx, &mut clean_pages, &mut dirty_pages);
            }
            iters += take;
        }

        // ─── 2. Flush dirty pages under read latch ────────────────────
        for (_, g) in &dirty_pages {
            self.write_victim_to_disk_if_dirty_r(g).unwrap();
        }

        // ─── 3. Latch clean pages for eviction ────────────────────────
        for (idx, meta) in clean_pages.drain(..) {
            if let Some(g) = FrameWriteGuard::try_new(
                meta,
                self.pages.get_ptr(idx as usize),
                false,
            ) {
                if g.page_key().is_none() {
                    continue;
                }
                self.write_victim_to_disk_if_dirty_w(&g).unwrap();
                to_evict.push((idx, g));
            }
        }

        // ─── 4. Upgrade dirty page latches (read → write) ─────────────
        for (idx, g) in dirty_pages.drain(..) {
            if let Ok(gw) = g.try_upgrade(false) {
                to_evict.push((idx, gw));
            }
        }

        // ─── 5. Notify translator, clear frames, return to free list ──
        let mut freed = 0;
        for (idx, g) in to_evict.drain(..) {
            let page = g.page_key();
            if let Some(pk) = page {
                // The replacement is committed under this write guard. Record
                // it before a concurrent claimant can see the mapping gone.
                #[cfg(feature = "pt_page_access")]
                life(Life::Evict, ProfilePageId::native(pk), idx, 0);
                on_evict(&pk, idx);
            }
            let _cost_reclaim = crate::page_access_profile::time_phase(crate::page_access_profile::Phase::Common);
            {
                #[cfg(feature="bp_predicache")]
                let _reverse_ref = crate::page_access_profile::time_phase(crate::page_access_profile::Phase::Mapping);
                g.set_page_key(None);
            }
            g.evict_info().reset();
            // Publish the free index after releasing the frame latch. A
            // racing allocator would otherwise pop and discard the index.
            drop(g);
            self.enqueue_free_frame(idx);
            freed += 1;
        }

        // Always decrement (no-op for 0). Always return Ok if we got past the
        // collect phase — eviction failure surfaces via choose_victim later.
        crate::page_access_profile::batch_done(freed);
        self.used_frames.fetch_sub(freed, Ordering::AcqRel);
        Ok(())
    }

    /// Classify a single frame during clock scan. Textbook second-chance:
    ///   - access calls `update()` → mark = true ("recently accessed")
    ///   - scan: if mark==true → `reset()` (clear, give second chance), skip
    ///   - scan: if mark==false (no access since prior scan) → candidate
    #[inline]
    fn classify_frame(
        &self,
        index: u32,
        clean: &mut Vec<(u32, *mut FrameMeta<E>)>,
        dirty: &mut Vec<(u32, FrameReadGuard<E>)>,
    ) {
        let idx = index as usize;
        let meta_ptr = self.metas.get_ptr(idx);
        let meta: &mut FrameMeta<E> = unsafe { &mut *meta_ptr };

        // Skip empty or latched frames immediately.
        if meta.key().is_none() || meta.latch.is_locked() {
            return;
        }

        let marked = meta.evict_info.score() > 0;
        if marked {
            meta.evict_info.reset();
            return;
        }

        let is_dirty = meta.is_dirty.load(Ordering::Acquire);
        if is_dirty {
            if let Some(g) = FrameReadGuard::try_new(meta_ptr, self.pages.get_ptr(idx)) {
                if g.page_key().is_some() {
                    dirty.push((index, g));
                }
            }
        } else {
            clean.push((index, meta_ptr));
        }
    }

    // ------------------------------------------------------------------
    // Disk I/O (called during eviction)
    // ------------------------------------------------------------------

    fn write_victim_to_disk_if_dirty_w(
        &self,
        guard: &FrameWriteGuard<E>,
    ) -> Result<(), MemPoolStatus> {
        if let Some(key) = guard.page_key() {
            if guard
                .dirty()
                .compare_exchange(true, false, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                let container = self.container_manager.get_container(key.c_key);
                container.write_page(key.page_id, guard)?;
            }
        }
        Ok(())
    }

    fn write_victim_to_disk_if_dirty_r(
        &self,
        guard: &FrameReadGuard<E>,
    ) -> Result<(), MemPoolStatus> {
        if let Some(key) = guard.page_key() {
            if guard
                .dirty()
                .compare_exchange(true, false, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                let container = self.container_manager.get_container(key.c_key);
                container.write_page(key.page_id, guard)?;
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // Flush
    // ------------------------------------------------------------------

    /// Flush all dirty frames to disk. Holds read latches; spins on contention.
    pub fn flush_all(&self) -> Result<(), MemPoolStatus> {
        (0..self.num_frames).into_par_iter().for_each(|i| {
            let frame = loop {
                if let Some(g) = self.try_get_read_guard(i as u32) {
                    break g;
                }
                std::hint::spin_loop();
            };
            self.write_victim_to_disk_if_dirty_r(&frame).unwrap();
        });
        self.container_manager.flush_all()?;
        Ok(())
    }

    /// Flush all, then clear every frame and re-populate the free list. The
    /// `on_reset` hook is called for each resident (page_key, frame_idx) pair
    /// so the translator can clear its mapping table. The frame index lets
    /// translators that allow multiple keys per index (e.g. PT promotion races)
    /// guard with `if mapping.get(pk) == Some(idx)` before removing.
    pub fn flush_all_and_reset<F>(&self, on_reset: F) -> Result<(), MemPoolStatus>
    where
        F: Fn(&PageKey, u32) + Sync,
    {
        (0..self.num_frames).into_par_iter().for_each(|i| {
            let mut frame = loop {
                if let Some(g) = self.try_get_write_guard(i as u32, false) {
                    break g;
                }
                std::hint::spin_loop();
            };
            self.write_victim_to_disk_if_dirty_w(&frame).unwrap();
            let page = frame.page_key();
            if let Some(pk) = page {
                on_reset(&pk, i as u32);
            }
            frame.clear();
            #[cfg(feature = "pt_page_access")]
            if let Some(pk) = page {
                life(Life::Remove, ProfilePageId::native(pk), i as u32, 0);
            }
        });

        self.container_manager.flush_all()?;

        while self.free_list.pop().is_ok() {}
        for i in 0..self.num_frames {
            self.free_list.push(i as u32).unwrap();
        }
        self.clock_hand.store(0, Ordering::Release);
        self.used_frames.store(0, Ordering::Release);

        Ok(())
    }

    /// Clear the dirty flag on all frames. Used for testing / benchmarking
    /// workload switches.
    pub fn clear_dirty_flags(&self) -> Result<(), MemPoolStatus> {
        (0..self.num_frames).into_par_iter().for_each(|i| {
            let meta = unsafe { &*self.metas.get_ptr(i) };
            meta.is_dirty.store(false, Ordering::Release);
        });
        self.container_manager.flush_all()?;
        Ok(())
    }
}
