use super::node::{self, COOL, PID};
use super::Mode;
use crate::bp::{
    buffer_pool_clock::{directory_entry, PageToFrame},
    eviction_policy::{ClockEvictionPolicy as Clock, EvictionPolicy},
    frame_guards::FrameMeta,
    frame_manager::FrameManager,
    mem_pool_trait::PageKey,
    ContainerKey, FrameReadGuard, FrameWriteGuard,
};
use crate::{
    container::ContainerManager,
    page::Page,
    page_access_profile::{self as pt, Life, Phase, Wait},
};
use dashmap::{mapref::entry::Entry, DashMap};
use std::{
    cell::RefCell,
    collections::HashMap,
    io,
    mem::size_of,
    sync::{
        atomic::{
            AtomicBool, AtomicU32, AtomicU64,
            Ordering::{AcqRel, Acquire, Relaxed, Release},
        },
        Arc, Condvar, Mutex, MutexGuard,
    },
    thread,
};

const BUSY: u32 = u32::MAX;
pub(super) const ROOT: u32 = u32::MAX;
type Read = FrameReadGuard<Clock>;
type Write = FrameWriteGuard<Clock>;
#[derive(Default)]
struct State {
    pins: AtomicU32,
    parent: AtomicU32,
    children: AtomicU32,
    cool: AtomicBool,
}
#[derive(Default)]
struct Flight {
    done: Mutex<bool>,
    wake: Condvar,
}
pub struct Pool {
    #[cfg(test)]
    reads: AtomicU64,
    trees: AtomicU32,
    frames: FrameManager<Clock>,
    state: Box<[State]>,
    directory: Option<PageToFrame>,
    links: Mutex<()>,
    flights: DashMap<PageKey, Arc<Flight>>,
}
pub(super) struct Pin<'a> {
    pub pool: &'a Pool,
    pub id: u32,
    pending: RefCell<Option<pt::FixScope>>,
}
impl Pin<'_> {
    pub fn key(&self) -> PageKey {
        self.pool.frames.meta(self.id).key().unwrap()
    }
    pub fn read(&self) -> Read {
        let g = self.pool.read(self.id);
        self.finish(&g);
        g
    }
    pub fn write(&self) -> Write {
        let g = self.pool.write(self.id);
        self.finish(&g);
        g
    }
    fn finish(&self, g:&Page) {
        if let Some(f) = self.pending.borrow_mut().take() {
            f.finish_node(pt::PageId::native(self.key()), || node::level(g)==0)
        }
    }
}
impl Drop for Pin<'_> {
    fn drop(&mut self) {
        let free = self.pool.frames.meta(self.id).key().is_none();
        if self.pool.state[self.id as usize].pins.fetch_sub(1, AcqRel) == 1 && free {
            self.pool.frames.enqueue_free_frame(self.id)
        }
    }
}
pub(super) struct ScanPin {
    pool: Arc<Pool>,
    id: u32,
}

impl ScanPin {
    pub fn keep(pool: &Arc<Pool>, p:&Pin<'_>) -> Self {
        assert!(
            std::ptr::eq(p.pool, pool.as_ref())
            && pool.pin(p.id)
        );

        Self {
            pool:pool.clone(),
            id:p.id
        }
    }

    pub fn read(&self) -> Read {
        self.pool.read(self.id)
    }

    pub fn borrow_pin(&self) -> Pin<'_> {
        assert!(self.pool.pin(self.id));

        Pin {
            pool:&self.pool,
            id:self.id,
            pending:RefCell::new(None)
        }
    }
}

impl Drop for ScanPin {
    fn drop(&mut self) {
        // Serialize last-pin release with a concurrent merge.
        let _cost = pt::time_phase(Phase::Reference);
        let _links = held(&self.pool.links);

        drop(Pin {
            pool:&self.pool,
            id:self.id,
            pending:RefCell::new(None)
        });
    }
}

fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.try_lock().unwrap_or_else(|_| {
        let _w = pt::wait(Wait::Lock);
        m.lock().unwrap()
    })
}
impl Pool {
    pub fn new(n: usize, cm: Arc<ContainerManager>, mode: Mode) -> io::Result<Self> {
        if n < 12 || n >= BUSY as usize {
            return Err(io::Error::other("Lean pool requires 12..u32::MAX frames"));
        }
        let frames = FrameManager::new(n, cm).map_err(|e| io::Error::other(format!("{e:?}")))?;
        Ok(Self {
            #[cfg(test)]
            reads: AtomicU64::new(0),
            trees: AtomicU32::new(0),
            frames,
            state: (0..n).map(|_| State::default()).collect(),
            directory: (mode == Mode::Pid).then(PageToFrame::new),
            links: Mutex::new(()),
            flights: DashMap::new(),
        })
    }
    pub fn cm(&self) -> &ContainerManager {
        self.frames.container_manager()
    }
    pub fn len(&self) -> usize {
        self.state.len()
    }
    pub(super) fn set_trees(&self, n: usize) {
        self.trees.store(n as u32, Relaxed)
    }
    pub(super) fn tracked_parts(&self) -> pt::Space {
        let mut space = self.frames.space_base();
        // Both layouts allocate parent and child counters in State.
        // The tagged child word replaces a PID in place, with no extra page bytes.
        space.reverse = self.len() * 2 * size_of::<AtomicU32>();
        space.map = space.reverse + self.directory.as_ref().map_or(0, PageToFrame::slot_bytes);
        space.desc += self.len() * size_of::<State>() - space.reverse;
        space.inflight = super::map_bytes(&self.flights)
            + self.flights.len() * (size_of::<Flight>() + 2 * size_of::<usize>());
        space.aux += space.inflight + self.trees.load(Relaxed) as usize
            * (size_of::<super::tree::Tree>() + 2 * size_of::<usize>());
        space
    }
    pub(super) fn index_for_catalog(&self) -> HashMap<(u16, u32), u32> {
        (0..self.len() as u32)
            .filter_map(|id| {
                self.frames
                    .meta(id)
                    .key()
                    .map(|k| ((k.c_key.c_id(), k.page_id), id))
            })
            .collect()
    }
    pub(super) fn copy_for_catalog(&self, id: u32) -> Box<Page> {
        self.canonical(&self.read(id))
    }
    fn read(&self, i: u32) -> Read {
        if let Some(g) = self.frames.try_get_read_guard(i) {
            return g;
        }
        let _w = pt::wait(Wait::Lock);
        loop {
            if let Some(g) = self.frames.try_get_read_guard(i) {
                return g;
            }
            thread::yield_now()
        }
    }
    fn write(&self, i: u32) -> Write {
        if let Some(g) = self.frames.try_get_write_guard(i, false) {
            return g;
        }
        let _w = pt::wait(Wait::Lock);
        loop {
            if let Some(g) = self.frames.try_get_write_guard(i, false) {
                return g;
            }
            thread::yield_now()
        }
    }
    fn tag(&self, id: u32) -> u64 {
        self.frames.metas.get_ptr(id as usize).addr() as u64
    }
    fn id(&self, tag: u64) -> u32 {
        // Address arithmetic stays inside the stable descriptor arena. Disk tags
        // are validated on ingress and never dereferenced as process pointers.
        let delta = ((tag & !COOL) as usize)
            .checked_sub(self.tag(0) as usize)
            .unwrap();
        let i = delta / size_of::<FrameMeta<Clock>>();
        assert!(i < self.len() && self.tag(i as u32) == tag & !COOL);
        i as u32
    }
    fn pin(&self, id: u32) -> bool {
        self.state[id as usize]
            .pins
            .fetch_update(AcqRel, Acquire, |v| (v < BUSY - 1).then(|| v + 1))
            .is_ok()
    }
    fn unpin(&self, id: u32) {
        self.state[id as usize].pins.fetch_sub(1, Release);
    }
    fn set_parent_edge(&self, parent: u32, key: PageKey, id: u32, new: u64) {
        if self.directory.is_some() || parent == ROOT {
            return;
        }
        let _r = pt::time_phase(Phase::Reference);
        let mut p = self.write(parent);
        let old = self.tag(id);
        let slot = (0..=node::count(&p))
            .find(|&i| node::edge(&p, i) & !COOL == old)
            .expect("resident child has no incoming Swip");
        debug_assert_eq!(self.frames.meta(id).key(), Some(key));
        crate::page_access_profile::light(2); node::set_edge(&mut p, slot, new);
    }
    fn reclaim(&self, id: u32) -> io::Result<bool> {
        let st = &self.state[id as usize];
        let Some(key) = self.frames.meta(id).key() else {
            return Ok(false);
        };
        if st.parent.load(Acquire) == ROOT || st.children.load(Acquire) != 0 {
            return Ok(false);
        }
        {
            let _ref = pt::time_phase(Phase::Reference);
            let _links = held(&self.links);
            if self.frames.meta(id).key() != Some(key)
                || st.parent.load(Acquire) == ROOT
                || st.children.load(Acquire) != 0
                || st.pins.compare_exchange(0, BUSY, AcqRel, Acquire).is_err()
            {
                return Ok(false);
            }
            let m = self.frames.meta(id);
            if {
                let _clock = pt::time_phase(Phase::Common);
                m.evict_info.score() != 0
            } {
                let _clock = pt::time_phase(Phase::Common);
                m.evict_info.reset();
                st.pins.store(0, Release);
                return Ok(false);
            }
            if !st.cool.swap(true, AcqRel) {
                self.set_parent_edge(st.parent.load(Relaxed), key, id, self.tag(id) | COOL);
                pt::lean_event(1);
                st.pins.store(0, Release);
                return Ok(false);
            }
        }
        // Reserved, childless, and unpinned. A concurrent split may reparent
        // the victim, so validate the current incoming edge after writeback.
        if let Err(e) = self.flush_one(id) {
            st.pins.store(0, Release);
            return Err(e);
        }
        let edge = pt::time_phase(Phase::Reference);
        let _links = held(&self.links);
        let parent = st.parent.load(Acquire);
        self.set_parent_edge(parent, key, id, PID | u64::from(key.page_id));
        if let Some(d) = &self.directory {
            assert!(d.remove_if(key, id));
        }
        self.state[parent as usize].children.fetch_sub(1, Relaxed);
        let g = self.write(id);
        drop(edge);
        pt::life(Life::Evict, pt::PageId::native(key), id, 0);
        pt::lean_event(3);
        g.set_page_key(None);
        self.frames.decrement_used();
        st.cool.store(false, Relaxed);
        st.pins.store(0, Release);
        drop(g);
        self.frames.enqueue_free_frame(id);
        Ok(true)
    }
    pub fn blank(&self) -> io::Result<Pin<'_>> {
        let _a = pt::time_phase(Phase::Common);
        if let Some(_turn) = self.frames.clock_turn() {
            let mut freed = 0;

            for _ in 0..self.len() * 5 {
                let id = self.frames.fetch_add_clock_hand(1) as u32;

                if self.reclaim(id)? {
                    freed += 1;

                    if freed == crate::bp::CLOCK_TARGET {
                        break;
                    }
                }
            }

            pt::batch_done(freed);
        }
        {
            // The last pin or the evictor publishes a free slot only after
            // releasing it. Claim the hint before taking the payload latch so
            // an overlapping checkpoint cannot consume a free slot's hint.
            if let Some(id) = self.frames.pop_lean_free_hint() {
                debug_assert!(self.frames.meta(id).key().is_none());
                assert_eq!(self.state[id as usize].pins.swap(1, AcqRel), 0);
                return Ok(Pin {
                    pool: self,
                    id,
                    pending: RefCell::new(None),
                });
            }
        }
        Err(io::Error::from(io::ErrorKind::WouldBlock))
    }
    fn raw_pid(&self, tag: u64) -> u32 {
        if tag & PID != 0 {
            tag as u32
        } else {
            self.frames.meta(self.id(tag)).key().unwrap().page_id
        }
    }
    pub fn canonical(&self, p: &Page) -> Box<Page> {
        let mut out = Box::new(Page::new_empty());
        out.copy(p);
        if node::level(p) > 0 && self.directory.is_none() {
            let _r = pt::time_phase(Phase::Reference);
            for slot in 0..=node::count(p) {
                node::set_edge(
                    &mut out,
                    slot,
                    PID | u64::from(self.raw_pid(node::edge(p, slot))),
                )
            }
        }
        out
    }
    fn flush_one(&self, id: u32) -> io::Result<()> {
        let g = {
            let _ref = pt::time_phase(Phase::Reference);
            self.write(id)
        };
        if let Some(k) = g.page_key().filter(|_| g.dirty().load(Acquire)) {
            let image = self.canonical(&g);
            self.cm()
                .get_container(k.c_key)
                .write_page(k.page_id, &image)?;
            pt::lean_event(5);
            g.dirty().store(false, Release);
        }
        Ok(())
    }
    pub fn flush(&self) -> io::Result<()> {
        for id in 0..self.len() as u32 {
            if self.frames.meta(id).key().is_some() {
                self.flush_one(id)?
            }
        }
        self.cm()
            .flush_all()
            .map_err(|e| io::Error::other(format!("{e:?}")))
    }
    fn install(&self, id: u32, key: PageKey, parent: u32, kind: Life) {
        let st = &self.state[id as usize];
        st.parent.store(parent, Release);
        st.cool.store(false, Release);
        assert_eq!(st.children.load(Relaxed), 0);
        if parent != ROOT {
            self.state[parent as usize].children.fetch_add(1, Relaxed);
        }
        if let Some(d) = &self.directory {
            d.publish(key, id)
        }
        let _frame = pt::time_phase(Phase::Common);
        self.frames.increment_used();
        self.frames.meta(id).evict_info.update();
        self.frames.record_frame_admission(id);
        pt::life(kind, pt::PageId::native(key), id, 0);
    }
    pub(super) fn hot_read(&self, c: ContainerKey, tag: u64) -> Option<Read> {
        let fix = pt::begin_fix();
        let (id, direct) = {
        let _t = pt::time_phase(
            if self.directory.is_some() {
                Phase::Translation
            } else {
                Phase::Address
            }
        );
            if let Some(d) = &self.directory {
                (d.get(PageKey::new(c, tag as u32))?, false)
            } else if tag & (PID | COOL) == 0 {
                (self.id(tag), true)
            } else {
                return None;
            }
        };
        let g = {
            let _latch = pt::time_phase(Phase::Latch);
            self.frames.try_get_read_guard(id).or_else(||{
                #[cfg(feature="light")] pt::save5(tag,1);
                None
            })?
        };
        let k = {
            let _v = pt::time_phase(Phase::Validate);
            crate::page_access_profile::light(5); let k = g.page_key()?;
            if k.c_key != c
                || (!direct && k.page_id != tag as u32)
                || self.state[id as usize].cool.load(Acquire)
                || self.state[id as usize].pins.load(Acquire) == BUSY
            {
                return None;
            }
            k
        };
        if direct {
            pt::direct_route();
            pt::lean_event(0)
        } else {
            pt::jump(pt::Jump::Indirect)
        }
        self.frames.meta(id).evict_info.update();
        fix.finish_node(pt::PageId::native(k), || node::level(&g)==0);
        Some(g)
    }
    fn existing(&self, tag: u64, c: ContainerKey) -> Option<(u32, bool)> {
        let _t = pt::time_phase(
            if self.directory.is_some() {
                Phase::Translation
            } else {
                Phase::Address
            }
        );
        let (id, direct) = if let Some(d) = &self.directory {
            (d.get(PageKey::new(c, tag as u32))?, false)
        } else if tag & PID == 0 {
            (self.id(tag), true)
        } else {
            return None;
        };
        let _v = pt::time_phase(Phase::Validate);
        crate::page_access_profile::light(5); if !self.pin(id) {
            return None;
        }
        let k = self.frames.meta(id).key();
        if k.is_none_or(|k| k.c_key != c || (!direct && k.page_id != tag as u32)) {
            self.unpin(id);
            return None;
        }
        Some((id, direct))
    }
    // The caller holds a tree structure read/write guard, so the slot number
    // stays stable. Its tagged value may still be changed by cooling or paging.
    pub fn follow<'a>(
        &'a self,
        c: ContainerKey,
        root: &AtomicU64,
        parent: Option<(&Pin<'_>, usize)>,
    ) -> io::Result<Pin<'a>> {
        let fix = pt::begin_fix();
        let read_edge =
            || parent.map_or_else(|| root.load(Acquire), |(p, i)| node::edge(&p.read(), i));
        loop {
            // Keep the parent read latch through the child pin (ABA protection).
            let guard = parent.map(|(p, _)| p.read());
            let tag = guard
                .as_ref()
                .map_or_else(|| root.load(Acquire), |p| node::edge(p, parent.unwrap().1));
            #[cfg(feature="light")] pt::resume5(tag);
            let found = self.existing(tag, c);
            drop(guard);
            if let Some((id, direct)) = found {
                if direct {
                    pt::direct_route()
                } else {
                    pt::jump(pt::Jump::Indirect)
                }
                if self.state[id as usize].cool.load(Acquire) {
                    let _ref =
                        pt::time_phase(Phase::Reference);
                    let _links = held(&self.links);
                    if self.state[id as usize].cool.swap(false, AcqRel) {
                        let key = self.frames.meta(id).key().unwrap();
                        self.set_parent_edge(
                            self.state[id as usize].parent.load(Relaxed),
                            key,
                            id,
                            self.tag(id),
                        );
                        pt::lean_event(2);
                    }
                }
                self.frames.meta(id).evict_info.update();
                if direct {
                    pt::lean_event(0)
                }
                return Ok(Pin {
                    pool: self,
                    id,
                    pending: RefCell::new(Some(fix)),
                });
            }
            if tag & PID == 0 {
                pt::lean_event(7);
                let _w = pt::wait(Wait::Version);
                thread::yield_now();
                continue;
            }
            let key = PageKey::new(c, tag as u32);
            pt::jump(pt::Jump::Indirect);
            let lookup = pt::time_phase(Phase::Validate);

            crate::page_access_profile::light(8); let flight = match directory_entry(
                &self.flights, key
            ) {
                Entry::Vacant(e) => {
                    drop(lookup);
                    let _alloc = pt::time_phase(Phase::Alloc);
                    crate::page_access_profile::light(0); let f = Arc::new(Flight::default());
                    e.insert(f.clone());
                    f
                }
                Entry::Occupied(e) => {
                    let f = e.get().clone();
                    drop(e);
                    drop(lookup);
                    let _w = pt::wait(Wait::InFlight);
                    let mut done = f.done.lock().unwrap();
                    while !*done {
                        done = f.wake.wait(done).unwrap()
                    }
                    drop(done);
                    drop(_w);

                    {
                        let _release = pt::time_phase(Phase::Alloc);
                        drop(f);
                    }
                    pt::lean_event(4);
                    continue;
                }
            };
            let result = (|| -> io::Result<Option<Pin<'a>>> {
                {
                    let _check =
                        pt::time_phase(Phase::Validate);
                    let _links = held(&self.links);
                    crate::page_access_profile::light(5); if read_edge() != tag
                        || self
                            .directory
                            .as_ref()
                            .is_some_and(|d| d.get(key).is_some())
                    {
                        return Ok(None);
                    }
                }
                let pin = self.blank()?;
                {
                    let _load =
                        pt::time_phase(Phase::Common);
                    let mut g = self.write(pin.id);
                    #[cfg(test)]
                    self.reads.fetch_add(1, Relaxed);
                    self.cm().get_container(c).read_page(key.page_id, &mut g)?;
                    pt::lean_event(6);
                    node::check_disk(&g, key.page_id)?;
                }
                let _publish =
                    pt::time_phase(Phase::Reference);
                let _links = held(&self.links);
                let newtag = self.tag(pin.id);
                let g = self.write(pin.id);
                g.set_page_key(Some(key));
                g.dirty().store(false, Release);
                drop(g);
                self.install(pin.id, key, parent.map_or(ROOT, |(p, _)| p.id), Life::Load);
                if self.directory.is_none() {
                    let _r = pt::time_phase(Phase::Reference);
                    crate::page_access_profile::light(2); if let Some((p, i)) = parent {
                        node::set_edge(&mut self.write(p.id), i, newtag)
                    } else {
                        root.store(newtag, Release)
                    }
                }
                Ok(Some(pin))
            })();
            // Notify while the entry still names this flight.
            {
                let _release = pt::time_phase(Phase::Alloc);
                crate::page_access_profile::light(0); *flight.done.lock().unwrap() = true;
                if let Entry::Occupied(e) = directory_entry(&self.flights, key) {
                    e.remove();
                }
                flight.wake.notify_all();
                drop(flight);
            }
            #[cfg(feature="light")]
            if result.as_ref().is_err_and(|e| e.kind()==io::ErrorKind::WouldBlock) {
                pt::save5(tag,1<<3);
            }
            if let Some(pin) = result? {
                pin.pending.replace(Some(fix));
                return Ok(pin);
            }
        }
    }
    #[cfg(test)]
    pub(super) fn physical_reads(&self) -> u64 {
        self.reads.load(Relaxed)
    }
    pub fn audit_residents(&self) -> io::Result<()> {
        pt::verify_lean_live(
            (0..self.len() as u32)
                .filter_map(|id| self.frames.meta(id).key().map(pt::PageId::native)),
        )
    }
    pub fn snapshot(&self, k: Life) {
        self.frames.snapshot_page_access_residency(k)
    }
    pub fn start_frames(&self) {
        self.frames.start_frame_use_profile()
    }
    pub fn print_frames(&self) {
        self.frames.frame_use_profile().print("buffer_frames")
    }
    // All new pages have pre-reserved frames. Nothing below this boundary can
    // fail. The caller owns the tree's structure write lock; no user can
    // observe half a split. Eviction uses links when rewriting parent slots.
    pub fn publish(
        &self,
        c: ContainerKey,
        root: &AtomicU64,
        images: &[(u32, Box<Page>)],
        new: &[Pin<'_>],
        retired: &[Pin<'_>],
    ) {
        let _links = {
            let _ref = pt::time_phase(Phase::Reference);
            held(&self.links)
        };
        let mut residents = HashMap::new();
        for id in images
            .iter()
            .map(|(id, _)| *id)
            .chain(retired.iter().map(|p| p.id))
        {
            let p = self.read(id);
            if p.page_key().is_some() && node::level(&p) > 0 {
                let _r = pt::time_phase(Phase::Reference);
                for i in 0..=node::count(&p) {
                    let t = node::edge(&p, i);
                    let f = if let Some(d) = &self.directory {
                        d.get(PageKey::new(c, t as u32))
                    } else {
                        (t & PID == 0).then(|| self.id(t))
                    };
                    if let Some(f) = f {
                        residents.insert(self.frames.meta(f).key().unwrap().page_id, f);
                    }
                }
            }
        }
        for (id, page) in images {
            let mut g = self.write(*id);
            if g.page_key().is_none() {
                let k = PageKey::new(c, page.get_id());
                g.set_page_key(Some(k));
                self.install(*id, k, ROOT, Life::Create);
                residents.insert(k.page_id, *id);
            }
            g.copy(page);
            g.dirty().store(true, Release);
            self.state[*id as usize].children.store(0, Relaxed);
        }
        for (id, image) in images {
            if node::level(image) > 0 {
                let _r = pt::time_phase(Phase::Reference);
                let mut p = self.write(*id);
                for i in 0..=node::count(&p) {
                    if let Some(&child) = residents.get(&(node::edge(&p, i) as u32)) {
                        self.state[child as usize].parent.store(*id, Release);
                        self.state[*id as usize].children.fetch_add(1, Relaxed);
                        if self.directory.is_none() {
                            let flag = if self.state[child as usize].cool.load(Relaxed) {
                                COOL
                            } else {
                                0
                            };
                            crate::page_access_profile::light(2); node::set_edge(&mut p, i, self.tag(child) | flag);
                        }
                    }
                }
            }
        }
        for pin in retired {
            let _unlink =
                pt::time_phase(Phase::Reference);
            let id = pin.id;
            let k = pin.key();
            let g = self.write(id);
            assert_ne!(k.page_id, 0);
            if let Some(d) = &self.directory {
                assert!(d.remove_if(k, id))
            }
            pt::life(Life::Remove, pt::PageId::native(k), id, 0);
            self.state[id as usize].children.store(0, Relaxed);
            self.state[id as usize].cool.store(false, Relaxed);
            g.dirty().store(false, Release);
            g.set_page_key(None);
            self.frames.decrement_used();
        }
        for pin in new {
            let k = pin.key();
            if k.page_id == 0 && self.directory.is_none() {
                let _publish =
                    pt::time_phase(Phase::Reference);
                crate::page_access_profile::light(2); root.store(self.tag(pin.id), Release)
            }
        }
    }
}
