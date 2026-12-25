#!/usr/bin/env python3

from pathlib import Path as P
import csv
import os
import shutil
import subprocess as sp
import tempfile
import statistics
import fcntl
import sys

repo=P.cwd()

base=P(
    '/media/zhangqian/My Passport/24ubuntu/data/'
    'tpcc-seven/2c82154752bd9edd'
)

db=base/'base-hash-w8/db'
pages=db.parent/'pages.csv'

seconds=int(os.getenv('DURATION','200'))
rounds=int(os.getenv('ROUNDS','2'))

def check(ok,msg):
    if not ok:
        raise RuntimeError(msg)

check(
    seconds>=40 and seconds%20==0 and rounds>0,
    '时长须为20的倍数且至少40秒'
)

patch=P(
    sp.check_output(
        ['git','rev-parse','--absolute-git-dir'],
        text=True
    ).strip()
)/'pre-audit-v2.patch'

check(patch.is_file(),'请先安装 PRE_AUDIT_V2')

sp.run(
    ['git','apply','-R','--check',patch],
    check=True
)

check(
    db.is_dir()
    and pages.is_file()
    and sum(1 for _ in pages.open())>32769,
    '缺少原始 W8 数据库快照或容量不符合 G2'
)

lock=(base/'experiment.lock').open('a')
fcntl.flock(lock,fcntl.LOCK_EX|fcntl.LOCK_NB)

out=P(
    tempfile.mkdtemp(
        prefix='pre-ab.',
        dir=base
    )
)

print('='*80)
print('PrediCache 插桩对照实验 V2')
print('='*80)
print('原始数据',db)
print('结果目录',out)
print('执行时长',seconds)
print('重复轮数',rounds)
print('预计事务执行时间',seconds*rounds*8/60,'分钟')
print('='*80,flush=True)

shutil.copy2(patch,out/'change.patch')

os.environ.update(
    CARGO_BUILD_JOBS='2',
    TPCC_WORKER_SEED='73',
    LEAN_PROFILE='full',
    LIPAH_VM_TOUCH='1',
    LIPAH_VM_PMU='off'
)

for k in [
    'TPCC_IO_STAT_FILE',
    'LIPAH_BACKEND',
    'LIPAH_UNIFIED_SELFTEST',
    'PT_PROMOTE_PROB_DEMOTE',
    'PT_PROMOTE_PROB_NO_DEMOTE'
]:
    os.environ.pop(k,None)

def run(*args,**opts):
    sp.run(args,check=True,**opts)

def csvrows(p):
    with p.open(newline='') as f:
        return list(csv.DictReader(f))

def steady(rows):
    interval=[
        x for x in rows
        if x['scope']=='interval'
        and int(x['window_id'])>=2
    ]

    check(
        len(interval)==seconds//20-1,
        '稳态统计窗口数量异常'
    )

    return {
        k:sum(int(x[k]) for x in interval)
        for k in interval[0]
        if k not in (
            'backend',
            'scope',
            'frame_space',
            'window_id',
            'end_s'
        )
        and '_per_' not in k
    }

def write(p,rows):
    with p.open('w',newline='') as f:
        w=csv.DictWriter(
            f,
            fieldnames=list(rows[0])
        )
        w.writeheader()
        w.writerows(rows)

def record(lines,key):
    line,=[
        x for x in lines
        if x.startswith(key+' ')
    ]

    return dict(
        x.split('=',1)
        for x in line.split()[1:]
    )

def build(ver):

    print()
    print('='*80)
    print('开始编译',ver)
    print('='*80,flush=True)

    src=out/ver
    src.mkdir()

    shutil.copytree(
        repo/'lipah',
        src/'lipah',
        ignore=shutil.ignore_patterns(
            'target',
            '__pycache__'
        )
    )

    shutil.copy2(
        repo/'build-cost7.sh',
        src
    )

    if ver=='old':

        run(
            'git','apply','--reverse',
            patch,
            cwd=src
        )

    run(
        'bash',
        repo/'run-tpcc-unified.sh',
        '--prepare-lean-source',
        src,
        '16'
    )

    target=out/'target'

    run(
        'cargo',
        '+nightly-2026-06-02',
        'build',
        '--release',
        '--locked',
        '--features',
        '16k_page,pt_profile_expand,pt_page_access,bp_predicache,no_tree_hint',
        '--bin',
        'tpcc_page_profile',
        cwd=src/'lipah',
        env=dict(
            os.environ,
            CARGO_TARGET_DIR=str(target)
        )
    )

    exe=src/'pre'

    shutil.copy2(
        target/'release/tpcc_page_profile',
        exe
    )

    run(exe,'--print-profile-config')

    return exe

