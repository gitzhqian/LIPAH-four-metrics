use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    env,
    ffi::{c_char, c_void, CString},
    fs::{self, File},
    io::{self, Read, Write},
    marker::PhantomData,
    mem::MaybeUninit,
    path::{Path, PathBuf},
    ptr,
    rc::{Rc, Weak},
    slice,
    sync::{Arc, Mutex, OnceLock, RwLock},
    thread,
};

use crate::bp::prelude::{ContainerId, DatabaseId};
#[cfg(feature = "pt_profile_expand")]
use crate::bp::FrameUseStats;
use crate::page::PAGE_SIZE;

use super::{
    ContainerDS, ContainerOptions, ContainerType, DBOptions, ScanOptions, TxnOptions,
    TxnStorageStatus as Status, TxnStorageTrait,
};

const DB_ID: DatabaseId = 0;
const BUFFER_BYTES: usize = PAGE_SIZE;
const CATALOG_NAME: &str = "lipah-zero.catalog";
const CATALOG_VERSION: &[u8; 8] = b"LIPZERO2";
static ENGINE_OPEN: Mutex<bool> = Mutex::new(false);

#[cfg(feature = "pt_page_access")]
type ProfileCallback = extern "C" fn(u32, u32, u32, u32, u32, u64);

#[cfg(feature = "pt_page_access")]
#[derive(Clone, Copy)]
struct ProfileCatalogPage {
    store: u32,
    pid: u32,
    internal: bool,
    rank: u64,
}

#[cfg(feature = "pt_page_access")]
thread_local! {
    static PROFILE_CATALOG: RefCell<Vec<ProfileCatalogPage>> = const { RefCell::new(Vec::new()) };
}

#[cfg(feature = "pt_page_access")]
extern "C" fn page_access_catalog_entry(kind: u32, store: u32, pid: u32, frame: u32, _: u32, rank: u64) {
    if kind == 10 {
        PROFILE_CATALOG.with(|entries| entries.borrow_mut().push(ProfileCatalogPage {
            store, pid, internal: frame == 1, rank,
        }));
    }
}

extern "C" {
    fn zero_page_size_bytes() -> u32;
    fn zero_open(path: *const c_char, create: u8, buf_mib: u32, swizzle: u8, volume_direct: u8) -> i32;
    fn zero_close();
    #[cfg(feature = "pt_profile_expand")]
    fn zero_frame_use_start() -> i32;
    #[cfg(feature = "pt_profile_expand")]
    fn zero_frame_use_start_cold(frames_total: *mut u64, resident_at_start: *mut u64) -> i32;
    #[cfg(feature = "pt_profile_expand")]
    fn zero_frame_use_read(out: *mut FrameUseStats) -> i32;
    #[cfg(feature = "pt_page_access")]
    fn zero_pid_profile_start(callback: ProfileCallback) -> i32;
    #[cfg(feature = "pt_page_access")]
    fn zero_worker_time_set_enabled(enabled: u8) -> i32;
    #[cfg(feature = "pt_page_access")]
    fn zero_pid_profile_snapshot(kind: u32) -> i32;
    #[cfg(feature = "pt_page_access")]
    fn zero_pid_profile_stop() -> i32;
    #[cfg(feature = "pt_page_access")]
    fn zero_pid_profile_catalog(store: u32, callback: ProfileCallback) -> i32;
    fn zero_sync() -> i32;
    fn zero_begin() -> i32;
    fn zero_begin_native_2pl() -> i32;
    fn zero_commit(lazy: u8) -> i32;
    fn zero_abort() -> i32;
    fn zero_store_create(out: *mut u32) -> i32;
    fn zero_insert(store: u32, key: *const u8, klen: usize, val: *const u8, vlen: usize) -> i32;
    fn zero_update(store: u32, key: *const u8, klen: usize, val: *const u8, vlen: usize) -> i32;
    fn zero_delete(store: u32, key: *const u8, klen: usize) -> i32;
    fn zero_get(
        store: u32,
        key: *const u8,
        klen: usize,
        out: *mut u8,
        capacity: usize,
        len: *mut usize,
    ) -> i32;
    fn zero_scan_open(
        store: u32,
        lower: *const u8,
        lower_len: usize,
        upper: *const u8,
        upper_len: usize,
        out: *mut *mut c_void,
    ) -> i32;
    fn zero_scan_next(
        cursor: *mut c_void,
        key: *mut u8,
        key_capacity: usize,
        key_len: *mut usize,
        value: *mut u8,
        value_capacity: usize,
        value_len: *mut usize,
    ) -> i32;
    fn zero_scan_close(cursor: *mut c_void);
}

