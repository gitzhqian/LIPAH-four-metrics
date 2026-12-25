use super::*;
use crate::txn_storage as tx;
use std::collections::BTreeMap;
fn put(s: &LeanStore, k: &[u8], v: &[u8], old: bool) {
    s.put_raw(&(), 0, k, Default::default(), old, Some(v))
        .unwrap()
}
#[test]
fn both_modes_reopen_split_scan_and_reuse() {
    for first in [Mode::Pid, Mode::Swip] {
        let dir = tempfile::tempdir().unwrap();
        let mut oracle = BTreeMap::new();
        let s = LeanStore::open(dir.path(), 24, first, true, false).unwrap();
        s.create_container(0, ContainerOptions::primary("data", tx::ContainerDS::BTree))
            .unwrap();
        for j in 0..2400u32 {
            let i = (j * 977) % 2400;
            let mut k = i.to_be_bytes().to_vec();
            k.extend_from_slice(&[8; 90]);
            let v = vec![(i % 251) as u8; 360];
            put(&s, &k, &v, false);
            oracle.insert(k, v);
        }
        for (k, v) in oracle.iter_mut().step_by(13) {
            *v = vec![3; 490];
            put(&s, k, v, true)
        }
        for k in oracle.keys().step_by(7).cloned().collect::<Vec<_>>() {
            s.put_raw(&(), 0, &k, Default::default(), true, None)
                .unwrap();
            oracle.remove(&k);
        }
        let mut cat = Vec::new();
        s.catalog(&mut cat).unwrap();
        assert!(cat.len() > 100);
        s.flush().unwrap();
        drop(s);
        let second = if first == Mode::Pid {
            Mode::Swip
        } else {
            Mode::Pid
        };
        let s = LeanStore::open(dir.path(), 24, second, false, false).unwrap();
        std::thread::scope(|scope| {
            for lane in 0..4 {
                let s = &s;
                let oracle = &oracle;
                scope.spawn(move || {
                    for (k, v) in oracle.iter().skip(lane).step_by(4) {
                        assert_eq!(s.get_raw(&(), 0, k, None).unwrap().0, *v)
                    }
                });
            }
        });
        let mut cur = s
            .open_raw(
                &(),
                0,
                ScanOptions {
                    lower_inc: 250u32.to_be_bytes().to_vec(),
                    upper_exc: 1350u32.to_be_bytes().to_vec(),
                },
            )
            .unwrap();
        let mut actual = Vec::new();
        while let Some((k, v, _)) = s.next_raw(&(), &mut cur).unwrap() {
            actual.push((k, v))
        }
        let expect = oracle
            .into_iter()
            .filter(|(k, _)| &k[..4] >= &250u32.to_be_bytes() && &k[..4] < &1350u32.to_be_bytes())
            .collect::<Vec<_>>();
        assert_eq!(actual, expect);
    }
}
#[test]
fn native_secondary_abort_and_next_key() {
    for mode in [Mode::Pid, Mode::Swip] {
        let d = tempfile::tempdir().unwrap();
        tx::native_selftest(&LeanStore::open(d.path(), 24, mode, true, false).unwrap());
    }
}

#[test]
fn merged_tree_reopens_and_root_contracts() {
    for mode in [Mode::Swip, Mode::Pid] {
        let d = tempfile::tempdir().unwrap();
        let s = LeanStore::open(d.path(), 32, mode, true, false).unwrap();
        s.create_container(0, ContainerOptions::primary("data", tx::ContainerDS::BTree))
            .unwrap();
        for i in 0u32..600 {
            put(&s, &i.to_be_bytes(), &[7; 620], false)
        }
        for i in 0u32..599 {
            s.put_raw(&(), 0, &i.to_be_bytes(), Default::default(), true, None)
                .unwrap()
        }
        let mut c = vec![];
        s.catalog(&mut c).unwrap();
        assert_eq!(String::from_utf8(c).unwrap().lines().count(), 2);
        s.flush().unwrap();
        drop(s);
        let s = LeanStore::open(d.path(), 32, mode, false, false).unwrap();
        assert_eq!(
            s.get_raw(&(), 0, &599u32.to_be_bytes(), None).unwrap().0,
            vec![7; 620]
        );
    }
}

