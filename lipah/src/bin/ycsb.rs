include!("lean_support/ycsb.rs");
use std::{
    fs::{self, Metadata, OpenOptions},
    io::Write,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{atomic::{AtomicBool, Ordering}, Arc, Barrier},
    time::Instant,
};

use clap::{Parser, ValueEnum};
use fbtree::{
    bp::MemPool,
    container::ContainerManager,
    prelude::{
        run_ycsb_for_thread, run_ycsb_for_thread_with_latency, ycsb_load_all_tables, ycsb_open_tables,
        ycsb_show_table_stats, ReadTxn, TxnStorageTrait, UpdateTxn, YCSBConfig, YCSBOutput,
        YCSBStat, YCSBTableInfo, YCSBTxnProfile, YCSBTxnProfileID, PAGE_SIZE,
    },
    random::gen_random_pathname,
    txn_storage::NoWaitTxnStorage,
};
use hdrhistogram::Histogram;
#[cfg(feature = "pt_page_access")]
use fbtree::page_access_profile as pt;

const MIB: usize = 1024 * 1024;
#[cfg(any(feature = "bp_clock", feature = "vmcache"))]
const EVICTION_BATCH_SIZE: usize = 64;
#[cfg(feature = "vmcache")]
const VMCACHE_CONTAINER_BITS: usize = 3;

// #[global_allocator]
// static ALLOC: rpmalloc::RpMalloc = rpmalloc::RpMalloc;

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Phase {
    LoadAndRun,
    Load,
    Run,
}

#[derive(Parser)]
struct YcsbArgs {
    #[command(flatten)]
    workload: YCSBConfig,

    /// Report the selected backend's page size without opening a database.
    #[arg(long)]
    print_page_size: bool,

    /// Report the active benchmark configuration without opening a database.
    #[arg(long)]
    print_profile_config: bool,

    /// Persist the loaded data, empty the database buffer pool and skip warmup.
    #[arg(long)]
    cold_start: bool,

    /// Separate dataset creation and transaction measurement when reusing a dataset.
    #[arg(long, value_enum, default_value = "load-and-run")]
    phase: Phase,

    /// Native database directory. Required for --phase load or run (Zero uses ZERO_DB_DIR).
    #[arg(long)]
    db_dir: Option<PathBuf>,

    /// Allow reusing the same persisted image across independent YCSB-C runs.
    #[arg(long)]
    reuse_read_only_dataset: bool,

    /// Export reachable YCSB pages from a persisted dataset and exit.
    #[arg(long)]
    page_access_catalog: Option<PathBuf>,
}

