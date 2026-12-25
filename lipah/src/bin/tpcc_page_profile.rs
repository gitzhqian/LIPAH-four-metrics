include!("lean_support/tpcc.rs");
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
};

use clap::{Parser, ValueEnum};
use fbtree::{
    affinity::{get_current_cpu, get_total_cpus, with_affinity},
    bp::MemPool,
    container::ContainerManager,
    page_access_profile as pt,
    prelude::{TxnStorageTrait, PAGE_SIZE},
    tpcc::prelude::{
        run_tpcc_profiled, tpcc_gen_all_tables, tpcc_load_schema, TPCCConfig, TPCCStat,
        TPCCTableInfo, TPCCTxnProfileID,
    },
    txn_storage::NoWaitTxnStorage,
};

const MANIFEST: &str = "lipah-tpcc-profile.dataset";
const MIB: usize = 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Phase {
    Load,
    Catalog,
    Run,
}

#[derive(Parser)]
struct Args {
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    monitor_interval_s: Option<u64>,
    #[arg(long)]
    print_page_size: bool,
    #[arg(long)]
    print_profile_config: bool,
    #[arg(long, value_enum, default_value = "run")]
    phase: Phase,
    #[arg(long)]
    db_dir: Option<PathBuf>,
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u16).range(1..))]
    num_warehouses: u16,
    #[arg(long, default_value_t = 3)]
    num_threads: usize,
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..))]
    exec_time: u64,
    #[arg(long, default_value_t = 1024, value_parser = clap::value_parser!(u32).range(1..))]
    buffer_mib: u32,
    #[arg(long)]
    page_catalog: Option<PathBuf>,
    #[arg(long)]
    profile_dir: Option<PathBuf>,
}

