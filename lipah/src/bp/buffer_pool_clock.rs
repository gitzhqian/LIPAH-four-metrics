//! Shadow re-implementation of `BufferPoolClock` (LIPAH) on top of
//! `FrameManager`.
//!
//! **Status: shadow** — coexists with the original `BufferPoolClock`. Intended
//! to be behaviorally identical; use for A/B testing and migration verification.
//! After PT and TLB-BP have also been migrated and parity is confirmed, the
//! original `BufferPoolClock` can be deleted and this renamed.
//!
//! Owns: `PageToFrame` (the translation table). Delegates everything else to
//! `FrameManager`.

#[allow(unused_imports)]
use crate::log;

use super::{
    buffer_pool::BPStats,
    eviction_policy::{ClockEvictionPolicy, EvictionPolicy},
    frame_guards::{FrameReadGuard, FrameWriteGuard},
    frame_manager::FrameManager,
    macro_profile::{scoped as macro_profile_scoped, BpMacroOp},
    mem_pool_trait::{ContainerKey, MemPool, MemPoolStatus, MemoryStats, PageFrameKey, PageKey},
};
use crate::{container::ContainerManager, log_debug, page::{Page, PageId}};
use crate::page_access_profile as pt;
#[cfg(feature = "pt_page_access")]
use crate::page_access_profile::{life, Life, PageId as ProfilePageId};
#[cfg(feature = "pt_profile_expand")]
use super::FrameUseStats;

#[cfg(any(feature = "pt_profile", feature = "pt_counts"))]
use std::sync::atomic::AtomicU64;
use std::{
    collections::BTreeMap,
    sync::{atomic::Ordering, Arc},
};

#[cfg(feature = "hash_spin")]
use super::hash_spin::SpinTable;
#[cfg(all(feature = "hash_spin", any(feature = "bp_array", feature = "lean_backend", feature = "vmcache", feature = "bp_predicache", feature = "zero_backend")))]
compile_error!("select hash_spin without another buffer manager");
use dashmap::DashMap;

#[cfg(feature = "bp_array")]
use super::array_page_map::{ArrayPageMap as PageToFrame, LOADING};

#[cfg(not(feature = "bp_array"))]
const LOADING: u32 = u32::MAX - 1;

// Conventional and LIPAH share the same clock page-table fallback.
const EXCLUSIVE_PAGE_TABLE: bool = cfg!(all(
    feature = "bp_clock",
    not(any(feature = "bp_array", feature = "zero_backend")),
));

type EvictionPolicyImpl = ClockEvictionPolicy;
type FWGuard = FrameWriteGuard<EvictionPolicyImpl>;
type FRGuard = FrameReadGuard<EvictionPolicyImpl>;

pub(super) fn directory_get<'a, K: Eq + std::hash::Hash, V>(
    map: &'a DashMap<K, V>,
    key: &K,
) -> Option<dashmap::mapref::one::Ref<'a, K, V>> {
    #[cfg(feature = "pt_page_access")]
    if pt::measuring() {
        use dashmap::try_result::TryResult;
        if !cfg!(feature="lean_backend"){pt::light(46)}
        return match map.try_get(key) {
            TryResult::Present(entry) => Some(entry),
            TryResult::Absent => None,
            TryResult::Locked => {
            let _wait = if cfg!(feature = "lean_backend") {
                pt::wait(pt::Wait::Lock)
            } else {
                pt::mapping_contention()
            };
                map.get(key)
            }
        };
    }
    map.get(key)
}

pub(super) fn directory_entry<'a, K: Eq + std::hash::Hash + Copy, V>(
    map: &'a DashMap<K, V>,
    key: K,
) -> dashmap::mapref::entry::Entry<'a, K, V> {
    #[cfg(feature = "pt_page_access")]
    if pt::measuring() {
        if !cfg!(feature="lean_backend"){pt::light(47)}
        return map.try_entry(key).unwrap_or_else(|| {
            let _wait = if cfg!(feature = "lean_backend") {
                pt::wait(pt::Wait::Lock)
            } else {
                pt::mapping_contention()
            };
            map.entry(key)
        });
    }
    map.entry(key)
}

// Observe contended shard acquisitions without timing every uncontended lock.
#[cfg(not(feature = "bp_array"))]
fn exclusive_entry<K: Eq + std::hash::Hash + Copy, V>(
    map: &DashMap<K, V>, key: K,
) -> dashmap::Entry<'_, K, V> {
    #[cfg(feature = "pt_page_access")]
    {
        if !pt::measuring() {
            return map.entry(key);
        }
        pt::light(47);
        if let Some(entry) = map.try_entry(key) {
            return entry;
        }
        let _wait = pt::mapping_contention();
        map.entry(key)
    }
    #[cfg(not(feature = "pt_page_access"))]
    map.entry(key)
}

/// Counters to mirror PT's `fast_path_coverage` on LIPAH (`bp_clock_v2`).
/// Gated by the existing `pt_counts` feature so they add zero overhead by
/// default. See plan: PT strength/weakness study, Part B1.
#[cfg(any(feature = "pt_profile", feature = "pt_counts"))]
struct LipahCoverage {
    /// Reads + writes where the caller-supplied `frame_id` hint hit.
    pub hint_hits: AtomicU64,
    /// Reads + writes that fell through to the PID translation table.
    pub hint_misses: AtomicU64,
    /// Pages evicted — used as a "residency churn" counter to match PT's
    /// `residency_evictions_from_preferred` concept (LIPAH has no preferred
    /// frame, so this is just total evictions).
    pub evictions: AtomicU64,
}

#[cfg(any(feature = "pt_profile", feature = "pt_counts"))]
impl LipahCoverage {
    fn new() -> Self {
        Self {
            hint_hits: AtomicU64::new(0),
            hint_misses: AtomicU64::new(0),
            evictions: AtomicU64::new(0),
        }
    }
}

