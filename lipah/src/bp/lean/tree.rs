use super::{
    node::{self, Row, PID},
    pool::{Pin, Pool},
};
use crate::{bp::ContainerKey, page::Page, page_access_profile as pt};
use std::{
    collections::VecDeque,
    io,
    sync::{atomic::AtomicU64, RwLock},
};

pub struct Tree {
    pub c: ContainerKey,
    pub(super) locks: crate::txn_storage::locktable::ConcurrentLockTable,
    root: AtomicU64,
    version: AtomicU64,
    structure: RwLock<()>,
}
use super::pool::ScanPin;

#[derive(Default)]
pub(super) struct ScanPath {
    epoch: u64,
    pages: Vec<ScanPin>,
    slot: usize,
}

pub struct Cursor {
    pub(super) container: u16,
    pub(super) next: Option<Vec<u8>>,
    pub(super) end: Vec<u8>,
    pub(super) rows: VecDeque<Row>,
}
fn retry<T>(mut f: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for _ in 0..64 {
        match f() {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                pt::lean_event(7);
                let _w = pt::wait(pt::Wait::FreeFrame);
                std::thread::yield_now()
            }
            r => return r,
        }
    }
    Err(io::Error::other(
        "Lean buffer too small for pinned roots and split path",
    ))
}
type Trail<'a> = Vec<(Pin<'a>, usize)>;
impl Tree {
    pub fn at(id: u16) -> Self {
        Self {
            c: ContainerKey::new(0, id),
            locks: Default::default(),
            root: AtomicU64::new(PID),
            version: AtomicU64::new(0),
            structure: RwLock::new(()),
        }
    }
    pub fn create(&self, pool: &Pool) -> io::Result<()> {
        let cont = pool.cm().get_container(self.c);
        if cont.num_pages() != 0 {
            return Err(io::Error::from(io::ErrorKind::AlreadyExists));
        }
        let pin = pool.blank()?;
        let id = pin.id;
        cont.inc_page_count(1);
        pool.publish(
            self.c,
            &self.root,
            &[(id, node::image(0, 0, &[], &[], &[], 0).unwrap())],
            &[pin],
            &[],
        );
        Ok(())
    }
    fn leaf<'a>(&self, pool: &'a Pool, k: &[u8], keep: bool) -> io::Result<(Pin<'a>, Trail<'a>)> {
        let mut p = pool.follow(self.c, &self.root, None)?;
        let mut trail = Vec::new();
        loop {
            let g = p.read();
            if node::level(&g) == 0 {
                drop(g);
                return Ok((p, trail));
            }
            let slot = node::route(&g, k);
            drop(g);
            let child = pool.follow(self.c, &self.root, Some((&p, slot)))?;
            if keep {
                trail.push((p, slot))
            }
            p = child;
        }
    }
    pub fn get(&self, pool: &Pool, k: &[u8]) -> io::Result<Vec<u8>> {
        self.visit(pool, k, |v| v.to_vec())
    }
    pub(super) fn visit<T>(
        &self,
        pool: &Pool,
        k: &[u8],
        f: impl FnOnce(&[u8]) -> T,
    ) -> io::Result<T> {
        #[cfg(feature="light")] let _trail=pt::trail5();
        let mut f = Some(f);
        use std::sync::atomic::Ordering::Acquire;
        // Read guards make all byte accesses legal in Rust. Try-latch the
        // child before releasing its parent. The epoch covers multi-page edits.
        let read_version = || {
            let _v = pt::time_phase(pt::Phase::Validate);
            {crate::page_access_profile::light(5); self.version.load(Acquire)}
        };

        let version = read_version();
        if version % 2 == 0 {
            if let Some(mut g) = pool.hot_read(self.c, self.root.load(Acquire)) {
                loop {
                    if read_version() != version {
                        break;
                    }
                    if node::level(&g) == 0 {
                        let pos = node::search(&g, k);
                        if read_version() == version {
                            let i = pos.map_err(|_| io::ErrorKind::NotFound)?;
                            return Ok(f.take().unwrap()(node::value(&g, i)));
                        }
                        break;
                    }
                    let slot = node::route(&g, k);
                    let Some(child) = pool.hot_read(self.c, node::edge(&g, slot)) else {
                        break;
                    };
                    g = child;
                }
            }
        }
        // Cold, cooling and contended paths may block. Restart the physical
        // descent under a stable topology, without aborting the transaction.
        pt::lean_event(8);
        retry(|| {
            let _guard = {
                let _latch = pt::time_phase(pt::Phase::Latch);
                { #[cfg(feature="light")] {pt::read_tree5(&self.structure)} #[cfg(not(feature="light"))] {self.structure.read().unwrap()} }
            };

            let (p, _) = {
                let _descent = pt::time_phase(pt::Phase::Validate);
                self.leaf(pool, k, false)?
            };
            let g = p.read();
            let i = node::search(&g, k).map_err(|_| io::ErrorKind::NotFound)?;
            Ok(f.take().unwrap()(node::value(&g, i)))
        })
    }
    // Seek from the root, following upper fences across empty leaves. Do not
    // retain cached tuple bytes across transactional lock acquisitions.
    pub(super) fn first_ge(&self, pool: &Pool, start: &[u8]) -> io::Result<Option<Row>> {
        self.visit_ge(pool, start, |row, _| row)
    }
    pub(super) fn visit_ge<T>(
        &self,
        pool: &Pool,
        start: &[u8],
        f: impl FnOnce(Option<Row>, bool) -> T,
    ) -> io::Result<T> {
        let mut visit = Some(f);
        retry5(|| {
            let _stable = { #[cfg(feature="light")] {pt::read_tree5(&self.structure)} #[cfg(not(feature="light"))] {self.structure.read().unwrap()} };
            let mut key = start.to_vec();
            let mut crossed = false;
            loop {
                let (p, _) = self.leaf(pool, &key, false)?;
                let g = p.read();
                let i = node::search(&g, &key).unwrap_or_else(|i| i);
                if i < node::count(&g) {
                    return Ok(visit.take().unwrap()(
                        Some((node::key(&g, i), node::value(&g, i).to_vec())),
                        crossed,
                    ));
                }
                let high = node::high(&g);
                if high.is_empty() {
                    return Ok(visit.take().unwrap()(None, crossed));
                }
                key = high.to_vec();
                crossed = true;
            }
        })
    }
    pub(super) fn seek_scan<T>(
        &self,
        pool: &std::sync::Arc<Pool>,
        path:&mut ScanPath,
        start:&[u8],
        f:impl FnOnce(Option<Row>,bool)->T
    ) -> io::Result<T> {
        let mut visit = Some(f);

        retry5(|| {
            let _stable = { #[cfg(feature="light")] {pt::read_tree5(&self.structure)} #[cfg(not(feature="light"))] {self.structure.read().unwrap()} };

            let epoch = self.version.load(
                std::sync::atomic::Ordering::Acquire
            );

            if epoch != path.epoch {
                path.pages.clear();
                path.epoch = epoch;
                path.slot = 0;
            }

            let mut key = start.to_vec();
            let mut crossed = false;
            let mut child = None;

            loop {
                let g = if child.is_some() || path.pages.is_empty() {
                    let p = match child.take() {
                        Some(pin) => pin,
                        None => pool.follow(
                            self.c, &self.root, None
                        )?,
                    };

                    let g = p.read();

                    path.pages.push(
                        ScanPin::keep(pool, &p)
                    );

                    path.slot = 0;
                    g
                } else {
                    path.pages.last().unwrap().read()
                };

                let high = node::high(&g);

                if key.as_slice() < node::low(&g)
                    || (!high.is_empty() && key.as_slice() >= high)
                {
                    drop(g);
                    path.pages.pop();
                    path.slot = 0;
                    continue;
                }

                if node::level(&g) > 0 {
                    let slot = node::route(&g, &key);
                    drop(g);

                    let p = path.pages.last().unwrap().borrow_pin();

                    child = Some(pool.follow(
                        self.c,
                        &self.root,
                        Some((&p, slot))
                    )?);

                    continue;
                }

                let n = node::count(&g);
                let j = path.slot;

                // In-place edits can change slot positions
                // without a structural epoch change.
                let i = if j <= n
                    && (j == 0 || node::cmp(&g,j-1,&key).is_lt())
                    && (j == n || !node::cmp(&g,j,&key).is_lt())
                {
                    j
                } else {
                    node::search(&g,&key)
                        .unwrap_or_else(|pos| pos)
                };

                if i < n {
                    path.slot = i+1;

                    return Ok(visit.take().unwrap()(
                        Some((
                            node::key(&g,i),
                            node::value(&g,i).to_vec()
                        )),
                        crossed
                    ));
                }

                if high.is_empty() {
                    return Ok(
                        visit.take().unwrap()(None,crossed)
                    );
                }

                key = high.to_vec();
                crossed = true;

                drop(g);
                path.pages.pop();
                path.slot = 0;
            }
        })
    }

    pub fn next(&self, pool: &Pool, cur: &mut Cursor) -> io::Result<Option<Row>> {
        loop {
            if let Some(r) = cur.rows.pop_front() {
                return Ok(Some(r));
            }
            let Some(start) = cur.next.as_ref() else {
                return Ok(None);
            };
            let (rows, next) = retry5(|| {
                let _guard = { #[cfg(feature="light")] {pt::read_tree5(&self.structure)} #[cfg(not(feature="light"))] {self.structure.read().unwrap()} };
                let (p, _) = self.leaf(pool, start, false)?;
                let g = p.read();
                let i = node::search(&g, start).unwrap_or_else(|i| i);
                let mut rows = VecDeque::new();
                for j in i..node::count(&g) {
                    let k = node::key(&g, j);
                    if !cur.end.is_empty() && k >= cur.end {
                        return Ok((rows, None));
                    }
                    rows.push_back((k, node::value(&g, j).to_vec()));
                }
                let hi = node::high(&g);
                let next = (!hi.is_empty() && (cur.end.is_empty() || hi < cur.end.as_slice()))
                    .then(|| hi.to_vec());
                Ok((rows, next))
            })?;
            cur.rows = rows;
            cur.next = next;
        }
    }
    pub fn put(&self, pool: &Pool, k: &[u8], old: bool, v: Option<&[u8]>) -> io::Result<()> {
        self.put_record(pool, k, old, v, false)
    }
    pub(super) fn clear_ghost(&self, pool: &Pool, k: &[u8]) -> io::Result<()> {
        retry5(|| {
            let _guard = { #[cfg(feature="light")] {pt::read_tree5(&self.structure)} #[cfg(not(feature="light"))] {self.structure.read().unwrap()} };
            let (pin, _) = self.leaf(pool, k, false)?;
            let mut page = pin.write();
            let i = node::search(&page, k).map_err(|_| io::ErrorKind::NotFound)?;
            assert!(
                node::is_ghost(&page, i),
                "missing native insert reservation"
            );
            node::mark_ghost(&mut page, i, false);
            page.dirty()
                .store(true, std::sync::atomic::Ordering::Release);
            Ok(())
        })
    }
    pub(super) fn put_record(
        &self,
        pool: &Pool,
        k: &[u8],
        old: bool,
        v: Option<&[u8]>,
        ghost: bool,
    ) -> io::Result<()> {
        if !node::legal(k, v.unwrap_or_default()) {
            return Err(io::Error::other("record exceeds Lean page capacity"));
        }
        retry5(|| {
            {
                let _guard = { #[cfg(feature="light")] {pt::read_tree5(&self.structure)} #[cfg(not(feature="light"))] {self.structure.read().unwrap()} };
                let (p, _) = self.leaf(pool, k, false)?;
                let mut g = p.write();
                let pos = node::search(&g, k);
                verify(pos, old)?;
                let done = match (pos, v) {
                    (Ok(i), None) => {
                        if g.get_id() != 0 && node::count(&g) <= 2 {
                            false
                        } else {
                            node::remove(&mut g, i);
                            true
                        }
                    }
                    (Ok(i), Some(v)) => node::replace(&mut g, i, v),
                    (Err(i), Some(v)) => node::insert(&mut g, i, k, v),
                    _ => return Err(io::ErrorKind::NotFound.into()),
                };
                if done {
                    if ghost {
                        node::mark_ghost(&mut g, pos.expect_err("new ghost"), true);
                    }
                    g.dirty().store(true, std::sync::atomic::Ordering::Release);
                    return Ok(());
                }
            }
            let _guard = { #[cfg(feature="light")] {pt::write_tree5(&self.structure)} #[cfg(not(feature="light"))] {self.structure.write().unwrap()} };
            let _epoch = Edit::begin(&self.version);
            let (p, mut trail) = self.leaf(pool, k, true)?;
            let g = p.read();
            let pos = node::search(&g, k);
            verify(pos, old)?;
            let mut items = node::rows(&g);
            if v.is_none() {
                let mut after = pool.canonical(&g);
                node::remove(&mut after, pos.unwrap());
                drop(g);
                return self.rebalance(pool, p, trail, after);
            }
            let mut ghosts = node::ghost_keys(&g);
            ghosts.retain(|key| key.as_slice() != k);
            if ghost {
                ghosts.push(k.to_vec());
            }
            let v = v.unwrap().to_vec();
            match pos {
                Ok(i) => items[i].1 = v,
                Err(i) => items.insert(i, (k.to_vec(), v)),
            }
            let mut lo = node::low(&g).to_vec();
            let mut hi = node::high(&g).to_vec();
            drop(g);
            let cont = pool.cm().get_container(self.c);
            let base = u32::try_from(cont.num_pages()).map_err(io::Error::other)?;
            let mut fresh = Vec::new();
            let mut writes = Vec::new();
            let (mut pid, mut frame, mut level, mut upper) = (p.key().page_id, p.id, 0, 0);
            // Keep every overwritten frame pinned until publication.
            let mut pinned = vec![p];
            loop {
                if let Some(pg) = node::image(pid, level, &lo, &hi, &items, upper) {
                    writes.push((frame, pg));
                    break;
                }
                let right_pid = base
                    .checked_add(fresh.len() as u32)
                    .ok_or(io::ErrorKind::OutOfMemory)?;
                let root_split = trail.is_empty();
                let left_pid = if root_split {
                    right_pid.checked_add(1).ok_or(io::ErrorKind::OutOfMemory)?
                } else {
                    pid
                };
                let (sep, left, right) =
                    split(level, left_pid, right_pid, &lo, &hi, &items, upper)?;
                let right_frame = pool.blank()?;
                writes.push((right_frame.id, right));
                fresh.push(right_frame);
                if root_split {
                    let left_frame = pool.blank()?;
                    writes.push((left_frame.id, left));
                    fresh.push(left_frame);
                    let root_row = (sep, (PID | u64::from(left_pid)).to_le_bytes().to_vec());
                    let root = node::image(
                        0,
                        level + 1,
                        &[],
                        &[],
                        &[root_row],
                        PID | u64::from(right_pid),
                    )
                    .unwrap();
                    writes.push((frame, root));
                    break;
                }
                writes.push((frame, left));
                let (parent, i) = trail.pop().unwrap();
                let parent_page = pool.canonical(&parent.read());
                level = node::level(&parent_page);
                pid = parent_page.get_id();
                frame = parent.id;
                lo = node::low(&parent_page).to_vec();
                hi = node::high(&parent_page).to_vec();
                let n = node::count(&parent_page);
                upper = node::edge(&parent_page, n);
                items = node::rows(&parent_page);
                if i == n {
                    upper = PID | u64::from(right_pid)
                } else {
                    items[i].1 = (PID | u64::from(right_pid)).to_le_bytes().to_vec()
                }
                items.insert(i, (sep, (PID | u64::from(left_pid)).to_le_bytes().to_vec()));
                pinned.push(parent);
            }
            if !fresh.is_empty() {
                assert_eq!(cont.inc_page_count(fresh.len()), base as usize)
            }
            for (_, image) in &mut writes {
                node::restore_ghosts(image, &ghosts);
            }
            pool.publish(self.c, &self.root, &writes, &fresh, &[]);
            Ok(())
        })
    }
    fn rebalance<'a>(
        &self,
        pool: &'a Pool,
        mut page: Pin<'a>,
        mut trail: Trail<'a>,
        mut after: Box<Page>,
    ) -> io::Result<()> {
        let mut writes = Vec::new();
        let mut keep = Vec::new();
        let mut retired = Vec::new();
        loop {
            if node::count(&after) > 2 || trail.is_empty() {
                writes.push((page.id, after));
                keep.push(page);
                break;
            }
            let (parent, i) = trail.pop().unwrap();
            let pg = pool.canonical(&parent.read());
            let n = node::count(&pg);
            if n == 0 {
                writes.push((page.id, after));
                keep.push(page);
                break;
            }
            let left = if i < n { i } else { i - 1 };
            let peer = pool.follow(
                self.c,
                &self.root,
                Some((&parent, if i == left { left + 1 } else { left })),
            )?;
            let peer_image = pool.canonical(&peer.read());
            let (a, b) = if i == left {
                (&after, &peer_image)
            } else {
                (&peer_image, &after)
            };
            let level = node::level(a);
            let mut rows = node::rows(a);
            if level > 0 {
                rows.push((
                    node::key(&pg, left),
                    node::edge(a, node::count(a)).to_le_bytes().to_vec(),
                ))
            }
            rows.extend(node::rows(b));
            let shrink = pg.get_id() == 0 && n == 1;
            let pid = if shrink { 0 } else { a.get_id() };
            let upper = if level > 0 {
                node::edge(b, node::count(b))
            } else {
                0
            };
            let Some(mut merged) =
                node::image(pid, level, node::low(a), node::high(b), &rows, upper)
            else {
                writes.push((page.id, after));
                keep.push(page);
                break;
            };
            if level == 0 {
                node::restore_ghosts(&mut merged, &node::ghost_keys(a));
                node::restore_ghosts(&mut merged, &node::ghost_keys(b));
            }
            let (a, b) = if i == left {
                (page, peer)
            } else {
                (peer, page)
            };
            retired.push(b);
            if shrink {
                retired.push(a);
                writes.push((parent.id, merged));
                keep.push(parent);
                break;
            }
            writes.push((a.id, merged));
            keep.push(a);
            let mut parent_new = pg;
            node::remove(&mut parent_new, left);
            node::set_edge(&mut parent_new, left, PID | u64::from(pid));
            page = parent;
            after = parent_new;
        }
        pool.publish(self.c, &self.root, &writes, &[], &retired);
        Ok(())
    }
}
fn verify(pos: Result<usize, usize>, old: bool) -> io::Result<()> {
    match (pos.is_ok(), old) {
        (true, false) => Err(io::ErrorKind::AlreadyExists.into()),
        (false, true) => Err(io::ErrorKind::NotFound.into()),
        _ => Ok(()),
    }
}
fn split(
    level: usize,
    l: u32,
    r: u32,
    lo: &[u8],
    hi: &[u8],
    items: &[Row],
    upper: u64,
) -> io::Result<(Vec<u8>, Box<Page>, Box<Page>)> {
    let total: usize = items.iter().map(|(k, v)| 6 + k.len() + v.len()).sum();
    let mut used = 0usize;
    let mut pivots = Vec::new();
    for (i, (k, v)) in items.iter().enumerate() {
        if i > 0 && (level == 0 || i + 1 < items.len()) {
            pivots.push((used.abs_diff(total / 2), i))
        }
        used += 6 + k.len() + v.len();
    }
    pivots.sort_unstable();
    for (_, i) in pivots {
        let (sep, left_upper, right_from) = if level == 0 {
            let common = items[i - 1]
                .0
                .iter()
                .zip(&items[i].0)
                .take_while(|(a, b)| a == b)
                .count();
            (items[i].0[..common + 1].to_vec(), 0, i)
        } else {
            (
                items[i].0.clone(),
                u64::from_le_bytes(items[i].1.as_slice().try_into().unwrap()),
                i + 1,
            )
        };
        if let Some(a) = node::image(l, level, lo, &sep, &items[..i], left_upper) {
            if let Some(b) = node::image(r, level, &sep, hi, &items[right_from..], upper) {
                return Ok((sep, a, b));
            }
        }
    }
    Err(io::Error::other("no legal byte-balanced split"))
}

struct Edit<'a>(&'a AtomicU64);
impl<'a> Edit<'a> {
    fn begin(epoch: &'a AtomicU64) -> Self {
        epoch.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        Self(epoch)
    }
}
impl Drop for Edit<'_> {
    fn drop(&mut self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Release);
    }
}

fn retry5<T>(f:impl FnMut()->io::Result<T>)->io::Result<T> {
    #[cfg(feature="light")] let _trail=pt::trail5();
    retry(f)
}