pub fn main() {
    let YcsbArgs {
        workload: mut config,
        print_page_size,
        print_profile_config,
        cold_start,
        phase,
        db_dir,
        reuse_read_only_dataset,
        page_access_catalog,
    } = YcsbArgs::parse();
    let zero = matches!(std::env::var("LIPAH_BACKEND").as_deref(), Ok("zero"));
    assert!(cfg!(feature="lean_backend") || !matches!(std::env::var("LIPAH_BACKEND").as_deref(),Ok("lean-swip"|"lean-pid")),"rebuild with lean_backend");
    let page_size = if zero {
        #[cfg(not(feature = "zero_backend"))]
        {
            panic!("LIPAH_BACKEND=zero requires building with --features zero_backend")
        }
        #[cfg(feature = "zero_backend")]
        {
            fbtree::txn_storage::ZeroTxnStorage::page_size_bytes()
                .expect("validate Zero page size before opening database")
        }
    } else {
        PAGE_SIZE
    };
    if print_page_size {
        println!("ycsb_build page_size_bytes={page_size}");
        return;
    }
    log_profile_config(page_size, zero);
    if print_profile_config {
        return;
    }
    let page_access_dir = std::env::var_os("YCSB_PAGE_ACCESS_DIR")
        .filter(|path| !path.is_empty()).map(PathBuf::from);
    if page_access_catalog.is_some() || page_access_dir.is_some() {
        assert!(cfg!(feature = "pt_page_access"), "rebuild YCSB with the pt_page_access feature");
        assert!(phase == Phase::Run, "page access profiling requires --phase run");
    }
    if reuse_read_only_dataset {
        assert!(phase == Phase::Run && cold_start && config.workload_type == 'C',
            "--reuse-read-only-dataset requires --phase run --cold-start -w C");
        let maintenance = if zero { "engine-default" } else { "memory-only" };
        println!("ycsb_dataset_reuse read_maintenance={maintenance} schema={DATASET_SCHEMA}");
    }
    println!("Page size: {page_size}");
    #[cfg(feature = "no_tree_hint")]
    {
        println!("Tree hint disabled");
    }
    #[cfg(not(feature = "no_tree_hint"))]
    {
        println!("Tree hint enabled");
    }
    #[cfg(feature = "no_bp_hint")]
    {
        println!("BP hint disabled");
    }
    #[cfg(not(feature = "no_bp_hint"))]
    {
        println!("BP hint enabled");
    }
    if cold_start {
        config.warmup_time = 0;
        println!("Cold buffer-pool start, warmup skipped");
    }
    assert!(config.num_keys > 0, "YCSB requires at least one key");
    if phase != Phase::Load {
        assert!(config.exec_time > 0 && config.num_threads > 0, "YCSB requires positive duration and worker count");
        config.prepare_key_sampling();
        if let Some((start, keys)) = config.hot_region() {
            println!("ycsb_hot_region start={start} keys={keys}");
        }
    }
    println!("config: {:?}", config);

    #[cfg(feature="lean_backend")]
    if let Some(mode)=fbtree::bp::lean::Mode::env(){
        let temporary = if phase == Phase::LoadAndRun && db_dir.is_none() {
            Some(tempfile::tempdir().expect("create temporary Lean YCSB database"))
        } else { None };
        let path = db_dir.as_deref().or_else(|| temporary.as_ref().map(|d| d.path()))
            .expect("set --db-dir for --phase load or run");
        return run_lean_ycsb(&config, mode, phase, cold_start, path,
            page_access_catalog.as_deref(), page_access_dir.as_deref());
    }

    #[cfg(feature = "zero_backend")]
    if zero {
        println!("Storage backend: Zero");
        assert!(db_dir.is_none(), "set ZERO_DB_DIR for the Zero backend");
        let path = PathBuf::from(std::env::var_os("ZERO_DB_DIR").expect("set ZERO_DB_DIR"));
        if phase == Phase::Run {
            assert!(std::env::var("ZERO_CREATE").as_deref() == Ok("0"), "set ZERO_CREATE=0 for --phase run");
            verify_dataset(&path, &config);
        } else {
            assert!(std::env::var("ZERO_CREATE").as_deref() == Ok("1"), "set ZERO_CREATE=1 to load YCSB into an empty Zero database");
        }
        let txn_storage = fbtree::txn_storage::ZeroTxnStorage::from_env_with_volume_io(true)
            .expect("Could not open the Zero database");
        let tbl_info = if phase == Phase::Run {
            ycsb_open_tables(&txn_storage)
        } else {
            let tables = ycsb_load_all_tables(&txn_storage, &config);
            txn_storage.finish_load().expect("Could not finish the Zero load");
            tables
        };
        if phase == Phase::Load {
            drop(txn_storage);
            let data = fs::metadata(path.join("db")).expect("read Zero data file size");
            finish_dataset(&path, &config, [data]);
            return;
        }
        if phase == Phase::LoadAndRun {
            ycsb_show_table_stats(&txn_storage, &tbl_info);
        }
        let (txn_storage, tbl_info) = if cold_start && phase == Phase::LoadAndRun {
            let storage = txn_storage
                .reopen_cold()
                .expect("Could not reopen the loaded Zero database");
            let tables = ycsb_open_tables(&storage);
            (storage, tables)
        } else {
            (txn_storage, tbl_info)
        };
        #[cfg(feature = "pt_page_access")]
        if let Some(path) = page_access_catalog.as_deref() {
            let mut out = std::io::BufWriter::new(fs::File::create(path).expect("create Zero page catalog"));
            txn_storage.write_page_access_catalog(&mut out).expect("write Zero page catalog");
            out.flush().expect("flush Zero page catalog");
            return;
        }
        #[cfg(feature = "pt_page_access")]
        if let Some(dir) = page_access_dir.as_deref() {
            let backend = if std::env::var("ZERO_SWIZZLE").as_deref() == Ok("1") {
                "zero-on"
            } else {
                "zero-off"
            };
            let frames = std::env::var("ZERO_BUFFER_MIB").expect("set ZERO_BUFFER_MIB").parse::<usize>().unwrap()*1024*1024/PAGE_SIZE;
            configure_page_access(dir, backend, "buffer_frames", config.exec_time, frames-1);
            txn_storage.start_page_access_profile();
        }

        run_benchmark(&config, &txn_storage, &tbl_info, || {
            #[cfg(feature = "pt_page_access")]
            if pt::collecting_page_details() {
                txn_storage.snapshot_page_access_residency(true);
            }
            #[cfg(feature = "pt_profile_expand")]
            if cold_start {
                txn_storage.start_cold_frame_use_profile();
            } else {
                txn_storage.start_frame_use_profile();
            }
        });
        #[cfg(feature = "pt_page_access")]
        if pt::configured() {
            let details = pt::collecting_page_details();
            if details {
                txn_storage.snapshot_page_access_residency(false);
            }
            txn_storage.stop_page_access_profile();
            pt::write_results(details, details).expect("write Zero page access profile");
        }
        #[cfg(feature = "pt_profile_expand")]
        txn_storage.print_frame_use_profile();
        return;
    }

    let num_frames = buffer_pool_frames(&config);
    println!("num_frames: {}", num_frames);

    assert!(phase == Phase::LoadAndRun || db_dir.is_some(), "set --db-dir for --phase load or run");
    let temporary = db_dir.is_none();
    let base_dir = db_dir.unwrap_or_else(|| PathBuf::from(gen_random_pathname(Some("ycsb"))));
    if phase == Phase::Run {
        verify_dataset(&base_dir, &config);
        #[cfg(feature = "vmcache")]
        check_vmcache_dataset(&base_dir);
    } else if base_dir.exists() {
        assert!(fs::read_dir(&base_dir).expect("read YCSB directory").next().is_none(), "YCSB load requires an empty database directory");
    }
    let cm = Arc::new(ContainerManager::new(&base_dir, true, temporary).expect("open YCSB containers"));

    #[cfg(feature = "bp_clock")]
    let bp = {
        println!(
            "Buffer pool: {} + Clock",
            if cfg!(feature = "bp_array") { "Array" } else { "Hash" }
        );
        Arc::new(fbtree::bp::BufferPoolClock::<EVICTION_BATCH_SIZE>::new(num_frames, cm).unwrap())
    };
    #[cfg(feature = "bp_predicache")]
    let bp = {
        println!("Buffer pool: PrediCache-like");
        Arc::new(fbtree::bp::PrediCache::new(num_frames, cm).unwrap())
    };
    #[cfg(feature = "vmcache")]
    let bp = {
        println!("Buffer pool: vmcache-like");
        Arc::new(
            fbtree::bp::VMCachePool::<false, EVICTION_BATCH_SIZE, VMCACHE_CONTAINER_BITS>::new(
                num_frames, cm,
            )
            .unwrap(),
        )
    };
    #[cfg(not(any(feature = "bp_clock", feature = "bp_predicache", feature = "vmcache")))]
    let bp = Arc::new(fbtree::bp::BufferPool::new(num_frames, cm).unwrap());
    let (txn_storage, tbl_info) = if phase == Phase::Run {
        let storage = if reuse_read_only_dataset {
            NoWaitTxnStorage::load_without_persistent_read_maintenance(&bp)
        } else {
            NoWaitTxnStorage::load(&bp)
        };
        let tables = ycsb_open_tables(&storage);
        (storage, tables)
    } else {
        let storage = NoWaitTxnStorage::new(&bp);
        let tables = ycsb_load_all_tables(&storage, &config);
        (storage, tables)
    };
    if phase == Phase::Load {
        bp.flush_all().expect("persist YCSB data");
        #[cfg(feature = "vmcache")]
        check_vmcache_dataset(&base_dir);
        let files = fs::read_dir(base_dir.join("0"))
            .expect("read YCSB data files")
            .map(|entry| entry.unwrap().metadata().unwrap());
        finish_dataset(&base_dir, &config, files);
        return;
    }
    if phase == Phase::LoadAndRun {
        ycsb_show_table_stats(&txn_storage, &tbl_info);
        println!("BP stats after load: \n{}", unsafe { bp.stats() });
    }

    #[cfg(feature = "pt_page_access")]
    if let Some(path) = page_access_catalog.as_deref() {
        let mut out = std::io::BufWriter::new(fs::File::create(path).expect("create YCSB page catalog"));
        txn_storage.write_page_access_catalog(&mut out).expect("write YCSB page catalog");
        out.flush().expect("flush YCSB page catalog");
        return;
    }
    #[cfg(feature = "pt_page_access")]
    if let Some(dir) = page_access_dir.as_deref() {
        let (backend, frame_space) = if cfg!(feature = "vmcache") {
            ("vmcache", "vmcache_virtual_slots")
        } else if cfg!(feature = "bp_predicache") {
            ("predicache", "buffer_frames")
        } else if cfg!(feature = "bp_array") {
            ("calico", "buffer_frames")
        } else if cfg!(feature = "bp_clock") {
            (if cfg!(feature = "hash_spin") { "hash-spin" } else if cfg!(feature = "no_bp_hint") { "hash" } else { "lipah" }, "buffer_frames")
        } else {
            panic!("page access profiling needs a backend from build-ycsb-frame-profile.sh")
        };
        #[cfg(feature = "vmcache")]
        let slots = fbtree::bp::VMCachePool::<false,EVICTION_BATCH_SIZE,VMCACHE_CONTAINER_BITS>::PAGE_ENTRIES;
        #[cfg(not(feature = "vmcache"))]
        let slots = num_frames;
        configure_page_access(dir, backend, frame_space, config.exec_time,slots);
        #[cfg(any(feature="bp_clock",feature="bp_predicache",feature="vmcache"))]
        {
            let pool = Arc::clone(&bp);
            pt::register_space(num_frames, move || pool.space_stats());
        }
    }

    run_benchmark(&config, &txn_storage, &tbl_info, || {
        if cold_start {
            bp.prepare_cold_start()
                .expect("Could not flush and reset the buffer pool");
        } else {
            println!("BP stats after warmup: \n{}", unsafe { bp.stats() });
            #[cfg(feature = "pt_profile_expand")]
            bp.start_frame_use_profile();
        }
        #[cfg(feature = "pt_page_access")]
        if pt::collecting_page_details() {
            bp.snapshot_page_access_residency(pt::Life::Start);
        }
    });
    #[cfg(feature = "pt_page_access")]
    if pt::configured() {
        let details = pt::collecting_page_details();
        if details {
            bp.snapshot_page_access_residency(pt::Life::End);
        }
        pt::write_results(details, details).expect("write page access profile");
    }
    #[cfg(feature = "pt_profile_expand")]
    bp.print_frame_use_profile();
    println!("BP stats: \n{}", unsafe { bp.stats() });
}

