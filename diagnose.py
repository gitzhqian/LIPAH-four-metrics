#!/usr/bin/env python3
"""Read only consolidated tables. Never combine workload, repetition or drain rows."""
import csv, sys, tarfile
from pathlib import Path
from collections import defaultdict
COLUMNS = [s+'_cycles' for s in 'alloc mapping reference move translation validate'.split()]
PATHS = 'path_direct_no_wait path_direct_wait path_chasing_no_wait path_chasing_wait'.split()
ID = 'case backend frame_space scope window_id end_s'.split()
BACKENDS = 'hash calico lipah predicache vmcache zero-on'.split()
def require(ok, why):
    if not ok: raise ValueError(why)
def read(p, keys=None):
    with p.open(newline='') as f:
        reader=csv.DictReader(f)
        if keys: require(reader.fieldnames==keys, f'列不匹配 {p}')
        rows=list(reader)
        require(rows, f'空表 {p}')
        return rows
def write(f,rows):
    w=csv.DictWriter(f, list(rows[0]))
    w.writeheader()
    w.writerows(rows)
def load(root):
    rows=[]
    for p in sorted(root.rglob('four-tables/manage_overhead.csv')):
        costs=read(p, ID+COLUMNS)
        paths=read(p.with_name('access_method.csv'), ID+PATHS)
        def key(d):return tuple(d[k] for k in ID)
        access={key(d):d for d in paths}
        require(len(access)==len(paths), '重复访问记录')
        for r in costs:
            a=access.pop(key(r))
            b=r['backend']
            ban=[] if b in ('vmcache','predicache') else ['move_cycles']
            if b in ('hash','vmcache'):ban+=['reference_cycles','validate_cycles']
            if b=='calico': ban+=['validate_cycles']
            if b=='vmcache':ban+=['mapping_cycles']
            require(all(int(r[c])==0 for c in ban),f'{b} 存在未允许的类别')
            fixes=sum(int(a[k]) for k in PATHS)
            total=sum(int(r[k]) for k in COLUMNS)
            def ratio(n,d):return round(n/d,6) if d else ''
            rows.append(dict(run=str(p.parent.parent.relative_to(root)),**r,fixes=fixes,total_cycles=total,
                 cycles_per_fix=ratio(total,fixes),
                 **{k+'_per_fix':ratio(int(r[k]),fixes) for k in COLUMNS},
                 **{k+'_share_pct':ratio(int(r[k])*100,total) for k in COLUMNS}))
        require(not access,'访问记录与开销记录不匹配')
    require(rows,'没有找到 four-tables/manage_overhead.csv')
    return rows
def report(root,rows,duration,step):
    groups=defaultdict(list)
    for r in rows: groups[r['backend']].append(r)
    require(set(groups)==set(BACKENDS),'机制不全')
    for b,g in groups.items():
        require(len({(r['case'],r['run']) for r in g})==1,b)
        expected=[('total','0','')]+[('interval',str(i),str(step*i)) for i in range(1,duration//step+1)]+[('drain',str(duration//step+1),'')]
        require([(x['scope'],x['window_id'],x['end_s']) for x in g]==expected,b+' 窗口错误')
        require(sum(x['fixes'] for x in g[1:-1])>0,b+' 测量期间没有成功 Fix')
        for k in [*COLUMNS,'fixes']:
            require(int(g[0][k])==sum(int(r[k]) for r in g[1:]),b+' 不守恒 '+k)
    suite,=root.glob('w40.*/tpcc/tpcc-page-profile-4k.*/summary.csv')
    probe=(suite.parent/'w40/vmcache/repeat-1/vm-probe.txt').read_text().splitlines()
    require('touch=1' in probe and 'mode=off' in probe,'vmcache 配置错误')
    perf=read(suite)
    require(len(perf)==6 and {r['backend'] for r in perf}==set(BACKENDS),'性能记录缺失')
    result=[]
    measured=[]
    for r in perf:
        b=r['backend']
        require([r[k] for k in ('warehouses','buffer_mib','threads','duration_s','repetition')]==['40','2048','3',str(duration),'1'],b+' 参数错误')
        require(all(int(r[k])==int(groups[b][0][k]) for k in COLUMNS),b+' 汇总不一致')
        d={k:r[k] for k in 'backend warehouses buffer_mib threads duration_s repetition cc throughput_ops_s avg_latency_us p95_latency_us p99_latency_us commits elapsed_s sys_aborts user_aborts'.split()}
        attempts=sum(int(r[k]) for k in ('commits','sys_aborts','user_aborts'))
        require(attempts>0,b+' 无事务')
        for k in ('sys','user','total'):
            v=int(r[k+'_aborts']) if k!='total' else attempts-int(r['commits'])
            d[k+'_abort_pct']=round(100*v/attempts,6)
        result.append(d)
        windows=groups[b][1:-1]
        fixes=sum(row['fixes'] for row in windows)
        sums={k:sum(int(row[k]) for row in windows) for k in COLUMNS}
        total=sum(sums.values())
        measured.append(dict(backend=b, duration_s=duration, interval_s=step,
                             successful_fixes=fixes, **sums, total_cycles=total,
                             **{k+'_per_fix':v/fixes for k,v in sums.items()},
                             cycles_per_fix=total/fixes,
                             throughput_ops_s=d['throughput_ops_s']))
        print(b, 'TPS', d['throughput_ops_s'], 'ticks/Fix', round(total/fixes,3))
    for name,data in [('costs',rows),('performance',result),('totals',measured)]:
        with (root/(name+'.csv')).open('w',newline='') as f:write(f,data)
    with tarfile.open(root/'cost73-core.tar.gz','w:gz') as tar:
        files=[root/k for k in ('performance.csv','totals.csv','costs.csv','config.txt','verified-binaries.sha256')]
        files+=[suite,*root.glob('w40.*/four-tables/*.csv'),*suite.parent.glob('w40/*/repeat-1/vm-probe.txt')]
        for f in files:
            if f.is_file():tar.add(f,arcname=str(f.relative_to(root)))
    print(f'通过 6 × {duration//step} 个窗口及收尾核对',root/'cost73-core.tar.gz')
if __name__=='__main__':
    root=Path(sys.argv[1]).expanduser().resolve(strict=True)
    data=load(root)
    if sys.argv[2:3]==['--w40']:
        config=dict(line.split('=',1) for line in (root/'config.txt').read_text().splitlines())
        duration,step=int(config['duration_s']),int(config['interval_s'])
        require(duration>0 and step>0 and duration%step==0,'统计窗口配置错误')
        report(root,data,duration,step)
    else: write(sys.stdout,data)
