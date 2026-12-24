use super::*;

/// Smoke test for the native transaction API, run on a disposable image.
pub fn native_selftest<S: TxnStorageTrait>(db: &S) {
    let p = db
        .create_container(0, ContainerOptions::primary("primary", ContainerDS::BTree))
        .unwrap();
    let sec = db
        .create_container(
            0,
            ContainerOptions::secondary("secondary", ContainerDS::BTree, p),
        )
        .unwrap();
    let begin = || db.begin_txn(0, TxnOptions::default()).unwrap();
    let seed = begin();
    db.insert_value(&seed, p, vec![10], vec![1]).unwrap();
    db.insert_value(&seed, p, vec![30], vec![3]).unwrap();
    db.insert_value(&seed, sec, vec![90], vec![10]).unwrap();
    db.commit_txn(&seed, false).unwrap();

    let t = begin();
    db.update_value(&t, p, [10], vec![4]).unwrap();
    db.insert_value(&t, p, vec![20], vec![2]).unwrap();
    db.insert_value(&t, sec, vec![92], vec![20]).unwrap();
    let lookup = |t: &S::TxnHandle, c, lo, hi| {
        let i = db
            .scan_range(
                t,
                c,
                ScanOptions {
                    lower_inc: vec![lo],
                    upper_exc: vec![hi],
                },
            )
            .unwrap();
        let mut rows = Vec::new();
        db.iter_for_each(t, &i, &mut |k, v| {
            rows.push((k.to_vec(), v.to_vec()));
            true
        })
        .unwrap();
        db.drop_iterator_handle(i).unwrap();
        rows
    };
    assert_eq!(
        lookup(&t, sec, 90, 93),
        vec![(vec![90], vec![4]), (vec![92], vec![2])]
    );
    let other = begin();
    assert_eq!(
        db.get_value(&other, p, [20]),
        Err(TxnStorageStatus::TxnConflict)
    );
    db.abort_txn(&other).unwrap();
    db.abort_txn(&t).unwrap();
    let t = begin();
    assert_eq!(lookup(&t, sec, 90, 93), vec![(vec![90], vec![1])]);
    assert_eq!(
        db.get_value(&t, p, [20]),
        Err(TxnStorageStatus::KeyNotFound)
    );
    assert!(lookup(&t, p, 11, 29).is_empty());
    let w = begin();
    assert_eq!(
        db.insert_value(&w, p, vec![22], vec![7]),
        Err(TxnStorageStatus::TxnConflict)
    );
    db.abort_txn(&w).unwrap();
    db.commit_txn(&t, false).unwrap();
    let w = begin();
    db.insert_value(&w, p, vec![22], vec![7]).unwrap();
    db.commit_txn(&w, false).unwrap();
    // Stopping after the first row must not reserve the maximum gap.
    let r = begin();
    let i = db.scan_range(&r, p, ScanOptions::default()).unwrap();
    assert_eq!(db.iter_for_each(&r, &i, &mut |_, _| false).unwrap(), 1);
    assert_eq!(db.iter_next(&r, &i).unwrap().unwrap().0, vec![22]);
    db.drop_iterator_handle(i).unwrap();
    let w = begin();
    db.insert_value(&w, p, vec![40], vec![4]).unwrap();
    db.commit_txn(&w, false).unwrap();
    db.commit_txn(&r, false).unwrap();
    println!("native_selftest PASS");
}
