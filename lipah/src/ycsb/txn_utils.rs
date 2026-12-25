use std::{
    cell::{Cell, RefCell},
    ops::{Index, IndexMut},
    sync::{
        atomic::{AtomicBool, Ordering},
        OnceLock,
    },
    time::{Duration, Instant},
};

use clap::{Parser, ValueEnum};
use rand::{
    distr::{Distribution, Uniform},
    rngs::SmallRng,
    RngCore, SeedableRng,
};

use crate::{
    prelude::{urand_int, TxnStorageStatus, TxnStorageTrait},
    random::{
        gen_random_byte_vec, gen_truncated_randomized_exponential_backoff, small_thread_rng,
        FastZipf,
    },
};

// do not warn about unused imports
#[allow(unused_imports)]
use crate::log;
use crate::log_info;

use super::{loader::YCSBTableInfo, read_txn::ReadTxn, update_txn::UpdateTxn};

const DEFAULT_ZIPF_SKEW: f64 = 0.99;
const DEFAULT_KEY_SEED: u64 = 1;
const HOT_REGION_PERCENT_DENOMINATOR: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum YcsbKeyPattern {
    Uniform,
    ZipfContiguous,
    ZipfScattered,
    HotRegionSequential,
    HotRegionRandom,
}

impl YcsbKeyPattern {
    fn uses_hot_region(self) -> bool {
        matches!(self, Self::HotRegionSequential | Self::HotRegionRandom)
    }
}

#[derive(Debug, Parser, Clone)]
pub struct YCSBConfig {
    /// Workload type
    #[clap(short = 'w', long, default_value = "A")]
    pub workload_type: char,

    // Number of threads
    #[clap(short = 't', long, default_value = "1")]
    pub num_threads: usize,

    /// Number of records. Default 10 M
    #[clap(short = 'n', long, default_value = "1000")]
    pub num_keys: usize,

    /// Key size
    #[clap(short = 'k', long, default_value = "8")]
    pub key_size: usize,

    /// Record size
    #[clap(short = 'v', long, default_value = "100")]
    pub value_size: usize,

    /// Zipf skew in [0, 1). Explicit Zipf patterns default to 0.99.
    #[clap(short = 's', long, default_value = "0.0")]
    pub skew_factor: f64,

    /// Key selection pattern. If omitted, use the legacy skew factor.
    #[arg(long, value_enum)]
    pub key_pattern: Option<YcsbKeyPattern>,

    /// Key-selection seed. Explicit patterns default to 1.
    #[arg(long)]
    pub key_seed: Option<u64>,

    /// First key in the interval used by either hot-region access pattern.
    #[arg(long, default_value_t = 0)]
    pub hot_region_start: usize,

    /// Keys in the hot region. Zero selects floor(1% of all keys), at least one.
    #[arg(long, default_value_t = 0)]
    pub hot_region_keys: usize,

    /// Warmup time in seconds
    #[clap(short = 'd', long, default_value = "3")]
    pub warmup_time: u64,

    /// Execution time in seconds
    #[clap(short = 'D', long, default_value = "10")]
    pub exec_time: u64,

    #[arg(skip)]
    key_zeta: OnceLock<(usize, f64, f64)>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum YCSBStatus {
    Success,
    SystemAbort,
    Bug(String),
}

/// Struct to accumulate output data.
#[derive(Debug)]
pub struct YCSBOutput {
    pub out: u64,
}

impl Default for YCSBOutput {
    fn default() -> Self {
        Self::new()
    }
}

impl YCSBOutput {
    /// Creates a new `Output` instance.
    pub fn new() -> Self {
        YCSBOutput { out: 0 }
    }

    /// Writes any type `T` into the output by merging its bytes.
    pub fn write<T: Sized>(&mut self, t: &T) {
        let data = unsafe {
            std::slice::from_raw_parts((t as *const T) as *const u8, std::mem::size_of::<T>())
        };
        self.merge(data);
    }

    /// Merges the provided data into the output.
    fn merge(&mut self, data: &[u8]) {
        let mut size = data.len();
        let mut ptr = data.as_ptr();
        while size >= std::mem::size_of::<u64>() {
            let temp = unsafe { *(ptr as *const u64) };
            self.out = self.out.wrapping_add(temp);
            ptr = unsafe { ptr.add(std::mem::size_of::<u64>()) };
            size -= std::mem::size_of::<u64>();
        }
        if size > 0 {
            let mut temp: u64 = 0;
            unsafe {
                std::ptr::copy_nonoverlapping(ptr, &mut temp as *mut u64 as *mut u8, size);
            }
            self.out = self.out.wrapping_add(temp);
        }
    }