#[cfg(feature = "pt_page_access")]
fn configure_page_access(dir: &Path, backend: &'static str, frame_space: &'static str, seconds: u64, slots:usize) {
    let catalog = std::env::var_os("YCSB_PAGE_ACCESS_CATALOG")
        .filter(|path| !path.is_empty()).map(PathBuf::from);
    pt::configure(dir, backend, frame_space, catalog.as_deref().expect("complete page catalogue required"), seconds,slots,std::env::var("YCSB_MONITOR_INTERVAL_S").ok().map(|s|s.parse().unwrap()))
        .expect("configure page access profile");
}

fn log_profile_config(page_size: usize, zero: bool) {
    let translation = if zero {
        "zero"
    } else if cfg!(feature = "bp_array") {
        "array-clock"
    } else if cfg!(feature = "bp_clock") {
        if cfg!(feature = "hash_spin") { "hash-spin" } else { "clock-hash" }
    } else if cfg!(feature = "bp_predicache") {
        "predicache"
    } else if cfg!(feature = "vmcache") {
        "vmcache"
    } else {
        "hash-lru"
    };
    #[cfg(feature="lean_backend")]
    let translation=fbtree::bp::lean::Mode::env().map_or(translation,|m|m.name());
    let zero_swizzle = if zero {
        #[cfg(feature = "zero_backend")]
        {
            let swizzling = fbtree::txn_storage::ZeroTxnStorage::configured_swizzling()
                .expect("validate ZERO_SWIZZLE");
            if swizzling { "1" } else { "0" }
        }
        #[cfg(not(feature = "zero_backend"))]
        {
            unreachable!("Zero backend has already been validated")
        }
    } else {
        "na"
    };
    let state = |enabled| if enabled { "on" } else { "off" };
    let bp_hint = state(cfg!(all(feature="bp_clock", not(any(feature="no_bp_hint",feature="bp_array")))) && !zero);
    let tree_hint = state(!cfg!(feature = "no_tree_hint"));
    let frame_profile = state(cfg!(feature = "pt_profile_expand"));
    println!(
        "ycsb_config page_size_bytes={page_size} translation={translation} bp_hint={bp_hint} \
         tree_hint={tree_hint} frame_profile={frame_profile} zero_swizzle={zero_swizzle} \
         data_io=direct schema={DATASET_SCHEMA}"
    );
}