#[test]
fn cold_readers_share_io_and_failure_releases_claim() {
    use std::os::unix::fs::FileExt;
    for mode in [Mode::Swip, Mode::Pid] {
        let dir = tempfile::tempdir().unwrap();
        let s = LeanStore::open(dir.path(), 16, mode, true, false).unwrap();
        s.create_container(0, ContainerOptions::primary("data", tx::ContainerDS::BTree))
            .unwrap();
        put(&s, b"row", b"value", false);
        s.flush().unwrap();
        drop(s);
        let file = fs::OpenOptions::new()
            .write(true)
            .open(dir.path().join("0/0"))
            .unwrap();
        let offset = (PAGE_SIZE - crate::page::AVAILABLE_PAGE_SIZE) as u64;
        file.write_all_at(b"BAD!", offset).unwrap();
        let s = LeanStore::open(dir.path(), 16, mode, false, false).unwrap();
        assert!(s.get_raw(&(), 0, b"row", None).is_err());
        file.write_all_at(b"LS01", offset).unwrap();
        let start = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    start.wait();
                    assert_eq!(s.get_raw(&(), 0, b"row", None).unwrap().0, b"value");
                });
            }
        });
        assert_eq!(s.pool().physical_reads(), 2);
    }
}
#[test]
fn point_readers_during_concurrent_tree_edits() {
    for mode in [Mode::Swip, Mode::Pid] {
        let d = tempfile::tempdir().unwrap();
        let s = LeanStore::open(d.path(), 24, mode, true, false).unwrap();
        s.create_container(0, ContainerOptions::primary("data", tx::ContainerDS::BTree))
            .unwrap();
        put(&s, b"anchor", b"stable", false);
        std::thread::scope(|scope| {
            for lane in 0..3u32 {
                let s = &s;
                scope.spawn(move || {
                    for i in 0..400u32 {
                        let k = (i * 3 + lane).to_be_bytes();
                        put(s, &k, &[2; 480], false);
                        assert_eq!(s.get_raw(&(), 0, b"anchor", None).unwrap().0, b"stable");
                    }
                    for i in 0..350u32 {
                        s.put_raw(
                            &(),
                            0,
                            &(i * 3 + lane).to_be_bytes(),
                            Default::default(),
                            true,
                            None,
                        )
                        .unwrap();
                    }
                });
            }
        });
        s.flush().unwrap();
        drop(s);
        let s = LeanStore::open(d.path(), 24, mode, false, false).unwrap();
        let mut cur = s.open_raw(&(), 0, ScanOptions::default()).unwrap();
        let mut count = 0;
        while s.next_raw(&(), &mut cur).unwrap().is_some() {
            count += 1
        }
        assert_eq!(count, 151);
    }
}

#[test]
fn native_ghosts_survive_splits_and_eviction_then_commit_or_abort() {
    let dir = tempfile::tempdir().unwrap();
    let store = LeanStore::open(dir.path(), 16, Mode::Swip, true, false).unwrap();
    let c = store
        .create_container(
            0,
            ContainerOptions::primary("stock", tx::ContainerDS::BTree),
        )
        .unwrap();
    for commit in [false, true] {
        let t = store.begin_txn(0, TxnOptions::default()).unwrap();
        for n in 0..640u32 {
            let k = n.to_be_bytes();
            store
                .insert_value(&t, c, k.to_vec(), vec![(n % 251) as u8; 800])
                .unwrap();
        }
        let reader = store.begin_txn(0, TxnOptions::default()).unwrap();
        assert_eq!(
            store.get_value(&reader, c, 2u32.to_be_bytes()),
            Err(Status::TxnConflict)
        );
        store.abort_txn(&reader).unwrap();
        if commit {
            store.commit_txn(&t, false).unwrap();
        } else {
            store.abort_txn(&t).unwrap();
            let reader = store.begin_txn(0, TxnOptions::default()).unwrap();
            let i = store
                .scan_range(&reader, c, ScanOptions::default())
                .unwrap();
            assert!(store.iter_next(&reader, &i).unwrap().is_none());
            store.commit_txn(&reader, false).unwrap();
        }
        store.verify_finished();
    }
    store.flush().unwrap();
    drop(store);
    let store = LeanStore::open(dir.path(), 16, Mode::Swip, false, false).unwrap();
    let reader = store.begin_txn(0, TxnOptions::default()).unwrap();
    for n in 0..640u32 {
        assert_eq!(
            store.get_value(&reader, c, n.to_be_bytes()).unwrap(),
            vec![(n % 251) as u8; 800]
        );
    }
    store.commit_txn(&reader, false).unwrap();
    store.verify_finished();
}

#[test]
fn scan_survives_edits_and_clock6() {
    let d = tempfile::tempdir().unwrap();

    let db = LeanStore::open(
        d.path(),24,Mode::Swip,true,false
    ).unwrap();

    let c = db.create_container(
        0,
        ContainerOptions::primary("scan",tx::ContainerDS::BTree)
    ).unwrap();

    let k = |i:u32| i.to_be_bytes().to_vec();

    for i in (0..900).step_by(2) {
        put(&db,&k(i),&[1;700],false);
    }

    let t = db.begin_txn(0,TxnOptions::default()).unwrap();

    let scan = db.scan_range(
        &t,c,
        ScanOptions{
            lower_inc:k(10),
            upper_exc:k(800)
        }
    ).unwrap();

    let next = || db.iter_next(&t,&scan).unwrap();

    assert_eq!(next().unwrap().0,k(10));

    db.insert_value(&t,c,k(11),vec![3]).unwrap();
    db.update_value(&t,c,k(12),vec![4]).unwrap();
    db.delete_value(&t,c,k(14)).unwrap();

    assert_eq!(next(),Some((k(11),vec![3])));
    assert_eq!(next(),Some((k(12),vec![4])));

    for i in 900..1250 {
        put(&db,&k(i),&[7;700],false);
    }

    for i in (16..800).step_by(2) {
        assert_eq!(next().unwrap().0,k(i));
    }

    assert!(next().is_none());

    let other=db.scan_range(
        &t,c,ScanOptions::default()
    ).unwrap();

    assert!(db.iter_next(&t,&other).unwrap().is_some());

    db.abort_txn(&t).unwrap();

    assert_eq!(
        db.iter_next(&t,&other),
        Err(Status::TxnNotFound)
    );

    db.verify_finished();
}
