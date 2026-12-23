#[cfg(feature = "lean_backend")]
fn run_lean_ycsb(
    config: &YCSBConfig,
    mode: fbtree::bp::lean::Mode,
    phase: Phase,
    cold: bool,
    path: &Path,
    catalog: Option<&Path>,
    profile: Option<&Path>,
) {
    use fbtree::{
        bp::lean::{space, LeanStore},
        txn_storage::unified::Unified,
    };
    let frames = buffer_pool_frames(config);
    let create = phase != Phase::Run;
    let mut raw = LeanStore::open(path, frames, mode, create, true).expect("open Lean YCSB");
    if create {
        ycsb_load_all_tables(&raw, config);
        raw.flush().expect("flush Lean image");
        let files = fs::read_dir(path.join("0"))
            .unwrap()
            .map(|f| f.unwrap().metadata().unwrap());
        finish_dataset(path, config, files);
        if phase == Phase::Load {
            return;
        }
        if cold {
            drop(raw);
            raw = LeanStore::open(path, frames, mode, false, true).unwrap()
        }
    } else {
        verify_dataset(path, config)
    }
    if let Some(file) = catalog {
        let mut w = std::io::BufWriter::new(
            OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(file)
                .unwrap(),
        );
        raw.catalog(&mut w).unwrap();
        w.flush().unwrap();
        return;
    }
    let storage = Unified::new(raw);
    let tables = ycsb_open_tables(&storage);
    let index = storage.physical();
    let txn_only = std::env::var("LEAN_PROFILE").as_deref() == Ok("txn");
    run_benchmark(config, &storage, &tables, || {
        if let Some(dir) = profile {
            let cat = if txn_only {
                PathBuf::new() // This profile records transactions only.
            } else if config.warmup_time > 0 {
                let p = dir.with_extension("warm-catalog.csv");
                let mut w = std::io::BufWriter::new(
                    OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&p)
                        .unwrap(),
                );
                index.catalog(&mut w).unwrap();
                w.flush().unwrap();
                p
            } else {
                PathBuf::from(
                    std::env::var_os("YCSB_PAGE_ACCESS_CATALOG")
                        .expect("set YCSB_PAGE_ACCESS_CATALOG"),
                )
            };
            pt::configure(
                dir,
                mode.name(),
                "buffer_frames",
                &cat,
                config.exec_time,
                frames,
                std::env::var("YCSB_MONITOR_INTERVAL_S")
                    .ok()
                    .map(|s| s.parse().unwrap()),
            )
            .unwrap();
            if !txn_only {
                space::register(index.pool());
                index.pool().start_frames();
                index.pool().snapshot(pt::Life::Start);
            }
        }
    });
    storage.verify_finished();
    if pt::configured() && txn_only {
        pt::write_lean_txn_only().unwrap()
    } else if pt::configured() {
        index.pool().audit_residents().unwrap();
        index.pool().snapshot(pt::Life::End);
        index.pool().print_frames();
        pt::write_results(true, true).unwrap()
    }
    index.flush().expect("flush Lean image")
}