fn main() -> io::Result<()> {
    #[cfg(feature="pt_page_access")]
    if std::env::var("PT_CALIBRATE").as_deref()==Ok("1"){
        pt::calibrate();return Ok(())
    }
    let args = Args::parse();
    let zero = std::env::var("LIPAH_BACKEND").as_deref() == Ok("zero");
    let backend = if zero {
        "zero-on"
    } else if cfg!(feature = "vmcache") {
        "vmcache"
    } else if cfg!(feature = "bp_predicache") {
        "predicache"
    } else if cfg!(feature = "bp_array") {
        "calico"
    } else if cfg!(feature = "hash_spin") {
        "hash-spin"
    } else if cfg!(all(feature = "bp_clock", feature = "no_bp_hint")) {
        "hash"
    } else if cfg!(feature = "bp_clock") {
        "lipah"
    } else {
        panic!("build TPC-C with an experiment buffer-pool backend")
    };
    let lean_requested=matches!(std::env::var("LIPAH_BACKEND").as_deref(),Ok("lean-swip"|"lean-pid"));
    #[cfg(feature="lean_backend")]
    let backend=fbtree::bp::lean::Mode::env().map_or(backend,|m|m.name());
    if lean_requested && !cfg!(feature="lean_backend"){return Err(io::Error::other("rebuild with lean_backend"))}
    let has_bp_hint = cfg!(all(feature = "bp_clock", not(feature = "no_bp_hint")));
    let has_tree_hint = !cfg!(feature = "no_tree_hint");
    if !zero && (has_bp_hint != (backend == "lipah") || has_tree_hint != (backend == "lipah")) {
        return Err(io::Error::other("inconsistent TPC-C backend and LIPAH hint features"));
    }
    let cc = if zero { "lipah_unified_nowait_2pl_v1" } else { "lipah_native_nowait_2pl_v1" };
    if !lean_requested { assert_eq!(PAGE_SIZE, 4096); }
    if zero {
        #[cfg(not(feature = "zero_backend"))]
        panic!("LIPAH_BACKEND=zero requires zero_backend");
        #[cfg(feature = "zero_backend")]
        {
            let _ = fbtree::txn_storage::ZeroTxnStorage::page_size_bytes()?;
        }
    }
    if args.monitor_interval_s.is_some() && args.phase != Phase::Run {
        return Err(io::Error::other("continuous monitoring requires the run phase"));
    }
    if args.print_page_size {
        println!("tpcc_build page_size_bytes={PAGE_SIZE}");
        return Ok(());
    }
    if args.print_profile_config {
        println!("tpcc_build page_size_bytes={PAGE_SIZE} backend={backend} cc={cc} schema=baseline");
        return Ok(());
    }

    assert!(args.num_threads > 0, "--num-threads must be positive");
    let db = args.db_dir.as_deref().expect("specify --db-dir");
    let image_format = if lean_requested { "lean-btree-v1" } else if zero { "zero-unified-v1" } else { "native" };
    let manifest = format!(
        "tpcc-profile-v2 {image_format} baseline {} {PAGE_SIZE}\n",
        args.num_warehouses,
    );
    if args.phase == Phase::Load {
        fs::create_dir_all(db)?;
        assert!(fs::read_dir(db)?.next().is_none(), "load requires an empty directory");
    } else {
        assert_eq!(fs::read_to_string(db.join(MANIFEST))?, manifest, "incompatible TPC-C dataset");
    }

    let seed_label=std::env::var("TPCC_WORKER_SEED").unwrap_or_else(|_|"os".to_owned());
    let lipah_hints = has_bp_hint && has_tree_hint && !zero;
    let hint_policy = if lipah_hints { "bp+slot" } else { "off" };
    let policy = if zero { "deferred" } else { "native-ghost-insert" };
    println!(
        "tpcc_config backend={backend} cc={cc} page_size_bytes={PAGE_SIZE} key_bytes=table-specific \
         value_bytes=table-specific warehouses={} buffer_mib={} threads={} duration_s={} \
         seed={seed_label} schema=baseline warehouse_selection=random-per-attempt wal=0 write_policy={policy} lipah_hints={hint_policy}",
        args.num_warehouses, args.buffer_mib, args.num_threads, args.exec_time
    );

    #[cfg(feature="lean_backend")]
    if let Some(mode)=fbtree::bp::lean::Mode::env(){return run_lean(&args,db,&manifest,mode)}

    #[cfg(feature = "zero_backend")]
    if zero {
        return run_zero(&args, db, &manifest);
    }

    let cm = Arc::new(ContainerManager::new(db, true, false)?);
    let frames = args.buffer_mib as usize * MIB / PAGE_SIZE;
    #[cfg(feature = "bp_clock")]
    let bp = Arc::new(fbtree::bp::BufferPoolClock::<{fbtree::bp::CLOCK_TARGET}>::new(frames, cm).unwrap());
    #[cfg(feature = "bp_predicache")]
    let bp = Arc::new(fbtree::bp::PrediCache::new(frames, cm).unwrap());
    #[cfg(feature = "vmcache")]
    let bp = Arc::new(fbtree::bp::VMCachePool::<false, {fbtree::bp::CLOCK_TARGET}>::new(frames, cm).unwrap());
    #[cfg(not(any(feature = "bp_clock", feature = "bp_predicache", feature = "vmcache")))]
    let bp = Arc::new(fbtree::bp::BufferPool::new(frames, cm).unwrap());

    if args.phase == Phase::Load {
        let storage = NoWaitTxnStorage::new(&bp);
        if std::env::var("LIPAH_UNIFIED_SELFTEST").as_deref()==Ok("1"){
            fbtree::txn_storage::native_selftest(&storage);
            return Ok(());
        }
        tpcc_gen_all_tables(&storage, args.num_warehouses);
        bp.flush_all().expect("persist TPC-C data");
        drop(storage);
        drop(bp);
        return finish_load(db, &manifest, false);
    }

    let storage = NoWaitTxnStorage::load(&bp);
    if args.phase == Phase::Catalog {
        let mut out = create_writer(args.catalog())?;
        storage.write_page_access_catalog(&mut out)?;
        return out.flush();
    }

    let tables = tpcc_load_schema(&storage);
    let frame_space = if cfg!(feature = "vmcache") { "vmcache_virtual_slots" } else { "buffer_frames" };
    run_measurement(&args, &storage, &tables, |config| {
        if !page_stats_on(false) {
            bp.flush_all_and_reset().expect("cold start");
            if config.warmup_time > 0 {
                fbtree::tpcc::prelude::run_tpcc(true, config, &storage, &tables);
                storage.verify_finished();
            }
            return pt::configure_tpcc(args.profile(), backend, "buffer_frames", args.catalog(),
                args.exec_time, args.buffer_mib as usize * MIB / PAGE_SIZE, args.monitor_interval_s, true);
        }
        bp.prepare_cold_start().expect("clear the TPC-C buffer pool");
        #[cfg(feature = "vmcache")]
        let slots = fbtree::bp::VMCachePool::<false, {fbtree::bp::CLOCK_TARGET}>::PAGE_ENTRIES;
        #[cfg(not(feature = "vmcache"))]
        let slots = frames;
        pt::configure(args.profile(),backend,frame_space,args.catalog(),args.exec_time,slots,args.monitor_interval_s)?;
        #[cfg(any(feature="bp_clock",feature="bp_predicache",feature="vmcache"))]
        if args.monitor_interval_s.is_some() {
            let pool = Arc::clone(&bp);
            pt::register_space(frames, move || pool.space_stats());
        }
        bp.snapshot_page_access_residency(pt::Life::Start);
        Ok(())
    })?;
    storage.verify_finished();
    if !page_stats_on(false) { return pt::write_lean_txn_only(); }
    bp.snapshot_page_access_residency(pt::Life::End);
    bp.print_frame_use_profile();

    pt::write_results(true, true)
}