#[cfg(not(feature = "bp_array"))]
pub(super) struct PageToFrame {
    containers: DashMap<ContainerKey, Arc<DashMap<PageId, u32>>>,
}

#[cfg(not(feature = "bp_array"))]
impl PageToFrame {
    pub(super) fn new() -> Self {
        let _create = pt::time_phase(pt::Phase::Mapping);
        Self { containers: DashMap::new() }
    }

    pub(super) fn get(&self, key: PageKey) -> Option<u32> {
        crate::page_access_profile::light(4); let _directory = pt::time_phase(pt::Phase::Mapping);
        if EXCLUSIVE_PAGE_TABLE {
            let pages = match exclusive_entry(&self.containers, key.c_key) {
                dashmap::Entry::Occupied(e) => Arc::clone(e.get()),
                dashmap::Entry::Vacant(_) => return None,
            };
            let frame = match exclusive_entry(&pages, key.page_id) {
                dashmap::Entry::Occupied(e) => {
                    let _resolve = pt::time_phase(pt::Phase::Translation);
                    *e.get()
                },
                dashmap::Entry::Vacant(_) => return None,
            };
            return Some(frame);
        }
        let pages = directory_get(&self.containers, &key.c_key)?;
        let frame = *directory_get(&pages, &key.page_id)?;
        (frame != LOADING).then_some(frame)
    }

    fn claim_load(&self, key: PageKey) -> bool {
        let _cost_mappinginsert = crate::page_access_profile::time_phase(crate::page_access_profile::Phase::Mapping);
        use dashmap::mapref::entry::Entry;
        let pages = directory_entry(&self.containers, key.c_key).or_default().clone();
        let result = match directory_entry(&pages, key.page_id) {
            Entry::Vacant(entry) => {
                crate::page_access_profile::light(1); entry.insert(LOADING);
                true
            }
            Entry::Occupied(entry) => {
                if *entry.get() == LOADING {
                    pt::set_retry_reason(pt::Wait::InFlight);
                }
                false
            }
        };
        result
    }

    pub(super) fn publish(&self, key: PageKey, frame: u32) {
        let _cost_mappinginsert = crate::page_access_profile::time_phase(crate::page_access_profile::Phase::Mapping);
        let pages = directory_entry(&self.containers, key.c_key).or_default().clone();
        crate::page_access_profile::light(1); directory_entry(&pages, key.page_id).insert(frame);
    }

    pub(super) fn remove_if(&self, key: PageKey, frame: u32) -> bool {
        let _cost_mappingremove = crate::page_access_profile::time_phase(crate::page_access_profile::Phase::Mapping);
        use dashmap::mapref::entry::Entry;
        directory_get(&self.containers, &key.c_key).is_some_and(|pages| {
            match directory_entry(&pages, key.page_id) {
                Entry::Occupied(e) if *e.get() == frame => { crate::page_access_profile::light(1); e.remove(); true }
                _ => false,
            }
        })
    }

#[cfg(feature="pt_page_access")]
    fn space_counts(&self, s:&mut pt::Space) {
        s.map = pt::dash_bytes(&self.containers);
        for entry in self.containers.iter() {
            let pages=entry.value().as_ref();
            s.map += std::mem::size_of_val(pages) + 2*std::mem::size_of::<usize>() + pt::dash_bytes(pages);
        }
    }
    #[cfg(feature = "lean_backend")]
    pub(super) fn slot_bytes(&self) -> usize {
        let mut space = pt::Space::default();
        self.space_counts(&mut space);
        space.map
    }

    fn entries(&self, container: Option<ContainerKey>) -> Vec<(PageKey, u32)> {
        let mut entries = Vec::new();
        for entry in &self.containers {
            let (c_key, pages) = entry.pair();
            if container.is_some_and(|container| container != *c_key) {
                continue;
            }
            entries.extend(pages.iter().filter_map(|page| {
                let (pid, frame) = page.pair();
                (*frame != LOADING).then_some((PageKey::new(*c_key, *pid), *frame))
            }));
        }
        entries
    }
}

#[cfg(feature = "bp_array")]
impl PageToFrame {
    fn claim_load(&self, key: PageKey) -> bool {
        let _cost_mappinginsert = crate::page_access_profile::time_phase(crate::page_access_profile::Phase::Mapping);
        match self.claim_empty(key) {
            Ok(_) => true,
            Err(state) => {
                if state == LOADING {
                    pt::set_retry_reason(pt::Wait::InFlight);
                }
                false
            }
        }
    }

    fn publish(&self, key: PageKey, frame: u32) {
        let _cost_mappinginsert = crate::page_access_profile::time_phase(crate::page_access_profile::Phase::Mapping);
        self.publish_space_slot(key,frame);
    }
}

pub struct BufferPoolClock<const EVICTION_BATCH_SIZE: usize> {
    fm: FrameManager<EvictionPolicyImpl>,
    #[cfg(not(feature = "hash_spin"))]
    page_to_frame: PageToFrame,
    #[cfg(feature = "hash_spin")]
    page_to_frame: SpinTable,
    stats: BPStats,
    #[cfg(any(feature = "pt_profile", feature = "pt_counts"))]
    coverage: LipahCoverage,
}

impl<const EVICTION_BATCH_SIZE: usize> Drop for BufferPoolClock<EVICTION_BATCH_SIZE> {
    fn drop(&mut self) {
        if self.fm.container_manager().remove_dir_on_drop() {
            // ContainerManager cleans up its temp dir.
        } else {
            self.flush_all_and_reset().unwrap();
        }
    }
}

