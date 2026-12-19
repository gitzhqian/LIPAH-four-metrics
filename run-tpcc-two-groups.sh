#!/usr/bin/env bash
set -euo pipefail
mode=${1:-all}
case "$mode" in all|g1|g2|g2-4k|g2-16k) ;; *) echo '用法 bash run-tpcc-two-groups.sh [all|g1|g2|g2-4k|g2-16k]' >&2; exit 2;; esac
repo=$(realpath -- "${COST73_REPO:-$PWD}")
seconds=${TPCC_DURATION_S:-200}
step=${TPCC_MONITOR_INTERVAL_S:-20}
load_mib=${TPCC_LOAD_BUFFER_MIB:-32768}
repeats=${TPCC_REPEATS:-1}
for value in "$seconds" "$step" "$load_mib" "$repeats"; do
  [[ $value =~ ^[1-9][0-9]*$ ]] || exit 2
done
if [[ $mode != g1 ]] && (( seconds % step != 0 || seconds / step > 10000 )); then
  echo '测量时长须为采样间隔的整数倍，且窗口数不得超过 10000' >&2
  exit 2
fi
for cmd in rsync cmake cargo python3 nproc; do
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
export TPCC_DURATION_S=$seconds TPCC_REPEATS=$repeats TPCC_BUFFER_MIB=32768 TPCC_LOAD_BUFFER_MIB=$load_mib
export LIPAH_VM_TOUCH=1 LIPAH_VM_PMU=off
if [[ -n ${ZERO_BOOST_LIB_DIR:-} ]]; then export LD_LIBRARY_PATH="$ZERO_BOOST_LIB_DIR:${LD_LIBRARY_PATH:-}"; fi
printf 'duration_s=%s\ninterval_s=%s\nload_mib=%s\nrepeats=%s\n' "$seconds" "$step" "$load_mib" "$repeats" >"$out/config.txt"