const DATASET_MANIFEST: &str = "lipah-ycsb.dataset";
const DATASET_SCHEMA: &str = "primary-only";

fn dataset_manifest(config: &YCSBConfig) -> String {
    #[cfg(feature="lean_backend")]
    let suffix=if fbtree::bp::lean::Mode::env().is_some(){" lean-btree-v1"}else{""};
    #[cfg(not(feature="lean_backend"))]
    let suffix="";
    format!("{} {} {} {PAGE_SIZE} {DATASET_SCHEMA}{suffix}\n", config.num_keys, config.key_size, config.value_size)
}

fn finish_dataset(path: &Path, config: &YCSBConfig, files: impl IntoIterator<Item = Metadata>) {
    let (bytes, file_bytes) = files.into_iter().fold((0, 0), |(allocated, length), file| {
        (allocated + file.blocks() * 512, length + file.len())
    });
    let mut manifest = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path.join(DATASET_MANIFEST))
        .expect("create YCSB dataset manifest");
    manifest.write_all(dataset_manifest(config).as_bytes()).expect("write YCSB dataset manifest");
    manifest.sync_all().expect("persist YCSB dataset manifest");
    println!(
        "ycsb_dataset bytes={bytes} records={} file_bytes={file_bytes} page_size_bytes={PAGE_SIZE} schema={DATASET_SCHEMA}",
        config.num_keys
    );
}