impl<const EVICTION_BATCH_SIZE: usize> BufferPoolClock<EVICTION_BATCH_SIZE> {
#[cfg(feature="pt_page_access")]
    pub fn space_stats(&self) -> pt::Space {
        let mut s=self.fm.space_base();
        self.page_to_frame.space_counts(&mut s);
        s
    }
    pub fn new(
        num_frames: usize,
        container_manager: Arc<ContainerManager>,
    ) -> Result<Self, MemPoolStatus> {
        if num_frames < EVICTION_BATCH_SIZE {
            panic!("Number of frames must be greater than the eviction batch size");
        }
        assert!(num_frames <= LOADING as usize, "frame IDs must fit below the reserved mapping state");
        Ok(Self {
            fm: FrameManager::new(num_frames, container_manager)?,
            #[cfg(not(feature = "hash_spin"))]
            page_to_frame: PageToFrame::new(),
            #[cfg(feature = "hash_spin")]
            page_to_frame: SpinTable::new(num_frames),
            stats: BPStats::new(),
            #[cfg(any(feature = "pt_profile", feature = "pt_counts"))]
            coverage: LipahCoverage::new(),
        })
    }

    /// Translator hook for eviction: drop mapping only if it still points at
    /// the frame being evicted (concurrent remap by another thread is possible
    /// in principle — this check keeps us safe).
    fn on_evict(&self, pk: &PageKey, idx: u32) {
        self.page_to_frame.remove_if(*pk, idx);
        #[cfg(any(feature = "pt_profile", feature = "pt_counts"))]
        self.coverage.evictions.fetch_add(1, Ordering::Relaxed);
    }

    fn allocate_frame(&self) -> Result<FWGuard, MemPoolStatus> {
        let _cost_allocinit = crate::page_access_profile::time_phase(crate::page_access_profile::Phase::Common);
        self.fm
            .ensure_free_frames(EVICTION_BATCH_SIZE, |pk, idx| self.on_evict(pk, idx))?;
        self.fm.choose_victim().ok_or(MemPoolStatus::CannotEvictPage)
    }

    #[cfg(not(feature = "hash_spin"))]
    fn load_page(&self, key: PageKey, busy: MemPoolStatus) -> Result<FWGuard, MemPoolStatus> {
        // Hold a claim in the translation table while fetching this PID. A
        // concurrent reader retries without performing a second disk read.
        if !self.page_to_frame.claim_load(key) {
            return Err(busy);
        }
        let result = self.load_claimed_page(key);
        if result.is_err() {
            self.page_to_frame.remove_if(key, LOADING);
        }
        result
    }

    #[cfg(not(feature = "hash_spin"))]
    fn load_claimed_page(&self, key: PageKey) -> Result<FWGuard, MemPoolStatus> {
        let _cost_allocinit = crate::page_access_profile::time_phase(crate::page_access_profile::Phase::Common);
        let mut frame = self.allocate_frame()?;
        if let Err(error) = self.read_into_frame(key, &mut frame) {
            let idx = frame.frame_id();
            drop(frame);
            self.fm.enqueue_free_frame(idx);
            return Err(error);
        }
        self.page_to_frame.publish(key, frame.frame_id());
        self.record_load(key, frame.frame_id());
        Ok(frame)
    }

    fn read_into_frame(&self, key: PageKey, frame: &mut FWGuard) -> Result<(), MemPoolStatus> {
        assert!(frame.page_key().is_none());
        assert!(!frame.dirty().load(Ordering::Acquire));
        let container = self.fm.container_manager().get_container(key.c_key);
        container.read_page(key.page_id, frame)?;
        frame.set_page_key(Some(key));
        frame.evict_info().update();
        self.fm.increment_used();
        Ok(())
    }

    #[inline]
    fn record_load(&self, _key: PageKey, _frame_id: u32) {
        #[cfg(feature = "pt_page_access")]
        life(Life::Load, ProfilePageId::native(_key), _frame_id, 0);
        #[cfg(feature = "pt_profile_expand")]
        self.fm.record_frame_admission(_frame_id);
    }

    fn fix_page<G>(
        &self,
        key: PageKey,
        busy: MemPoolStatus,
        hit: impl FnOnce(u32) -> Result<G, MemPoolStatus>,
        loaded: impl FnOnce(FWGuard) -> G,
    ) -> Result<G, MemPoolStatus> {
        // Hash uses the two-level exclusive entry lookup from LIPAH vldb2025.
        pt::jump(pt::Jump::Indirect);
        #[cfg(not(feature = "bp_array"))]
        if EXCLUSIVE_PAGE_TABLE {
            #[cfg(not(feature = "no_bp_hint"))]
            pt::hint_event(pt::HintEvent::TableFallback);
            // Eviction may remove a translation. Never run it under an entry lock.
            self.fm
                .ensure_free_frames(EVICTION_BATCH_SIZE, |pk, idx| self.on_evict(pk, idx))?;
            crate::page_access_profile::light(4); let directory = pt::time_phase(pt::Phase::Mapping);
            #[cfg(not(feature = "hash_spin"))]
            let pages = exclusive_entry(&self.page_to_frame.containers, key.c_key)
                .or_default()
                .clone();
            #[cfg(not(feature = "hash_spin"))]
            let vacant = {
                let entry = exclusive_entry(&pages, key.page_id);
                match entry {
                    dashmap::Entry::Occupied(entry) => {
                        // Keep the shard locked until the nonblocking frame-latch attempt finishes.
                        let guard = {
                            let _resolve = pt::time_phase(
                                pt::Phase::Translation
                            );
                            hit(*entry.get())
                        };
                        drop(entry);
                        return guard;
                    }
                    dashmap::Entry::Vacant(entry) => entry,
                }
            };
            #[cfg(feature = "hash_spin")]
            let mut vacant = {
                let chain = self.page_to_frame.reader(key);
                if let Some(idx) = SpinTable::lookup(&chain, key) {
                    let _resolve =
                        pt::time_phase(pt::Phase::Translation);
                    return hit(idx);
                }
                drop(chain);
                let chain = self.page_to_frame.writer(key);
                // A concurrent miss can install the same PID between locks.
                if let Some(idx) = SpinTable::lookup(&chain, key) {
                    let _resolve =
                        pt::time_phase(pt::Phase::Translation);
                    return hit(idx);
                }
                chain
            };
            drop(directory);
            let _frame = pt::time_phase(pt::Phase::Common);
            let mut frame = self.fm.choose_victim()
                .ok_or(MemPoolStatus::CannotEvictPage)?;
            let idx = frame.frame_id();
            #[cfg(feature = "pt_page_access")]
            let pending = self.fm.meta(idx).mark_pending_read(key);
            {
                crate::page_access_profile::light(1); let _mapping = pt::time_phase(pt::Phase::Mapping);
                #[cfg(not(feature = "hash_spin"))]
                drop(vacant.insert(idx));
                #[cfg(feature = "hash_spin")]
                {
                    self.page_to_frame.push(&mut vacant, key, idx);
                    drop(vacant);
                }
            }
            // The mapping is visible during I/O. Only the loader owns the frame latch.
            let result = self.read_into_frame(key, &mut frame);
            #[cfg(feature = "pt_page_access")]
            drop(pending);
            if let Err(error) = result {
                self.page_to_frame.remove_if(key, idx);
                drop(frame);
                self.fm.enqueue_free_frame(idx);
                return Err(error);
            }
            self.record_load(key, idx);
            return Ok(loaded(frame));
        }

        #[cfg(feature = "hash_spin")]
        unreachable!("hash_spin requires the clock lookup path");
        #[cfg(not(feature = "hash_spin"))]
        match self.page_to_frame.get(key) {
            Some(idx) => {
                let _resolve = pt::time_phase(pt::Phase::Translation);
                hit(idx)
            },
            None => self.load_page(key, busy).map(loaded),
        }
    }

