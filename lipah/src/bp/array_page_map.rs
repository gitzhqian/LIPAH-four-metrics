use std::{
    cell::RefCell,
    sync::{
        atomic::{AtomicU32, AtomicU64, Ordering},
        Arc,
    },
};

use dashmap::DashMap;
use crate::page_access_profile as pt;

use super::mem_pool_trait::{ContainerKey, PageKey};
use super::buffer_pool_clock::{directory_entry, directory_get};

pub(super) const EMPTY: u32 = u32::MAX;
pub(super) const LOADING: u32 = u32::MAX - 1;
const SEGMENT_SIZE: usize = 1024;

type SegmentKey = (ContainerKey, u32);
struct Segment {
    slots: [AtomicU32; SEGMENT_SIZE],
    #[cfg(feature="pt_page_access")]
    seen: Option<[AtomicU64; SEGMENT_SIZE/64]>,
}
impl std::ops::Deref for Segment {
    type Target=[AtomicU32; SEGMENT_SIZE];
    fn deref(&self)->&Self::Target { &self.slots }
}

struct CachedSegment {
    map_id: u64,
    key: SegmentKey,
    segment: Arc<Segment>,
}

static NEXT_MAP_ID: AtomicU64 = AtomicU64::new(0);
thread_local! {
    static LAST_SEGMENT: RefCell<Option<CachedSegment>> = const { RefCell::new(None) };
}

pub(super) struct ArrayPageMap {
    id: u64,
    segments: DashMap<SegmentKey, Arc<Segment>>,
    #[cfg(feature="pt_page_access")]
    ever: AtomicU64,
    #[cfg(feature="pt_page_access")]
    track_seen: bool,
}

impl ArrayPageMap {
    pub(super) fn claim_empty(&self, key: PageKey) -> Result<u32, u32> {
        self.with_mapping_slot(key, true, |segment, index| {
            let r=segment[index].compare_exchange(EMPTY,LOADING,Ordering::AcqRel,Ordering::Acquire);
            if r.is_ok(){pt::light(1)}
            r
        }).expect("a creating lookup always supplies a slot")
    }

    pub(super) fn publish_space_slot(&self, key: PageKey, frame: u32) {
        self.with_mapping_slot(key, true, |segment, index| {
            #[cfg(feature = "pt_page_access")]
            if let Some(seen) = &segment.seen {
                let _history = pt::time_phase(pt::Phase::Other);
                let bit = 1u64 << (index % 64);
                if seen[index / 64].fetch_or(bit, Ordering::Relaxed) & bit == 0 {
                    self.ever.fetch_add(1, Ordering::Relaxed);
                }
            }
            crate::page_access_profile::light(1); segment[index].store(frame, Ordering::Release);
        }).expect("a creating lookup always supplies a slot");
    }
#[cfg(feature="pt_page_access")]
    pub(super) fn space_counts(&self,s:&mut pt::Space) {
        s.map=pt::dash_bytes(&self.segments);
        s.segments=self.segments.len();
        s.ever=self.ever.load(Ordering::Relaxed) as usize;
        s.map+=s.segments*(SEGMENT_SIZE*std::mem::size_of::<AtomicU32>()+2*std::mem::size_of::<usize>());
    }
    pub(super) fn new() -> Self {
        let id = NEXT_MAP_ID
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .expect("array page map identifiers exhausted");
        Self {
            id,
            segments: DashMap::new(),
            #[cfg(feature="pt_page_access")]
            ever:AtomicU64::new(0),
            #[cfg(feature="pt_page_access")]
            track_seen: std::env::var("TPCC_PAGE_STATS").as_deref() != Ok("off"),
        }
    }

    fn split_key(key: PageKey) -> (SegmentKey, usize) {
        (
            (key.c_key, key.page_id / SEGMENT_SIZE as u32),
            (key.page_id % SEGMENT_SIZE as u32) as usize,
        )
    }

    fn cache_segment(&self, key: SegmentKey, segment: &Arc<Segment>) {
        let _ = LAST_SEGMENT.try_with(|cache| {
            crate::page_access_profile::light(7); *cache.borrow_mut() = Some(CachedSegment {
                map_id: self.id,
                key,
                segment: Arc::clone(segment),
            });
        });
    }

    fn with_cached<R>(&self, key: SegmentKey, read: impl FnOnce(&Arc<Segment>) -> R) -> Option<R> {
        LAST_SEGMENT
            .try_with(|cache| {
                let cache = cache.borrow();
                let entry = cache.as_ref()?;
                if entry.map_id == self.id && entry.key == key {
                    Some(read(&entry.segment))
                } else {
                    None
                }
            })
            .ok()
            .flatten()
    }

    fn lookup_segment(&self, key: SegmentKey) -> Option<Arc<Segment>> {
        crate::page_access_profile::light(6); let segment = Arc::clone(directory_get(&self.segments, &key)?.value());
        self.cache_segment(key, &segment);
        Some(segment)
    }

    fn find_segment(&self, key: SegmentKey) -> Option<Arc<Segment>> {
        self.with_cached(key, Arc::clone).or_else(|| self.lookup_segment(key))
    }

