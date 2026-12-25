// One bucket per hash range. No bucket guard may cross eviction or disk I/O.
use super::mem_pool_trait::{ContainerKey, PageKey};
use crate::page_access_profile as pt;
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard, TryLockError, TryLockResult};

type Chain = Vec<(PageKey, u32)>;

fn spin<T>(mut acquire: impl FnMut() -> TryLockResult<T>) -> T {
    match acquire() {
        Ok(guard) => return guard,
        Err(TryLockError::Poisoned(_)) => panic!("poisoned spin bucket"),
        Err(TryLockError::WouldBlock) => {}
    }
    let _wait = pt::mapping_contention();
    loop {
        std::hint::spin_loop();
        match acquire() {
            Ok(guard) => return guard,
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Poisoned(_)) => panic!("poisoned spin bucket"),
        }
    }
}

pub(super) struct SpinTable {
    buckets: Box<[RwLock<Chain>]>,
    hasher: RandomState,
    #[cfg(feature = "pt_page_access")]
    capacity: Option<std::sync::atomic::AtomicUsize>,
}

fn find(chain: &Chain, key: PageKey) -> Option<u32> {
    chain.iter().find(|(page, _)| *page == key).map(|&(_, frame)| frame)
}

impl SpinTable {
    pub(super) fn new(frames: usize) -> Self {
        let _create = pt::time_phase(pt::Phase::Mapping);
        let count = (2 * frames).next_power_of_two();
        Self {
            buckets: (0..count)
                .map(|_| RwLock::default())
                .collect(),
            hasher: RandomState::new(),

            #[cfg(feature = "pt_page_access")]
            capacity: (
                std::env::var("TPCC_PAGE_STATS").as_deref()
                    != Ok("off")
            ).then(Default::default),
        }
    }

    fn bucket(&self, key: PageKey) -> &RwLock<Chain> {
        &self.buckets[self.hasher.hash_one(key) as usize & (self.buckets.len() - 1)]
    }

    pub(super) fn reader(&self, key: PageKey) -> RwLockReadGuard<'_, Chain> {
        let bucket = self.bucket(key);
        spin(|| bucket.try_read())
    }

    pub(super) fn writer(&self, key: PageKey) -> RwLockWriteGuard<'_, Chain> {
        let bucket = self.bucket(key);
        spin(|| bucket.try_write())
    }

    pub(super) fn lookup(
        chain: &Chain,
        key: PageKey,
    ) -> Option<u32> {
        let _resolve = pt::time_phase(pt::Phase::Translation);
        find(chain, key)
    }

    pub(super) fn push(
        &self,
        chain: &mut Chain,
        key: PageKey,
        frame: u32,
    ) {
        #[cfg(feature = "pt_page_access")]
        let before = chain.capacity();

        chain.push((key, frame));

        #[cfg(feature = "pt_page_access")]
        if chain.capacity() != before {
            if let Some(total) = &self.capacity {
                let _stats = pt::time_phase(pt::Phase::Other);

                total.fetch_add(
                    chain.capacity() - before,
                    std::sync::atomic::Ordering::Relaxed,
                );
            }
        }
    }

    pub(super) fn get(&self, key: PageKey) -> Option<u32> {
        let _time = pt::time_phase(pt::Phase::Mapping);
        let chain = self.reader(key);
        Self::lookup(&chain, key)
    }

    pub(super) fn publish(&self, key: PageKey, frame: u32) {
        let _time = pt::time_phase(pt::Phase::Mapping);
        let mut chain = self.writer(key);
        assert!(find(&chain, key).is_none(), "duplicate new page");
        self.push(&mut chain, key, frame);
    }

    pub(super) fn remove_if(&self, key: PageKey, frame: u32) -> bool {
        let _time = pt::time_phase(pt::Phase::Mapping);
        let mut chain = self.writer(key);
        if let Some(i) = chain.iter().position(|entry| *entry == (key, frame)) {
            chain.swap_remove(i);
            return true;
        }
        false
    }

    pub(super) fn entries(&self, container: Option<ContainerKey>) -> Vec<(PageKey, u32)> {
        let mut out = Vec::new();
        for bucket in &self.buckets {
            let chain = spin(|| bucket.try_read());
            out.extend(chain.iter().copied().filter(|(k, _)| container.is_none_or(|c| c == k.c_key)));
        }
        out
    }

    #[cfg(feature = "pt_page_access")]
    pub(super) fn space_counts(&self, space: &mut pt::Space) {
        space.map = std::mem::size_of_val(&*self.buckets);
        if let Some(total) = &self.capacity {
            space.map += total.load(
                std::sync::atomic::Ordering::Relaxed
            ) * std::mem::size_of::<(PageKey, u32)>();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_read_excludes_writer_and_conditional_remove_handles_collisions() {
        let table = SpinTable::new(1);
        let c = ContainerKey::new(0, 1);
        let key = PageKey::new(c, 1);
        let collision = (2..).map(|i| PageKey::new(c, i))
            .find(|k| std::ptr::eq(table.bucket(*k), table.bucket(key))).unwrap();
        table.publish(key, 3);
        table.publish(collision, 4);
        let reader = table.reader(key);
        assert!(table.bucket(collision).try_read().is_ok());
        assert!(table.bucket(collision).try_write().is_err());
        drop(reader);
        assert!(!table.remove_if(key, 4));
        assert!(table.remove_if(key, 3));
        assert_eq!(table.get(collision), Some(4));
    }
}