fn verify_dataset(path: &Path, config: &YCSBConfig) {
    let manifest = fs::read_to_string(path.join(DATASET_MANIFEST))
        .expect("run YCSB --phase load before measuring this database");
    assert_eq!(manifest.split_whitespace().nth(4), Some(DATASET_SCHEMA),
        "YCSB requires a {DATASET_SCHEMA} dataset. Recreate this dataset with --phase load in an empty directory.");
    assert_eq!(manifest, dataset_manifest(config), "YCSB record count, key/value sizes and page size must match --phase load");
}

#[cfg(feature = "vmcache")]
fn check_vmcache_dataset(path: &Path) {
    type Pool = fbtree::bp::VMCachePool<false, EVICTION_BATCH_SIZE, VMCACHE_CONTAINER_BITS>;
    let max_containers = 1 << VMCACHE_CONTAINER_BITS;
    let max_container_pages = Pool::PAGE_ENTRIES / max_containers;
    let mut largest_container_pages = 0;
    for entry in fs::read_dir(path.join("0")).expect("read VMCache YCSB containers") {
        let entry = entry.expect("read VMCache container entry");
        let container = entry.file_name().to_string_lossy().parse::<usize>()
            .expect("parse VMCache container ID");
        let bytes = entry.metadata().expect("read VMCache container size").len();
        let pages = bytes.div_ceil(PAGE_SIZE as u64);
        assert!(container < max_containers && pages <= max_container_pages as u64,
            "VMCache container {container} has {pages} pages (limits: container ID < {max_containers}, pages <= {max_container_pages})");
        largest_container_pages = largest_container_pages.max(pages);
    }
    println!("ycsb_vmcache_capacity slots={} max_container_pages={max_container_pages} largest_container_pages={largest_container_pages}", Pool::PAGE_ENTRIES);
}

