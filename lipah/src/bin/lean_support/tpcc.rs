#[cfg(feature = "lean_backend")]
fn run_lean(
    args: &Args,
    db: &Path,
    manifest: &str,
    mode: fbtree::bp::lean::Mode,
) -> io::Result<()> {
    use fbtree::{
        bp::lean::{space, LeanStore},
        txn_storage::unified::{self, Unified},
    };
    let frames = args.buffer_mib as usize * MIB / PAGE_SIZE;
    let index = LeanStore::open(db, frames, mode, args.phase == Phase::Load, true)?;
    if args.phase == Phase::Load {
        if std::env::var("LIPAH_UNIFIED_SELFTEST").as_deref() == Ok("1") {
            unified::selftest(index);
            return Ok(());
        }
        tpcc_gen_all_tables(&index, args.num_warehouses);
        index.flush()?;
        return finish_load(db, manifest, false);
    }
    if args.phase == Phase::Catalog {
        let mut out = create_writer(args.catalog())?;
        index.catalog(&mut out)?;
        return out.flush();
    }
    let storage = Unified::new(index);
    let tables = tpcc_load_schema(&storage);
    let index = storage.physical();
    let low = std::env::var("LEAN_PROFILE").as_deref() == Ok("txn");
    run_measurement(args, &storage, &tables, |config| {
        if config.warmup_time > 0 {
            fbtree::tpcc::prelude::run_tpcc(true, config, &storage, &tables);
            storage.verify_finished();
        }
        if low {
            return pt::configure(
                args.profile(),
                mode.name(),
                "buffer_frames",
                args.catalog(),
                args.exec_time,
                frames,
                args.monitor_interval_s,
            );
        }
        let catalog = if config.warmup_time > 0 {
            let path = args.profile().with_extension("warm-catalog.csv");
            let mut w = create_writer(&path)?;
            index.catalog(&mut w)?;
            w.flush()?;
            path
        } else {
            args.catalog().to_path_buf()
        };
        pt::configure(
            args.profile(),
            mode.name(),
            "buffer_frames",
            &catalog,
            args.exec_time,
            frames,
            args.monitor_interval_s,
        )?;
        space::register(index.pool());
        index.pool().start_frames();
        index.pool().snapshot(pt::Life::Start);
        Ok(())
    })?;
    storage.verify_finished();
    if !low {
        index.pool().audit_residents()?;
        index.pool().snapshot(pt::Life::End);
        index.pool().print_frames();
        pt::write_results(true, true)?;
    } else {
        pt::write_lean_txn_only()?
    }
    index.flush()
}
