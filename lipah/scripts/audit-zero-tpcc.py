#!/usr/bin/env python3
"""Audit only complete Zero-on cases, preserving the baseline audit and drain rules."""
import argparse, csv, json, runpy, sys
from pathlib import Path

audit = runpy.run_path(str(Path(__file__).with_name('validate-tpcc-continuous.py')))
rows, require, log = [audit[k] for k in ('rows','require','log_record')]

def check(case, scale, seconds, threads, buffer, step, formal):
    profile = case/'profile'
    cfg = log(case/'run.log', 'tpcc_config')
    expect = dict(backend='zero-on', schema='baseline', cc='zero_native_2pl',
                  page_size_bytes=4096, warehouses=scale, threads=threads, buffer_mib=buffer,
                  duration_s=seconds, warehouse_selection='random-per-attempt')
    require(all(cfg.get(k) == str(v) for k,v in expect.items()), f'{case}: wrong config {cfg}')
    settings = log(case/'run.log','zero_tpcc')
    require(all(settings.get(k) == '1' for k in ('swizzle','wal','dirty_eviction','volume_direct')),
            'wrong Zero storage settings')
    require('swizzling = true' in (case/'run.log').read_text(errors='replace'), 'missing swizzling confirmation')
    start = log(case/'run.log','pt_profile_expand_start')
    frames = log(case/'run.log','pt_profile_expand')
    require(start['mode']=='cold' and int(frames['frames_total'])==int(start['frames_total'])==buffer*256-1
            ==sum(int(frames[k]) for k in ('unused','used_once','reused')), 'frame accounting mismatch')
    stats = log(case/'run.log','tpcc_metrics')
    mix = rows(profile/'transaction_mix.csv')
    require(len(mix)==5 and len({r['transaction'] for r in mix})==5 and int(stats['commits'])>0,
            'no commits or missing transaction type')
    for f,k in [('commits','commits'),('sys_aborts','system_aborts'),('user_aborts','user_aborts')]:
        require(int(stats[f]) == sum(int(r[k]) for r in mix), f'inconsistent {f}')
    q = json.loads((profile/'summary/quality.json').read_text())
    require(q['catalog_scope']=='complete_inventory' and q['residency_exact'] and not q['issues']
            and q['unknown_fix_routes']==0 and not q['worker_time_present']
            and q['dropped_lifecycle']==0, f'{case}: invalid or incomplete profile, see quality.json')
    info = dict(case=str(case), resident_at_start=int(start['resident_at_start']),
                legacy_commits_including_drain=int(stats['commits']),
                dropped_intervals=q['dropped_intervals'],dropped_request_adjacency=q['dropped_request_adjacency'])
    if step:
        root = profile/'continuous'
        meta = json.loads((root/'manifest.json').read_text())
        require((meta['windows'],meta['interval_s'])==(seconds//step,step), 'window shape')
        info.update(audit['validate_run'](case, formal))
        require(info['neither_fixes']==0,'unclassified fixes')
        info['sustained_last_three'] = set(range(info['windows']-2,info['windows']+1)).issubset(
            info['sustained_windows_near_capacity'])
    else:
        require(not (profile/'continuous').exists(), 'unexpected continuous sampling')
    return info

def main():
    p=argparse.ArgumentParser()
    p.add_argument('suite',type=Path)
    p.add_argument('mode',choices=['scale','monitor','smoke','test'])
    p.add_argument('scale',type=int)
    p.add_argument('--test-settings',nargs=4,type=int,metavar=('seconds','threads','mib','step'))
    a=p.parse_args()
    formal=a.mode in ('scale','monitor')
    if a.mode=='test':
        require(a.test_settings is not None,'missing test settings')
        settings=a.test_settings
    elif a.mode=='smoke':
        require(a.scale==1,'invalid smoke scale')
        settings=(9,2,96,1)
    elif a.mode=='monitor':
        require(a.scale==40,'invalid monitor scale')
        settings=(90,3,2048,10)
    else:
        require(a.scale in [3,40,100],'invalid scale')
        settings=(60,3,6144,0)
    n=3 if formal else 1
    summary=rows(a.suite/'summary.csv')
    require(len(summary)==n and {int(r['repetition']) for r in summary}==set(range(1,n+1))
            and all(r['backend']=='zero-on' and int(r['warehouses'])==a.scale for r in summary),
            'incomplete or duplicate suite')
    reports=[check(a.suite/f'w{a.scale}/zero-on/repeat-{i}',a.scale,*settings,formal) for i in range(1,n+1)]
    pressure=all(r.get('sustained_last_three',True) for r in reports)
    complete=all(not r['dropped_intervals'] and not r['dropped_request_adjacency'] for r in reports)
    print(json.dumps(dict(mode=a.mode,warehouses=a.scale,runs=reports,counters_valid=True,
                         optional_details_complete=complete,
                         sustained_last_three=pressure if settings[3] else None),indent=2))
    if not complete:
        print('Warning: optional detail cap reached. Check quality.json before using interval/adjacency details.',file=sys.stderr)
    if settings[3] and not pressure:
        print('Warning: not all last three windows show evictions, reloads and >=90% occupancy.', file=sys.stderr)
        if a.mode in ('smoke','monitor'):
            sys.exit(3)

if __name__=='__main__':
    main()