fn buffer_pool_frames(config: &YCSBConfig) -> usize {
    #[cfg(any(feature = "bp_clock", feature = "vmcache"))]
    let min_frames = EVICTION_BATCH_SIZE;
    #[cfg(not(any(feature = "bp_clock", feature = "vmcache")))]
    let min_frames = 1;

    let frames = match std::env::var("LIPAH_YCSB_BUFFER_MIB") {
        Ok(raw) => {
            let mib = raw
                .parse::<usize>()
                .ok()
                .filter(|&mib| mib > 0)
                .expect("LIPAH_YCSB_BUFFER_MIB must be a positive integer");
            let bytes = mib
                .checked_mul(MIB)
                .expect("LIPAH_YCSB_BUFFER_MIB is too large");
            let frames = bytes / PAGE_SIZE;
            assert!(
                frames >= min_frames,
                "LIPAH_YCSB_BUFFER_MIB must allow at least {min_frames} frames (page size: {PAGE_SIZE} bytes)"
            );
            println!("Buffer pool capacity override: {mib} MiB");
            frames
        }
        Err(std::env::VarError::NotPresent) => {
            // Estimate room for the primary B-tree and its node overhead.
            let size = config
                .key_size
                .checked_add(config.value_size)
                .and_then(|bytes| bytes.checked_add(20))
                .and_then(|bytes| bytes.checked_mul(config.num_keys))
                .and_then(|bytes| bytes.checked_mul(8))
                .expect("Estimated YCSB buffer pool size exceeds the platform limit");
            println!("expected size in gigabytes: {}", size as f64 / (1024 * MIB) as f64);
            let frames = size / PAGE_SIZE;
            #[cfg(any(feature = "bp_clock", feature = "vmcache"))]
            let frames = frames.max(min_frames);
            frames
        }
        Err(std::env::VarError::NotUnicode(_)) => {
            panic!("LIPAH_YCSB_BUFFER_MIB must be a positive integer");
        }
    };
    assert!(
        (min_frames..=u32::MAX as usize).contains(&frames),
        "YCSB buffer pool must contain {min_frames} to {} frames (calculated {frames})",
        u32::MAX
    );
    frames
}