fn native_status(code: i32, operation: &str) -> Result<(), Status> {
    match code {
        0 => Ok(()),
        1 => Err(Status::KeyNotFound),
        2 => Err(Status::KeyExists),
        3 => Err(Status::TxnConflict),
        code => panic!("Zero {operation} failed with bridge status {code}"),
    }
}

struct Engine;

impl Drop for Engine {
    fn drop(&mut self) {
        let mut opened = ENGINE_OPEN.lock().unwrap();
        unsafe { zero_close() };
        *opened = false;
    }
}

#[derive(Clone)]
struct Container {
    store: u32,
    options: ContainerOptions,
}

type Catalog = BTreeMap<ContainerId, Container>;

/// Zero adapter for LIPAH's YCSB and TPC-C workload frontends.
pub struct ZeroTxnStorage {
    engine: Arc<Engine>,
    path: PathBuf,
    buf_mib: u32,
    swizzle: bool,
    volume_direct: bool,
    native_keyrange_locking: bool,
    loading_catalog: RwLock<Catalog>,
    catalog: OnceLock<Catalog>,
}

pub struct ZeroTxnHandle {
    // Zero keeps the current transaction in C++ thread-local storage.
    _thread_bound: PhantomData<Rc<()>>,
    engine: Arc<Engine>,
    active: Cell<bool>,
    cursors: RefCell<Vec<Weak<NativeCursor>>>,
}

impl ZeroTxnHandle {
    fn close_cursors(&self) {
        self.cursors.borrow_mut().retain(|cursor| {
            if let Some(cursor) = cursor.upgrade() {
                cursor.close();
            }
            false
        });
    }

    fn abort(&self) -> Result<(), Status> {
        if self.active.get() {
            self.close_cursors();
            if unsafe { zero_abort() } != 0 {
                return Err(Status::AbortFailed);
            }
            self.active.set(false);
        }
        Ok(())
    }
}

impl Drop for ZeroTxnHandle {
    fn drop(&mut self) {
        if self.abort().is_err() {
            eprintln!("Zero failed to abort a dropped transaction");
        }
    }
}

struct NativeCursor(Cell<*mut c_void>);

impl NativeCursor {
    fn close(&self) {
        let cursor = self.0.replace(ptr::null_mut());
        if !cursor.is_null() {
            unsafe { zero_scan_close(cursor) };
        }
    }
}

impl Drop for NativeCursor {
    fn drop(&mut self) {
        self.close();
    }
}

// The unchanged TPC-C frontend decodes some records with typed references.
#[repr(C, align(16))]
struct ScanBuffers {
    key: [MaybeUninit<u8>; BUFFER_BYTES],
    value: [MaybeUninit<u8>; BUFFER_BYTES],
    primary_value: [MaybeUninit<u8>; BUFFER_BYTES],
}

pub struct ZeroIteratorHandle {
    cursor: Rc<NativeCursor>,
    primary: Option<u32>,
    buffers: RefCell<ScanBuffers>,
}

fn env_flag(name: &str) -> io::Result<bool> {
    match env::var(name).as_deref() {
        Ok("1") => Ok(true),
        Ok("0") | Err(env::VarError::NotPresent) => Ok(false),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{name} must be 0 or 1"),
        )),
    }
}

fn invalid_catalog() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid Zero container catalog")
}

fn read_catalog(path: &Path) -> io::Result<Catalog> {
    let mut file = File::open(path.join(CATALOG_NAME))?;
    let mut version = [0; CATALOG_VERSION.len()];
    file.read_exact(&mut version)?;
    let stored_page_size = match &version {
        b"LIPZERO1" => 8192,
        CATALOG_VERSION => {
            let mut bytes = [0; 4];
            file.read_exact(&mut bytes)?;
            u32::from_be_bytes(bytes) as usize
        }
        _ => return Err(invalid_catalog()),
    };
    if stored_page_size != PAGE_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Zero database uses {stored_page_size}-byte pages, current build uses {PAGE_SIZE}"),
        ));
    }

    let mut catalog = Catalog::new();
    let mut entry_count = [0; 4];
    file.read_exact(&mut entry_count)?;
    for _ in 0..u32::from_be_bytes(entry_count) {
        let mut id = [0; 2];
        let mut store = [0; 4];
        let mut options_len = [0; 2];
        file.read_exact(&mut id)?;
        file.read_exact(&mut store)?;
        file.read_exact(&mut options_len)?;

        let mut options = vec![0; u16::from_be_bytes(options_len) as usize];
        file.read_exact(&mut options)?;
        if options.len() < 4
            || options[0] != ContainerDS::BTree.to_bytes()[0]
            || options[1] > 1
            || std::str::from_utf8(&options[4..]).is_err()
        {
            return Err(invalid_catalog());
        }
        let container = Container {
            store: u32::from_be_bytes(store),
            options: ContainerOptions::from_bytes(&options),
        };
        if catalog.insert(ContainerId::from_be_bytes(id), container).is_some() {
            return Err(invalid_catalog());
        }
    }
    for container in catalog.values() {
        if let ContainerType::Secondary(primary) = container.options.container_type() {
            if !catalog
                .get(&primary)
                .is_some_and(|primary| primary.options.container_type() == ContainerType::Primary)
            {
                return Err(invalid_catalog());
            }
        }
    }
    if file.read(&mut [0])? != 0 {
        return Err(invalid_catalog());
    }
    Ok(catalog)
}

