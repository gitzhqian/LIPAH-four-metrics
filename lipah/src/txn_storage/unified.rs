//! Common LIPAH no-wait, deferred-update transactions for TPC-C.
//! Object creation and bulk loading remain outside this measurement-only interface.
use super::ondisk_2pl::RWEntry;
use super::{
    locktable::ConcurrentLockTable, ContainerDS, ContainerOptions, ContainerType, DBOptions,
    NoWaitTxnStorage, ScanOptions, TxnOptions, TxnStorageStatus as Error, TxnStorageTrait,
};
use crate::{
    bp::prelude::{ContainerId as Id, DatabaseId as Db},
    txn_storage2::field::RecordHandle as Hint,
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap, VecDeque},
    rc::{Rc, Weak},
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        Arc, Mutex,
    },
};
type Res<T> = Result<T, Error>;
type Pair = (Vec<u8>, Vec<u8>);
type Row = (Vec<u8>, Hint);
type Item = (Vec<u8>, Vec<u8>, Hint);

// No transaction policy on this boundary. A batch gives Zero its required
// thread-local storage context. It must never acquire user-level Zero locks.
pub trait Physical: TxnStorageTrait {
    type Batch;
    type Cursor;
    const NATIVE_UNDO: bool;
    fn start(&self) -> Res<Self::Batch>;
    fn finish(&self, b: &Self::Batch, ok: bool) -> Res<()>;
    fn get_raw(&self, b: &Self::Batch, c: Id, k: &[u8], hint: Option<Hint>) -> Res<Row>;
    fn put_raw(
        &self,
        b: &Self::Batch,
        c: Id,
        k: &[u8],
        hint: Hint,
        old: bool,
        v: Option<&[u8]>,
    ) -> Res<()>;
    fn open_raw(&self, b: &Self::Batch, c: Id, range: ScanOptions) -> Res<Self::Cursor>;
    fn next_raw(&self, b: &Self::Batch, cur: &mut Self::Cursor) -> Res<Option<Item>>;
    fn secondary_value(&self, pk: &[u8]) -> Vec<u8> {
        pk.to_vec()
    }
    fn unpack<'a>(&self, v: &'a [u8]) -> (&'a [u8], Option<Hint>) {
        (v, None)
    }
    fn repair(&self, _: &mut Self::Cursor, _: &[u8], _: Option<Hint>, _: Hint) {}
}