    /// Translation path shared by get_page_for_read and read_page_with.
    fn read_slow_path_guard(&self, key: PageFrameKey) -> Result<FRGuard, MemPoolStatus> {
        let key = key.p_key();
        self.fix_page(
            key,
            MemPoolStatus::FrameReadLatchGrantFailed,
            |idx| {
                let guard = self.fm.resolve_read::<true>(idx)
                    .ok_or_else(|| {
                    self.fm.meta(idx).note_failed_page_latch(key);
                    MemPoolStatus::FrameReadLatchGrantFailed
                })?;
                if guard.page_key()!=Some(key) { pt::set_retry_reason(pt::Wait::Version); return Err(MemPoolStatus::FrameReadLatchGrantFailed);
                }
                let _clock = pt::time_phase(pt::Phase::Common);
                guard.evict_info().update();
                Ok(guard)
            },
            |frame| frame.downgrade(),
        )
    }
}

impl<const EVICTION_BATCH_SIZE: usize> MemPool for BufferPoolClock<EVICTION_BATCH_SIZE> {
    type EP = EvictionPolicyImpl;

    #[cfg(feature = "pt_page_access")]
    fn snapshot_page_access_residency(&self, kind: Life) {
        self.fm.snapshot_page_access_residency(kind);
    }

    #[cfg(feature = "pt_profile_expand")]
    fn start_frame_use_profile(&self) {
        self.fm.start_frame_use_profile();
    }

    #[cfg(feature = "pt_profile_expand")]
    fn frame_use_profile(&self) -> Option<FrameUseStats> {
        Some(self.fm.frame_use_profile())
    }

    fn create_container(&self, _c_key: ContainerKey, _is_temp: bool) -> Result<(), MemPoolStatus> {
        unimplemented!("Create container is not implemented");
    }

    fn drop_container(&self, _c_key: ContainerKey) -> Result<(), MemPoolStatus> {
        unimplemented!("Drop container is not implemented");
    }

    fn create_new_page_for_write(&self, c_key: ContainerKey) -> Result<FWGuard, MemPoolStatus> {
        let _cost_allocinit = crate::page_access_profile::time_phase(crate::page_access_profile::Phase::Common);
        let _macro_timer = macro_profile_scoped(BpMacroOp::CreateNewPage);
        self.stats.inc_new_page();

        let mut victim = self.allocate_frame()?;
        assert!(victim.page_key().is_none());
        assert!(!victim.dirty().load(Ordering::Acquire));

        let container = self.fm.container_manager().get_container(c_key);
        let page_id = container.inc_page_count(1) as PageId;
        let page_key = PageKey::new(c_key, page_id);
        victim.set_id(page_id);
        victim.set_page_key(Some(page_key));
        victim.dirty().store(true, Ordering::Release);
        victim.evict_info().update();
        self.fm.increment_used();
        self.page_to_frame.publish(page_key, victim.frame_id());
        #[cfg(feature = "pt_page_access")]
        life(Life::Create, ProfilePageId::native(page_key), victim.frame_id(), 0);
        #[cfg(feature = "pt_profile_expand")]
        self.fm.record_frame_admission(victim.frame_id());

        Ok(victim)
    }

    fn create_new_pages_for_write(
        &self,
        _c_key: ContainerKey,
        _num_pages: usize,
    ) -> Result<Vec<FWGuard>, MemPoolStatus> {
        unimplemented!("Create new pages for write is not implemented");
    }

    fn is_in_mem(&self, key: PageFrameKey) -> bool {
        #[cfg(not(feature = "no_bp_hint"))]
        {
            let _hint=pt::time_phase(pt::Phase::Validate);
            crate::page_access_profile::light(5); let frame_id = key.frame_id();
            if (frame_id as usize) < self.fm.num_frames()
                && self.fm.meta(frame_id).key() == Some(key.p_key())
            {
                return true;
            }
        }
        self.page_to_frame.get(key.p_key()).is_some()
    }

