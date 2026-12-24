//! LeanStore-style B+ tree with two interchangeable child-reference encodings.
mod native;
mod node;
mod pool;
pub mod space;
mod tree;
use crate::{
    bp::{ContainerId, ContainerKey, DatabaseId},
    container::ContainerManager,
    page::{Page, PAGE_SIZE},
    txn_storage::{
        ContainerOptions, ContainerType, DBOptions, ScanOptions, TxnOptions, TxnStorageStatus,
        TxnStorageStatus as Status, TxnStorageTrait,
    },
    txn_storage2::field::RecordHandle,
};
use arc_swap::ArcSwap;
pub use pool::Pool;
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
pub use tree::Cursor;
use tree::Tree;
pub(super) fn map_bytes<K: Eq + std::hash::Hash, V>(map: &dashmap::DashMap<K, V>) -> usize {
    std::mem::size_of_val(map.shards())
        + map
            .shards()
            .iter()
            .map(|s| s.read().allocation_info().1.size())
            .sum::<usize>()
}
type Res<T> = Result<T, Status>;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Swip,
    Pid,
}
impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Swip => "lean-swip",
            Self::Pid => "lean-pid",
        }
    }
    pub fn env() -> Option<Self> {
        match std::env::var("LIPAH_BACKEND").as_deref() {
            Ok("lean-swip") => Some(Self::Swip),
            Ok("lean-pid") => Some(Self::Pid),
            _ => None,
        }
    }
}
struct Database {
    pool: Arc<Pool>,
    path: PathBuf,
    schema: ArcSwap<Vec<(ContainerOptions, Arc<Tree>)>>,
    ddl: Mutex<()>,
    dirty_schema: std::sync::atomic::AtomicBool,
}
impl Database {
    fn checkpoint(&self) -> io::Result<()> {
        use std::sync::atomic::Ordering::{Acquire, Release};
        let _ddl = self.ddl.lock().unwrap();
        self.pool.flush()?;
        if self.dirty_schema.load(Acquire) {
            self.save_schema(&self.schema.load())?;
            self.dirty_schema.store(false, Release);
        }
        Ok(())
    }
    fn save_schema(&self, rows: &[(ContainerOptions, Arc<Tree>)]) -> io::Result<()> {
        let temp = self.path.with_extension("new");
        let mut f = fs::File::create(&temp)?;
        f.write_all(b"LEANBP01")?;
        f.write_all(&(PAGE_SIZE as u32).to_le_bytes())?;
        for (o, _) in rows {
            let b = o.to_bytes();
            f.write_all(&(b.len() as u32).to_le_bytes())?;
            f.write_all(&b)?
        }
        f.sync_all()?;
        fs::rename(temp, &self.path)?;
        fs::File::open(self.path.parent().unwrap())?.sync_all()?;
        Ok(())
    }
}
impl Drop for Database {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            if let Err(e) = self.checkpoint() {
                eprintln!("Lean clean shutdown failed: {e}")
            }
        }
    }
}
pub struct LeanStore {
    db: Arc<Database>,
}
fn status(e: io::Error) -> Status {
    match e.kind() {
        io::ErrorKind::NotFound => Status::KeyNotFound,
        io::ErrorKind::AlreadyExists => Status::KeyExists,
        _ => {
            eprintln!("Lean physical operation failed: {e}");
            Status::AbortFailed
        }
    }
}
impl LeanStore {
    pub fn open(
        path: &Path,
        frames: usize,
        mode: Mode,
        create: bool,
        direct: bool,
    ) -> io::Result<Self> {
        if !matches!(PAGE_SIZE, 4096 | 16384) {
            return Err(io::Error::other("Lean page size must be 4 KiB or 16 KiB"));
        }
        let schema = path.join("lean-v1.schema");
        let mut opts = Vec::new();
        if create {
            fs::create_dir_all(path)?;
            if fs::read_dir(path)?.next().is_some() {
                return Err(io::Error::other("Lean load needs an empty directory"));
            }
        } else {
            let mut file = fs::File::open(&schema)?;
            let mut header = [0; 12];
            file.read_exact(&mut header)?;
            if &header[..8] != b"LEANBP01" || header[8..] != (PAGE_SIZE as u32).to_le_bytes() {
                return Err(io::Error::other("incompatible Lean page format"));
            }
            let mut rest = Vec::new();
            file.read_to_end(&mut rest)?;
            let mut rest = rest.as_slice();
            while !rest.is_empty() {
                if rest.len() < 4 {
                    return Err(io::Error::other("truncated Lean schema"));
                }
                let n = u32::from_le_bytes(rest[..4].try_into().unwrap()) as usize;
                rest = &rest[4..];
                if n < 4
                    || n > rest.len()
                    || rest[0] > 2
                    || rest[1] > 1
                    || std::str::from_utf8(&rest[4..n]).is_err()
                {
                    return Err(io::Error::other("invalid Lean table descriptor"));
                }
                let opt = ContainerOptions::from_bytes(&rest[..n]);
                rest = &rest[n..];
                let id = u16::try_from(opts.len()).map_err(io::Error::other)?;
                opts.push((opt, Arc::new(Tree::at(id))));
            }
        }
        let pool = Pool::new(
            frames,
            Arc::new(ContainerManager::new(path, direct, false)?),
            mode,
        )?;
        if opts.len() + 10 > frames {
            return Err(io::Error::other(
                "Lean frame budget too small for table roots and split reserve",
            ));
        }
        pool.set_trees(opts.len());
        Ok(Self {
            db: Arc::new(Database {
                pool: Arc::new(pool),
                path: schema,
                schema: ArcSwap::from_pointee(opts),
                ddl: Mutex::new(()),
                dirty_schema: create.into(),
            }),
        })
    }
    pub fn pool(&self) -> &Arc<Pool> {
        &self.db.pool
    }
    fn tree(&self, c: u16) -> Res<Arc<Tree>> {
        self.db
            .schema
            .load()
            .get(c as usize)
            .map(|x| x.1.clone())
            .ok_or(Status::ContainerNotFound)
    }
    pub fn verify_finished(&self) {
        assert!(self
            .db
            .schema
            .load()
            .iter()
            .all(|(_, tree)| tree.locks.is_empty()));
    }
    pub fn flush(&self) -> io::Result<()> {
        self.db.checkpoint()
    }
    // Read canonical pages directly under quiescence. Building a catalogue
    // must not populate the measured buffer pool or displace warm pages.
    pub fn catalog(&self, w: &mut impl Write) -> io::Result<()> {
        let residents = self.pool().index_for_catalog();
        writeln!(w, "store,pid,role,rank")?;
        let mut g = Box::new(Page::new_empty());
        for (c, (opt, _)) in self.db.schema.load().iter().enumerate() {
            let file = self
                .pool()
                .cm()
                .get_container(ContainerKey::new(0, c as u16));
            let kind = if matches!(opt.container_type(), ContainerType::Primary) {
                "primary"
            } else {
                "secondary"
            };
            let mut pending = vec![0u32];
            let mut seen = vec![false; file.num_pages()];
            let mut rank = 0;
            while let Some(pid) = pending.pop() {
                let visited = seen
                    .get_mut(pid as usize)
                    .ok_or_else(|| io::Error::other("child PID outside container"))?;
                if std::mem::replace(visited, true) {
                    return Err(io::Error::other("duplicate incoming tree edge"));
                }
                if let Some(&frame) = residents.get(&(c as u16, pid)) {
                    g = self.pool().copy_for_catalog(frame)
                } else {
                    file.read_page(pid, &mut g)?
                }
                node::check_disk(&g, pid)?;
                if node::level(&g) == 0 {
                    writeln!(w, "{c},{pid},{kind}_leaf,{rank}")?;
                    rank += 1
                } else {
                    writeln!(w, "{c},{pid},{kind}_internal,")?;
                    for i in (0..=node::count(&g)).rev() {
                        pending.push(node::edge(&g, i) as u32)
                    }
                }
            }
        }
        Ok(())
    }
}
#[cfg(test)]
impl LeanStore {
    fn get_raw(
        &self,
        _: &(),
        c: u16,
        k: &[u8],
        _: Option<RecordHandle>,
    ) -> Res<(Vec<u8>, RecordHandle)> {
        Ok((
            self.tree(c)?.get(self.pool(), k).map_err(status)?,
            RecordHandle::default(),
        ))
    }
    fn put_raw(
        &self,
        _: &(),
        c: u16,
        k: &[u8],
        _: RecordHandle,
        old: bool,
        v: Option<&[u8]>,
    ) -> Res<()> {
        self.tree(c)?.put(self.pool(), k, old, v).map_err(status)
    }
    fn open_raw(&self, _: &(), c: u16, r: ScanOptions) -> Res<Cursor> {
        self.tree(c)?;
        Ok(Cursor {
            container: c,
            next: Some(r.lower_inc),
            end: r.upper_exc,
            rows: Default::default(),
        })
    }
    fn next_raw(&self, _: &(), cur: &mut Cursor) -> Res<Option<(Vec<u8>, Vec<u8>, RecordHandle)>> {
        Ok(self
            .tree(cur.container)?
            .next(self.pool(), cur)
            .map_err(status)?
            .map(|(k, v)| (k, v, RecordHandle::default())))
    }
}
impl TxnStorageTrait for LeanStore {
    type TxnHandle = native::Txn;
    type IteratorHandle = native::Scan;
    fn open_db(&self, _: DBOptions) -> Res<u16> {
        Ok(0)
    }
    fn close_db(&self, d: u16) -> Res<()> {
        if d != 0 {
            return Err(Status::DBNotFound);
        }
        self.flush().map_err(status)
    }
    fn delete_db(&self, _: u16) -> Res<()> {
        Err(Status::AbortFailed)
    }
    fn delete_container(&self, _: u16, _: u16) -> Res<()> {
        Err(Status::AbortFailed)
    }
    fn list_containers(&self, d: u16) -> Res<Vec<(u16, ContainerOptions)>> {
        if d != 0 {
            return Err(Status::DBNotFound);
        }
        Ok(self
            .db
            .schema
            .load()
            .iter()
            .enumerate()
            .map(|(i, (opt, _))| (i as u16, opt.clone()))
            .collect())
    }
    fn create_container(&self, d: u16, o: ContainerOptions) -> Res<u16> {
        if d != 0 {
            return Err(Status::DBNotFound);
        }
        let _ddl = self.db.ddl.lock().unwrap();
        let mut s = (**self.db.schema.load()).clone();
        if s.len() + 11 > self.pool().len() {
            return Err(Status::AbortFailed);
        }
        if s.iter().any(|(opt, _)| opt.name() == o.name()) {
            return Err(Status::ContainerExists);
        }
        let id = u16::try_from(s.len()).map_err(|_| Status::AbortFailed)?;
        if let ContainerType::Secondary(p) = o.container_type() {
            if usize::from(p) >= s.len() {
                return Err(Status::ContainerNotFound);
            }
        }
        let t = Arc::new(Tree::at(id));
        t.create(self.pool()).map_err(status)?;
        s.push((o, t));
        self.db
            .dirty_schema
            .store(true, std::sync::atomic::Ordering::Release);
        self.pool().set_trees(s.len());
        self.db.schema.store(Arc::new(s));
        Ok(id)
    }
    fn raw_insert_value(&self, d: u16, c: u16, k: Vec<u8>, v: Vec<u8>) -> Res<()> {
        if d != 0 {
            return Err(Status::DBNotFound);
        }
        self.tree(c)?
            .put(self.pool(), &k, false, Some(&v))
            .map_err(status)
    }