#[cfg(feature = "zero_backend")]
fn run_zero(args: &Args, db: &Path, manifest: &str) -> io::Result<()> {
    use fbtree::txn_storage::ZeroTxnStorage;

    assert!(ZeroTxnStorage::configured_swizzling()?, "TPC-C Zero requires ZERO_SWIZZLE=1");
    assert_eq!(std::env::var_os("ZERO_DB_DIR").as_deref(), Some(db.as_os_str()));
    assert_eq!(std::env::var("ZERO_BUFFER_MIB").ok().and_then(|raw| raw.parse::<u32>().ok()), Some(args.buffer_mib));
    assert_eq!(
        std::env::var("ZERO_CREATE").as_deref(),
        Ok(if args.phase == Phase::Load { "1" } else { "0" }),
    );
    if args.monitor_interval_s.is_some() {
        extern "C" { fn zero_tpcc_volume_io_v1() -> u32; }
        assert_eq!(unsafe { zero_tpcc_volume_io_v1() } as usize, PAGE_SIZE);
    }
    assert_eq!(std::env::var("LIPAH_ZERO_TPCC_DIRTY").as_deref(), Ok("1"));
    assert_eq!(std::env::var("ZERO_LOAD_WAL").as_deref(), Ok("0"));
    let storage = ZeroTxnStorage::from_env_with_volume_io(true)?;
    extern "C" { fn zero_tpcc_volatile_v1() -> bool; }
    assert!(unsafe { zero_tpcc_volatile_v1() }, "Zero WAL-off mode not active");
    println!("zero_tpcc swizzle=1 wal=0 dirty_eviction=1 volume_direct=1 undo=memory locks=none");
    if args.phase == Phase::Load {
        if std::env::var("LIPAH_UNIFIED_SELFTEST").as_deref()==Ok("1"){
            fbtree::txn_storage::unified::selftest(storage);
            return Ok(());
        }
        tpcc_gen_all_tables(&storage, args.num_warehouses);
        storage.finish_load()?;
        drop(storage);
        return finish_load(db, manifest, true);
    }
    if args.phase == Phase::Catalog {
        let mut out = create_writer(args.catalog())?;
        storage.write_page_access_catalog(&mut out)?;
        return out.flush();
    }

    let storage = fbtree::txn_storage::unified::Unified::new(storage);
    let tables = tpcc_load_schema(&storage);
    let physical = storage.physical();
    run_measurement(args, &storage, &tables, |config| {

        let (usable, _) = physical.start_cold_frame_use_with_budget();
        let frames = usize::try_from(usable).expect("frame count");
        assert_eq!(frames + 1, args.buffer_mib as usize * MIB / PAGE_SIZE);
        pt::configure(args.profile(),"zero-on","buffer_frames",args.catalog(),args.exec_time,frames,args.monitor_interval_s)?;
        if args.monitor_interval_s.is_some() {
            unsafe extern "C" { fn tpcc_zero_space(dst: *mut u64); }
            pt::register_space(frames, || {
                let mut v = [0u64;3];
                unsafe { tpcc_zero_space(v.as_mut_ptr()) };
                pt::Space { map:v[0] as usize,desc:v[1] as usize,aux:v[2] as usize,..Default::default() }
            });
        }
        physical.start_page_access_profile();
        physical.snapshot_page_access_residency(true);
        Ok(())
    })?;
    storage.verify_finished();
    physical.snapshot_page_access_residency(false);
    physical.stop_page_access_profile();
    physical.print_frame_use_profile();
    if std::env::var("COST71_ZERO_TIMERS").as_deref()==Ok("off") {
        println!("cost71 zero_timers=off diagnostic_only");
        return Ok(());
    }
    pt::write_results(true, true)
}