    fn get_page_keys_in_mem(&self, c_key: ContainerKey) -> Vec<PageFrameKey> {
        self.page_to_frame
            .entries(Some(c_key))
            .into_iter()
            .map(|(key, frame)| PageFrameKey::new_with_frame_id(key.c_key, key.page_id, frame))
            .collect()
    }

    fn get_page_for_write(&self, key: PageFrameKey) -> Result<FWGuard, MemPoolStatus> {
        let _cost_other = crate::page_access_profile::time_phase(crate::page_access_profile::Phase::Other);
        let _macro_timer = macro_profile_scoped(BpMacroOp::GetPageWrite);
        log_debug!("Page write: {}", key);
        self.stats.inc_write_count();

        // Fast path: use hint from caller.
        #[cfg(not(feature = "no_bp_hint"))]
        {
            let _hint=pt::time_phase(pt::Phase::Validate);
            crate::page_access_profile::light(5); let frame_id = key.frame_id();
            if (frame_id as usize) < self.fm.num_frames()
                && self.fm.meta(frame_id).key() == Some(key.p_key())
            {
                if let Some(g) =
                    self.fm.resolve_write::<true>(frame_id, false)
                {
                    if g.page_key() == Some(key.p_key()) {
                        drop(_hint);
                        pt::hint_event(pt::HintEvent::FrameHit);
                        pt::direct_route();
                        g.evict_info().update();
                        g.dirty().store(true, Ordering::Release);
                        #[cfg(any(feature = "pt_profile", feature = "pt_counts"))]
                        self.coverage.hint_hits.fetch_add(1, Ordering::Relaxed);
                        return Ok(g);
                    }
                }
            }
        }

        #[cfg(any(feature = "pt_profile", feature = "pt_counts"))]
        self.coverage.hint_misses.fetch_add(1, Ordering::Relaxed);

        let key = key.p_key();
        let guard = self.fix_page(
            key,
            MemPoolStatus::FrameWriteLatchGrantFailed,
            |idx| {
                let guard = self.fm.resolve_write::<true>(idx, false)
                    .ok_or_else(|| {
                    if EXCLUSIVE_PAGE_TABLE {
                        self.fm.meta(idx).note_failed_page_latch(key);
                    }
                    MemPoolStatus::FrameWriteLatchGrantFailed
                })?;
                if guard.page_key() != Some(key) {
                    return Err(MemPoolStatus::FrameWriteLatchGrantFailed);
                }
                let _clock = pt::time_phase(pt::Phase::Common);
                guard.evict_info().update();
                Ok(guard)
            },
            |frame| frame,
        )?;
        guard.dirty().store(true, Ordering::Release);
        Ok(guard)
    }

    fn get_page_for_read(&self, key: PageFrameKey) -> Result<FRGuard, MemPoolStatus> {
        let _cost_other = crate::page_access_profile::time_phase(crate::page_access_profile::Phase::Other);
        let _macro_timer = macro_profile_scoped(BpMacroOp::GetPageRead);
        log_debug!("Page read: {}", key);
        self.stats.inc_read_count();

        // Fast path: use hint from caller.
        #[cfg(not(feature = "no_bp_hint"))]
        let jump = {
            let _hint = pt::time_phase(pt::Phase::Validate);
            crate::page_access_profile::light(5); let frame_id = key.frame_id();
            if (frame_id as usize) < self.fm.num_frames() {
                if self.fm.meta(frame_id).key() == Some(key.p_key()) {
                    if let Some(g) =
                        self.fm.resolve_read::<true>(frame_id)
                        .filter(|g| g.page_key() == Some(key.p_key()))
                    {
                        drop(_hint);
                        pt::hint_event(pt::HintEvent::FrameHit);
                        pt::direct_route();
                        g.evict_info().update();
                        #[cfg(any(feature = "pt_profile", feature = "pt_counts"))]
                        self.coverage.hint_hits.fetch_add(1, Ordering::Relaxed);
                        return Ok(g);
                    }
                }
                pt::Jump::Hint
            } else {
                pt::Jump::Indirect
            }
        };
        #[cfg(feature = "no_bp_hint")]
        let jump = pt::Jump::Indirect;
        let _=jump;

        #[cfg(any(feature = "pt_profile", feature = "pt_counts"))]
        self.coverage.hint_misses.fetch_add(1, Ordering::Relaxed);

        self.read_slow_path_guard(key)
    }

    /// Callback read mirroring PrediCache/LAPT's `read_page_with`. The fast
    /// path uses the caller-supplied `frame_id` hint embedded in
    /// `PageFrameKey`. Meta/page pointers are hoisted next to the hint check
    /// so the compiler can surface the loads early — the page payload starts
    /// arriving in cache while the meta-key compare resolves.
    #[inline]
    fn read_page_with<F, R>(&self, key: PageFrameKey, f: F) -> Result<R, MemPoolStatus>
    where
        F: FnOnce(&Page) -> R,
        Self: Sized,
    {
        let management = pt::time_phase(pt::Phase::Other);
        let _macro_timer = macro_profile_scoped(BpMacroOp::GetPageRead);
        log_debug!("Page read: {}", key);
        self.stats.inc_read_count();

        // Fast path: use hint from caller.
        #[cfg(not(feature = "no_bp_hint"))]
        {
            let _hint=pt::time_phase(pt::Phase::Validate);
            crate::page_access_profile::light(5); let frame_id = key.frame_id();
            if (frame_id as usize) < self.fm.num_frames() {
                if self.fm.meta(frame_id).key() == Some(key.p_key()) {
                    if let Some(g) =
                        self.fm.resolve_read::<true>(frame_id)
                    {
                        if g.page_key() == Some(key.p_key()) {
                            drop(_hint);
                            pt::hint_event(pt::HintEvent::FrameHit);
                            pt::direct_route();
                            g.evict_info().update();
                            #[cfg(any(feature = "pt_profile", feature = "pt_counts"))]
                            self.coverage.hint_hits.fetch_add(1, Ordering::Relaxed);
                            drop(management);
                            return Ok(f(g.page()));
                        }
                    }
                }
            }
        }

        #[cfg(any(feature = "pt_profile", feature = "pt_counts"))]
        self.coverage.hint_misses.fetch_add(1, Ordering::Relaxed);

        let g = self.read_slow_path_guard(key)?;
        drop(management);
        Ok(f(g.page()))
    }

