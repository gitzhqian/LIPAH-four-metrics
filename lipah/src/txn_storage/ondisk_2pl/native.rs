//! Physical operations required by the original no-wait record/next-key protocol.
use super::*;

pub(crate) type Result<T> = std::result::Result<T, TxnStorageStatus>;

pub(crate) trait NativeTable {
    fn id(&self) -> ContainerId;
    fn locks(&self) -> &LockTable;
    /// Run the lock acquisition while the observed record is still stable.
    fn visit<T>(
        &self,
        key: &[u8],
        hint: Option<RecordHandle>,
        f: impl FnOnce(&[u8], RecordHandle) -> Result<T>,
    ) -> Result<T>;
    fn insert_ghost(
        &self,
        set: &ReadWriteSet,
        key: &[u8],
        value: &[u8],
        hint: Option<RecordHandle>,
    ) -> Result<RecordHandle>;
    fn apply(&self, key: &[u8], entry: &RWEntry, commit: bool);
}

/// Keep the successor stable until the reservation is in the index. On a
/// failed physical insertion, undo only the locks acquired by this operation.
pub(crate) fn reserve<T>(
    locks: &LockTable,
    set: &ReadWriteSet,
    key: &[u8],
    next: &[u8],
    publish: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let held = set.get(next);
    match held {
        Some(RWEntry::Read(..)) if !locks.try_upgrade(next.to_vec()) => {
            return Err(TxnStorageStatus::TxnConflict)
        }
        None if !locks.try_exclusive(next.to_vec()) => return Err(TxnStorageStatus::TxnConflict),
        _ => {}
    }
    let result = if locks.try_exclusive(key.to_vec()) {
        let r = publish();
        if r.is_err() {
            locks.release_exclusive(key.to_vec());
        }
        r
    } else {
        Err(TxnStorageStatus::TxnConflict)
    };
    match held {
        Some(RWEntry::Read(..)) => locks.downgrade(next),
        None => locks.release_exclusive(next.to_vec()),
        _ => {}
    }
    result
}

impl NoWaitTxn {
    pub(crate) fn new_native() -> Self {
        Self {
            rwset: UnsafeCell::new(HashMap::new()),
        }
    }
    pub(crate) fn native_read(
        &self,
        table: &impl NativeTable,
        key: &[u8],
        hint: Option<RecordHandle>,
    ) -> Result<(Vec<u8>, RecordHandle)> {
        let set = self.get_or_create_rwset(table.id());
        match set.get_mut(key) {
            Some(RWEntry::Read(_, pos)) => table.visit(key, Some(*pos), |v, h| {
                *pos = h;
                Ok((v.to_vec(), h))
            }),
            Some(RWEntry::Insert(_, h, v) | RWEntry::Update(_, h, v)) => Ok((v.clone(), *h)),
            Some(RWEntry::Delete(..)) => Err(TxnStorageStatus::KeyNotFound),
            None => table.visit(key, hint, |v, h| {
                if !table.locks().try_shared(key.to_vec()) {
                    return Err(TxnStorageStatus::TxnConflict);
                }
                set.insert(key.to_vec(), RWEntry::Read(false, h));
                Ok((v.to_vec(), h))
            }),
        }
    }
    pub(crate) fn native_insert(
        &self,
        table: &impl NativeTable,
        k: &[u8],
        v: &[u8],
        hint: Option<RecordHandle>,
    ) -> Result<RecordHandle> {
        let set = self.get_or_create_rwset(table.id());
        if let Some(e) = set.get_mut(k) {
            if let RWEntry::Delete(ghost, h) = *e {
                *e = RWEntry::Update(ghost, h, v.to_vec());
                return Ok(h);
            }
            return Err(TxnStorageStatus::KeyExists);
        }
        let h = table.insert_ghost(set, k, v, hint)?;
        set.insert(k.to_vec(), RWEntry::Insert(true, h, v.to_vec()));
        Ok(h)
    }
    pub(crate) fn native_change(
        &self,
        table: &impl NativeTable,
        k: &[u8],
        v: Option<&[u8]>,
        hint: Option<RecordHandle>,
    ) -> Result<RecordHandle> {
        let set = self.get_or_create_rwset(table.id());
        let entry = |ghost, h| match v {
            Some(v) => RWEntry::Update(ghost, h, v.to_vec()),
            None => RWEntry::Delete(ghost, h),
        };
        if let Some(e) = set.get_mut(k) {
            if matches!(e, RWEntry::Delete(..)) {
                return Err(TxnStorageStatus::KeyNotFound);
            }
            if matches!(e, RWEntry::Read(..)) && !table.locks().try_upgrade(k.to_vec()) {
                return Err(TxnStorageStatus::TxnConflict);
            }
            let h = e.physical_address();
            *e = entry(e.ghost_inserted(), h);
            return Ok(h);
        }
        table.visit(k, hint, |_, h| {
            if !table.locks().try_exclusive(k.to_vec()) {
                return Err(TxnStorageStatus::TxnConflict);
            }
            set.insert(k.to_vec(), entry(false, h));
            Ok(h)
        })
    }
    pub(crate) fn finish_native<T: NativeTable>(
        &self,
        table: impl Fn(ContainerId) -> T,
        commit: bool,
    ) {
        let sets = unsafe { &*self.rwset.get() };
        if commit {
            for (&id, set) in sets {
                let t = table(id);
                for (k, e) in set.iter() {
                    if matches!(e, RWEntry::Read(..)) {
                        t.locks().release_shared(k.clone());
                    }
                }
            }
        }
        for (&id, set) in sets {
            let t = table(id);
            for (k, e) in set.iter() {
                if matches!(e, RWEntry::Read(..)) {
                    if !commit {
                        t.locks().release_shared(k.clone());
                    }
                } else {
                    if commit || e.ghost_inserted() {
                        t.apply(k, e, commit);
                    }
                    t.locks().release_exclusive(k.clone());
                }
            }
        }
    }
}

