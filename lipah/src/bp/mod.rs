#[cfg(feature = "lean_backend")]
pub mod lean;
#[cfg(feature = "bp_array")]
mod array_page_map;
mod buffer_pool;
#[cfg(feature = "hash_spin")]
mod hash_spin;
mod buffer_pool_clock;
mod eviction_policy;
mod frame_guards;
#[cfg(feature = "pt_profile_expand")]
mod frame_use;
pub(crate) mod frame_manager;
pub(crate) mod hash;
mod in_mem_pool;
pub(crate) mod mmap_array;
mod macro_profile;
pub mod mem_pool_trait;
pub mod optimistic_page_map;
pub mod predicache;
mod resident_set;
mod vmcache;

use std::sync::Arc;

pub use buffer_pool::BufferPool;
pub use buffer_pool_clock::BufferPoolClock;
pub use eviction_policy::EvictionPolicy;
pub use frame_guards::{FrameReadGuard, FrameWriteGuard};
#[cfg(feature = "pt_profile_expand")]
pub use frame_use::FrameUseStats;
pub use in_mem_pool::InMemPool;
pub use macro_profile::reset as reset_macro_profile;
pub use mem_pool_trait::{
    ContainerId, ContainerKey, DatabaseId, MemPool, MemPoolStatus, PageFrameKey,
};
pub use predicache::{set_promote_probs as pt_set_promote_probs, PrediCache};
pub use vmcache::VMCachePool;

use crate::{container::ContainerManager, random::gen_random_pathname};

pub fn get_test_bp(num_frames: usize) -> Arc<BufferPool> {
    let base_dir = gen_random_pathname(Some("test_bp_direct"));
    let cm = Arc::new(ContainerManager::new(base_dir, true, true).unwrap());
    Arc::new(BufferPool::new(num_frames, cm).unwrap())
}

pub fn get_test_bp_with_kpc(num_frames: usize) -> Arc<BufferPool> {
    let base_dir = gen_random_pathname(Some("test_bp_with_kpc"));
    let cm = Arc::new(ContainerManager::new(base_dir, false, true).unwrap());
    Arc::new(BufferPool::new(num_frames, cm).unwrap())
}

pub fn get_test_vmcache<const IS_SMALL: bool, const EVICTION_BATCH_SIZE: usize>(
    num_frames: usize,
) -> Arc<VMCachePool<IS_SMALL, EVICTION_BATCH_SIZE>> {
    let base_dir = gen_random_pathname(Some("test_bp_direct"));
    let cm = Arc::new(ContainerManager::new(base_dir, true, true).unwrap());
    Arc::new(VMCachePool::<IS_SMALL, EVICTION_BATCH_SIZE>::new(num_frames, cm).unwrap())
}

pub fn get_test_bp_clock<const EVICTION_BATCH_SIZE: usize>(
    num_frames: usize,
) -> Arc<BufferPoolClock<EVICTION_BATCH_SIZE>> {
    let base_dir = gen_random_pathname(Some("test_bp_clock_direct"));
    let cm = Arc::new(ContainerManager::new(base_dir, true, true).unwrap());
    Arc::new(BufferPoolClock::<EVICTION_BATCH_SIZE>::new(num_frames, cm).unwrap())
}

pub fn get_test_predicache(num_frames: usize) -> Arc<PrediCache> {
    let base_dir = gen_random_pathname(Some("test_pt_direct"));
    let cm = Arc::new(ContainerManager::new(base_dir, true, true).unwrap());
    Arc::new(PrediCache::new(num_frames, cm).unwrap())
}

pub fn get_in_mem_pool() -> Arc<InMemPool> {
    Arc::new(InMemPool::new())
}
pub mod prelude {
    pub use super::{
        get_in_mem_pool, get_test_bp, get_test_predicache, BufferPool, ContainerId, ContainerKey,
        DatabaseId, FrameReadGuard, FrameWriteGuard, InMemPool, MemPool,
        MemPoolStatus, PageFrameKey, PrediCache,
    };
}

pub const CLOCK_TARGET: usize = 64;

#[derive(Default)]
pub(super) struct ClockGate(std::sync::Mutex<()>);

impl ClockGate {
    fn enter(&self, n:usize, used:impl Fn()->usize)
        -> Option<std::sync::MutexGuard<'_, ()>> {
        let high = || used() as u128 * 20 > n as u128 * 19;

        if !high() {
            return None;
        }

        let guard = match self.0.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::WouldBlock)
                if used() < n => return None,
            _ => {
                let _w = crate::page_access_profile::wait(
                    crate::page_access_profile::Wait::FreeFrame
                );
                self.0.lock().unwrap()
            }
        };

        high().then_some(guard)
    }
}