impl ZeroTxnStorage {
    /// Validate the Rust and linked Zero builds before opening a database.
    pub fn page_size_bytes() -> io::Result<usize> {
        let native = unsafe { zero_page_size_bytes() } as usize;
        if native == 0 {
            return Err(io::Error::other("Zero libsm and headers disagree on page size"));
        }
        if native != PAGE_SIZE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("Zero libsm uses {native}-byte pages, Rust build uses {PAGE_SIZE}"),
            ));
        }
        Ok(native)
    }

    /// Read the swizzling setting used when opening Zero.
    pub fn configured_swizzling() -> io::Result<bool> {
        env_flag("ZERO_SWIZZLE")
    }

    pub fn from_env() -> io::Result<Self> {
        Self::from_env_with_volume_io(false)
    }

    pub fn from_env_with_volume_io(volume_direct: bool) -> io::Result<Self> {
        Self::from_env_with_locking(volume_direct, false)
    }

    /// Use Zero's native key-range locking with transaction-local undo for TPC-C.
    pub fn from_env_with_native_2pl(volume_direct: bool) -> io::Result<Self> {
        Self::from_env_with_locking(volume_direct, true)
    }

    fn from_env_with_locking(volume_direct: bool, native_keyrange_locking: bool) -> io::Result<Self> {
        let path = PathBuf::from(env::var_os("ZERO_DB_DIR").ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "ZERO_DB_DIR is required")
        })?);
        let create = env_flag("ZERO_CREATE")?;
        if native_keyrange_locking && (env::var("ZERO_LOAD_WAL").as_deref() != Ok("0")
            || env::var("LIPAH_ZERO_TPCC_DIRTY").as_deref() != Ok("1")) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "TPC-C requires the dedicated volatile 2PL build and ZERO_LOAD_WAL=0",
            ));
        }
        let swizzle = Self::configured_swizzling()?;
        let buf_mib = match env::var("ZERO_BUFFER_MIB") {
            Err(env::VarError::NotPresent) => 512,
            value => value
                .ok()
                .and_then(|value| value.parse::<u32>().ok())
                .filter(|size| *size > 0)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "ZERO_BUFFER_MIB must be a positive integer",
                    )
                })?,
        };

        Self::open(path, create, buf_mib, swizzle, volume_direct, native_keyrange_locking)
    }

    fn open(
        path: PathBuf,
        create: bool,
        buf_mib: u32,
        swizzle: bool,
        volume_direct: bool,
        native_keyrange_locking: bool,
    ) -> io::Result<Self> {
        let page_size = Self::page_size_bytes()?;
        let mut opened = ENGINE_OPEN.lock().unwrap();
        if *opened {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "a Zero engine is already open in this process",
            ));
        }

        let catalog = if create {
            fs::create_dir_all(&path)?;
            if fs::read_dir(&path)?.next().transpose()?.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "ZERO_CREATE=1 requires an empty database directory",
                ));
            }
            None
        } else {
            Some(read_catalog(&path)?)
        };
        let path = path.canonicalize()?;
        let native_path = CString::new(path.as_os_str().as_encoded_bytes()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "ZERO_DB_DIR contains a NUL byte")
        })?;
        let code = unsafe {
            zero_open(
                native_path.as_ptr(),
                u8::from(create),
                buf_mib,
                u8::from(swizzle),
                u8::from(volume_direct),
            )
        };
        if code != 0 {
            return Err(io::Error::other(format!("Zero open failed with status {code}")));
        }
        *opened = true;
        println!("Zero buffer pool = {buf_mib} MiB, page size = {page_size} bytes, swizzling = {swizzle}");

        Ok(Self {
            engine: Arc::new(Engine),
            path,
            buf_mib,
            swizzle,
            volume_direct,
            native_keyrange_locking,
            loading_catalog: RwLock::new(Catalog::new()),
            catalog: catalog.map_or_else(OnceLock::new, OnceLock::from),
        })
    }

    /// Finish any load and reopen the persisted database with a fresh buffer pool.
    pub fn reopen_cold(self) -> io::Result<Self> {
        if Arc::strong_count(&self.engine) != 1 {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "drop Zero transaction handles before reopening the database",
            ));
        }
        self.finish_load()?;
        let path = self.path.clone();
        let buf_mib = self.buf_mib;
        let swizzle = self.swizzle;
        let volume_direct = self.volume_direct;
        let native_keyrange_locking = self.native_keyrange_locking;
        drop(self); // Zero's clean shutdown writes back dirty pages before closing.
        Self::open(path, false, buf_mib, swizzle, volume_direct, native_keyrange_locking)
    }

    /// Called between the warmup and measurement worker groups.
    #[cfg(feature = "pt_profile_expand")]
    pub fn start_frame_use_profile(&self) {
        let code = unsafe { zero_frame_use_start() };
        assert_eq!(code, 0, "Zero frame-use profiling failed (bridge status {code}); apply the Zero patch and rebuild libsm");
    }

    /// Start with zero admissions and report the frames occupied by Zero startup.
    #[cfg(feature = "pt_profile_expand")]
    pub fn start_cold_frame_use_profile(&self) {
        self.start_cold_frame_use_with_budget();
    }

    #[cfg(feature = "pt_profile_expand")]
    pub fn start_cold_frame_use_with_budget(&self) -> (u64, u64) {
        let mut frames_total = 0;
        let mut resident_at_start = 0;
        let code =
            unsafe { zero_frame_use_start_cold(&mut frames_total, &mut resident_at_start) };
        assert_eq!(
            code, 0,
            "Zero cold frame-use profiling failed (bridge status {code}); apply zero_bridge/zero-frame-use-cold-start.patch and rebuild libsm"
        );
        FrameUseStats::print_cold_start("buffer_frames", frames_total, resident_at_start);
        (frames_total, resident_at_start)
    }

    /// Called after all measurement workers have joined.
    #[cfg(feature = "pt_profile_expand")]
    pub fn print_frame_use_profile(&self) {
        let mut counts = FrameUseStats::default();
        let code = unsafe { zero_frame_use_read(&mut counts) };
        assert_eq!(code, 0, "Zero frame-use snapshot failed (bridge status {code})");
        counts.print("buffer_frames");
    }

    #[cfg(feature = "pt_page_access")]
    pub fn start_page_access_profile(&self) {
        let code = unsafe { zero_pid_profile_start(crate::page_access_profile::zero_event) };
        assert_eq!(code, 0, "Zero page access profiling requires zero-pid-profile.patch and rebuilt libsm");
        if crate::page_access_profile::worker_timing_enabled() {
            let code = unsafe { zero_worker_time_set_enabled(1) };
            assert_eq!(code, 0, "Zero management scopes require a rebuilt Zero engine");
        }
    }

    #[cfg(feature = "pt_page_access")]
    pub fn snapshot_page_access_residency(&self, start: bool) {
        let code = unsafe { zero_pid_profile_snapshot(if start { 5 } else { 6 }) };
        assert_eq!(code, 0, "Zero page access snapshot failed");
    }

    #[cfg(feature = "pt_page_access")]
    pub fn stop_page_access_profile(&self) {
        if crate::page_access_profile::worker_timing_enabled() {
            let code = unsafe { zero_worker_time_set_enabled(0) };
            assert_eq!(code, 0, "Zero worker timing stop failed");
        }
        let code = unsafe { zero_pid_profile_stop() };
        assert_eq!(code, 0, "Zero page access profiling stop failed");
    }

    #[cfg(feature = "pt_page_access")]
    pub fn write_page_access_catalog(&self, out: &mut impl Write) -> io::Result<()> {
        writeln!(out, "store,pid,role,rank,tree")?;
        self.with_catalog(|catalog| {
            for container in catalog.values() {
                let (leaf, internal) = match container.options.container_type() {
                    ContainerType::Primary => ("primary_leaf", "primary_internal"),
                    ContainerType::Secondary(_) => ("secondary_leaf", "secondary_internal"),
                };
                let code = unsafe {
                    zero_pid_profile_catalog(container.store, page_access_catalog_entry)
                };
                let entries = PROFILE_CATALOG.with(|p| std::mem::take(&mut *p.borrow_mut()));
                if code != 0 {
                    return Err(io::Error::other(format!(
                        "Zero page catalog failed for store {} (status {code})", container.store
                    )));
                }
                for page in entries {
                    if page.internal {
                        writeln!(out, "0,{},{internal},,{}", page.pid, page.store)?;
                    } else {
                        writeln!(out, "0,{},{leaf},{},{}", page.pid, page.rank, page.store)?;
                    }
                }
            }
            Ok(())
        })
    }

    pub fn finish_load(&self) -> io::Result<()> {
        let mut catalog = self.loading_catalog.write().unwrap();
        if self.catalog.get().is_some() {
            return Ok(());
        }
        let code = unsafe { zero_sync() };
        if code != 0 {
            return Err(io::Error::other(format!("Zero log sync failed with status {code}")));
        }

        let temporary = self.path.join("lipah-zero.catalog.tmp");
        let mut file = File::create(&temporary)?;
        file.write_all(CATALOG_VERSION)?;
        file.write_all(&(PAGE_SIZE as u32).to_be_bytes())?;
        file.write_all(&(catalog.len() as u32).to_be_bytes())?;
        for (id, container) in catalog.iter() {
            let options = container.options.to_bytes();
            let options_len = u16::try_from(options.len()).map_err(|_| invalid_catalog())?;
            file.write_all(&id.to_be_bytes())?;
            file.write_all(&container.store.to_be_bytes())?;
            file.write_all(&options_len.to_be_bytes())?;
            file.write_all(&options)?;
        }
        file.sync_all()?;
        fs::rename(&temporary, self.path.join(CATALOG_NAME))?;
        File::open(&self.path)?.sync_all()?;

        let loaded = std::mem::take(&mut *catalog);
        self.catalog.get_or_init(|| loaded);
        Ok(())
    }

    fn check_db(db_id: DatabaseId) -> Result<(), Status> {
        if db_id == DB_ID {
            Ok(())
        } else {
            Err(Status::DBNotFound)
        }
    }

    fn check_txn(&self, txn: &ZeroTxnHandle) -> Result<(), Status> {
        if txn.active.get() && Arc::ptr_eq(&self.engine, &txn.engine) {
            Ok(())
        } else {
            Err(Status::TxnNotFound)
        }
    }

    fn with_catalog<R>(&self, f: impl FnOnce(&Catalog) -> R) -> R {
        if let Some(catalog) = self.catalog.get() {
            return f(catalog);
        }
        let loading = self.loading_catalog.read().unwrap();
        f(self.catalog.get().unwrap_or(&loading))
    }

    fn store(&self, c_id: ContainerId) -> Result<u32, Status> {
        self.with_catalog(|catalog| {
            catalog
                .get(&c_id)
                .map(|container| container.store)
                .ok_or(Status::ContainerNotFound)
        })
    }

    fn with_next<R>(
        &self,
        txn: &ZeroTxnHandle,
        iter: &ZeroIteratorHandle,
        f: impl FnOnce(&[u8], &[u8]) -> R,
    ) -> Result<Option<R>, Status> {
        self.check_txn(txn)?;
        let cursor = iter.cursor.0.get();
        if cursor.is_null() {
            return Err(Status::TxnNotFound);
        }
        let mut buffers = iter.buffers.borrow_mut();
        let ScanBuffers {
            key,
            value,
            primary_value,
        } = &mut *buffers;
        let mut key_len = 0;
        let mut value_len = 0;
        let code = unsafe {
            zero_scan_next(
                cursor,
                key.as_mut_ptr().cast(),
                key.len(),
                &mut key_len,
                value.as_mut_ptr().cast(),
                value.len(),
                &mut value_len,
            )
        };
        if code == 1 {
            return Ok(None);
        }
        native_status(code, "scan next")?;
        assert!(key_len <= key.len() && value_len <= value.len());
        // A successful scan initialized both output prefixes.
        let key = unsafe { slice::from_raw_parts(key.as_ptr().cast(), key_len) };
        let value = unsafe { slice::from_raw_parts(value.as_ptr().cast(), value_len) };
        let value = match iter.primary {
            Some(store) => Self::get_into(store, value, primary_value)?,
            None => value,
        };
        Ok(Some(f(key, value)))
    }

    fn get_into<'a>(
        store: u32,
        key: &[u8],
        output: &'a mut [MaybeUninit<u8>],
    ) -> Result<&'a [u8], Status> {
        let mut len = 0;
        let code = unsafe {
            zero_get(
                store,
                key.as_ptr(),
                key.len(),
                output.as_mut_ptr().cast(),
                output.len(),
                &mut len,
            )
        };
        native_status(code, "get")?;
        assert!(len <= output.len());
        // A successful get initialized the output prefix.
        Ok(unsafe { slice::from_raw_parts(output.as_ptr().cast(), len) })
    }
}