    // Charge directory lookup, TLS entry replacement and owned Arc acquisition
    // Segment lookup and Arc management belong to Mapping.
    fn with_mapping_slot<R>(&self, key: PageKey, create: bool,
                            update: impl FnOnce(&Segment, usize) -> R) -> Option<R> {
        let (group, index) = Self::split_key(key);
        let _directory = pt::time_phase(pt::Phase::Mapping);
        let segment = match self.find_segment(group) {
            Some(segment) => segment,
            None if create => {
                crate::page_access_profile::light(6); let entry = directory_entry(&self.segments, group).or_insert_with(|| {
                    let _alloc = pt::time_phase(pt::Phase::Alloc);
                    crate::page_access_profile::light(0); Arc::new(Segment {
                        slots: std::array::from_fn(|_| AtomicU32::new(EMPTY)),
                        #[cfg(feature = "pt_page_access")]
                        seen: self.track_seen.then(|| std::array::from_fn(|_| AtomicU64::new(0))),
                    })
                });
                let segment = Arc::clone(entry.value());
                self.cache_segment(group, &segment);
                segment
            }
            None => return None,
        };
        Some(update(&segment, index))
    }

    pub(super) fn get(&self, key: PageKey) -> Option<u32> {
        crate::page_access_profile::light(4); let _cost_translation = crate::page_access_profile::time_phase(crate::page_access_profile::Phase::Translation);
        let (group, index) = Self::split_key(key);
        // A cached read borrows the thread's segment without touching the
        // shared Arc reference count on the translation hot path.
        let read_slot = |segment: &Arc<Segment>| {
            segment[index].load(Ordering::Acquire)
        };
        let frame = match self.with_cached(group, read_slot) {
            Some(frame) => frame,
            None => {
        let _directory = pt::time_phase(pt::Phase::Mapping);
                let segment = self.lookup_segment(group)?;
                let _translation = pt::time_phase(pt::Phase::Translation);
                read_slot(&segment)
            }
        };
        (frame < LOADING).then_some(frame)
    }

    pub(super) fn remove_if(&self, key: PageKey, frame: u32) -> bool {
        let _cost_mappingremove = crate::page_access_profile::time_phase(crate::page_access_profile::Phase::Mapping);
        frame != EMPTY && self.with_mapping_slot(key, false, |segment, index| {
            let ok=segment[index].compare_exchange(frame,EMPTY,Ordering::AcqRel,Ordering::Acquire).is_ok();
            if ok {pt::light(1)}
            ok
        }).unwrap_or(false)
    }

    // Quiesce updates when a consistent snapshot across segments is required.
    pub(super) fn entries(&self, container: Option<ContainerKey>) -> Vec<(PageKey, u32)> {
        let mut entries = Vec::new();
        for segment in &self.segments {
            let (c_key, group) = *segment.key();
            if container.is_some_and(|wanted| wanted != c_key) {
                continue;
            }
            let first_page = group * SEGMENT_SIZE as u32;
            for (index, slot) in segment.value().iter().enumerate() {
                let frame = slot.load(Ordering::Acquire);
                if frame < LOADING {
                    entries.push((PageKey::new(c_key, first_page + index as u32), frame));
                }
            }
        }
        entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "pt_page_access")]
    #[test]
    fn optional_seen_history_does_not_change_mapping() {
        for track in [false, true] {
            let mut map = ArrayPageMap::new();
            map.track_seen = track;
            let key = PageKey::new(ContainerKey::new(0, 1), 12);
            for frame in [5, 6] {
                assert_eq!(map.claim_empty(key), Ok(EMPTY));
                map.publish_space_slot(key, frame);
                assert_eq!(map.get(key), Some(frame));
                assert!(map.remove_if(key, frame));
            }
            let segment = map.lookup_segment(ArrayPageMap::split_key(key).0).unwrap();
            assert_eq!(segment.seen.as_ref().map(|s| s[0].load(Ordering::Relaxed)),
                       track.then_some(1 << 12));
            assert_eq!(map.ever.load(Ordering::Relaxed), u64::from(track));
        }
    }

    #[test]
    fn sparse_groups_and_container_prefixes_are_independent() {
        let map = ArrayPageMap::new();
        let container = ContainerKey::new(0, 1);
        let keys = [
            PageKey::new(container, SEGMENT_SIZE as u32 - 1),
            PageKey::new(container, SEGMENT_SIZE as u32),
            PageKey::new(container, u32::MAX),
            PageKey::new(ContainerKey::new(0, 2), SEGMENT_SIZE as u32),
        ];
        for (i, key) in keys.into_iter().enumerate() {
            assert_eq!(map.get(key), None);
            assert_eq!(map.claim_empty(key), Ok(EMPTY));
            assert_eq!(map.get(key), None);
            map.publish_space_slot(key, i as u32);
        }
        for (i, key) in keys.into_iter().enumerate() {
            assert_eq!(map.get(key), Some(i as u32));
        }
        assert_eq!(map.segments.len(), 4);
        assert_eq!(map.entries(Some(container)).len(), 3);
        assert!(!map.remove_if(keys[1], 0));
        assert!(map.remove_if(keys[1], 1));
        assert_eq!(map.get(keys[1]), None);
        assert_eq!(ArrayPageMap::new().get(keys[0]), None);
    }
}