    fn prefetch_page(&self, _key: PageFrameKey) -> Result<(), MemPoolStatus> {
        Ok(())
    }

    fn flush_all(&self) -> Result<(), MemPoolStatus> {
        self.fm.flush_all()
    }

    fn flush_all_and_reset(&self) -> Result<(), MemPoolStatus> {
        // Translator hook: clear all mappings as frames are swept.
        self.fm.flush_all_and_reset(|pk, idx| {
            self.page_to_frame.remove_if(*pk, idx);
        })
    }

    fn clear_dirty_flags(&self) -> Result<(), MemPoolStatus> {
        self.fm.clear_dirty_flags()
    }

    fn fast_evict(&self, _frame_id: u32) -> Result<(), MemPoolStatus> {
        Ok(())
    }

    unsafe fn stats(&self) -> MemoryStats {
        let new_page = self.stats.new_page();
        let read_count = self.stats.read_count();
        let read_count_waiting_for_write = self.stats.read_request_waiting_for_write_count();
        let write_count = self.stats.write_count();

        let mut num_frames_per_container = BTreeMap::new();
        for i in 0..self.fm.num_frames() {
            if let Some(key) = self.fm.meta(i as u32).key() {
                *num_frames_per_container.entry(key.c_key).or_insert(0) += 1;
            }
        }

        let mut disk_io_per_container = BTreeMap::new();
        for (c_key, (count, file_stats)) in &self.fm.container_manager().get_stats() {
            disk_io_per_container.insert(
                *c_key,
                (
                    *count as i64,
                    file_stats.read_count() as i64,
                    file_stats.write_count() as i64,
                ),
            );
        }
        let (total_created, total_disk_read, total_disk_write) = disk_io_per_container
            .iter()
            .fold((0, 0, 0), |acc, (_, (created, read, write))| {
                (acc.0 + created, acc.1 + read, acc.2 + write)
            });

        MemoryStats {
            bp_num_frames_in_mem: self.fm.num_frames(),
            bp_new_page: new_page,
            bp_read_frame: read_count,
            bp_read_frame_wait: read_count_waiting_for_write,
            bp_write_frame: write_count,
            bp_num_frames_per_container: num_frames_per_container,
            disk_created: total_created as usize,
            disk_read: total_disk_read as usize,
            disk_write: total_disk_write as usize,
            disk_io_per_container,
        }
    }

    unsafe fn reset_stats(&self) {
        self.stats.clear();
    }

    #[cfg(any(feature = "pt_profile", feature = "pt_counts"))]
    fn sample_coverage(&self) -> (u64, u64) {
        let hits = self.coverage.hint_hits.load(Ordering::Relaxed);
        let misses = self.coverage.hint_misses.load(Ordering::Relaxed);
        (hits, hits + misses)
    }

    fn print_profile(&self) {
        #[cfg(any(feature = "pt_profile", feature = "pt_counts"))]
        {
            let hits = self.coverage.hint_hits.load(Ordering::Relaxed);
            let misses = self.coverage.hint_misses.load(Ordering::Relaxed);
            let total = hits + misses;
            let cov = if total == 0 {
                0.0
            } else {
                hits as f64 / total as f64
            };
            println!("\n=== LIPAH-V2 Coverage ===");
            println!(
                "Hint hits:   {:>12}  ({:.1}%)",
                hits,
                hits as f64 / total.max(1) as f64 * 100.0
            );
            println!(
                "Hint misses: {:>12}  ({:.1}%)",
                misses,
                misses as f64 / total.max(1) as f64 * 100.0
            );
            println!(
                "Evictions:   {:>12}",
                self.coverage.evictions.load(Ordering::Relaxed)
            );
            println!(
                "fast_path_coverage: {:.4}  (hits={}, total={})",
                cov, hits, total
            );
        }
    }
}

#[cfg(test)]
impl<const EVICTION_BATCH_SIZE: usize> BufferPoolClock<EVICTION_BATCH_SIZE> {
    /// # Safety
    /// Caller must ensure no other thread is touching the buffer pool.
    unsafe fn run_checks(&self) {
        self.check_all_frames_unlatched();
        self.check_page_to_frame();
        self.check_frame_id_and_page_id_match();
    }

    unsafe fn check_all_frames_unlatched(&self) {
        for i in 0..self.fm.num_frames() {
            self.fm.try_get_write_guard(i as u32, false).unwrap();
        }
    }

    unsafe fn check_page_to_frame(&self) {
        use std::collections::HashMap;
        let mut frame_to_page = HashMap::new();
        for (key, frame) in self.page_to_frame.entries(None) {
            assert!(frame_to_page.insert(frame as usize, key).is_none());
        }
        for i in 0..self.fm.num_frames() {
            let frame = loop {
                if let Some(g) = self.fm.try_get_read_guard(i as u32) {
                    break g;
                }
                std::hint::spin_loop();
            };
            if let Some(pk) = frame_to_page.get(&i) {
                assert_eq!(frame.page_key().unwrap(), *pk);
            } else {
                assert_eq!(frame.page_key(), None);
            }
        }
    }