    /// Invalidates the output by resetting it.
    pub fn invalidate(&mut self) {
        self.out = 0;
    }
}

/// Enumeration representing transaction profile IDs.
#[repr(u8)]
#[derive(Debug, Clone, Copy)]
pub enum YCSBTxnProfileID {
    ReadTxn = 0,
    UpdateTxn = 1,
    Max = 2,
}

impl From<u8> for YCSBTxnProfileID {
    fn from(val: u8) -> Self {
        match val {
            0 => YCSBTxnProfileID::ReadTxn,
            1 => YCSBTxnProfileID::UpdateTxn,
            _ => panic!("Invalid TxnProfileID"),
        }
    }
}

impl std::fmt::Display for YCSBTxnProfileID {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            YCSBTxnProfileID::ReadTxn => write!(f, "ReadTxn"),
            YCSBTxnProfileID::UpdateTxn => write!(f, "WriteTxn"),
            YCSBTxnProfileID::Max => write!(f, "Max"),
        }
    }
}

// Mapping from TxProfileID to transaction profile structs.
pub trait YCSBTxnProfile {
    fn new(config: &YCSBConfig) -> Self;
    fn run<T: TxnStorageTrait>(
        &self,
        config: &YCSBConfig,
        txn_storage: &T,
        tbl_info: &YCSBTableInfo,
        stat: &mut YCSBStat,
        out: &mut YCSBOutput,
    ) -> YCSBStatus;
}

/// Statistics per transaction type.
#[derive(Debug)]
pub struct YCSBPerTxnType {
    pub num_commits: usize,
    pub num_sys_aborts: usize,
    pub total_latency: u64,
    pub min_latency: u64,
    pub max_latency: u64,
}

impl Default for YCSBPerTxnType {
    fn default() -> Self {
        Self::new()
    }
}

impl YCSBPerTxnType {
    /// Creates a new `PerTxType` instance.
    pub fn new() -> Self {
        YCSBPerTxnType {
            num_commits: 0,
            num_sys_aborts: 0,
            total_latency: 0,
            min_latency: u64::MAX,
            max_latency: 0,
        }
    }

    /// Adds statistics from another `PerTxType`.
    pub fn add(&mut self, rhs: &YCSBPerTxnType) {
        self.num_commits += rhs.num_commits;
        self.num_sys_aborts += rhs.num_sys_aborts;

        self.total_latency += rhs.total_latency;
        self.min_latency = std::cmp::min(self.min_latency, rhs.min_latency);
        self.max_latency = std::cmp::max(self.max_latency, rhs.max_latency);
    }
}

/// Overall statistics struct.

#[derive(Debug)]
pub struct YCSBStat {
    pub per_type: [YCSBPerTxnType; YCSBTxnProfileID::Max as usize],
}

impl Default for YCSBStat {
    fn default() -> Self {
        Self::new()
    }
}

impl YCSBStat {
    /// Creates a new `Stat` instance.
    pub fn new() -> Self {
        YCSBStat {
            per_type: [YCSBPerTxnType::new(), YCSBPerTxnType::new()],
        }
    }

    /// Gets a mutable reference to `PerTxType` based on `TxProfileID`.
    pub fn get_mut(&mut self, tx_type: YCSBTxnProfileID) -> &mut YCSBPerTxnType {
        &mut self.per_type[tx_type as usize]
    }

    /// Gets an immutable reference to `PerTxType` based on `TxProfileID`.
    pub fn get(&self, tx_type: YCSBTxnProfileID) -> &YCSBPerTxnType {
        &self.per_type[tx_type as usize]
    }

    /// Adds statistics from another `Stat`.
    pub fn add(&mut self, rhs: &YCSBStat) {
        for i in 0..(YCSBTxnProfileID::Max as usize) {
            self.per_type[i].add(&rhs.per_type[i]);
        }
    }

    /// Aggregates performance statistics across all transaction types.
    pub fn aggregate_perf(&self) -> YCSBPerTxnType {
        let mut out = YCSBPerTxnType::new();
        for i in 0..(YCSBTxnProfileID::Max as usize) {
            out.add(&self.per_type[i]);
        }
        out
    }
}

