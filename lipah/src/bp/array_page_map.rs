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
    seen: [AtomicU64; SEGMENT_SIZE/64],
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
}

pub(super) struct ArraySlot {
    segment: Arc<Segment>,
    index: usize,
}

impl ArraySlot {
    pub(super) fn compare_exchange(&self, old: u32, new: u32) -> Result<u32, u32> {
        self.segment[self.index].compare_exchange(old, new, Ordering::AcqRel, Ordering::Acquire)
    }

    pub(super) fn store(&self, value: u32) {
        self.segment[self.index].store(value, Ordering::Release);
    }
}

impl ArrayPageMap {
    pub(super) fn publish_space_slot(&self,key:PageKey,frame:u32) {
        let slot=self.slot(key);
        #[cfg(feature="pt_page_access")]
        {
            let bit=1u64<<(slot.index%64);
            if slot.segment.seen[slot.index/64].fetch_or(bit,Ordering::Relaxed)&bit==0 {
                self.ever.fetch_add(1,Ordering::Relaxed);
            }
        }
        slot.store(frame);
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
            *cache.borrow_mut() = Some(CachedSegment {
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
        let segment = Arc::clone(directory_get(&self.segments, &key)?.value());
        self.cache_segment(key, &segment);
        Some(segment)
    }

    fn find_segment(&self, key: SegmentKey) -> Option<Arc<Segment>> {
        self.with_cached(key, Arc::clone).or_else(|| self.lookup_segment(key))
    }

    pub(super) fn slot(&self, key: PageKey) -> ArraySlot {
        let (group, index) = Self::split_key(key);
        let segment = self.find_segment(group).unwrap_or_else(|| {
            let _allocate=pt::time_phase(pt::Phase::Alloc);
            let entry = directory_entry(&self.segments, group)
                .or_insert_with(|| Arc::new(Segment {slots:std::array::from_fn(|_| AtomicU32::new(EMPTY)),
                #[cfg(feature="pt_page_access")] seen:std::array::from_fn(|_|AtomicU64::new(0))}));
            let segment = Arc::clone(entry.value());
            self.cache_segment(group, &segment);
            segment
        });
        ArraySlot { segment, index }
    }

    pub(super) fn get(&self, key: PageKey) -> Option<u32> {
        let _cost_translation = crate::page_access_profile::time_phase(crate::page_access_profile::Phase::Translation);
        let (group, index) = Self::split_key(key);
        // A cached read borrows the thread's segment without touching the
        // shared Arc reference count on the translation hot path.
        let read_slot = |segment: &Arc<Segment>| {
            segment[index].load(Ordering::Acquire)
        };
        let frame = match self.with_cached(group, read_slot) {
            Some(frame) => frame,
            None => read_slot(&self.lookup_segment(group)?),
        };
        (frame < LOADING).then_some(frame)
    }

    pub(super) fn remove_if(&self, key: PageKey, frame: u32) -> bool {
        let _cost_mappingremove = crate::page_access_profile::time_phase(crate::page_access_profile::Phase::Mapping);
        let (group, index) = Self::split_key(key);
        frame != EMPTY
            && self.find_segment(group).is_some_and(|segment| {
                ArraySlot { segment, index }
                    .compare_exchange(frame, EMPTY)
                    .is_ok()
            })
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
            let slot = map.slot(key);
            assert_eq!(slot.compare_exchange(EMPTY, LOADING), Ok(EMPTY));
            assert_eq!(map.get(key), None);
            slot.store(i as u32);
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