    unsafe fn check_frame_id_and_page_id_match(&self) {
        for i in 0..self.fm.num_frames() {
            let frame = loop {
                if let Some(g) = self.fm.try_get_read_guard(i as u32) {
                    break g;
                }
                std::hint::spin_loop();
            };
            if let Some(key) = frame.page_key() {
                assert_eq!(key.page_id, frame.get_id());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bp::get_test_bp_clock;

    #[cfg(not(feature = "bp_array"))]
    #[test]
    #[cfg(not(feature = "hash_spin"))]
    fn lookup_shard_lock_scope() {
        use dashmap::try_result::TryResult;

        let bp = get_test_bp_clock::<1>(4);
        let c_key = ContainerKey::new(0, 0);
        let key = bp.create_new_page_for_write(c_key).unwrap().page_frame_key().unwrap();
        let pid = key.p_key().page_id;
        let pages = bp.page_to_frame.containers.get(&c_key).unwrap().clone();
        bp.fix_page(
            key.p_key(),
            MemPoolStatus::FrameReadLatchGrantFailed,
            |idx| {
                assert_eq!(matches!(pages.try_get(&pid), TryResult::Locked), EXCLUSIVE_PAGE_TABLE);
                Ok(bp.fm.try_get_read_guard(idx).unwrap())
            },
            |_| panic!("expected a resident page"),
        ).unwrap();

        bp.read_page_with(key, |_| {
            assert!(matches!(pages.try_get(&pid), TryResult::Present(_)));
        }).unwrap();
    }

    #[test]
    fn test_create_read_write() {
        let bp = get_test_bp_clock::<1>(4);
        let c_key = ContainerKey::new(0, 0);

        let mut g = bp.create_new_page_for_write(c_key).unwrap();
        g[0] = 42;
        let pk = g.page_frame_key().unwrap();
        drop(g);

        let r = bp.get_page_for_read(pk).unwrap();
        assert_eq!(r[0], 42);
    }

    #[test]
    fn test_eviction_and_refault() {
        // 2 frames, 5 pages → force eviction + disk I/O
        let bp = get_test_bp_clock::<1>(2);
        let c_key = ContainerKey::new(0, 0);
        let mut keys = Vec::new();
        for i in 0..5u8 {
            let mut g = bp.create_new_page_for_write(c_key).unwrap();
            g[0] = i;
            keys.push(g.page_frame_key().unwrap());
        }
        for (i, k) in keys.iter().enumerate() {
            let r = bp.get_page_for_read(*k).unwrap();
            assert_eq!(r[0], i as u8);
        }
    }

    #[test]
    fn test_flush_and_reset() {
        let bp = get_test_bp_clock::<1>(3);
        let c_key = ContainerKey::new(0, 0);
        let mut keys = Vec::new();
        for i in 0..6 {
            let mut g = bp.create_new_page_for_write(c_key).unwrap();
            g[0] = i as u8;
            keys.push(g.page_frame_key().unwrap());
        }
        bp.flush_all_and_reset().unwrap();
        for (i, k) in keys.iter().enumerate() {
            let r = bp.get_page_for_read(*k).unwrap();
            assert_eq!(r[0], i as u8);
        }
    }

    #[test]
    fn failed_fault_releases_claim_and_frame() {
        let bp = get_test_bp_clock::<1>(2);
        let c_key = ContainerKey::new(0, 0);
        let missing = PageFrameKey::new(c_key, 100);
        for _ in 0..4 {
            assert!(matches!(
                bp.get_page_for_read(missing),
                Err(MemPoolStatus::FileManagerError(_))
            ));
            assert!(!bp.is_in_mem(missing));
        }
        for _ in 0..2 {
            bp.create_new_page_for_write(c_key).unwrap();
        }
        unsafe { bp.run_checks() };
    }

    #[test]
    fn concurrent_refault_shares_one_resident_frame() {
        let bp = get_test_bp_clock::<1>(4);
        let c_key = ContainerKey::new(0, 0);
        let key = {
            let mut page = bp.create_new_page_for_write(c_key).unwrap();
            page[0] = 42;
            PageFrameKey::new(c_key, page.get_id())
        };
        bp.flush_all_and_reset().unwrap();
        std::thread::scope(|scope| {
            let readers: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| loop {
                        match bp.get_page_for_read(key) {
                            Ok(page) => {
                                assert_eq!(page[0], 42);
                                break page.frame_id();
                            }
                            Err(MemPoolStatus::FrameReadLatchGrantFailed) => std::thread::yield_now(),
                            Err(error) => panic!("unexpected page-fault error: {error:?}"),
                        }
                    })
                })
                .collect();
            for reader in readers {
                let frame = reader.join().unwrap();
                assert_eq!(bp.page_to_frame.get(key.p_key()), Some(frame));
            }
        });
        #[cfg(feature = "stat")]
        assert_eq!(unsafe { bp.stats() }.disk_read, 1);
        unsafe { bp.run_checks() };
    }