impl std::fmt::Display for YCSBStat {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let mut out = String::new();
        for i in 0..(YCSBTxnProfileID::Max as usize) {
            out.push_str(&format!("TxnType: {:?}\n", YCSBTxnProfileID::from(i as u8)));
            out.push_str(&format!(
                "  num_commits: {}\n",
                self.per_type[i].num_commits
            ));
            out.push_str(&format!(
                "  num_sys_aborts: {}\n",
                self.per_type[i].num_sys_aborts
            ));
            out.push_str(&format!(
                "  total_latency: {}\n",
                self.per_type[i].total_latency
            ));
            out.push_str(&format!(
                "  min_latency: {}\n",
                self.per_type[i].min_latency
            ));
            out.push_str(&format!(
                "  max_latency: {}\n",
                self.per_type[i].max_latency
            ));
            out.push_str("]\n");
        }
        write!(f, "{}", out)
    }
}

impl Index<YCSBTxnProfileID> for YCSBStat {
    type Output = YCSBPerTxnType;

    fn index(&self, index: YCSBTxnProfileID) -> &Self::Output {
        &self.per_type[index as usize]
    }
}

impl IndexMut<YCSBTxnProfileID> for YCSBStat {
    fn index_mut(&mut self, index: YCSBTxnProfileID) -> &mut Self::Output {
        &mut self.per_type[index as usize]
    }
}

// ---------- Functions for generating keys and values ----------

pub fn get_key_bytes(key: usize, key_size: usize) -> Vec<u8> {
    if key_size < std::mem::size_of::<usize>() {
        panic!("Key size is less than the size of usize");
    }
    let mut key_vec = vec![0u8; key_size];
    let bytes = key.to_be_bytes().to_vec();
    key_vec[key_size - bytes.len()..].copy_from_slice(&bytes);
    key_vec
}

pub fn from_key_bytes(key: &[u8]) -> usize {
    // The last 8 bytes of the key is the key

    usize::from_be_bytes(
        key[key.len() - std::mem::size_of::<usize>()..]
            .try_into()
            .unwrap(),
    )
}

pub fn get_key(num_keys: usize, skew_factor: f64) -> usize {
    crate::zipfan::FastZipf::new(small_thread_rng(), skew_factor, num_keys)
        .sample()
        .min(num_keys - 1)
}

#[derive(Clone, Copy, PartialEq)]
struct KeySelection {
    num_keys: usize,
    first_key: usize,
    pattern: YcsbKeyPattern,
    theta: f64,
    seed: Option<u64>,
}

impl YCSBConfig {
    /// Return the effective (start key, key count) for a hot-region pattern.
    pub fn hot_region(&self) -> Option<(usize, usize)> {
        if !self.key_pattern.is_some_and(YcsbKeyPattern::uses_hot_region) {
            return None;
        }
        let start = self.hot_region_start;
        let remaining = self
            .num_keys
            .checked_sub(start)
            .filter(|&remaining| remaining > 0)
            .expect("YCSB hot-region start must be smaller than --num-keys");
        let len = if self.hot_region_keys == 0 {
            (self.num_keys / HOT_REGION_PERCENT_DENOMINATOR).max(1)
        } else {
            self.hot_region_keys
        };
        assert!(len <= remaining, "YCSB hot region extends past --num-keys");
        Some((start, len))
    }

    fn key_selection(&self) -> KeySelection {
        let (pattern, theta) = match self.key_pattern {
            Some(pattern @ (
                YcsbKeyPattern::Uniform
                | YcsbKeyPattern::HotRegionSequential
                | YcsbKeyPattern::HotRegionRandom
            )) => (pattern, 0.0),
            Some(pattern) if self.skew_factor == 0.0 => (pattern, DEFAULT_ZIPF_SKEW),
            Some(pattern) => (pattern, self.skew_factor),
            None if self.skew_factor == 0.0 => (YcsbKeyPattern::Uniform, 0.0),
            None => (YcsbKeyPattern::ZipfContiguous, self.skew_factor),
        };
        let (first_key, num_keys) = self.hot_region().unwrap_or((0, self.num_keys));
        KeySelection {
            num_keys,
            first_key,
            pattern,
            theta,
            seed: self.key_seed.or_else(|| self.key_pattern.map(|_| DEFAULT_KEY_SEED)),
        }
    }

