#!/usr/bin/env bash
set -euo pipefail
mode=${1:-all}
case "$mode" in lean-*) exec bash "$(dirname -- "$0")/run-lean-tpcc.sh" "${mode#lean-}";; esac
if [[ $mode != --prepare-lean-source ]]; then
case "$mode" in all|g1|g2|g2-4k|g2-16k|g2-4k-zero) ;; *) echo '用法 bash run-tpcc-unified.sh [all|g1|g2|g2-4k|g2-16k|g2-4k-zero]' >&2; exit 2;; esac
repo=$(realpath -- "${COST73_REPO:-$PWD}")
g1_seconds=${TPCC_G1_DURATION_S:-60}
g2_seconds=${TPCC_G2_DURATION_S:-200}
warmup=${TPCC_G1_WARMUP_S:-30}
step=${TPCC_MONITOR_INTERVAL_S:-20}
load_mib=${TPCC_LOAD_BUFFER_MIB:-32768}
vmcache_slot_bits=${TPCC_G2_VMCACHE_SLOT_BITS:-29}
[[ $vmcache_slot_bits =~ ^(28|29|30)$ ]] || { echo 'vmcache 槽位位数应为 28、29 或 30' >&2; exit 2; }
selection=all
if [[ $mode == g2-4k-zero ]]; then selection=zero-on; fi
g1_repeats=${TPCC_G1_REPEATS:-3}
g2_repeats=${TPCC_G2_REPEATS:-1}
for value in "$g1_seconds" "$g2_seconds" "$warmup" "$step" "$load_mib" "$g1_repeats" "$g2_repeats"; do
  [[ $value =~ ^[1-9][0-9]*$ ]] || exit 2
done
if [[ $mode != g1 ]] && (( g2_seconds % step != 0 || g2_seconds / step > 10000 )); then
  echo '测量时长须为采样间隔的整数倍，且窗口数不得超过 10000' >&2
  exit 2
fi
for cmd in rsync cmake cargo python3 nproc findmnt; do
  command -v "$cmd" >/dev/null || { echo "缺少 $cmd" >&2; exit 1; }
done
(( $(nproc) >= 41 )) || { echo '40 个事务线程与独立主线程需要至少 41 个可用逻辑 CPU' >&2; exit 2; }
cargo +nightly-2026-06-02 --version
ssd=${SSD:-/data/tmp/tpcc-scratch}
results=${RESULTS:-/data/results}
mkdir -p -- "$ssd" "$results"
ssd=$(realpath -- "$ssd")
out=$(mktemp -d -- "$(realpath -- "$results")/tpcc-two-groups-XXXXXXXX")
echo "结果目录 $out"
exec > >(tee -a "$out/runner.log") 2>&1
unset LIPAH_BACKEND LIPAH_UNIFIED_SELFTEST COST71_ZERO_TIMERS TPCC_NATIVE_SNAPSHOT TPCC_ZERO_SNAPSHOT TPCC_INTERLEAVE TPCC_MONITOR_INTERVAL_S
export TPCC_BUFFER_MIB=32768 TPCC_LOAD_BUFFER_MIB=$load_mib
unset TPCC_IO_STAT_FILE
export LIPAH_VM_TOUCH=1 LIPAH_VM_PMU=off
if [[ -n ${ZERO_BOOST_LIB_DIR:-} ]]; then export LD_LIBRARY_PATH="$ZERO_BOOST_LIB_DIR:${LD_LIBRARY_PATH:-}"; fi
printf 'g1_duration_s=%s\ng2_duration_s=%s\ng1_warmup_s=%s\ninterval_s=%s\nload_mib=%s\ng1_repeats=%s\ng2_repeats=%s\n' "$g1_seconds" "$g2_seconds" "$warmup" "$step" "$load_mib" "$g1_repeats" "$g2_repeats" >"$out/config.txt"

fi