// Atomic publication of predicates and write intents. This mutex only protects
// short metadata operations; no page access or waiting for a transaction here.
#[derive(Default)]
struct Predicates {
    scans: Vec<(u64, ScanOptions)>,
    writers: BTreeMap<Vec<u8>, u64>,
}
fn inside(r: &ScanOptions, k: &[u8]) -> bool {
    k >= r.lower_inc.as_slice() && (r.upper_exc.is_empty() || k < r.upper_exc.as_slice())
}
struct Table {
    primary: Option<Id>,
    keys: ConcurrentLockTable,
    ranges: Mutex<Predicates>,
}
struct Inner<B: Physical> {
    index: B,
    tables: HashMap<Id, Table>,
    next: AtomicU64,
    commits: AtomicU64,
    aborts: AtomicU64,
}
pub struct Unified<B: Physical>(Arc<Inner<B>>);
struct Held {
    exclusive: bool,
    // None means that the key was absent when first locked.
    entry: Option<RWEntry>,
    before: Option<Vec<u8>>,
}
impl Held {
    fn visible(&self) -> Option<Row> {
        match self.entry.as_ref()? {
            RWEntry::Read(_, p) => Some((self.before.as_ref().unwrap().clone(), *p)),
            RWEntry::Insert(_, p, v) | RWEntry::Update(_, p, v) => Some((v.clone(), *p)),
            RWEntry::Delete(..) => None,
        }
    }
    fn hint(&self) -> Hint {
        self.entry
            .as_ref()
            .map(RWEntry::physical_address)
            .unwrap_or_default()
    }
    fn changed(&self) -> bool {
        matches!(
            self.entry,
            Some(RWEntry::Update(..) | RWEntry::Insert(..) | RWEntry::Delete(false, _))
        )
    }
}
#[derive(Default)]
struct Local {
    entries: HashMap<Vec<u8>, Held>,
    scans: bool,
}
type CursorCell<B> = RefCell<Option<<B as Physical>::Cursor>>;
pub struct Transaction<B: Physical> {
    owner: Arc<Inner<B>>,
    id: u64,
    batch: B::Batch,
    active: Cell<bool>,
    doomed: Cell<bool>,
    sets: RefCell<HashMap<Id, Local>>,
    cursors: RefCell<Vec<Weak<CursorCell<B>>>>,
}
pub struct Iter<B: Physical> {
    tx: u64,
    owner: std::sync::Weak<Inner<B>>,
    c: Id,
    cursor: Rc<CursorCell<B>>,
    head: RefCell<Option<Item>>,
    pending: RefCell<VecDeque<Vec<u8>>>,
    eof: Cell<bool>,
}
impl<B: Physical> Unified<B> {
    pub fn new(index: B) -> Self {
        let tables = index
            .list_containers(0)
            .unwrap()
            .into_iter()
            .map(|(id, opt)| {
                let primary = match opt.container_type() {
                    ContainerType::Primary => None,
                    ContainerType::Secondary(p) => Some(p),
                };
                (
                    id,
                    Table {
                        primary,
                        keys: ConcurrentLockTable::new(),
                        ranges: Mutex::default(),
                    },
                )
            })
            .collect();
        Self(Arc::new(Inner {
            index,
            tables,
            next: 0.into(),
            commits: 0.into(),
            aborts: 0.into(),
        }))
    }
    pub fn physical(&self) -> &B {
        &self.0.index
    }
    pub fn verify_finished(&self) {
        let n = self.0.next.load(Relaxed);
        let commits = self.0.commits.load(Relaxed);
        let aborts = self.0.aborts.load(Relaxed);
        assert!(n > 0 && n == commits + aborts);
        for table in self.0.tables.values() {
            assert!(table.keys.is_empty());
            let p = table.ranges.lock().unwrap();
            assert!(p.writers.is_empty() && p.scans.is_empty());
        }
        println!("unified_2pl begins={n} commits={commits} aborts={aborts} locks_left=0");
    }
    fn check(&self, t: &Transaction<B>) -> Res<()> {
        if !Arc::ptr_eq(&self.0, &t.owner) || !t.active.get() {
            return Err(Error::TxnNotFound);
        }
        if t.doomed.get() {
            return Err(Error::TxnConflict);
        }
        Ok(())
    }
    // Only this layer acquires S/X locks or upgrades them. Negative point
    // lookups are locked too. Keep the write intent until physical rollback or commit.
    fn access<R>(
        &self,
        t: &Transaction<B>,
        c: Id,
        k: &[u8],
        write: bool,
        hint: Option<Hint>,
        op: impl FnOnce(&mut Held) -> Res<R>,
    ) -> Res<R> {
        self.check(t)?;
        let table = self.0.tables.get(&c).ok_or(Error::ContainerNotFound)?;
        let mut sets = t.sets.borrow_mut();
        let map = &mut sets.entry(c).or_default().entries;
        if !map.contains_key(k) {
            let got = if write {
                table.keys.try_exclusive(k.to_vec())
            } else {
                table.keys.try_shared(k.to_vec())
            };
            if !got {
                return t.conflict();
            }
            let mut h = Held {
                exclusive: write,
                entry: None,
                before: None,
            };
            if write && !t.intent(table, k) {
                table.keys.release_exclusive(k.to_vec());
                return t.conflict();
            }
            let result = self.0.index.get_raw(&t.batch, c, k, hint);
            let mut error = None;
            match result {
                Ok((v, p)) => {
                    h.entry = Some(RWEntry::Read(false, p));
                    h.before = Some(v);
                }
                Err(Error::KeyNotFound) => (),
                Err(e) => error = Some(e),
            }
            map.insert(k.to_vec(), h);
            if let Some(e) = error {
                t.doomed.set(true);
                return Err(e);
            }
        }
        let h = map.get_mut(k).unwrap();
        if write && !h.exclusive {
            if !table.keys.try_upgrade(k.to_vec()) {
                return t.conflict();
            }
            if !t.intent(table, k) {
                table.keys.downgrade(k);
                return t.conflict();
            }
            h.exclusive = true;
        }
        op(h)
    }
    fn read(&self, t: &Transaction<B>, c: Id, k: &[u8], hint: Option<Hint>) -> Res<Row> {
        self.access(t, c, k, false, hint, |h| {
            h.visible().ok_or(Error::KeyNotFound)
        })
    }
    fn set(
        &self,
        t: &Transaction<B>,
        c: Id,
        k: &[u8],
        value: Option<Vec<u8>>,
        insert: bool,
    ) -> Res<()> {
        self.access(t, c, k, true, None, |h| {
            let exists = matches!(
                h.entry,
                Some(RWEntry::Read(..) | RWEntry::Update(..) | RWEntry::Insert(..))
            );
            if insert && exists {
                return Err(Error::KeyExists);
            }
            if !insert && !exists {
                return Err(Error::KeyNotFound);
            }
            let fresh = h.before.is_none();
            let p = h.hint();
            h.entry = Some(match value {
                None => RWEntry::Delete(fresh, p),
                Some(v) if fresh => RWEntry::Insert(true, p, v),
                Some(v) => RWEntry::Update(false, p, v),
            });
            Ok(())
        })
    }
    fn complete(&self, t: &Transaction<B>, fail_after: Option<usize>) -> Res<()> {
        if !Arc::ptr_eq(&self.0, &t.owner) || !t.active.get() {
            return Err(Error::TxnNotFound);
        }
        if t.doomed.get() {
            t.cancel();
            return Err(Error::Aborted);
        }
        t.close_scans();
        let sets = t.sets.borrow();
        let idx = &self.0.index;
        let mut done: Vec<(Id, &[u8], &Held, bool)> = Vec::new();
        let mut failure = None;
        'apply: for (&c, local) in sets.iter() {
            for (k, h) in &local.entries {
                if !h.changed() {
                    continue;
                }
                assert!(h.exclusive);
                let v = match h.entry.as_ref().unwrap() {
                    RWEntry::Insert(_, _, v) | RWEntry::Update(_, _, v) => Some(v.as_slice()),
                    RWEntry::Delete(..) => None,
                    _ => unreachable!(),
                };
                if let Err(e) = idx.put_raw(&t.batch, c, k, h.hint(), h.before.is_some(), v) {
                    failure = Some(e);
                    break 'apply;
                }
                done.push((c, k, h, v.is_some()));
                if fail_after == Some(done.len()) {
                    failure = Some(Error::TxnConflict);
                    break 'apply;
                }
            }
        }
        if let Some(reason) = failure {
            // Zero uses volatile physical undo under our X locks; Foster compensates
            // the successfully applied prefix. A broken rollback invalidates the run.
            if !B::NATIVE_UNDO {
                for (c, k, h, exists) in done.into_iter().rev() {
                    idx.put_raw(&t.batch, c, k, h.hint(), exists, h.before.as_deref())
                        .expect("physical compensation failed");
                }
            }
            drop(sets);
            t.cancel();
            if reason != Error::TxnConflict {
                panic!("unexpected write under exclusive lock: {reason:?}")
            }
            return Err(Error::Aborted);
        }
        idx.finish(&t.batch, true)
            .expect("physical commit failed; discard this copy");
        drop(sets);
        t.release(true);
        Ok(())
    }
}
impl<B: Physical> Transaction<B> {
    fn conflict<T>(&self) -> Res<T> {
        self.doomed.set(true);
        Err(Error::TxnConflict)
    }
    fn intent(&self, table: &Table, k: &[u8]) -> bool {
        let mut p = table.ranges.lock().unwrap();
        if p.scans.iter().any(|(id, r)| *id != self.id && inside(r, k)) {
            return false;
        }
        assert!(p.writers.insert(k.to_vec(), self.id).is_none());
        true
    }
    fn close_scans(&self) {
        for ptr in self.cursors.borrow_mut().drain(..) {
            if let Some(c) = ptr.upgrade() {
                c.borrow_mut().take();
            }
        }
    }
    fn cancel(&self) {
        if self.active.get() {
            self.close_scans();
            self.owner
                .index
                .finish(&self.batch, false)
                .expect("physical abort failed");
            self.release(false);
        }
    }
    fn release(&self, ok: bool) {
        assert!(self.active.replace(false));
        for (c, set) in self.sets.borrow_mut().drain() {
            let table = &self.owner.tables[&c];
            if set.scans || set.entries.values().any(|r| r.exclusive) {
                let mut p = table.ranges.lock().unwrap();
                if set.scans {
                    p.scans.retain(|(id, _)| *id != self.id)
                }
                for (k, h) in &set.entries {
                    if h.exclusive {
                        assert_eq!(p.writers.remove(k), Some(self.id));
                    }
                }
            }
            for (k, h) in set.entries {
                if h.exclusive {
                    table.keys.release_exclusive(k)
                } else {
                    table.keys.release_shared(k)
                }
            }
        }
        if ok {
            self.owner.commits.fetch_add(1, Relaxed);
        } else {
            self.owner.aborts.fetch_add(1, Relaxed);
        }
    }
}
impl<B: Physical> Drop for Transaction<B> {
    fn drop(&mut self) {
        self.cancel()
    }
}