    /// Validate key selection and precompute any Zipf normalization before timed startup.
    pub fn prepare_key_sampling(&self) {
        let selection = self.key_selection();
        assert!(selection.num_keys > 0, "YCSB requires at least one key");
        assert!((0.0..1.0).contains(&selection.theta), "YCSB Zipf skew must be in [0, 1)");
        if matches!(selection.pattern, YcsbKeyPattern::ZipfContiguous | YcsbKeyPattern::ZipfScattered) {
            self.zeta(selection);
        }
    }

    fn zeta(&self, selection: KeySelection) -> f64 {
        let compute = || FastZipf::zeta(selection.num_keys, selection.theta);
        let &(n, theta, zeta) = self.key_zeta.get_or_init(|| {
            (selection.num_keys, selection.theta, compute())
        });
        if n == selection.num_keys && theta == selection.theta {
            zeta
        } else {
            // A library caller can change the public workload parameters.
            compute()
        }
    }

    pub(super) fn sample_key(&self) -> usize {
        PINNED_REQUEST_KEY.get().unwrap_or_else(|| self.next_key())
    }

    fn next_key(&self) -> usize {
        let selection = self.key_selection();
        KEY_SAMPLER.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.as_ref().is_none_or(|sampler| sampler.selection != selection) {
                *slot = Some(KeySampler::new(self, selection, 0));
            }
            slot.as_mut().unwrap().sample()
        })
    }
}

// The worker owns its rank stream. Promotion, conflict backoff, and value
// generation use other RNGs and therefore do not perturb it.
thread_local! {
    static KEY_SAMPLER: RefCell<Option<KeySampler>> = const { RefCell::new(None) };
    static PINNED_REQUEST_KEY: Cell<Option<usize>> = const { Cell::new(None) };
}

struct PinnedRequestKey(Option<usize>);

impl Drop for PinnedRequestKey {
    fn drop(&mut self) {
        PINNED_REQUEST_KEY.set(self.0);
    }
}

enum RankSampler {
    Uniform(Uniform<usize>, SmallRng),
    Zipf(FastZipf),
    Sequential { next: usize },
}

struct KeySampler {
    selection: KeySelection,
    ranks: RankSampler,
    permutation: Option<KeyPermutation>,
}

impl KeySampler {
    fn new(config: &YCSBConfig, selection: KeySelection, thread_id: usize) -> Self {
        let rng = || match selection.seed {
            Some(seed) => SmallRng::seed_from_u64(seed.wrapping_add(thread_id as u64)),
            None => SmallRng::from_os_rng(),
        };
        let ranks = match selection.pattern {
            YcsbKeyPattern::Uniform | YcsbKeyPattern::HotRegionRandom => {
                RankSampler::Uniform(Uniform::new(0, selection.num_keys).unwrap(), rng())
            }
            YcsbKeyPattern::HotRegionSequential => {
                let workers = config.num_threads.max(1);
                let phase = (thread_id % workers) as u128 * selection.num_keys as u128;
                RankSampler::Sequential { next: (phase / workers as u128) as usize }
            }
            YcsbKeyPattern::ZipfContiguous | YcsbKeyPattern::ZipfScattered => {
                RankSampler::Zipf(FastZipf::with_zeta(
                    rng(),
                    selection.theta,
                    selection.num_keys,
                    config.zeta(selection),
                ))
            }
        };
        let permutation = (selection.pattern == YcsbKeyPattern::ZipfScattered).then(|| {
            KeyPermutation::new(selection.num_keys, selection.seed.unwrap_or(DEFAULT_KEY_SEED))
        });
        Self { selection, ranks, permutation }
    }

    fn sample(&mut self) -> usize {
        let rank = match &mut self.ranks {
            RankSampler::Uniform(distribution, rng) => distribution.sample(rng),
            RankSampler::Zipf(zipf) => zipf.sample().min(self.selection.num_keys - 1),
            RankSampler::Sequential { next } => {
                let rank = *next;
                *next += 1;
                if *next == self.selection.num_keys {
                    *next = 0;
                }
                rank
            }
        };
        let rank = self.permutation.as_ref().map_or(rank, |permutation| {
            permutation.apply(rank, self.selection.num_keys)
        });
        self.selection.first_key + rank
    }
}

struct KeyPermutation {
    mask: u64,
    shift: u32,
    offset: u64,
}