impl TxnStorageTrait for ZeroTxnStorage {
    type TxnHandle = ZeroTxnHandle;
    type IteratorHandle = ZeroIteratorHandle;

    fn open_db(&self, _options: DBOptions) -> Result<DatabaseId, Status> {
        Ok(DB_ID)
    }

    fn close_db(&self, db_id: DatabaseId) -> Result<(), Status> {
        Self::check_db(db_id)
    }

    fn delete_db(&self, db_id: DatabaseId) -> Result<(), Status> {
        Self::check_db(db_id)?;
        Err(Status::AbortFailed)
    }

    fn create_container(
        &self,
        db_id: DatabaseId,
        options: ContainerOptions,
    ) -> Result<ContainerId, Status> {
        Self::check_db(db_id)?;
        if options.data_structure() != ContainerDS::BTree
            || options.name().len() > u16::MAX as usize - 4
        {
            return Err(Status::AbortFailed);
        }

        let mut catalog = self.loading_catalog.write().unwrap();
        if self.catalog.get().is_some() {
            return Err(Status::AbortFailed);
        }
        if catalog.values().any(|container| container.options.name() == options.name()) {
            return Err(Status::ContainerExists);
        }
        if let ContainerType::Secondary(primary) = options.container_type() {
            if !catalog
                .get(&primary)
                .is_some_and(|primary| primary.options.container_type() == ContainerType::Primary)
            {
                return Err(Status::ContainerNotFound);
            }
        }

        let id = match catalog.last_key_value() {
            Some((&last, _)) => last.checked_add(1).ok_or(Status::AbortFailed)?,
            None => 0,
        };
        let txn = self.begin_txn(db_id, TxnOptions::default())?;
        let mut store = 0;
        native_status(unsafe { zero_store_create(&mut store) }, "create store")?;
        self.commit_txn(&txn, false)?;
        catalog.insert(id, Container { store, options });
        Ok(id)
    }

