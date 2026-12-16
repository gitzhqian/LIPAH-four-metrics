use crate::{
    bp::ContainerId,
    prelude::{ContainerDS, ContainerOptions, DBOptions, TxnStorageTrait, DB_ID},
};

use super::txn_utils::{get_key_bytes, get_new_value, YCSBConfig};

pub struct YCSBTableInfo {
    pub primary: ContainerId,
}

fn primary_options() -> ContainerOptions {
    ContainerOptions::primary("primary", ContainerDS::BTree)
}

pub fn ycsb_load_all_tables(
    txn_storage: &impl TxnStorageTrait,
    config: &YCSBConfig,
) -> YCSBTableInfo {
    let db_id = txn_storage.open_db(DBOptions::new("ycsb")).expect("open YCSB database");
    assert_eq!(db_id, DB_ID);
    let primary = txn_storage
        .create_container(db_id, primary_options())
        .expect("create YCSB primary B-tree");
    println!("======== Containers ========");
    println!("Primary container: {primary}");

    for key in 0..config.num_keys {
        txn_storage
            .raw_insert_value(
                db_id,
                primary,
                get_key_bytes(key, config.key_size),
                get_new_value(config.value_size),
            )
            .expect("insert into YCSB primary B-tree");
    }

    YCSBTableInfo { primary }
}

pub fn ycsb_open_tables(txn_storage: &impl TxnStorageTrait) -> YCSBTableInfo {
    let containers = txn_storage.list_containers(DB_ID).expect("read YCSB catalog");
    if let [(primary, options)] = containers.as_slice() {
        if *options == primary_options() {
            return YCSBTableInfo { primary: *primary };
        }
    }
    panic!(
        "YCSB primary-only schema requires exactly one primary B-tree named `primary`. \
         Found {containers:?}. Recreate this dataset with --phase load in an empty directory."
    );
}

pub fn ycsb_show_table_stats(txn_storage: &impl TxnStorageTrait, table_info: &YCSBTableInfo) {
    let primary = table_info.primary;
    let stats = txn_storage.get_container_stats(DB_ID, primary).expect("read YCSB primary stats");
    println!("========= Primary (c_id: {primary}) =========");
    println!("{stats}");
}