impl<B: Physical> TxnStorageTrait for Unified<B> {
    type TxnHandle = Transaction<B>;
    type IteratorHandle = Iter<B>;
    fn open_db(&self, o: DBOptions) -> Res<Db> {
        self.0.index.open_db(o)
    }
    fn close_db(&self, d: Db) -> Res<()> {
        self.0.index.close_db(d)
    }
    fn delete_db(&self, _: Db) -> Res<()> {
        Err(Error::AbortFailed)
    }
    fn create_container(&self, _: Db, _: ContainerOptions) -> Res<Id> {
        Err(Error::AbortFailed)
    }
    fn delete_container(&self, _: Db, _: Id) -> Res<()> {
        Err(Error::AbortFailed)
    }
    fn list_containers(&self, d: Db) -> Res<Vec<(Id, ContainerOptions)>> {
        self.0.index.list_containers(d)
    }
    fn raw_insert_value(&self, _: Db, _: Id, _: Vec<u8>, _: Vec<u8>) -> Res<()> {
        Err(Error::AbortFailed)
    }
    fn begin_txn(&self, d: Db, _: TxnOptions) -> Res<Transaction<B>> {
        if d != 0 {
            return Err(Error::DBNotFound);
        }
        let batch = self.0.index.start()?;
        Ok(Transaction {
            owner: self.0.clone(),
            id: self.0.next.fetch_add(1, Relaxed),
            batch,
            active: Cell::new(true),
            doomed: Cell::new(false),
            sets: RefCell::default(),
            cursors: RefCell::default(),
        })
    }
    fn commit_txn(&self, t: &Transaction<B>, lazy: bool) -> Res<()> {
        assert!(!lazy);
        self.complete(t, None)
    }
    fn abort_txn(&self, t: &Transaction<B>) -> Res<()> {
        if !Arc::ptr_eq(&self.0, &t.owner) {
            return Err(Error::TxnNotFound);
        }
        t.cancel();
        Ok(())
    }
    fn drop_txn(&self, t: Transaction<B>) -> Res<()> {
        self.abort_txn(&t)
    }
    fn wait_for_txn(&self, t: &Transaction<B>) -> Res<()> {
        if t.active.get() {
            Err(Error::TxnConflict)
        } else {
            Ok(())
        }
    }
    fn num_values(&self, t: &Transaction<B>, c: Id) -> Res<usize> {
        let i = self.scan_range(t, c, ScanOptions::default())?;
        self.iter_for_each(t, &i, &mut |_, _| true)
            .map(|n| n as usize)
    }
    fn check_value<K: AsRef<[u8]>>(&self, t: &Transaction<B>, c: Id, k: K) -> Res<bool> {
        match self.get_value(t, c, k) {
            Ok(_) => Ok(true),
            Err(Error::KeyNotFound) => Ok(false),
            Err(e) => Err(e),
        }
    }
    fn get_value<K: AsRef<[u8]>>(&self, t: &Transaction<B>, c: Id, k: K) -> Res<Vec<u8>> {
        let (v, _) = self.read(t, c, k.as_ref(), None)?;
        if let Some(p) = self.0.tables[&c].primary {
            let (pk, h) = self.0.index.unpack(&v);
            return self.read(t, p, pk, h).map(|r| r.0);
        }
        Ok(v)
    }
    fn insert_value(&self, t: &Transaction<B>, c: Id, k: Vec<u8>, v: Vec<u8>) -> Res<()> {
        let tab = self.0.tables.get(&c).ok_or(Error::ContainerNotFound)?;
        let v = if tab.primary.is_some() {
            self.0.index.secondary_value(&v)
        } else {
            v
        };
        self.set(t, c, &k, Some(v), true)
    }
    fn insert_values(&self, t: &Transaction<B>, c: Id, kvs: Vec<Pair>) -> Res<()> {
        for (k, v) in kvs {
            self.insert_value(t, c, k, v)?
        }
        Ok(())
    }
    fn update_value<K: AsRef<[u8]>>(&self, t: &Transaction<B>, c: Id, k: K, v: Vec<u8>) -> Res<()> {
        let tab = self.0.tables.get(&c).ok_or(Error::ContainerNotFound)?;
        let v = if tab.primary.is_some() {
            self.0.index.secondary_value(&v)
        } else {
            v
        };
        self.set(t, c, k.as_ref(), Some(v), false)
    }
    fn update_value_with_func<K: AsRef<[u8]>, F: FnOnce(&mut [u8])>(
        &self,
        t: &Transaction<B>,
        c: Id,
        k: K,
        f: F,
    ) -> Res<()> {
        if self
            .0
            .tables
            .get(&c)
            .ok_or(Error::ContainerNotFound)?
            .primary
            .is_some()
        {
            return Err(Error::AbortFailed);
        }
        let mut v = self.get_value(t, c, k.as_ref())?;
        f(&mut v);
        self.update_value(t, c, k, v)
    }
    fn delete_value<K: AsRef<[u8]>>(&self, t: &Transaction<B>, c: Id, k: K) -> Res<()> {
        self.set(t, c, k.as_ref(), None, false)
    }
    fn scan_range(&self, t: &Transaction<B>, c: Id, r: ScanOptions) -> Res<Iter<B>> {
        self.check(t)?;
        let table = self.0.tables.get(&c).ok_or(Error::ContainerNotFound)?;
        {
            let mut p = table.ranges.lock().unwrap();
            if p.writers
                .range(r.lower_inc.clone()..)
                .take_while(|(k, _)| inside(&r, k))
                .any(|(_, id)| *id != t.id)
            {
                return t.conflict();
            }
            p.scans.push((
                t.id,
                ScanOptions {
                    lower_inc: r.lower_inc.clone(),
                    upper_exc: r.upper_exc.clone(),
                },
            ));
        }
        let pending = {
            let mut sets = t.sets.borrow_mut();
            let s = sets.entry(c).or_default();
            s.scans = true;
            let mut keys = s
                .entries
                .iter()
                .filter(|(k, h)| inside(&r, k) && matches!(h.entry, Some(RWEntry::Insert(..))))
                .map(|(k, _)| k.clone())
                .collect::<Vec<_>>();
            keys.sort_unstable();
            keys.into()
        };
        let raw = self.0.index.open_raw(&t.batch, c, r)?;
        let cur = Rc::new(RefCell::new(Some(raw)));
        let mut cursors = t.cursors.borrow_mut();
        cursors.retain(|w| w.strong_count() > 0);
        cursors.push(Rc::downgrade(&cur));
        Ok(Iter {
            tx: t.id,
            owner: Arc::downgrade(&self.0),
            c,
            cursor: cur,
            head: RefCell::default(),
            pending: RefCell::new(pending),
            eof: Cell::new(false),
        })
    }
    fn iter_next(&self, t: &Transaction<B>, i: &Iter<B>) -> Res<Option<Pair>> {
        self.check(t)?;
        if i.tx != t.id || !std::sync::Weak::ptr_eq(&i.owner, &Arc::downgrade(&self.0)) {
            return Err(Error::TxnNotFound);
        }
        let idx = &self.0.index;
        loop {
            let mut cur = i.cursor.borrow_mut();
            let mut head = i.head.borrow_mut();
            let mut pending = i.pending.borrow_mut();
            if head.is_none() && !i.eof.get() {
                *head = idx.next_raw(&t.batch, cur.as_mut().unwrap())?;
                if head.is_none() {
                    i.eof.set(true);
                    cur.take();
                }
            }
            let mine = pending
                .front()
                .is_some_and(|k| head.as_ref().is_none_or(|(raw, ..)| k < raw));
            let (k, v, physical) = if mine {
                let k = pending.pop_front().unwrap();
                let v = t.sets.borrow()[&i.c].entries[&k].visible();
                (k, v, false)
            } else if let Some((k, v, hint)) = head.take() {
                let table = &self.0.tables[&i.c];
                let mut sets = t.sets.borrow_mut();
                let s = sets.get_mut(&i.c).unwrap();
                let v = if let Some(h) = s.entries.get(&k) {
                    h.visible()
                } else {
                    if !table.keys.try_shared(k.clone()) {
                        return t.conflict();
                    }
                    s.entries.insert(
                        k.clone(),
                        Held {
                            exclusive: false,
                            entry: Some(RWEntry::Read(false, hint)),
                            before: Some(v.clone()),
                        },
                    );
                    Some((v, hint))
                };
                (k, v, true)
            } else {
                return Ok(None);
            };
            let Some((v, _)) = v else { continue };
            if let Some(p) = self.0.tables[&i.c].primary {
                let (pk, h) = idx.unpack(&v);
                let (row, pos) = self.read(t, p, pk, h)?;
                if physical
                    && matches!(
                        t.sets.borrow()[&i.c].entries[&k].entry,
                        Some(RWEntry::Read(..))
                    )
                {
                    idx.repair(cur.as_mut().unwrap(), pk, h, pos);
                }
                return Ok(Some((k, row)));
            }
            return Ok(Some((k, v)));
        }
    }
    fn iter_for_each(
        &self,
        t: &Transaction<B>,
        i: &Iter<B>,
        f: &mut dyn FnMut(&[u8], &[u8]) -> bool,
    ) -> Res<u64> {
        let mut n = 0;
        while let Some((k, v)) = self.iter_next(t, i)? {
            n += 1;
            if !f(&k, &v) {
                break;
            }
        }
        Ok(n)
    }
    fn drop_iterator_handle(&self, i: Iter<B>) -> Res<()> {
        drop(i);
        Ok(())
    }
}
/// Run against an empty throwaway database in an isolated process. Exercise
/// production adapters and transaction methods, including deliberate partial failure.
pub fn selftest<B: Physical>(idx: B) {
    let p = idx
        .create_container(
            0,
            ContainerOptions::primary("self_primary", ContainerDS::BTree),
        )
        .unwrap();
    let s = idx
        .create_container(
            0,
            ContainerOptions::secondary("self_secondary", ContainerDS::BTree, p),
        )
        .unwrap();
    let db = Unified::new(idx);
    let begin = || db.begin_txn(0, TxnOptions::default()).unwrap();
    let scan = |t: &Transaction<B>, c, lo: u8, hi: u8| {
        db.scan_range(
            t,
            c,
            ScanOptions {
                lower_inc: vec![lo],
                upper_exc: vec![hi],
            },
        )
    };
    let t = begin();
    db.insert_value(&t, p, vec![10], vec![1]).unwrap();
    db.insert_value(&t, p, vec![30], vec![3]).unwrap();
    db.insert_value(&t, s, vec![90], vec![10]).unwrap();
    assert_eq!(
        db.0.index.get_raw(&t.batch, p, &[10], None),
        Err(Error::KeyNotFound)
    );
    assert_eq!(db.get_value(&t, s, [90]).unwrap(), [1]);
    db.commit_txn(&t, false).unwrap();
    let t = begin();
    db.insert_value(&t, p, vec![20], vec![2]).unwrap();
    db.update_value_with_func(&t, p, [10], |v| v[0] = 4)
        .unwrap();
    db.delete_value(&t, p, [30]).unwrap();
    assert_eq!(db.0.index.get_raw(&t.batch, p, &[10], None).unwrap().0, [1]);
    assert_eq!(db.0.index.get_raw(&t.batch, p, &[30], None).unwrap().0, [3]);
    let i = scan(&t, p, 5, 40).unwrap();
    assert_eq!(db.iter_next(&t, &i).unwrap(), Some((vec![10], vec![4])));
    assert_eq!(db.iter_next(&t, &i).unwrap(), Some((vec![20], vec![2])));
    assert!(db.iter_next(&t, &i).unwrap().is_none());
    let si = scan(&t, s, 89, 91).unwrap();
    assert_eq!(db.iter_next(&t, &si).unwrap(), Some((vec![90], vec![4])));
    db.abort_txn(&t).unwrap();
    assert_eq!(db.iter_next(&t, &si), Err(Error::TxnNotFound));
    let t = begin();
    assert_eq!(db.get_value(&t, p, [10]).unwrap(), [1]);
    assert_eq!(db.get_value(&t, p, [30]).unwrap(), [3]);
    assert_eq!(db.get_value(&t, p, [20]), Err(Error::KeyNotFound));
    assert_eq!(db.get_value(&t, s, [90]).unwrap(), [1]);
    // A second thread must fail immediately, without entering a Zero lock wait.
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let w = begin();
                assert_eq!(
                    db.update_value(&w, p, [10], vec![9]),
                    Err(Error::TxnConflict)
                );
                db.abort_txn(&w).unwrap();
            })
            .join()
            .unwrap();
    });
    db.commit_txn(&t, false).unwrap();
    let t = begin();
    let i = scan(&t, p, 11, 29).unwrap();
    assert_eq!(db.iter_next(&t, &i).unwrap(), None);
    drop(i);
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let w = begin();
                assert_eq!(
                    db.insert_value(&w, p, vec![22], vec![7]),
                    Err(Error::TxnConflict)
                );
                db.abort_txn(&w).unwrap();
                let w = begin();
                db.insert_value(&w, p, vec![29], vec![8]).unwrap();
                db.commit_txn(&w, false).unwrap();
            })
            .join()
            .unwrap();
    });
    db.commit_txn(&t, false).unwrap();
    let t = begin();
    db.update_value(&t, p, [10], vec![9]).unwrap();
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let w = begin();
                assert_eq!(db.get_value(&w, p, [10]), Err(Error::TxnConflict));
                drop(w);
                let w = begin();
                assert!(matches!(scan(&w, p, 10, 12), Err(Error::TxnConflict)));
                drop(w);
            })
            .join()
            .unwrap();
    });
    db.abort_txn(&t).unwrap();
    let t = begin();
    db.update_value(&t, p, [10], vec![6]).unwrap();
    db.delete_value(&t, p, [30]).unwrap();
    db.insert_value(&t, p, vec![20], vec![2]).unwrap();
    db.insert_value(&t, s, vec![91], vec![20]).unwrap();
    assert_eq!(db.complete(&t, Some(3)), Err(Error::Aborted));
    let t = begin();
    assert_eq!(db.get_value(&t, p, [10]).unwrap(), [1]);
    assert_eq!(db.get_value(&t, p, [30]).unwrap(), [3]);
    assert_eq!(db.get_value(&t, p, [20]), Err(Error::KeyNotFound));
    assert_eq!(
        db.0.index.get_raw(&t.batch, s, &[91], None),
        Err(Error::KeyNotFound)
    );
    db.update_value_with_func(&t, p, [10], |v| v[0] = 8)
        .unwrap();
    db.delete_value(&t, p, [30]).unwrap();
    db.insert_value(&t, p, vec![20], vec![2]).unwrap();
    db.insert_value(&t, s, vec![91], vec![20]).unwrap();
    db.commit_txn(&t, false).unwrap();
    let t = begin();
    assert_eq!(db.get_value(&t, p, [10]).unwrap(), [8]);
    assert_eq!(db.get_value(&t, p, [30]), Err(Error::KeyNotFound));
    assert_eq!(db.get_value(&t, s, [91]).unwrap(), [2]);
    db.commit_txn(&t, false).unwrap();
    db.verify_finished();
    println!("unified_selftest PASS");
}
