use std::time::SystemTime;

#[allow(unused_imports)]
use crate::log;
use crate::prelude::get_key_bytes;

use crate::{
    prelude::{TxnOptions, TxnStorageStatus, TxnStorageTrait, DB_ID},
    write_fields,
};

use super::{
    loader::YCSBTableInfo,
    txn_utils::{TxHelper, YCSBConfig, YCSBOutput, YCSBStat, YCSBStatus, YCSBTxnProfile, YCSBTxnProfileID},
};

pub struct ReadTxn {}

impl ReadTxn {
    pub const NAME: &'static str = "Read";
    pub const ID: YCSBTxnProfileID = YCSBTxnProfileID::ReadTxn;
}

impl YCSBTxnProfile for ReadTxn {
    fn new(_config: &YCSBConfig) -> Self {
        Self {}
    }

    fn run<T: TxnStorageTrait>(
        &self,
        config: &YCSBConfig,
        txn_storage: &T,
        tbl_info: &YCSBTableInfo,
        stat: &mut YCSBStat,
        out: &mut YCSBOutput,
    ) -> YCSBStatus {
        let start = SystemTime::now();

        let mut helper = TxHelper::new(txn_storage, &mut stat[ReadTxn::ID]);
        let txn = txn_storage.begin_txn(DB_ID, TxnOptions::default()).unwrap();

        let key = config.sample_key();
        let key_bytes = get_key_bytes(key, config.key_size);
        match txn_storage.get_value(&txn, tbl_info.primary, &key_bytes) {
            Ok(value) => {
                let len = key_bytes.len() + value.len();
                write_fields!(out, &len);
            }
            Err(TxnStorageStatus::KeyNotFound) => {
                txn_storage.abort_txn(&txn).expect("abort YCSB read with missing key");
                panic!("YCSB primary B-tree is missing loaded key {key}");
            }
            Err(e) => {
                return helper.kill::<()>(&txn, &Err(e));
            }
        }

        let elapsed = start.elapsed().unwrap().as_micros() as u64;
        helper.commit(&txn, elapsed)
    }
}