    fn delete_container(&self, db_id: DatabaseId, c_id: ContainerId) -> Result<(), Status> {
        Self::check_db(db_id)?;
        let _ = self.store(c_id)?;
        // Zero's ss_m::destroy_index returns eNOTIMPLEMENTED at the pinned revision.
        Err(Status::AbortFailed)
    }

    fn list_containers(
        &self,
        db_id: DatabaseId,
    ) -> Result<Vec<(ContainerId, ContainerOptions)>, Status> {
        Self::check_db(db_id)?;
        Ok(self.with_catalog(|catalog| {
            catalog
                .iter()
                .map(|(&id, container)| (id, container.options.clone()))
                .collect()
        }))
    }

    fn raw_insert_value(
        &self,
        db_id: DatabaseId,
        c_id: ContainerId,
        key: Vec<u8>,
        value: Vec<u8>,
    ) -> Result<(), Status> {
        Self::check_db(db_id)?;
        let store = self.store(c_id)?;
        // The existing loaders unwrap their inserts. Retry transient concurrent
        // insert conflicts here so a loader thread can complete its partition.
        for _ in 0..64 {
            let txn = self.begin_txn(db_id, TxnOptions::default())?;
            let code = unsafe {
                zero_insert(store, key.as_ptr(), key.len(), value.as_ptr(), value.len())
            };
            match native_status(code, "load insert") {
                Ok(()) => match self.commit_txn(&txn, true) {
                    Ok(()) => return Ok(()),
                    Err(Status::Aborted) => {}
                    Err(error) => return Err(error),
                },
                Err(Status::TxnConflict) => {}
                Err(error) => return Err(error),
            }
            txn.abort()?;
            thread::yield_now();
        }
        Err(Status::TxnConflict)
    }