    fn begin_txn(&self, db: DatabaseId, _: TxnOptions) -> Res<Self::TxnHandle> {
        if db != 0 {
            return Err(Status::DBNotFound);
        }
        Ok(native::Txn::new(self.db.clone()))
    }
    fn commit_txn(&self, t: &Self::TxnHandle, asynchronous: bool) -> Res<()> {
        if asynchronous {
            return Err(Status::AbortFailed);
        }
        t.finish(self, true)
    }
    fn abort_txn(&self, t: &Self::TxnHandle) -> Res<()> {
        t.finish(self, false)
    }
    fn wait_for_txn(&self, _: &Self::TxnHandle) -> Res<()> {
        Ok(())
    }
    fn drop_txn(&self, t: Self::TxnHandle) -> Res<()> {
        drop(t);
        Ok(())
    }
    fn num_values(&self, t: &Self::TxnHandle, c: u16) -> Res<usize> {
        let i = self.scan_range(t, c, ScanOptions::default())?;
        self.iter_for_each(t, &i, &mut |_, _| true)
            .map(|v| v as usize)
    }
    fn check_value<K: AsRef<[u8]>>(&self, t: &Self::TxnHandle, c: u16, k: K) -> Res<bool> {
        match self.get_value(t, c, k) {
            Ok(_) => Ok(true),
            Err(Status::KeyNotFound) => Ok(false),
            Err(e) => Err(e),
        }
    }
    fn get_value<K: AsRef<[u8]>>(&self, t: &Self::TxnHandle, c: u16, k: K) -> Res<Vec<u8>> {
        let table = self.table(c)?;
        let txn = t.active(self)?;
        let v = txn.native_read(&table, k.as_ref(), None)?.0;
        if let Some(primary) = table.primary {
            txn.native_read(&self.table(primary)?, &v, None)
                .map(|r| r.0)
        } else {
            Ok(v)
        }
    }
    fn insert_value(&self, t: &Self::TxnHandle, c: u16, k: Vec<u8>, v: Vec<u8>) -> Res<()> {
        t.active(self)?
            .native_insert(&self.table(c)?, &k, &v, None)
            .map(|_| ())
    }
    fn insert_values(
        &self,
        t: &Self::TxnHandle,
        c: u16,
        items: Vec<(Vec<u8>, Vec<u8>)>,
    ) -> Res<()> {
        for (k, v) in items {
            self.insert_value(t, c, k, v)?;
        }
        Ok(())
    }
    fn update_value<K: AsRef<[u8]>>(
        &self,
        t: &Self::TxnHandle,
        c: u16,
        k: K,
        v: Vec<u8>,
    ) -> Res<()> {
        t.active(self)?
            .native_change(&self.table(c)?, k.as_ref(), Some(&v), None)
            .map(|_| ())
    }
    fn update_value_with_func<K: AsRef<[u8]>, F: FnOnce(&mut [u8])>(
        &self,
        t: &Self::TxnHandle,
        c: u16,
        k: K,
        f: F,
    ) -> Res<()> {
        let mut v = self.get_value(t, c, k.as_ref())?;
        f(&mut v);
        self.update_value(t, c, k, v)
    }
    fn delete_value<K: AsRef<[u8]>>(&self, t: &Self::TxnHandle, c: u16, k: K) -> Res<()> {
        t.active(self)?
            .native_change(&self.table(c)?, k.as_ref(), None, None)
            .map(|_| ())
    }
    fn scan_range(&self, t: &Self::TxnHandle, c: u16, r: ScanOptions) -> Res<Self::IteratorHandle> {
        t.scan(self, c, r)
    }
    fn iter_next(
        &self,
        t: &Self::TxnHandle,
        i: &Self::IteratorHandle,
    ) -> Res<Option<(Vec<u8>, Vec<u8>)>> {
        i.next(self, t)
    }
    fn iter_for_each(
        &self,
        t: &Self::TxnHandle,
        i: &Self::IteratorHandle,
        f: &mut dyn FnMut(&[u8], &[u8]) -> bool,
    ) -> Res<u64> {
        let mut count = 0;
        while let Some((k, v)) = self.iter_next(t, i)? {
            count += 1;
            if !f(&k, &v) {
                break;
            }
        }
        Ok(count)
    }
    fn drop_iterator_handle(&self, i: Self::IteratorHandle) -> Res<()> {
        drop(i);
        Ok(())
    }
}
#[cfg(test)]
mod tests;