pub(super) struct FosterTable<'a, M: MemPool> {
    id: u16,
    tree: &'a FosterBtree<M>,
    locks: &'a LockTable,
}
impl<'a, M: MemPool> From<&'a PrimaryStorage<M>> for FosterTable<'a, M> {
    fn from(s: &'a PrimaryStorage<M>) -> Self {
        Self {
            id: s.c_id,
            tree: &s.btree,
            locks: &s.locktable,
        }
    }
}
impl<'a, M: MemPool> From<&'a SecondaryStorage<M>> for FosterTable<'a, M> {
    fn from(s: &'a SecondaryStorage<M>) -> Self {
        Self {
            id: s.c_id,
            tree: &s.btree,
            locks: &s.locktable,
        }
    }
}
impl<M: MemPool> NativeTable for FosterTable<'_, M> {
    fn id(&self) -> u16 {
        self.id
    }
    fn locks(&self) -> &LockTable {
        self.locks
    }
    fn visit<T>(
        &self,
        k: &[u8],
        h: Option<RecordHandle>,
        f: impl FnOnce(&[u8], RecordHandle) -> Result<T>,
    ) -> Result<T> {
        let hint = h.filter(|_| SLOT_HINTS).map(native_hint);
        let page = self.tree.traverse_to_leaf_for_read_with_hint(
            k,
            hint.map(|(h, _)| record_handle_to_pf_key(&h, self.id)),
        );
        let i = record_slot(&page, k, hint).ok_or(TxnStorageStatus::KeyNotFound)?;
        f(
            page.get_val(i),
            native_position(page.get_id(), page.frame_id(), i),
        )
    }
    fn insert_ghost(
        &self,
        set: &ReadWriteSet,
        k: &[u8],
        v: &[u8],
        h: Option<RecordHandle>,
    ) -> Result<RecordHandle> {
        let hint = h.filter(|_| SLOT_HINTS).map(native_hint);
        let mut p = self.tree.traverse_to_leaf_for_write_with_hint(
            k,
            hint.map(|(h, _)| record_handle_to_pf_key(&h, self.id)),
        );
        let i = p.upper_bound_slot_id(&BTreeKey::new(k)) - 1;
        if i != 0 && p.get_raw_key(i) == k {
            return Err(TxnStorageStatus::KeyExists);
        }
        let next = p.get_raw_key(i + 1).to_vec();
        reserve(self.locks, set, k, &next, || {
            self.tree.insert_at_slot_or_split(&mut p, i + 1, k, v, true);
            Ok(native_position(p.get_id(), p.frame_id(), i + 1))
        })
    }
    fn apply(&self, k: &[u8], e: &RWEntry, commit: bool) {
        let hint = SLOT_HINTS.then(|| native_hint(e.physical_address()));
        let mut p = self.tree.traverse_to_leaf_for_write_with_hint(
            k,
            hint.map(|(h, _)| record_handle_to_pf_key(&h, self.id)),
        );
        let i = record_slot(&p, k, hint).expect("locked key vanished");
        if !commit {
            p.remove_at(i);
            return;
        }
        match e {
            RWEntry::Update(ghost, _, v) => {
                if *ghost {
                    p.unghostify_at(i);
                }
                self.tree.update_at_slot_or_split(&mut p, i, k, v);
            }
            RWEntry::Insert(..) => p.unghostify_at(i),
            RWEntry::Delete(..) => p.remove_at(i),
            RWEntry::Read(..) => unreachable!(),
        }
    }
}