    fn begin_txn(&self, db_id: DatabaseId, _options: TxnOptions) -> Result<Self::TxnHandle, Status> {
        Self::check_db(db_id)?;
        let code = unsafe {
            if self.native_keyrange_locking {
                zero_begin_native_2pl()
            } else {
                zero_begin()
            }
        };
        native_status(code, "begin transaction")?;
        Ok(ZeroTxnHandle {
            _thread_bound: PhantomData,
            engine: Arc::clone(&self.engine),
            active: Cell::new(true),
            cursors: RefCell::new(Vec::new()),
        })
    }

    fn commit_txn(&self, txn: &Self::TxnHandle, async_commit: bool) -> Result<(), Status> {
        self.check_txn(txn)?;
        txn.close_cursors();
        match native_status(
            unsafe { zero_commit(u8::from(async_commit)) },
            "commit transaction",
        ) {
            Ok(()) => {
                txn.active.set(false);
                Ok(())
            }
            Err(Status::TxnConflict) => Err(Status::Aborted),
            Err(_) => Err(Status::AbortFailed),
        }
    }

    fn abort_txn(&self, txn: &Self::TxnHandle) -> Result<(), Status> {
        if !Arc::ptr_eq(&self.engine, &txn.engine) {
            return Err(Status::TxnNotFound);
        }
        txn.abort()
    }