fn page_stats_on(lean: bool) -> bool {
    match std::env::var("TPCC_PAGE_STATS").as_deref() {
        Ok("on") => true,
        Ok("off") => false,
        Err(_) => !(lean && std::env::var("LEAN_PROFILE").as_deref() == Ok("txn")),
        _ => panic!("TPCC_PAGE_STATS must be on or off"),
    }
}
impl Args {
    fn catalog(&self) -> &Path {
        self.page_catalog.as_deref().expect("specify --page-catalog")
    }

    fn profile(&self) -> &Path {
        self.profile_dir.as_deref().expect("specify --profile-dir")
    }


}

fn create_writer(path: &Path) -> io::Result<BufWriter<File>> {
    Ok(BufWriter::new(OpenOptions::new().write(true).create_new(true).open(path)?))
}

fn finish_load(db: &Path, manifest: &str, zero: bool) -> io::Result<()> {
    let mut allocated = 0;
    let mut bytes = 0;
    let mut add_size = |file: fs::Metadata| {
        allocated += file.blocks() * 512;
        bytes += file.len();
    };
    if zero {
        add_size(fs::metadata(db.join("db"))?);
    } else {
        for file in fs::read_dir(db.join("0"))? {
            add_size(file?.metadata()?);
        }
    }
    let mut marker = OpenOptions::new().write(true).create_new(true).open(db.join(MANIFEST))?;
    marker.write_all(manifest.as_bytes())?;
    marker.sync_all()?;
    println!("tpcc_dataset data_allocated_bytes={allocated} data_file_bytes={bytes}");
    Ok(())
}

fn run_measurement(
    args: &Args,
    storage: &impl TxnStorageTrait,
    tables: &TPCCTableInfo,
    before_measurement: impl FnOnce(&TPCCConfig) -> io::Result<()>,
) -> io::Result<()> {
    let main_cpu = get_total_cpus() - 1;
    if args.num_threads > main_cpu {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} workers requested, but the baseline CPU layout allows {main_cpu}", args.num_threads),
        ));
    }
    let config = TPCCConfig {
        bp_size: 0,
        num_warehouses: args.num_warehouses,
        num_threads: args.num_threads,
        random_abort: false,
        fixed_warehouse_per_thread: false,
        warmup_time: 0,
        exec_time: args.exec_time,
    };
    let result = with_affinity(main_cpu, || {
        println!("Main thread pinned to CPU {}", get_current_cpu());
        before_measurement(&config)?;
        pt::start();
        let result = run_tpcc_profiled(&config, storage, tables);
        pt::stop();
        Ok::<_, io::Error>(result)
    })??;

    let mut stat = TPCCStat::new();
    for (worker, output) in &result.stats_and_outs {
        stat.add(worker);
        std::hint::black_box(output);
    }
    let aggregate = stat.aggregate_perf();
    if let Ok(status) = fs::read_to_string("/proc/self/status") {
        if let Some(kib) = status.lines().find_map(|line| {
            line.strip_prefix("VmHWM:")?.split_whitespace().next()?.parse::<u64>().ok()
        }) {
            println!("tpcc_resources peak_rss_kib={kib}");
        }
    }
    let elapsed = result.elapsed.as_secs_f64();
    let commits = aggregate.num_commits;
    if pt::collecting_page_details() {
        pt::TPCC_COMMITS.set(commits as u64).unwrap();
    }
    assert_eq!(result.latency_us.len(), commits as u64);
    let avg = result.latency_total_us as f64 / commits.max(1) as f64;
    let p95 = result.latency_us.value_at_quantile(0.95);
    let p99 = result.latency_us.value_at_quantile(0.99);
    let throughput = commits as f64 / elapsed;
    println!(
        "tpcc_metrics throughput_ops_s={throughput:.3} avg_latency_us={avg:.3} \
         p95_latency_us={p95} p99_latency_us={p99} commits={commits} elapsed_s={elapsed:.6} \
         sys_aborts={} user_aborts={}",
        aggregate.num_sys_aborts, aggregate.num_usr_aborts
    );

    let mut out = create_writer(&args.profile().join("transaction_mix.csv"))?;
    writeln!(out, "transaction,selected,commits,system_aborts,user_aborts")?;
    for (idx, selected) in result.requests.into_iter().enumerate() {
        let kind = TPCCTxnProfileID::from(idx as u8);
        let row = stat.get(kind);
        writeln!(
            out, "{kind},{selected},{},{},{}",
            row.num_commits, row.num_sys_aborts, row.num_usr_aborts
        )?;
    }
    out.flush()
}