impl KeyPermutation {
    fn new(num_keys: usize, seed: u64) -> Self {
        let width = usize::BITS - (num_keys - 1).leading_zeros();
        Self {
            mask: u64::MAX.checked_shr(64 - width).unwrap_or(0),
            shift: (width / 2).max(1),
            offset: SmallRng::seed_from_u64(seed).next_u64(),
        }
    }

    fn apply(&self, mut rank: usize, num_keys: usize) -> usize {
        loop {
            // Addition, xor-shift, and odd multiplication are reversible at
            // this bit width. Cycle walking restricts that permutation to the
            // actual key range without collisions or changing rank weights.
            let mut value = (rank as u64).wrapping_add(self.offset) & self.mask;
            value ^= value >> self.shift;
            value = value.wrapping_mul(0xbf58476d1ce4e5b9) & self.mask;
            value ^= value >> self.shift;
            value = value.wrapping_mul(0x94d049bb133111eb) & self.mask;
            rank = (value ^ (value >> self.shift)) as usize;
            if rank < num_keys {
                return rank;
            }
        }
    }
}

pub fn get_new_value(value_size: usize) -> Vec<u8> {
    gen_random_byte_vec(value_size, value_size)
}

/// Helper struct for transaction management.
/// This struct keeps track of transaction statistics and
/// commits and aborts transactions based on the result
/// returned by the transactional storage.
pub(super) struct TxHelper<'a, T: TxnStorageTrait> {
    txn_storage: &'a T,
    per_type: &'a mut YCSBPerTxnType,
}

impl<'a, T: TxnStorageTrait> TxHelper<'a, T> {
    /// Creates a new `TxHelper` instance.
    pub fn new(txn_storage: &'a T, per_type: &'a mut YCSBPerTxnType) -> Self {
        TxHelper {
            txn_storage,
            per_type,
        }
    }

    /// Handles a failed transaction and updates statistics.
    pub fn kill<K>(
        &mut self,
        handler: &T::TxnHandle,
        res: &Result<K, TxnStorageStatus>,
    ) -> YCSBStatus {
        match res {
            Err(_e) => {
                self.per_type.num_sys_aborts += 1;
                self.txn_storage.abort_txn(handler).unwrap();
                YCSBStatus::SystemAbort
            }
            Ok(_) => {
                panic!("Not a failed transaction");
            }
        }
    }

    /// Attempts to commit the transaction and updates statistics.
    /// If the transaction fails to commit, it is aborted and statistics are updated.
    pub fn commit(&mut self, handler: &T::TxnHandle, time: u64) -> YCSBStatus {
        match self.txn_storage.commit_txn(handler, false) {
            Ok(_) => {
                self.per_type.total_latency += time;
                self.per_type.min_latency = std::cmp::min(self.per_type.min_latency, time);
                self.per_type.max_latency = std::cmp::max(self.per_type.max_latency, time);
                self.per_type.num_commits += 1;
                YCSBStatus::Success
            }
            Err(TxnStorageStatus::Aborted) => {
                self.txn_storage.abort_txn(handler).unwrap();
                self.per_type.num_sys_aborts += 1;
                YCSBStatus::SystemAbort
            }
            Err(e) => {
                panic!("Unexpected error: {:?}", e);
            }
        }
    }
}

pub fn run_with_retry<T, P>(
    _thread_id: usize,
    config: &YCSBConfig,
    txn_storage: &T,
    tbl_info: &YCSBTableInfo,
    stat: &mut YCSBStat,
    out: &mut YCSBOutput,
) -> bool
where
    T: TxnStorageTrait,
    P: YCSBTxnProfile,
{
    // A hot-region request consumes exactly one key, even if it must retry.
    let _request_key = config
        .key_pattern
        .is_some_and(YcsbKeyPattern::uses_hot_region)
        .then(|| PinnedRequestKey(PINNED_REQUEST_KEY.replace(Some(config.next_key()))));
    let request = P::new(config);
    let mut attempts = 0;
    loop {
        let status = request.run(config, txn_storage, tbl_info, stat, out);
        #[cfg(feature = "pt_page_access")]
        {
            use crate::page_access_profile::monitor::{self, Outcome};
            if monitor::configured() {
                monitor::record(match &status {
                    YCSBStatus::Success => Outcome::Commit,
                    YCSBStatus::SystemAbort => Outcome::SystemAbort,
                    YCSBStatus::Bug(_) => Outcome::Bug,
                });
            }
        }
        match status {
            YCSBStatus::Success => {
                log_info!("Success");
                return true;
            }
            YCSBStatus::SystemAbort => {
                log_info!("SystemAbort");
                #[cfg(feature="light")] let _backoff=crate::page_access_profile::slow(8);
        std::thread::sleep(Duration::from_nanos(
                    gen_truncated_randomized_exponential_backoff(attempts),
                ));
                attempts += 1;
                // Retry the transaction
            }
            YCSBStatus::Bug(_reason) => {
                log_info!("Other: {}", _reason);
                return false;
            }
        }
    }
}