bins={
    k:build(k)
    for k in ('old','new')
}

check(
    bins['old'].read_bytes()!=bins['new'].read_bytes(),
    '新旧版本二进制相同，请检查编译缓存'
)

print()
print('[PASS] 新旧版本独立编译成功')

results=[]

order='HAGDBCEF'

labels={
    'A':'新版 OFF',
    'B':'新版事件统计',
    'C':'新版 OPM 粗粒度计时',
    'D':'新版完整计时',
    'E':'新版 1/32 采样',
    'F':'新版完整计时及诊断',
    'G':'旧版完整计时',
    'H':'旧版 OFF',
}

for r in range(1,rounds+1):

    sequence=order if r%2 else order[::-1]

    print()
    print('='*80)
    print('第',r,'轮')
    print('顺序',sequence)
    print('='*80,flush=True)

    for mode in sequence:

        ver='old' if mode in 'GH' else 'new'

        on='off' if mode in 'AH' else 'on'

        timing='1' if mode in 'DEFG' else '0'

        audit={
            'C':'coarse',
            'F':'diag'
        }.get(mode,'off')

        n=32 if mode=='E' else 1

        case=out/f'r{r}-{mode}'
        case.mkdir()

        print()
        print('-'*80)
        print('开始实验',case.name,labels[mode])
        print('源码版本',ver)
        print('页级统计',on)
        print('管理计时',timing)
        print('诊断模式',audit)
        print('采样分母',n)
        print('运行日志',case/'run.log')
        print('-'*80,flush=True)

        env=dict(
            os.environ,
            TPCC_PAGE_STATS=on,
            TPCC_MANAGEMENT_TIMING=timing,
            PT_SAMPLE=str(n),
            PT_AUDIT=audit
        )

        with tempfile.TemporaryDirectory(dir=out) as t:

            image=P(t)/'db'

            print('复制数据库快照',flush=True)

            run(
                'cp',
                '-a',
                '--reflink=auto',
                '--sparse=always',
                db,
                image
            )

            print('落盘并请求释放文件缓存',flush=True)

            for p in image.rglob('*'):

                if p.is_file():

                    with p.open('rb') as f:

                        os.fsync(f.fileno())

                        os.posix_fadvise(
                            f.fileno(),
                            0,
                            0,
                            os.POSIX_FADV_DONTNEED
                        )

            print('开始执行 TPC-C',flush=True)

            with (case/'run.log').open('w') as f:

                run(
                    bins[ver],
                    '--phase','run',
                    '--db-dir',image,
                    '--buffer-mib','512',
                    '--num-warehouses','8',
                    '--num-threads','3',
                    '--exec-time',str(seconds),
                    '--warmup-secs','0',
                    '--monitor-interval-s','20',
                    '--page-catalog',pages,
                    '--profile-dir',case/'profile',
                    env=env,
                    stdout=f,
                    stderr=sp.STDOUT
                )

        scripts=out/ver/'lipah/scripts'

        run(
            sys.executable,
            scripts/'check-native-profile.py',
            case,
            on
        )

        if on=='on':

            run(
                sys.executable,
                scripts/'check-four.py',
                case/'profile'
            )

        s=case/'profile/summary'

        lines=(case/'run.log').read_text().splitlines()

        cfg=record(lines,'tpcc_config')

        for k,v in dict(
            backend='predicache',
            page_size_bytes=16384,
            warehouses=8,
            threads=3,
            buffer_mib=512,
            duration_s=seconds,
            seed=73,
            warmup_s=0
        ).items():

            check(
                cfg[k]==str(v),
                f'配置异常 {k} 实际 {cfg[k]}'
            )

        m=record(lines,'tpcc_metrics')

        tx=[
            x for x in csvrows(s/'transactions.csv')
            if x['scope']=='interval'
        ]

        check(
            [int(x['window_id']) for x in tx]
            ==list(range(1,seconds//20+1)),
            '窗口异常'
        )

        tps=(
            sum(int(x['commits']) for x in tx[1:])
            /(seconds-20)
        )

        check(tps>0,'稳态提交吞吐量为零')

        a=int(m['sys_aborts'])+int(m['user_aborts'])

        res=dict(
            round=r,
            mode=mode,
            version=ver,
            seconds=seconds,
            tps_after20=tps,
            tps_full=m['throughput_ops_s'],
            avg_ms=float(m['avg_latency_us'])/1000,
            p99_ms=float(m['p99_latency_us'])/1000,
            abort_pct=100*a/(a+int(m['commits'])),
            fixes='',
            ticks_fix='',
            translation_fix='',
            validate_fix='',
            address_fix='',
            opm_ticks_call='',
            opm_fix='',
            checks_fix='',
            retries_fix='',
            switches_fix='',
            hit_pct='',
            reads_commit='',
            writes_commit=''
        )

        if on=='on':

            node=steady(
                csvrows(s/'node_io.csv')
            )

            fixes=(
                int(node['leaf_fixes'])
                +int(node['internal_fixes'])
            )

            check(fixes>0,'成功 fix 为零')

            routes=steady(
                csvrows(s/'access_method.csv')
            )

            check(
                fixes==sum(
                    v for k,v in routes.items()
                    if k.startswith('path_')
                ),
                'Access Method 与 node_io 分母不一致'
            )

            res.update(
                fixes=fixes,
                reads_commit=(
                    node['page_reads']/node['commits']
                ),
                writes_commit=(
                    node['page_writes']/node['commits']
                )
            )

            if ver=='new':

                info=csvrows(
                    s/'timing-policy.csv'
                )[0]

                check(
                    int(info['denominator'])==n
                    and (
                        n==1
                        or int(info['sampled_roots'])>0
                    ),
                    '采样未生效'
                )

            check(
                (s/'manage_overhead.csv').exists()
                ==(timing=='1'),
                '计时开关异常'
            )

            if timing=='1':

                cost=steady(
                    csvrows(s/'manage_overhead.csv')
                )

                detail=steady(
                    csvrows(s/'management_detail.csv')
                )

                res.update(
                    ticks_fix=(
                        sum(
                            int(v)
                            for k,v in cost.items()
                            if k.endswith('_cycles')
                        )/fixes
                    ),

                    translation_fix=(
                        int(cost['translation_cycles'])
                        /fixes
                    ),

                    validate_fix=(
                        int(cost['validate_cycles'])
                        /fixes
                    ),

                    address_fix=(
                        int(detail['direct_address_cycles'])
                        /fixes
                    )
                )

            if mode in 'CF':

                rows=csvrows(
                    s/'pre_diag.csv'
                )

                d={
                    k:int(v)
                    for k,v in list(rows[0].items())[5:]
                }

                check(
                    all(
                        v==sum(
                            int(x[k])
                            for x in rows[1:]
                        )
                        for k,v in d.items()
                    ),
                    '诊断计数不守恒'
                )

                d=steady(rows)

                if mode=='C':

                    check(
                        d['coarse_calls']>0
                        and d['coarse_ticks']>0,
                        '粗粒度计时未生效'
                    )

                    res['opm_ticks_call']=(
                        d['coarse_ticks']
                        /d['coarse_calls']
                    )

                else:

                    check(
                        d['version_checks']
                        >=d['opm_lookups']>0

                        and d['phase_switches']>0

                        and d['promotion_successes']
                        <=d['promotion_attempts']

                        and d['prediction_hits']
                        <=d['prediction_attempts'],

                        '诊断异常'
                    )

                    res.update(
                        opm_fix=(
                            d['opm_lookups']/fixes
                        ),

                        checks_fix=(
                            d['version_checks']/fixes
                        ),

                        retries_fix=(
                            d['version_retries']/fixes
                        ),

                        switches_fix=(
                            d['phase_switches']/fixes
                        ),

                        hit_pct=(
                            100*d['prediction_hits']
                            /d['prediction_attempts']
                        )
                    )

                    print()
                    print('PrediCache 诊断计数')

                    for k,v in d.items():
                        print(f'{k:<28} {v:>18,}')

        results.append(res)

        write(
            out/'comparison.csv',
            results
        )

        print()
        print('[PASS]',case.name,labels[mode])

        print(
            '稳态 TPS',
            f"{res['tps_after20']:.3f}"
        )

        print(
            '全程平均延迟 ms',
            f"{res['avg_ms']:.3f}"
        )

        print(
            '全程 P99 ms',
            f"{res['p99_ms']:.3f}"
        )

        print(
            '全程中止率',
            f"{res['abort_pct']:.3f}%"
        )

        if timing=='1':

            print(
                'Management ticks/fix',
                f"{res['ticks_fix']:.3f}"
            )

            print(
                'Translation ticks/fix',
                f"{res['translation_fix']:.3f}"
            )

            print(
                'Validate ticks/fix',
                f"{res['validate_fix']:.3f}"
            )

            print(
                'Address ticks/fix',
                f"{res['address_fix']:.3f}"
            )

        if mode=='C':

            print(
                'OPM ticks/call',
                f"{res['opm_ticks_call']:.3f}"
            )

        if mode=='F':

            print(
                'OPM lookups/fix',
                f"{res['opm_fix']:.6f}"
            )

            print(
                'Version checks/fix',
                f"{res['checks_fix']:.6f}"
            )

            print(
                'Version retries/fix',
                f"{res['retries_fix']:.8f}"
            )

            print(
                'Phase switches/fix',
                f"{res['switches_fix']:.3f}"
            )

            print(
                'Prediction hit rate',
                f"{res['hit_pct']:.3f}%"
            )

        print(flush=True)

print()
print('='*80)
print('PrediCache 各组实验汇总')
print('='*80)

print(
    f"{'Case':<8}"
    f"{'TPS':>12}"
    f"{'Avg ms':>12}"
    f"{'P99 ms':>12}"
    f"{'Abort %':>12}"
)

for z in results:

    case=f"r{z['round']}-{z['mode']}"

    print(
        f"{case:<8}"
        f"{z['tps_after20']:>12.3f}"
        f"{z['avg_ms']:>12.3f}"
        f"{z['p99_ms']:>12.3f}"
        f"{z['abort_pct']:>12.3f}"
    )

pairs=[]

print()
print('='*80)
print('插桩吞吐损失分析')
print('='*80)

for x,y in (
    'AB',
    'BC',
    'BD',
    'BE',
    'DF',
    'HG',
    'DE',
    'HA',
    'AD',
    'AE'
):

    ratios=[]

    for r in range(1,rounds+1):

        t={
            z['mode']:z['tps_after20']
            for z in results
            if z['round']==r
        }

        ratios.append(
            100*(1-t[y]/t[x])
        )

    pairs.append(
        dict(
            base=x,
            test=y,
            median_tps_loss_pct=statistics.median(ratios),
            per_round=ratios
        )
    )

    print(
        f"{x} -> {y}   "
        f"{statistics.median(ratios):>10.3f}%"
    )

write(
    out/'pairs.csv',
    pairs
)

print()
print('='*80)
print('[PASS] PrediCache 全部对照实验完成')
print('='*80)

print('实验目录')
print(out)

print()
print('性能及管理开销汇总')
print(out/'comparison.csv')

print()
print('插桩吞吐损失汇总')
print(out/'pairs.csv')

print()
print('诊断计数')

for r in range(1,rounds+1):
    print(
        out/f'r{r}-F/profile/summary/pre_diag.csv'
    )

print()
print('原始六种机制实验结果未修改')
print('='*80)