prepare() {
  local kib=$1 bytes=$(( $1 * 1024 ))
  local group=$2 bits=27
  if [[ $mode == --prepare-lean-source ]]; then
    tree=$3
  else
  [[ $group == g1 ]] || bits=$vmcache_slot_bits
  tree="$out/source-$group-${kib}k"
  mkdir -p -- "$tree"
  rsync -a --exclude='.git' --exclude='target' --exclude='zero-build' --exclude='__pycache__' \
    --exclude='*.dataset' --exclude='*.log' "$repo/lipah" "$repo/zero" "$repo/build-cost7.sh" "$repo/collect-four.py" "$tree/"
  fi
  python3 - "$tree" "$kib" "$bytes" "$bits" <<'PY'
import re, sys
from pathlib import Path
root=Path(sys.argv[1])
kib, size, bits=sys.argv[2:]
def patch(name,replacements):
    p=root/name
    text=p.read_text()
    for old,new in replacements:
        if old not in text:
            raise SystemExit(f'Cost73 版本不匹配 {name} 缺少 {old[:65]!r}')
        text=text.replace(old,new)
    p.write_text(text)
if bits != '27':
    patch('lipah/src/bp/vmcache.rs',[
        ('const VMCACHE_LARGE_SLOT_BITS: usize = 27;',f'const VMCACHE_LARGE_SLOT_BITS: usize = {bits};')])
if kib == '16':
    manifest = root / 'lipah/Cargo.toml'
    # Only change requirements on the two binaries this build invokes.
    blocks = re.split(r'(?m)(?=^\[\[bin\]\]\s*$)', manifest.read_text())
    for i, block in enumerate(blocks[1:], start=1):
        # The last binary can be followed by unrelated TOML tables.
        match = re.match(r'(?ms)^\[\[bin\]\][^\n]*\n.*?(?=^\[|\Z)', block)
        entry = match.group(0)
        if not re.search(r'(?m)^\s*name\s*=\s*["\'](?:tpcc_page_profile|ycsb)["\']', entry):
            continue
        entry = re.sub(
            r'(?ms)(^\s*required-features\s*=\s*\[)([^\]]*)(\])',
            lambda m: m[1] + re.sub(r'(["\'])4k_page\1', r'\g<1>16k_page\g<1>', m[2]) + m[3],
            entry,
        )
        blocks[i] = entry + block[match.end():]
    manifest.write_text(''.join(blocks))
build='build-cost7.sh'
runner='lipah/scripts/run-tpcc-page-profile.sh'
for name in [build,runner]:
    patch(name,[('4k_page',f'{kib}k_page'),('4096',size)])
r=root/runner
txt,n=re.subn(r'(?m)^  3\|10\|[^\n]*\) warehouses=\("\$3"\) ;;$',
              '  3|10|20|30|38|40|100|200|500) warehouses=("$3") ;;',r.read_text())
if n!=1: raise SystemExit('找不到仓库参数分支')
txt=txt.replace('  if [[ $backend == vmcache && $phase == run ]]; then',
'''  if [[ $phase == run && ${TPCC_FIXED_WAREHOUSE:-0} == 1 ]]; then
    args+=(--fixed-warehouse-per-thread --warmup-secs "$TPCC_WARMUP_S")
  fi
  if [[ $backend == vmcache && $phase == run ]]; then''')
r.write_text(txt.replace('local buffer_mib=1024','local buffer_mib=${TPCC_LOAD_BUFFER_MIB:-1024}').replace('tpcc-page-profile-4k.',f'tpcc-page-profile-{kib}k.'))
patch('lipah/src/page_access_profile.rs',[
    ('    struct Run {','    struct Run {\n        measure_cost: bool,'),
    ('    static ACTIVE: AtomicBool','    static MEASURE_COST: AtomicBool = AtomicBool::new(true);\n    static ACTIVE: AtomicBool'),
    ('        RUN.set(Run {','''        let measure_cost = std::env::var("TPCC_MANAGEMENT_TIMING").as_deref() != Ok("0");
        MEASURE_COST.store(measure_cost, Relaxed);
        RUN.set(Run {
            measure_cost,'''),
    ('        if r.backend.starts_with("zero-") {','        if r.measure_cost && r.backend.starts_with("zero-") {'),
    ('    pub fn time_phase(p: Phase) -> PhaseScope {\n        if !ACTIVE.load(Relaxed) {',
     '    pub fn time_phase(p: Phase) -> PhaseScope {\n        if !ACTIVE.load(Relaxed) || !MEASURE_COST.load(Relaxed) {'),
    ('            || sum[..6].iter().sum::<u64>() == 0','            || (r.measure_cost && sum[..6].iter().sum::<u64>() == 0)'),
    ('        for (name, head, start, end) in [','''        if !r.measure_cost {
            fs::write(dir.join("management-timing-disabled"), b"disabled\n")?;
        }
        for (name, head, start, end) in ['''),
    ('            let mut out = File::create(dir.join(format!("{name}.csv")))?;',
     '''            if name == "manage_overhead" && !r.measure_cost { continue; }
            let mut out = File::create(dir.join(format!("{name}.csv")))?;'''),
    ('        let r = RUN.get().unwrap();\n        LOCAL.with(|c| {',
     '        inc_at(i, v, RUN.get().unwrap().window());\n    }\n    fn inc_at(i: usize, v: u64, window: usize) {\n        let r = RUN.get().unwrap();\n        LOCAL.with(|c| {'),
    ('&a[r.window()][i]', '&a[window][i]'),
    ('        pub fn record(o: Outcome) {\n            inc(12 + o as usize, 1)\n        }',
     '''        pub fn start_instant() -> Instant {
            *RUN.get().unwrap().clock.get().unwrap()
        }
        pub fn window_rows() -> usize {
            RUN.get().filter(|r| r.continuous).map_or(0, |r| r.n + 1)
        }
        pub fn record(o: Outcome) -> usize {
            let window = RUN.get().unwrap().window();
            inc_at(12 + o as usize, 1, window);
            window
        }''')])
patch('lipah/scripts/check-four.py',[
    ("    for name in ('frame_use','page_residency','access_method','manage_overhead'):",
     '''    disabled = (root/'summary/management-timing-disabled').is_file()
    if disabled:
        check(not (root/'summary/manage_overhead.csv').exists(), 'management timing disabled')
    names = ('frame_use','page_residency','access_method')
    if not disabled:
        names += ('manage_overhead',)
    for name in names:''')])
patch('lipah/src/tpcc/txn_utils.rs',[
    ('    _logical_start: Option<u64>,','    _logical_start: Option<u64>,\n    _completed_window: &mut Option<usize>,'),
    ('            monitor::record(match &status {','            let window = monitor::record(match &status {'),
    ('                TPCCStatus::Bug(_) => Outcome::Bug,\n            });','                TPCCStatus::Bug(_) => Outcome::Bug,\n            });\n            if matches!(&status, TPCCStatus::Success) { *_completed_window = Some(window); }'),
    ('            let (txn_type, committed)', '            let mut completed_window = None;\n            let (txn_type, committed)'),
    ('                    logical_start,','                    logical_start,\n                    &mut completed_window,'),
    ('struct ProfiledWorker {','struct ProfiledWorker {\n    windows: Vec<WindowLatency>,'),
    ('impl ProfiledWorker {','''pub struct WindowLatency {
    pub histogram: Histogram<u64>,
    pub total_us: u128,
}
impl WindowLatency {
    fn new() -> Self {
        Self { histogram: Histogram::new(3).unwrap(), total_us: 0 }
    }
}
impl ProfiledWorker {'''),
    ('            latency_us: Histogram::new(3).expect("TPC-C latency histogram"),',
     '''            #[cfg(feature = "pt_page_access")]
            windows: (0..page_access_profile::monitor::window_rows()).map(|_| WindowLatency::new()).collect(),
            #[cfg(not(feature = "pt_page_access"))]
            windows: Vec::new(),
            latency_us: Histogram::new(3).expect("TPC-C latency histogram"),'''),
    ('                    profile.latency_total_us += u128::from(us);',
     '''                    if let Some(window) = completed_window {
                        let bucket = &mut profile.windows[window];
                        bucket.total_us += u128::from(us);
                        bucket.histogram.record(us.max(1)).expect("record window latency");
                    }
                    profile.latency_total_us += u128::from(us);'''),
    ('    let elapsed = std::thread::scope(|s| {',
     '    let elapsed = std::thread::scope(|s| {'),
    ('        if is_warmup {\n            std::thread::sleep',
     """        #[cfg(feature = "pt_page_access")]
        let io_sampled = if monitor_barrier.is_some() {
            sample_device_io(page_access_profile::monitor::start_instant(), config.exec_time)
        } else { false };
        #[cfg(not(feature = "pt_page_access"))]
        let io_sampled = false;
        if io_sampled {
            // The sampler has already waited until the measurement deadline.
        } else if is_warmup {
            std::thread::sleep"""),
    ('pub struct TpccProfiledResult {','pub struct TpccProfiledResult {\n    pub windows: Vec<WindowLatency>,'),
    ('        elapsed,\n        stats_and_outs:', '        elapsed,\n        windows: Vec::new(),\n        stats_and_outs:'),
    ('        result.latency_total_us += profile.latency_total_us;',
     '''        result.latency_total_us += profile.latency_total_us;
        if result.windows.is_empty() {
            result.windows = profile.windows;
        } else {
            assert_eq!(result.windows.len(), profile.windows.len());
            for (total, worker) in result.windows.iter_mut().zip(profile.windows) {
                total.total_us += worker.total_us;
                total.histogram.add(worker.histogram).expect("merge window latency");
            }
        }''')])
with (root/'lipah/src/tpcc/txn_utils.rs').open('a') as out:
    out.write(r'''
// Linux block-device counters on the filesystem holding the experiment copy.
#[cfg(feature = "pt_page_access")]
fn sample_device_io(epoch: Instant, duration: u64) -> bool {
    let (Some(stat), Ok(step)) = (std::env::var_os("TPCC_IO_STAT_FILE"), std::env::var("TPCC_MONITOR_INTERVAL_S")) else {return false};
    let Ok(step) = step.parse::<u64>() else {return false};
    assert!(step > 0 && duration % step == 0);
    let read = || -> [u64; 4] {
        let contents = std::fs::read_to_string(&stat).expect("read block-device statistics");
        let v: Vec<_> = contents.split_whitespace().take(7)
            .map(|x| x.parse::<u64>().expect("block-device statistic")).collect();
        [v[0], v[4], v[2], v[6]]
    };
    let mut previous = read();
    let mut previous_time = Instant::now();
    for window in 1..=duration/step {
        let deadline = epoch + Duration::from_secs(window*step);
        std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
        let current = read();
        let now = Instant::now();
        println!("tpcc_device_io window_id={} sample_s={:.9} read_ios={} write_ios={} read_bytes={} write_bytes={}",
            window, (now-previous_time).as_secs_f64(),
            current[0].checked_sub(previous[0]).unwrap(), current[1].checked_sub(previous[1]).unwrap(),
            512*current[2].checked_sub(previous[2]).unwrap(), 512*current[3].checked_sub(previous[3]).unwrap());
        previous=current;
        previous_time=now;
    }
    true
}
''')
patch('lipah/src/bin/tpcc_page_profile.rs',[
    ('        run_tpcc_profiled,','        run_tpcc, run_tpcc_profiled,'),
    ('    #[arg(long)]\n    profile_dir: Option<PathBuf>,','''    #[arg(long)]
    profile_dir: Option<PathBuf>,
    #[arg(long, default_value_t = 0)]
    warmup_secs: u64,
    #[arg(long)]
    fixed_warehouse_per_thread: bool,'''),
    ('    println!(\n        "tpcc_config', '''    if args.phase == Phase::Run && args.fixed_warehouse_per_thread {
        assert_eq!(args.num_threads, args.num_warehouses as usize);
    }
    let selection = if args.fixed_warehouse_per_thread { "fixed-per-worker" } else { "random-per-attempt" };
    println!(
        "tpcc_config'''),
    ('warehouse_selection=random-per-attempt wal=0','warehouse_selection={selection} warmup_s={} wal=0'),
    ('args.num_threads, args.exec_time\n','args.num_threads, args.exec_time, args.warmup_secs\n'),
    ('fixed_warehouse_per_thread: false,\n        warmup_time: 0,','fixed_warehouse_per_thread: args.fixed_warehouse_per_thread,\n        warmup_time: args.warmup_secs,'),
    ('        #[cfg(feature = "vmcache")]\n        let slots', '''        let catalog = if args.warmup_secs > 0 {
            let _ = run_tpcc(true, config, &storage, &tables);
            storage.verify_finished();
            let path = args.profile().with_extension("warm-catalog.csv");
            let mut writer = create_writer(&path)?;
            storage.physical().write_page_access_catalog(&mut writer)?;
            writer.flush()?;
            bp.start_frame_use_profile();
            path
        } else {
            args.catalog().to_path_buf()
        };
        #[cfg(feature = "vmcache")]
        let slots'''),
    ('frame_space,args.catalog(),','frame_space,&catalog,'),
    ('        let (usable, _) = physical.start_cold_frame_use_with_budget();','''        let catalog = if args.warmup_secs > 0 {
            let _ = run_tpcc(true, config, &storage, &tables);
            storage.verify_finished();
            let path = args.profile().with_extension("warm-catalog.csv");
            let mut writer = create_writer(&path)?;
            physical.write_page_access_catalog(&mut writer)?;
            writer.flush()?;
            path
        } else {
            args.catalog().to_path_buf()
        };
        let (usable, _) = physical.start_cold_frame_use_with_budget();'''),
    ('"zero-on","buffer_frames",args.catalog(),','"zero-on","buffer_frames",&catalog,'),
    ('assert_eq!(PAGE_SIZE, 4096);',f'assert_eq!(PAGE_SIZE, {size});'),
    ('    let throughput = commits as f64 / elapsed;',
     '''    for (index, window) in result.windows.iter().enumerate() {
        let count = window.histogram.len();
        println!("tpcc_window_latency window_id={} commits={} avg_latency_us={:.3} p99_latency_us={}",
                 index + 1, count, window.total_us as f64 / count.max(1) as f64,
                 window.histogram.value_at_quantile(0.99));
    }
    let throughput = commits as f64 / elapsed;''')])
PY
  [[ $mode != --prepare-lean-source ]] || return 0
  (cd -- "$tree"; bash build-cost7.sh; sha256sum --quiet -c verified-binaries.sha256)
}
if [[ $mode == --prepare-lean-source ]]; then
  [[ $# == 3 && -d $2/lipah && ($3 == 4 || $3 == 16) ]] || exit 2
  prepare "$3" g1 "$2"
  exit
fi
run_group() {
  local group=$1 kib=$2 threads monitor
  shift 2
  local duration repeats fixed management_timing io_stat=''
  if [[ $group == g1 ]]; then
    duration=$g1_seconds repeats=$g1_repeats fixed=1 monitor='' management_timing=0
  else
    duration=$g2_seconds repeats=$g2_repeats fixed=0 monitor=$step management_timing=1
    local dev
    dev=$(findmnt -rn -T "$ssd" -o MAJ:MIN | tr -d '[:space:]')
    io_stat="/sys/dev/block/$dev/stat"
    [[ -r $io_stat ]] || { echo "无法读取实验盘块设备统计 $io_stat" >&2; exit 1; }
  fi
  for warehouses in "$@"; do
    threads=$warehouses
    [[ $group == g1 ]] || threads=40
    (cd -- "$tree"
     TPCC_BIN_DIR="$tree/bin" TPCC_THREADS=$threads TPCC_MONITOR_INTERVAL_S=$monitor \
     TPCC_DURATION_S=$duration TPCC_REPEATS=$repeats TPCC_FIXED_WAREHOUSE=$fixed \
     TPCC_WARMUP_S=$warmup TPCC_IO_STAT_FILE=$io_stat TPCC_MANAGEMENT_TIMING=$management_timing \
     TPCC_ZERO_SNAPSHOT="${ZERO_RETRY_SNAPSHOT:-}" \
       bash lipah/scripts/run-tpcc-page-profile.sh "$out/$group-${kib}k/w$warehouses" "$ssd" "$warehouses" "$selection")
  done
  python3 "$tree/collect-four.py" "$out/$group-${kib}k"
}
if [[ $mode == all || $mode == g1 ]]; then
  prepare 4 g1
  run_group g1 4 1 10 20 30 40
fi
if [[ $mode == all || $mode == g2 || $mode == g2-4k || $mode == g2-4k-zero ]]; then
  prepare 4 g2
  if [[ $mode == g2-4k-zero ]]; then
    ZERO_RETRY_SNAPSHOT="${TPCC_W500_ZERO_4K_SNAPSHOT:-$out/zero-w500-4k-snapshot}" run_group g2 4 500
  else
    run_group g2 4 500
  fi
fi
if [[ $mode == all || $mode == g2 || $mode == g2-16k ]]; then
  prepare 16 g2
  run_group g2 16 500
fi
python3 - "$out" "$g1_seconds" "$g2_seconds" "$step" "$g1_repeats" "$g2_repeats" "$selection" <<'PY'
import csv, re, sys
from pathlib import Path
out=Path(sys.argv[1])
g1_seconds,g2_seconds,step,g1_repeats,g2_repeats=map(int,sys.argv[2:7])
selection=sys.argv[7]
backends={'hash','calico','lipah','predicache','vmcache','zero-on'}
fields='alloc mapping reference move translation validate'.split()
paths=['path_direct_no_wait','path_direct_wait','path_chasing_no_wait','path_chasing_wait']
def read(p):
    with p.open(newline='') as f: return list(csv.DictReader(f))
def write(p,rows):
    with p.open('w',newline='') as f:
        w=csv.DictWriter(f,list(rows[0]));w.writeheader();w.writerows(rows)
def abort(row):
    a=sum(int(row[k]) for k in ('sys_aborts','user_aborts'))
    n=a+int(row['commits'])
    return 100*a/n if n else ''
for group in sorted(out.glob('g[12]-*k')):
    continuous=group.name.startswith('g2-')
    seconds,repeats=(g2_seconds,g2_repeats) if continuous else (g1_seconds,g1_repeats)
    page_bytes=int(group.name.split('-')[1][:-1])*1024
    performance, windows, management=[],[],[]
    expected_scales=[500] if continuous else [1,10,20,30,40]
    for scale in expected_scales:
        suite,=(group/f'w{scale}').glob(f'tpcc-page-profile-{page_bytes//1024}k.*/summary.csv')
        expected={(b,i) for b in (backends if selection=="all" else {selection}) for i in range(1,repeats+1)}
        for r in read(suite):
            b,rep=r['backend'],int(r['repetition'])
            expected.remove((b,rep))
            threads=40 if continuous else scale
            assert [int(r[k]) for k in ('warehouses','threads','duration_s','buffer_mib')]==[scale,threads,seconds,32768]
            case=suite.parent/f'w{scale}/{b}/repeat-{rep}'
            meta=dict(warehouses=scale,threads=threads,backend=b,repetition=rep,page_bytes=page_bytes)
            performance.append(dict(**meta,**{k:r[k] for k in ('throughput_ops_s','avg_latency_us','p99_latency_us','commits','sys_aborts','user_aborts','elapsed_s')},abort_rate_pct=abort(r)))
            summary=case/'profile/summary'
            if not continuous:
                assert (summary/'management-timing-disabled').is_file()
                assert not (summary/'manage_overhead.csv').exists()
                continue
            access=read(summary/'access_method.csv')
            cost=read(summary/'manage_overhead.csv')
            scope='interval' if continuous else 'total'
            pairs=[(a,c) for a,c in zip(access,cost,strict=True) if a['scope']==scope]
            assert len(pairs)==(seconds//step if continuous else 1)
            for a,c in pairs:
                assert (a['scope'],a['window_id'])==(c['scope'],c['window_id'])
                fixes=sum(int(a[k]) for k in paths)
                ticks={k+'_cycles':int(c[k+'_cycles']) for k in fields}
                management.append(dict(**meta,scope=scope,window_id=a['window_id'],end_s=a['end_s'],successful_fixes=fixes,
                    **ticks,**{k+'_per_fix':v/fixes if fixes else '' for k,v in ticks.items()},
                    total_ticks_per_fix=sum(ticks.values())/fixes if fixes else ''))
            if continuous:
                latency={}
                device_io={}
                for line in (case/'run.log').read_text().splitlines():
                    if line.startswith('tpcc_window_latency '):
                        d=dict(re.findall(r'(\w+)=(\S+)',line))
                        latency[int(d['window_id'])]=d
                    if line.startswith('tpcc_device_io '):
                        d=dict(re.findall(r'(\w+)=(\S+)',line))
                        device_io[int(d['window_id'])]=d
                assert set(device_io)==set(range(1,seconds//step+1))
                tx=read(summary/'transactions.csv')
                assert len(latency)==len(tx)==seconds//step+1
                for row in tx:
                    i=int(row['window_id'])
                    d=latency[i]
                    assert int(d['commits'])==int(row['commits'])
                    if row['scope']=='interval':
                        disk=device_io[i]
                        sample=float(disk['sample_s'])
                        ios=int(disk['read_ios'])+int(disk['write_ios'])
                        windows.append(dict(**meta,window_id=i,end_s=i*step,throughput_ops_s=int(row['commits'])/step,
                            device_iops=ios/sample, device_read_ios=int(disk['read_ios']),
                            device_write_ios=int(disk['write_ios']), device_sample_s=sample,
                            io_page_equivalents_per_s=(int(disk['read_bytes'])+int(disk['write_bytes']))/page_bytes/sample,
                            avg_latency_us=d['avg_latency_us'] if int(d['commits']) else '',
                            p99_latency_us=d['p99_latency_us'] if int(d['commits']) else '',
                            **{k:row[k] for k in ('commits','sys_aborts','user_aborts')},abort_rate_pct=abort(row)))
        assert not expected, expected
    write(group/'performance.csv',performance)
    if continuous:
        write(group/'manage-overhead-per-fix.csv',management)
        write(group/'performance-windows.csv',windows)
        if seconds>200 and 200%step==0:
            write(group/'performance-first-200s.csv',[r for r in windows if r['end_s']<=200])
    print(group)
PY
