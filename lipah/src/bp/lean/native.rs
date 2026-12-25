//! Lean page operations for the native record and next-key lock protocol.
use super::*;
use crate::txn_storage::{
    locktable::ConcurrentLockTable,
    ondisk_2pl::{
        native::{reserve, NativeTable},
        NoWaitTxn, RWEntry, ReadWriteSet,
    },
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

pub(super) struct Table<'a> {
    tree: Arc<Tree>,
    pool: &'a Pool,
    pub(super) primary: Option<u16>,
}
impl LeanStore {
    pub(super) fn table(&self, id: u16) -> Res<Table<'_>> {
        let schema = self.db.schema.load();
        let (opts, tree) = schema.get(id as usize).ok_or(Status::ContainerNotFound)?;
        Ok(Table {
            tree: tree.clone(),
            pool: self.pool(),
            primary: match opts.container_type() {
                ContainerType::Primary => None,
                ContainerType::Secondary(c) => Some(c),
            },
        })
    }
}
impl Table<'_> {
    fn first(&self, key: &[u8]) -> Res<Option<node::Row>> {
        self.tree.first_ge(self.pool, key).map_err(status)
    }
}
fn successor(row: &Option<node::Row>) -> &[u8] {
    row.as_ref().map_or(&[], |(k, _)| k.as_slice())
}
impl NativeTable for Table<'_> {
    fn id(&self) -> u16 {
        self.tree.c.c_id()
    }
    fn locks(&self) -> &ConcurrentLockTable {
        &self.tree.locks
    }
    fn visit<T>(
        &self,
        k: &[u8],
        _: Option<RecordHandle>,
        f: impl FnOnce(&[u8], RecordHandle) -> Res<T>,
    ) -> Res<T> {
        self.tree
            .visit(self.pool, k, |v| f(v, RecordHandle::default()))
            .map_err(status)?
    }
    fn insert_ghost(
        &self,
        set: &ReadWriteSet,
        k: &[u8],
        v: &[u8],
        _: Option<RecordHandle>,
    ) -> Res<RecordHandle> {
        let first = self.first(k)?;
        let next = successor(&first);
        if k.is_empty() || next == k {
            return Err(Status::KeyExists);
        }
        reserve(self.locks(), set, k, next, || {
            // Splits may separate the target slot and successor. Re-seek under
            // the successor X lock before publishing the physical reservation.
            if successor(&self.first(k)?) != next {
                return Err(Status::TxnConflict);
            }
            self.tree
                .put_record(self.pool, k, false, Some(v), true)
                .map_err(status)?;
            Ok(RecordHandle::default())
        })
    }
    fn apply(&self, k: &[u8], e: &RWEntry, commit: bool) {
        let value = match (commit, e) {
            (true, RWEntry::Insert(..)) => {
                self.tree
                    .clear_ghost(self.pool, k)
                    .expect("cannot publish Lean insert");
                return;
            }
            (true, RWEntry::Update(_, _, v)) => Some(v.as_slice()),
            (false, _) | (true, RWEntry::Delete(..)) => None,
            _ => unreachable!(),
        };
        self.tree
            .put(self.pool, k, true, value)
            .expect("cannot finish locked Lean record");
    }
}
pub struct Txn {
    db: Arc<Database>,
    inner: NoWaitTxn,
    live: Cell<bool>,
    scan_paths: RefCell<Vec<Weak<RefCell<tree::ScanPath>>>>,
    identity: Rc<()>,
}
impl Txn {
    pub(super) fn new(db: Arc<Database>) -> Self {
        Self {
            db,
            inner: NoWaitTxn::new_native(),
            live: Cell::new(true),
            scan_paths: Default::default(),
            identity: Rc::new(()),
        }
    }
    pub(super) fn active(&self, s: &LeanStore) -> Res<&NoWaitTxn> {
        if self.live.get() && Arc::ptr_eq(&self.db, &s.db) {
            Ok(&self.inner)
        } else {
            Err(Status::TxnNotFound)
        }
    }
    pub(super) fn finish(&self, s: &LeanStore, commit: bool) -> Res<()> {
        self.active(s)?;
        for p in self.scan_paths.borrow_mut()
            .drain(..).filter_map(|w|w.upgrade())
        {
            p.take();
        }
        self.live.set(false);
        self.inner
            .finish_native(|c| s.table(c).expect("unknown locked Lean table"), commit);
        Ok(())
    }
    pub(super) fn scan(&self, s: &LeanStore, c: u16, r: ScanOptions) -> Res<Scan> {
        self.active(s)?;
        s.table(c)?;
        let path = Rc::new(
            RefCell::new(tree::ScanPath::default())
        );

        let mut paths = self.scan_paths.borrow_mut();

        paths.retain(|w| w.strong_count() != 0);
        paths.push(Rc::downgrade(&path));

        Ok(Scan {
            path,
            container: c,
            start: RefCell::new(Some(r.lower_inc)),
            upper: r.upper_exc,
            owner: Rc::downgrade(&self.identity),
        })
    }
}
impl Drop for Txn {
    fn drop(&mut self) {
        if self.live.get() {
            self.finish(
                &LeanStore {
                    db: self.db.clone(),
                },
                false,
            )
            .expect("abandoning Lean transaction");
        }
    }
}
pub struct Scan {
    container: u16,
    start: RefCell<Option<Vec<u8>>>,
    upper: Vec<u8>,
    path: Rc<RefCell<tree::ScanPath>>,
    owner: Weak<()>,
}
impl Scan {
    pub(super) fn next(&self, s: &LeanStore, t: &Txn) -> Res<Option<node::Row>> {
        let tx = t.active(s)?;
        if !Weak::ptr_eq(&self.owner, &Rc::downgrade(&t.identity)) {
            return Err(Status::TxnNotFound);
        }
        let table = s.table(self.container)?;
        let set = tx.get_or_create_rwset(self.container);
        let mut cursor = self.start.borrow_mut();
        while let Some(start) = cursor.as_ref() {
            let (current, crossed) = table
                .tree
                .seek_scan(s.pool(), &mut self.path.borrow_mut(), start, |row, crossed| {
                    let key = successor(&row);
                    if set.get(key).is_none() {
                        if !table.locks().try_shared(key.to_vec()) {
                            return Err(Status::TxnConflict);
                        }
                        set.insert(key.to_vec(), RWEntry::Read(false, RecordHandle::default()));
                    }
                    Ok((row, crossed))
                })
                .map_err(status)??;
            // If we released an empty leaf before locking its successor,
            // recheck the gap once under that lock. On the usual leaf path
            // the physical read latch already couples lookup and locking.
            if crossed && successor(&table.first(start)?) != successor(&current) {
                return Err(Status::TxnConflict);
            }
            let Some((key, mut value)) = current else {
                self.path.take();
                *cursor = None;
                break;
            };
            if !self.upper.is_empty() && key >= self.upper {
                self.path.take();
                *cursor = None;
                break;
            }
            let mut after = key.clone();
            after.push(0);
            *cursor = Some(after);
            match set.get(&key).unwrap() {
                RWEntry::Delete(..) => continue,
                RWEntry::Update(_, _, v) | RWEntry::Insert(_, _, v) => value = v.clone(),
                RWEntry::Read(..) => {}
            }
            if let Some(primary) = table.primary {
                value = tx.native_read(&s.table(primary)?, &value, None)?.0;
            }
            return Ok(Some((key, value)));
        }
        Ok(None)
    }
}