// Returns the proportion of each workload type
// (read, update, scan, insert, read-modify-write)
fn workload_proportion(workload_type: char) -> (usize, usize, usize, usize, usize) {
    match workload_type {
        'A' => (50, 50, 0, 0, 0), // Update heavy
        'B' => (95, 5, 0, 0, 0),  // Read mostly
        'C' => (100, 0, 0, 0, 0), // Read only
        'D' => {
            panic!("Workload type D not supported yet");
            // (5, 0, 0, 95, 0),  // Read latest workload
        }
        'E' => {
            panic!("Workload type E not supported yet");
            // (0, 0, 95, 5, 0) // Scan workload
        }
        'F' => {
            panic!("Workload type F not supported yet");
            // (50, 0, 0, 0, 50) // Read-modify-write workload
        }
        'X' => {
            // My workload. Scan only.
            (0, 0, 100, 0, 0)
        }
        _ => panic!("Invalid workload type. Choose from A, B, C, D, E, F"),
    }
}

pub fn run_ycsb_for_thread<T>(
    thread_id: usize,
    config: &YCSBConfig,
    txn_storage: &T,
    tbl_info: &YCSBTableInfo,
    flag: &AtomicBool, // while flag is true, keep running transactions
) -> (YCSBStat, YCSBOutput)
where
    T: TxnStorageTrait,
{
    run_ycsb_worker(thread_id, config, txn_storage, tbl_info, flag, None::<fn(Duration)>)
}

/// Record latency for each successful logical request, including retries,
/// backoff, and commit.
pub fn run_ycsb_for_thread_with_latency<T>(
    thread_id: usize,
    config: &YCSBConfig,
    txn_storage: &T,
    tbl_info: &YCSBTableInfo,
    flag: &AtomicBool,
    on_success: impl FnMut(Duration),
) -> (YCSBStat, YCSBOutput)
where
    T: TxnStorageTrait,
{
    run_ycsb_worker(thread_id, config, txn_storage, tbl_info, flag, Some(on_success))
}