    fn wait_for_txn(&self, _txn: &Self::TxnHandle) -> Result<(), Status> {
        // The native commit call waits unless explicitly asked to commit lazily.
        Ok(())
    }

    fn drop_txn(&self, txn: Self::TxnHandle) -> Result<(), Status> {
        self.abort_txn(&txn)
    }

    fn num_values(&self, txn: &Self::TxnHandle, c_id: ContainerId) -> Result<usize, Status> {
        let iter = self.scan_range(txn, c_id, ScanOptions::default())?;
        self.iter_for_each(txn, &iter, &mut |_, _| true).map(|n| n as usize)
    }

    fn check_value<K: AsRef<[u8]>>(
        &self,
        txn: &Self::TxnHandle,
        c_id: ContainerId,
        key: K,
    ) -> Result<bool, Status> {
        match self.get_value(txn, c_id, key) {
            Ok(_) => Ok(true),
            Err(Status::KeyNotFound) => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn get_value<K: AsRef<[u8]>>(
        &self,
        txn: &Self::TxnHandle,
        c_id: ContainerId,
        key: K,
    ) -> Result<Vec<u8>, Status> {
        self.check_txn(txn)?;
        let store = self.store(c_id)?;
        let mut value = [MaybeUninit::uninit(); BUFFER_BYTES];
        Self::get_into(store, key.as_ref(), &mut value).map(<[u8]>::to_vec)
    }

    fn insert_value(
        &self,
        txn: &Self::TxnHandle,
        c_id: ContainerId,
        key: Vec<u8>,
        value: Vec<u8>,
    ) -> Result<(), Status> {
        self.check_txn(txn)?;
        let store = self.store(c_id)?;
        let code = unsafe {
            zero_insert(store, key.as_ptr(), key.len(), value.as_ptr(), value.len())
        };
        native_status(code, "insert")
    }

    fn insert_values(
        &self,
        txn: &Self::TxnHandle,
        c_id: ContainerId,
        kvs: Vec<(Vec<u8>, Vec<u8>)>,
    ) -> Result<(), Status> {
        for (key, value) in kvs {
            self.insert_value(txn, c_id, key, value)?;
        }
        Ok(())
    }

    fn update_value<K: AsRef<[u8]>>(
        &self,
        txn: &Self::TxnHandle,
        c_id: ContainerId,
        key: K,
        value: Vec<u8>,
    ) -> Result<(), Status> {
        self.check_txn(txn)?;
        let key = key.as_ref();
        let store = self.store(c_id)?;
        let code = unsafe {
            zero_update(store, key.as_ptr(), key.len(), value.as_ptr(), value.len())
        };
        native_status(code, "update")
    }

    fn update_value_with_func<K: AsRef<[u8]>, F: FnOnce(&mut [u8])>(
        &self,
        txn: &Self::TxnHandle,
        c_id: ContainerId,
        key: K,
        update: F,
    ) -> Result<(), Status> {
        let key = key.as_ref();
        let mut value = self.get_value(txn, c_id, key)?;
        update(&mut value);
        self.update_value(txn, c_id, key, value)
    }

    fn delete_value<K: AsRef<[u8]>>(
        &self,
        txn: &Self::TxnHandle,
        c_id: ContainerId,
        key: K,
    ) -> Result<(), Status> {
        self.check_txn(txn)?;
        let key = key.as_ref();
        let store = self.store(c_id)?;
        let code = unsafe { zero_delete(store, key.as_ptr(), key.len()) };
        native_status(code, "delete")
    }

    fn scan_range(
        &self,
        txn: &Self::TxnHandle,
        c_id: ContainerId,
        options: ScanOptions,
    ) -> Result<Self::IteratorHandle, Status> {
        self.check_txn(txn)?;
        let (store, primary) = self.with_catalog(|catalog| {
            let container = catalog.get(&c_id).ok_or(Status::ContainerNotFound)?;
            let primary = match container.options.container_type() {
                ContainerType::Primary => None,
                ContainerType::Secondary(id) => {
                    Some(catalog.get(&id).ok_or(Status::ContainerNotFound)?.store)
                }
            };
            Ok::<_, Status>((container.store, primary))
        })?;
        let mut cursor = ptr::null_mut();
        let code = unsafe {
            zero_scan_open(
                store,
                options.lower_inc.as_ptr(),
                options.lower_inc.len(),
                options.upper_exc.as_ptr(),
                options.upper_exc.len(),
                &mut cursor,
            )
        };
        native_status(code, "open scan")?;
        assert!(!cursor.is_null(), "Zero returned a null cursor");

        let cursor = Rc::new(NativeCursor(Cell::new(cursor)));
        let mut cursors = txn.cursors.borrow_mut();
        cursors.retain(|cursor| cursor.strong_count() > 0);
        cursors.push(Rc::downgrade(&cursor));
        Ok(ZeroIteratorHandle {
            cursor,
            primary,
            buffers: RefCell::new(ScanBuffers {
                key: [MaybeUninit::uninit(); BUFFER_BYTES],
                value: [MaybeUninit::uninit(); BUFFER_BYTES],
                primary_value: [MaybeUninit::uninit(); BUFFER_BYTES],
            }),
        })
    }

    fn iter_next(
        &self,
        txn: &Self::TxnHandle,
        iter: &Self::IteratorHandle,
    ) -> Result<Option<(Vec<u8>, Vec<u8>)>, Status> {
        self.with_next(txn, iter, |key, value| (key.to_vec(), value.to_vec()))
    }

    fn iter_for_each(
        &self,
        txn: &Self::TxnHandle,
        iter: &Self::IteratorHandle,
        f: &mut dyn FnMut(&[u8], &[u8]) -> bool,
    ) -> Result<u64, Status> {
        let mut count = 0;
        while let Some(keep_going) = self.with_next(txn, iter, &mut *f)? {
            count += 1;
            if !keep_going {
                break;
            }
        }
        Ok(count)
    }

    fn drop_iterator_handle(&self, iter: Self::IteratorHandle) -> Result<(), Status> {
        drop(iter);
        Ok(())
    }
}

// TPC-C's sole user-level lock manager lives in unified.rs.
use crate::txn_storage2::field::RecordHandle as UnifiedHint;
impl super::unified::Physical for ZeroTxnStorage {
    type Batch = ZeroTxnHandle;
    type Cursor = ZeroIteratorHandle;
    const NATIVE_UNDO: bool = true;
    fn start(&self) -> Result<Self::Batch, Status> {
        assert!(!self.native_keyrange_locking);
        self.begin_txn(0, TxnOptions::default())
    }
    fn finish(&self, b: &Self::Batch, ok: bool) -> Result<(), Status> {
        if ok {
            self.commit_txn(b, false)
        } else {
            self.abort_txn(b)
        }
    }
    fn get_raw(
        &self,
        b: &Self::Batch,
        c: ContainerId,
        k: &[u8],
        _: Option<UnifiedHint>,
    ) -> Result<(Vec<u8>, UnifiedHint), Status> {
        self.get_value(b, c, k).map(|v| (v, UnifiedHint::default()))
    }
    fn put_raw(
        &self,
        b: &Self::Batch,
        c: ContainerId,
        k: &[u8],
        _: UnifiedHint,
        old: bool,
        v: Option<&[u8]>,
    ) -> Result<(), Status> {
        match v {
            Some(v) if old => self.update_value(b, c, k, v.to_vec()),
            Some(v) => self.insert_value(b, c, k.to_vec(), v.to_vec()),
            None => self.delete_value(b, c, k),
        }
    }
    fn open_raw(
        &self,
        b: &Self::Batch,
        c: ContainerId,
        r: ScanOptions,
    ) -> Result<Self::Cursor, Status> {
        let mut cursor = self.scan_range(b, c, r)?;
        // Return the raw primary key. Common code locks both the secondary
        // record and its primary target before resolving the reference.
        cursor.primary = None;
        Ok(cursor)
    }
    fn next_raw(
        &self,
        b: &Self::Batch,
        i: &mut Self::Cursor,
    ) -> Result<Option<(Vec<u8>, Vec<u8>, UnifiedHint)>, Status> {
        Ok(self
            .iter_next(b, i)?
            .map(|(k, v)| (k, v, UnifiedHint::default())))
    }
}