fn run_benchmark(
    config: &YCSBConfig,
    txn_storage: &impl TxnStorageTrait,
    tbl_info: &YCSBTableInfo,
    before_measurement: impl FnOnce(),
) {
    /*
    // Test all transactions
    let mut stat = YCSBStat::new();
    let mut out = YCSBOutput::new();
    test_all_transactions(config, txn_storage, tbl_info, &mut stat, &mut out);
    println!("{}", stat);
    */

    let flag = AtomicBool::new(true); // while flag is true, keep running the benchmark

    // Warmup
    if config.warmup_time > 0 {
        std::thread::scope(|s| {
            for i in 0..config.num_threads {
                let thread_id = i;
                let flag_ref = &flag;
                s.spawn(move || {
                    run_ycsb_for_thread(thread_id, config, txn_storage, tbl_info, flag_ref);
                });
            }
            std::thread::sleep(std::time::Duration::from_secs(config.warmup_time));
            flag.store(false, Ordering::Release);

            // Automatically join all threads
        });
    }

    before_measurement();

    flag.store(true, Ordering::Release);
    let start_barrier = Barrier::new(config.num_threads + 1);
    #[cfg(feature = "pt_page_access")]
    let profile_release = pt::configured().then(|| Barrier::new(config.num_threads + 1));
    let (elapsed, results) = std::thread::scope(|s| {
        let mut handlers = Vec::with_capacity(config.num_threads);
        for i in 0..config.num_threads {
            let thread_id = i;
            let flag_ref = &flag;
            let barrier = &start_barrier;
            #[cfg(feature = "pt_page_access")]
            let profile_release = profile_release.as_ref();
            let handler = s.spawn(move || {
                let mut histogram = Histogram::<u64>::new(3).unwrap();
                let mut total_ns = 0u128;
                barrier.wait();
                #[cfg(feature = "pt_page_access")]
                if let Some(release) = profile_release {
                    release.wait();
                }
                let (stats, out) = run_ycsb_for_thread_with_latency(
                    thread_id, config, txn_storage, tbl_info, flag_ref, |elapsed| {
                        let ns = elapsed.as_nanos();
                        total_ns += ns;
                        histogram.record(ns as u64).expect("record YCSB latency");
                    },
                );
                std::hint::black_box(out);
                (stats, histogram, total_ns)
            });
            handlers.push(handler);
        }
        start_barrier.wait();
        let start = Instant::now();
        #[cfg(feature = "pt_page_access")]
        if let Some(release) = profile_release.as_ref() {
            pt::start();
            if pt::monitor::configured(){pt::monitor::start();}
            release.wait();
        }
        std::thread::sleep(std::time::Duration::from_secs(config.exec_time));
        flag.store(false, Ordering::Release);
        let results: Vec<_> = handlers.into_iter().map(|handler| handler.join().unwrap()).collect();
        #[cfg(feature = "pt_page_access")]
        pt::stop();
        (start.elapsed(), results)
    });

    let mut final_stat = YCSBStat::new();
    let mut histogram = Histogram::<u64>::new(3).unwrap();
    let mut total_ns = 0u128;
    for (stat, worker_histogram, worker_total_ns) in results {
        final_stat.add(&stat);
        histogram.add(worker_histogram).expect("merge YCSB latency");
        total_ns += worker_total_ns;
    }
    let agg_stat = final_stat.aggregate_perf();
    let requests = histogram.len();
    #[cfg(feature="light")]
    if pt::collecting_page_details(){
        pt::TPCC_COMMITS.set(requests).unwrap();
    }
    assert_eq!(requests, agg_stat.num_commits as u64, "one latency sample per commit");
    #[cfg(feature = "pt_page_access")]
    pt::monitor::verify_ycsb_attempts(requests, agg_stat.num_sys_aborts as u64);
    let elapsed_s = elapsed.as_secs_f64();
    let throughput = requests as f64 / elapsed_s;
    let avg_us = total_ns as f64 / requests.max(1) as f64 / 1_000.0;
    let p95_us = histogram.value_at_quantile(0.95) as f64 / 1_000.0;
    let p99_us = histogram.value_at_quantile(0.99) as f64 / 1_000.0;

    let num_keys = config.num_keys;
    let key_size = config.key_size;
    let value_size = config.value_size;
    let num_threads = config.num_threads;
    let seconds = config.exec_time;

    println!(
        "{} keys(s), {} byte(s) key, {} byte(s) value, {} thread(s), {} second(s)",
        num_keys, key_size, value_size, num_threads, seconds
    );
    println!("    commits: {}", agg_stat.num_commits);
    println!("    sys_aborts: {}", agg_stat.num_sys_aborts);
    println!("Throughput: {throughput:.3} txns/s");
    println!(
        "ycsb_metrics throughput_ops_s={throughput:.3} avg_latency_us={avg_us:.3} \
         p95_latency_us={p95_us:.3} p99_latency_us={p99_us:.3} requests={requests} elapsed_s={elapsed_s:.6}"
    );

    println!("\nDetails:");

    for p in 0..YCSBTxnProfileID::Max as u8 {
        let p = YCSBTxnProfileID::from(p);
        let profile = format!("{}", p);
        let tries = final_stat[p].num_commits + final_stat[p].num_sys_aborts;
        println!(
        "    {:<15} c[{:6.2}%]:{:8}({:6.2}%)  sa:{:8}({:6.2}%)  avgl:{:8.0}  minl:{:8}  maxl:{:8}",
        profile,
        (final_stat[p].num_commits as f64) / (agg_stat.num_commits as f64) * 100.0,
        final_stat[p].num_commits,
        (final_stat[p].num_commits as f64) / (tries as f64) * 100.0,
        final_stat[p].num_sys_aborts,
        (final_stat[p].num_sys_aborts as f64) / (tries as f64) * 100.0,
        (final_stat[p].total_latency as f64) / (final_stat[p].num_commits as f64),
        if final_stat[p].min_latency == u64::MAX {
            0
        } else {
            final_stat[p].min_latency
        },
        final_stat[p].max_latency
    );
    }

    println!("\nStat Details:");
    println!("{}", final_stat);
}

pub fn test_all_transactions<T: TxnStorageTrait>(
    config: &YCSBConfig,
    txn_storage: &T,
    tbl_info: &YCSBTableInfo,
    stat: &mut YCSBStat,
    out: &mut YCSBOutput,
) {
    let count = 10000;

    println!("Running {} read transactions", count);
    for _ in 0..count {
        let txn = ReadTxn::new(config);
        txn.run(config, txn_storage, tbl_info, stat, out);
    }

    println!("Running {} update transactions", count);
    for _ in 0..count {
        let txn = UpdateTxn::new(config);
        txn.run(config, txn_storage, tbl_info, stat, out);
    }
}