fn run_ycsb_worker<T: TxnStorageTrait>(
    thread_id: usize,
    config: &YCSBConfig,
    txn_storage: &T,
    tbl_info: &YCSBTableInfo,
    flag: &AtomicBool,
    mut on_success: Option<impl FnMut(Duration)>,
) -> (YCSBStat, YCSBOutput) {
    let selection = config.key_selection();
    if flag.load(Ordering::Acquire) {
        KEY_SAMPLER.with(|slot| {
            *slot.borrow_mut() = Some(KeySampler::new(config, selection, thread_id));
        });
    }
    let mut stat = YCSBStat::new();
    let mut out = YCSBOutput::new();
    let (read, update, _scan, _insert, _rmw) = workload_proportion(config.workload_type);

    #[cfg(feature="light")] let _pmu=crate::page_access_profile::pmu();
        while flag.load(Ordering::Acquire) {
        let start = on_success.as_ref().map(|_| Instant::now());
        let x = urand_int(1, 100);
        let success = if x <= read {
            run_with_retry::<T, ReadTxn>(
                thread_id,
                config,
                txn_storage,
                tbl_info,
                &mut stat,
                &mut out,
            )
        } else if x <= read + update {
            run_with_retry::<T, UpdateTxn>(
                thread_id,
                config,
                txn_storage,
                tbl_info,
                &mut stat,
                &mut out,
            )
        } else {
            unimplemented!("Not implemented right now")
        };
        if success {
            if let (Some(start), Some(on_success)) = (start, &mut on_success) {
                on_success(start.elapsed());
            }
        }
    }
    (stat, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scattered_mapping_is_a_bijection() {
        for n in [1, 2, 17, 256, 513, 1000] {
            let permutation = KeyPermutation::new(n, 7);
            let mut keys: Vec<_> = (0..n).map(|rank| permutation.apply(rank, n)).collect();
            keys.sort_unstable();
            assert!(keys.into_iter().eq(0..n));
        }
    }

    #[test]
    fn zipf_patterns_use_the_same_seeded_rank_stream() {
        let contiguous = YCSBConfig::parse_from([
            "ycsb", "-n", "1025", "-s", "0.9", "--key-pattern", "zipf-contiguous",
            "--key-seed", "7",
        ]);
        let scattered = YCSBConfig::parse_from([
            "ycsb", "-n", "1025", "-s", "0.9", "--key-pattern", "zipf-scattered",
            "--key-seed", "7",
        ]);
        let n = contiguous.num_keys;
        let permutation = KeyPermutation::new(n, 7);
        let mut left = KeySampler::new(&contiguous, contiguous.key_selection(), 2);
        let mut right = KeySampler::new(&scattered, scattered.key_selection(), 2);
        for _ in 0..10_000 {
            let rank = left.sample();
            assert!(rank < n);
            assert_eq!(permutation.apply(rank, n), right.sample());
        }
    }

    fn hot_config(pattern: &str) -> YCSBConfig {
        YCSBConfig::parse_from([
            "ycsb", "-n", "100000", "-t", "3", "--key-pattern", pattern,
            "--hot-region-start", "90000", "--hot-region-keys", "10",
        ])
    }

    #[test]
    fn hot_sequential_workers_start_in_separate_phases_and_wrap() {
        let config = hot_config("hot-region-sequential");
        for (worker_id, initial_offset) in [0, 3, 6].into_iter().enumerate() {
            let mut sampler = KeySampler::new(&config, config.key_selection(), worker_id);
            let expected = (0..23).map(|step| 90_000 + (initial_offset + step) % 10);
            assert!((0..23).map(|_| sampler.sample()).eq(expected));
        }
    }

    #[test]
    fn hot_random_is_seeded_and_stays_in_the_same_interval() {
        let config = hot_config("hot-region-random");
        let mut sampler = KeySampler::new(&config, config.key_selection(), 1);
        let mut replay = KeySampler::new(&config, config.key_selection(), 1);
        for _ in 0..100 {
            let key = sampler.sample();
            assert!((90_000..90_010).contains(&key));
            assert_eq!(key, replay.sample());
        }
    }

    #[test]
    fn automatic_hot_length_uses_one_percent_of_the_full_dataset() {
        let mut config = hot_config("hot-region-sequential");
        config.hot_region_keys = 0;
        assert_eq!(config.hot_region(), Some((90_000, 1_000)));
        config.hot_region_start = 0;
        config.num_keys = 262_144;
        assert_eq!(config.hot_region(), Some((0, 2_621)));
        config.num_keys = 1;
        assert_eq!(config.hot_region(), Some((0, 1)));
    }

    #[test]
    #[should_panic(expected = "YCSB hot region extends past --num-keys")]
    fn hot_length_validation_does_not_add_untrusted_bounds() {
        let mut config = hot_config("hot-region-random");
        config.hot_region_keys = usize::MAX;
        config.prepare_key_sampling();
    }

    #[test]
    fn hot_request_retries_do_not_advance_the_stream() {
        struct RetryProbe(Cell<Option<usize>>);
        impl YCSBTxnProfile for RetryProbe {
            fn new(_config: &YCSBConfig) -> Self {
                Self(Cell::new(None))
            }

            fn run<T: TxnStorageTrait>(
                &self,
                config: &YCSBConfig,
                _txn_storage: &T,
                _tbl_info: &YCSBTableInfo,
                _stat: &mut YCSBStat,
                _out: &mut YCSBOutput,
            ) -> YCSBStatus {
                let key = config.sample_key();
                if let Some(first_key) = self.0.replace(Some(key)) {
                    assert_eq!(first_key, key);
                    YCSBStatus::Success
                } else {
                    YCSBStatus::SystemAbort
                }
            }
        }

        let config = hot_config("hot-region-sequential");
        assert!(run_with_retry::<_, RetryProbe>(
            0,
            &config,
            &crate::txn_storage::InMemStorage::new(),
            &YCSBTableInfo { primary: 0 },
            &mut YCSBStat::new(),
            &mut YCSBOutput::new(),
        ));
        assert_eq!(config.sample_key(), 90_001);
    }
}