prepare() {
  local kib=$1 bytes=$(( $1 * 1024 ))
  tree="$out/source-${kib}k"
  mkdir -p -- "$tree"
  rsync -a --exclude='.git' --exclude='target' --exclude='zero-build' --exclude='__pycache__' \
    --exclude='*.dataset' --exclude='*.log' "$repo/lipah" "$repo/zero" "$repo/build-cost7.sh" "$repo/collect-four.py" "$tree/"
  python3 - "$tree" "$kib" "$bytes" <<'PY'
import re, sys
from pathlib import Path
root=Path(sys.argv[1])
kib, size=sys.argv[2:]
def patch(name,replacements):
    p=root/name
    text=p.read_text()
    for old,new in replacements:
        if old not in text:
            raise SystemExit(f'Cost73 版本不匹配 {name} 缺少 {old[:65]!r}')
        text=text.replace(old,new)
    p.write_text(text)
build='build-cost7.sh'
runner='lipah/scripts/run-tpcc-page-profile.sh'
for name in [build,runner]:
    patch(name,[('4k_page',f'{kib}k_page'),('4096',size)])
r=root/runner
txt,n=re.subn(r'(?m)^  3\|10\|[^\n]*\) warehouses=\("\$3"\) ;;$',
              '  3|10|20|30|38|40|100|200|500) warehouses=("$3") ;;',r.read_text())
if n!=1: raise SystemExit('找不到仓库参数分支')
r.write_text(txt.replace('local buffer_mib=1024','local buffer_mib=${TPCC_LOAD_BUFFER_MIB:-1024}').replace('tpcc-page-profile-4k.',f'tpcc-page-profile-{kib}k.'))
patch('lipah/src/page_access_profile.rs',[
    ('        let r = RUN.get().unwrap();\n        LOCAL.with(|c| {',
     '        inc_at(i, v, RUN.get().unwrap().window());\n    }\n    fn inc_at(i: usize, v: u64, window: usize) {\n        let r = RUN.get().unwrap();\n        LOCAL.with(|c| {'),
    ('&a[r.window()][i]', '&a[window][i]'),
    ('        pub fn record(o: Outcome) {\n            inc(12 + o as usize, 1)\n        }',
     '''        pub fn window_rows() -> usize {
            RUN.get().filter(|r| r.continuous).map_or(0, |r| r.n + 1)
        }
        pub fn record(o: Outcome) -> usize {
            let window = RUN.get().unwrap().window();
            inc_at(12 + o as usize, 1, window);
            window
        }''')])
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
patch('lipah/src/bin/tpcc_page_profile.rs',[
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
  (cd -- "$tree"; bash build-cost7.sh; sha256sum --quiet -c verified-binaries.sha256)
}
run_group() {
  local group=$1 kib=$2 threads monitor
  shift 2
  [[ $group == g1 ]] && monitor='' || monitor=$step
  for warehouses in "$@"; do
    threads=$warehouses
    [[ $group == g1 ]] || threads=40
    (cd -- "$tree"
     TPCC_BIN_DIR="$tree/bin" TPCC_THREADS=$threads TPCC_MONITOR_INTERVAL_S=$monitor \
       bash lipah/scripts/run-tpcc-page-profile.sh "$out/$group-${kib}k/w$warehouses" "$ssd" "$warehouses" all)
  done
  python3 "$tree/collect-four.py" "$out/$group-${kib}k"
}
if [[ $mode == all || $mode == g1 || $mode == g2 || $mode == g2-4k ]]; then
  prepare 4
  if [[ $mode == all || $mode == g1 ]]; then run_group g1 4 1 10 20 30 40; fi
  if [[ $mode == all || $mode == g2 || $mode == g2-4k ]]; then run_group g2 4 500; fi
fi
if [[ $mode == all || $mode == g2 || $mode == g2-16k ]]; then
  prepare 16
  run_group g2 16 500
fi
python3 - "$out" "$seconds" "$step" "$repeats" <<'PY'
import csv, re, sys
from pathlib import Path
out=Path(sys.argv[1])
seconds, step, repeats=map(int,sys.argv[2:])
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
    page_bytes=int(group.name.split('-')[1][:-1])*1024
    performance, windows, management=[],[],[]
    expected_scales=[500] if continuous else [1,10,20,30,40]
    for scale in expected_scales:
        suite,=(group/f'w{scale}').glob(f'tpcc-page-profile-{page_bytes//1024}k.*/summary.csv')
        expected={(b,i) for b in backends for i in range(1,repeats+1)}
        for r in read(suite):
            b,rep=r['backend'],int(r['repetition'])
            expected.remove((b,rep))
            threads=40 if continuous else scale
            assert [int(r[k]) for k in ('warehouses','threads','duration_s','buffer_mib')]==[scale,threads,seconds,32768]
            case=suite.parent/f'w{scale}/{b}/repeat-{rep}'
            meta=dict(warehouses=scale,threads=threads,backend=b,repetition=rep,page_bytes=page_bytes)
            performance.append(dict(**meta,**{k:r[k] for k in ('throughput_ops_s','avg_latency_us','p99_latency_us','commits','sys_aborts','user_aborts','elapsed_s')},abort_rate_pct=abort(r)))
            summary=case/'profile/summary'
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
                for line in (case/'run.log').read_text().splitlines():
                    if line.startswith('tpcc_window_latency '):
                        d=dict(re.findall(r'(\w+)=(\S+)',line))
                        latency[int(d['window_id'])]=d
                tx=read(summary/'transactions.csv')
                assert len(latency)==len(tx)==seconds//step+1
                for row in tx:
                    i=int(row['window_id'])
                    d=latency[i]
                    assert int(d['commits'])==int(row['commits'])
                    if row['scope']=='interval':
                        windows.append(dict(**meta,window_id=i,end_s=i*step,throughput_ops_s=int(row['commits'])/step,
                            avg_latency_us=d['avg_latency_us'] if int(d['commits']) else '',
                            p99_latency_us=d['p99_latency_us'] if int(d['commits']) else '',
                            **{k:row[k] for k in ('commits','sys_aborts','user_aborts')},abort_rate_pct=abort(row)))
        assert not expected, expected
    write(group/'performance.csv',performance)
    write(group/'manage-overhead-per-fix.csv',management)
    if continuous: write(group/'performance-windows.csv',windows)
    print(group)
PY