    #[test]
    fn test_concurrent_write() {
        use std::sync::Arc;
        let bp = get_test_bp_clock::<1>(10);
        let c_key = ContainerKey::new(0, 0);
        let mut g = bp.create_new_page_for_write(c_key).unwrap();
        g[0] = 0;
        let pk = g.page_frame_key().unwrap();
        drop(g);

        let bp = Arc::new(bp);
        let threads: Vec<_> = (0..3)
            .map(|_| {
                let bp = bp.clone();
                std::thread::spawn(move || {
                    for _ in 0..50u8 {
                        loop {
                            if let Ok(mut g) = bp.get_page_for_write(pk) {
                                g[0] = g[0].wrapping_add(1);
                                break;
                            }
                        }
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let r = bp.get_page_for_read(pk).unwrap();
        assert_eq!(r[0], 150u8);
    }

    #[test]
    fn test_v2_and_frame_latch() {
        use std::thread;
        let db_id = 0;
        let num_frames = 10;
        let bp = get_test_bp_clock::<2>(num_frames);
        let c_key = ContainerKey::new(db_id, 0);
        let frame = bp.create_new_page_for_write(c_key).unwrap();
        let key = frame.page_frame_key().unwrap();
        drop(frame);

        let num_threads = 3;
        let num_iterations = 80;
        thread::scope(|s| {
            for _ in 0..num_threads {
                s.spawn(|| {
                    for _ in 0..num_iterations {
                        loop {
                            if let Ok(mut guard) = bp.get_page_for_write(key) {
                                guard[0] += 1;
                                break;
                            }
                            std::hint::spin_loop();
                        }
                    }
                });
            }
        });
        unsafe {
            bp.run_checks();
        }
        assert!(bp.is_in_mem(key));
        let guard = bp.get_page_for_read(key).unwrap();
        assert_eq!(guard[0], num_threads * num_iterations);
        drop(guard);
        unsafe {
            bp.run_checks();
        }
    }

    #[test]
    fn test_v2_create_new_page_with_checks() {
        let db_id = 0;
        let num_frames = 2;
        let bp = get_test_bp_clock::<1>(num_frames);
        let c_key = ContainerKey::new(db_id, 0);

        let num_traversal = 100;
        let mut count = 0;
        let mut keys = Vec::new();

        for _ in 0..num_traversal {
            let mut guard1 = bp.create_new_page_for_write(c_key).unwrap();
            guard1[0] = count;
            count += 1;
            keys.push(guard1.page_frame_key().unwrap());

            let mut guard2 = bp.create_new_page_for_write(c_key).unwrap();
            guard2[0] = count;
            count += 1;
            keys.push(guard2.page_frame_key().unwrap());
        }

        unsafe {
            bp.run_checks();
        }

        for i in 0..num_traversal {
            let g1 = bp.get_page_for_read(keys[i * 2]).unwrap();
            assert_eq!(g1[0], i as u8 * 2);
            let g2 = bp.get_page_for_read(keys[i * 2 + 1]).unwrap();
            assert_eq!(g2[0], i as u8 * 2 + 1);
        }

        unsafe {
            bp.run_checks();
        }
    }

    #[test]
    fn test_v2_all_frames_latched() {
        let db_id = 0;
        let num_frames = 1;
        let bp = get_test_bp_clock::<1>(num_frames);
        let c_key = ContainerKey::new(db_id, 0);

        let mut g1 = bp.create_new_page_for_write(c_key).unwrap();
        g1[0] = 1;

        // Single frame is latched → must fail.
        let res = bp.create_new_page_for_write(c_key);
        assert_eq!(res.unwrap_err(), MemPoolStatus::CannotEvictPage);

        drop(g1);
        let g2 = bp.create_new_page_for_write(c_key).unwrap();
        drop(g2);
    }

    #[test]
    fn test_v2_clear_frames() {
        let db_id = 0;
        let num_frames = 10;
        let bp = get_test_bp_clock::<2>(num_frames);
        let c_key = ContainerKey::new(db_id, 0);

        let mut keys = Vec::new();
        for i in 0..num_frames * 2 {
            let mut g = bp.create_new_page_for_write(c_key).unwrap();
            g[0] = i as u8;
            keys.push(g.page_frame_key().unwrap());
        }
        unsafe {
            bp.run_checks();
        }

        bp.flush_all_and_reset().unwrap();
        unsafe {
            bp.run_checks();
        }

        for (i, key) in keys.iter().enumerate() {
            let g = bp.get_page_for_read(*key).unwrap();
            assert_eq!(g[0], i as u8);
        }
        unsafe {
            bp.run_checks();
        }
    }

    #[test]
    fn test_v2_clear_frames_durable() {
        use tempfile::TempDir;
        let temp_dir = TempDir::new().unwrap();
        let db_id = 0;
        let num_frames = 10;
        let mut keys = Vec::new();

        {
            let cm =
                Arc::new(crate::container::ContainerManager::new(&temp_dir, false, false).unwrap());
            let bp1 = BufferPoolClock::<2>::new(num_frames, cm).unwrap();
            let c_key = ContainerKey::new(db_id, 0);

            for i in 0..num_frames * 10 {
                let mut g = bp1.create_new_page_for_write(c_key).unwrap();
                g[0] = i as u8;
                keys.push(g.page_frame_key().unwrap());
            }
            unsafe {
                bp1.run_checks();
            }

            bp1.flush_all_and_reset().unwrap();
            unsafe {
                bp1.run_checks();
            }
        }

        {
            let cm =
                Arc::new(crate::container::ContainerManager::new(&temp_dir, false, false).unwrap());
            let bp2 = BufferPoolClock::<2>::new(num_frames, cm).unwrap();
            for (i, key) in keys.iter().enumerate() {
                let g = bp2.get_page_for_read(*key).unwrap();
                assert_eq!(g[0], i as u8);
            }
            unsafe {
                bp2.run_checks();
            }
        }
    }

    #[test]
    fn test_v2_stats() {
        // Mirrors the original test_bpc_stats: exercises the stats API without
        // asserting concrete counts (counters are gated behind feature = "stat").
        let db_id = 0;
        let num_frames = 1;
        let bp = get_test_bp_clock::<1>(num_frames);
        let c_key = ContainerKey::new(db_id, 0);

        let key_1 = {
            let mut g = bp.create_new_page_for_write(c_key).unwrap();
            g[0] = 1;
            g.page_frame_key().unwrap()
        };
        let _ = unsafe { bp.stats() };

        let key_2 = {
            let mut g = bp.create_new_page_for_write(c_key).unwrap();
            g[0] = 2;
            g.page_frame_key().unwrap()
        };
        let _ = unsafe { bp.stats() };

        {
            let g = bp.get_page_for_read(key_1).unwrap();
            assert_eq!(g[0], 1);
        }
        let _ = unsafe { bp.stats() };

        {
            let g = bp.get_page_for_read(key_2).unwrap();
            assert_eq!(g[0], 2);
        }
        let _ = unsafe { bp.stats() };
    }
}
