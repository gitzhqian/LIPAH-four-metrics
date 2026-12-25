from pathlib import Path as P
import statistics,csv,fcntl,os
import shutil,subprocess as sp
import sys,tempfile,zipfile

repo=P.cwd()

base=P(
    '/media/zhangqian/My Passport/24ubuntu/data/'
    'tpcc-seven/2c82154752bd9edd'
)

db=base/'base-hash-w8/db'
pages=db.parent/'pages.csv'

seconds=int(os.getenv('DURATION','200'))
rounds=int(os.getenv('ROUNDS','2'))
step=20

def check(ok,msg):
    if not ok:
        raise RuntimeError(str(msg))

def run(*a,**kw):
    sp.run(a,check=True,**kw)

def read(name):
    with (s/(name+'.csv')).open() as f:
        return list(csv.DictReader(f))

def write(name,rows):
    with (out/(name+'.csv')).open(
        'w',newline=''
    ) as f:

        fields=list(dict.fromkeys(
            k for x in rows for k in x
        ))

        w=csv.DictWriter(f,fieldnames=fields)
        w.writeheader()
        w.writerows(rows)

def total(name):
    a=read(name)

    check(
        [x['scope'] for x in a]==
        ['total']+['interval']*(seconds//step)+['drain'],
        name
    )

    check(
        [int(x['window_id']) for x in a]
        ==list(range(len(a))),
        name
    )

    d={}

    for k in a[0]:
        if k in (
            'backend','frame_space',
            'scope','window_id','end_s'
        ) or '_per_' in k:
            continue

        check(
            int(a[0][k])==
            sum(int(x[k]) for x in a[1:]),
            (name,k)
        )

        # Skip total, first interval and drain.
        d[k]=sum(int(x[k]) for x in a[2:-1])

    return d

check(
    seconds>=2*step and
    seconds%step==0 and
    rounds>=1,
    '时长或轮数不正确'
)

check(
    db.is_dir() and
    pages.is_file() and
    sum(1 for _ in pages.open())>32769,
    '缺少 W8 快照'
)

lock=(base/'experiment.lock').open('a')

fcntl.flock(
    lock,
    fcntl.LOCK_EX|fcntl.LOCK_NB
)

patch=P(sp.check_output(
    ['git','rev-parse','--absolute-git-dir'],
    text=True
).strip())/'timer-v3.patch'

run('git','apply','--check','-R',patch)

out=P(tempfile.mkdtemp(
    prefix='pre-v3.',
    dir=base
))

print('='*80)
print('PrediCache Timer V3 对照实验')
print('='*80)
print('输出目录',out)
print('数据库快照',db)
print('单次执行时间',seconds)
print('轮数',rounds)
print('总实验次数',rounds*7)
print('='*80)

shutil.copy2(patch,out/'change.patch')

src=out/'build'
src.mkdir()

shutil.copytree(
    repo/'lipah',
    src/'lipah',
    ignore=shutil.ignore_patterns(
        'target','__pycache__'
    )
)

shutil.copy2(repo/'build-cost7.sh',src)

run(
    'bash',
    repo/'run-tpcc-unified.sh',
    '--prepare-lean-source',
    src,'16'
)

check(
    '|| !MEASURE_COST.load(Relaxed)' in
    (src/'lipah/src/page_access_profile.rs').read_text(),
    '构建脚本未注入开关'
)

target=out/'target'

for k in (
    'TPCC_IO_STAT_FILE',
    'LIPAH_BACKEND',
    'LIPAH_UNIFIED_SELFTEST',
    'PT_PROMOTE_PROB_DEMOTE',
    'PT_PROMOTE_PROB_NO_DEMOTE'
):
    os.environ.pop(k,None)

os.environ.update(
    CARGO_BUILD_JOBS='2',
    CARGO_TARGET_DIR=str(target),
    TPCC_WORKER_SEED='73',
    LEAN_PROFILE='full'
)

print('开始编译 PrediCache')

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
    cwd=src/'lipah'
)

exe=target/'release/tpcc_page_profile'

run(exe,'--print-profile-config')

scripts=src/'lipah/scripts'

results=[]
cross=[]
pairs=[]

order='ABDEIXY'

main=(
    'alloc mapping reference move '
    'translation validate'
).split()

for r in range(1,rounds+1):

    tps={}

    for mode in (
        order if r%2 else order[::-1]
    ):

        case=out/f'r{r}-{mode}'
        case.mkdir()

        print()
        print('='*80)
        print('开始',case)
        print('='*80)

        on='off' if mode=='A' else 'on'

        timed=mode in 'DE'

        audit={
            'I':'diag',
            'X':'cross',
            'Y':'whole'
        }.get(mode,'off')

        n=32 if mode in 'EXY' else 1

        env=dict(
            os.environ,
            TPCC_PAGE_STATS=on,
            TPCC_MANAGEMENT_TIMING=str(int(timed)),
            PT_SAMPLE=str(n),
            PT_AUDIT=audit
        )

        print('Page stats',on)
        print('Management timing',int(timed))
        print('Sampling denominator',n)
        print('Audit mode',audit)

        with tempfile.TemporaryDirectory(
            dir=out
        ) as t:

            image=P(t)/'db'

            run(
                'cp','-a',
                '--reflink=auto',
                '--sparse=always',
                db,image
            )

            for p in image.rglob('*'):
                if p.is_file():
                    with p.open('rb') as f:
                        os.fsync(f.fileno())

                        os.posix_fadvise(
                            f.fileno(),
                            0,0,
                            os.POSIX_FADV_DONTNEED
                        )

            with (case/'run.log').open('w') as log:

                run(
                    exe,
                    '--phase','run',
                    '--db-dir',image,
                    '--buffer-mib','512',
                    '--num-warehouses','8',
                    '--num-threads','3',
                    '--exec-time',str(seconds),
                    '--warmup-secs','0',
                    '--monitor-interval-s',str(step),
                    '--page-catalog',pages,
                    '--profile-dir',case/'profile',
                    env=env,
                    stdout=log,
                    stderr=sp.STDOUT
                )

        run(
            sys.executable,
            scripts/'check-native-profile.py',
            case,on
        )

        if on=='on':
            run(
                sys.executable,
                scripts/'check-four.py',
                case/'profile'
            )

        line,=[
            x for x in
            (case/'run.log').read_text().splitlines()
            if x.startswith('tpcc_config ')
        ]

        cfg=dict(
            x.split('=',1)
            for x in line.split()[1:]
        )

        for k,v in dict(
            backend='predicache',
            page_size_bytes=16384,
            warehouses=8,
            threads=3,
            buffer_mib=512,
            seed=73,
            duration_s=seconds,
            warmup_s=0
        ).items():
            check(cfg[k]==str(v),k)

        s=case/'profile/summary'

        tx=[
            x for x in read('transactions')
            if x['scope']=='interval'
        ]

        check(
            [int(x['window_id']) for x in tx]
            ==list(range(1,seconds//step+1)),
            case
        )

        commits=sum(
            int(x['commits'])
            for x in tx[1:]
        )

        aborts=sum(
            int(x[k])
            for x in tx[1:]
            for k in ('sys_aborts','user_aborts')
        )

        check(
            commits>0 and
            not any(int(x['bugs']) for x in tx),
            case
        )

        tps[mode]=commits/(seconds-step)

        row=dict(
            round=r,
            mode=mode,
            seconds=seconds,
            tps=tps[mode],
            abort_pct=100*aborts/(aborts+commits)
        )

        for file,enabled in [
            ('manage_overhead',timed),
            ('management_detail',timed),
            ('pre_diag',mode=='I')
        ]:

            check(
                (s/(file+'.csv')).exists()==enabled,
                (mode,file)
            )

        if on=='on':

            policy=read('timing-policy')[0]

            check(
                policy['model']=='timer-v3'
                and int(policy['denominator'])==n,
                policy
            )

            check(
                (int(policy['sampled_roots'])>0)
                ==(mode=='E'),
                policy
            )

            node=total('node_io')

            fixes=(
                node['internal_fixes']
                +node['leaf_fixes']
            )

            check(
                fixes==sum(total('access_method').values())
                and node['commits']==commits,
                case
            )

            row.update(
                fixes=fixes,
                reads_tx=node['page_reads']/commits,
                writes_tx=node['page_writes']/commits
            )

        if timed:

            d=total('manage_overhead')

            check(
                d['translation_cycles']>0
                and d['validate_cycles']>0
                and all(v%n==0 for v in d.values()),
                d
            )

            row.update({
                k+'_fix':d[k+'_cycles']/fixes
                for k in main
            })

            row.update(
                ticks_fix=sum(d.values())/fixes,
                address_fix=total(
                    'management_detail'
                )['direct_address_cycles']/fixes
            )

        if mode=='I':

            d=total('pre_diag')

            check(
                d['phase_switches']>0
                and d['version_checks']
                    >=d['opm_lookups']>0
                and d['coarse_ticks']
                    ==d['coarse_calls']==0,
                d
            )

            row.update(
                opm_fix=d['opm_lookups']/fixes,
                checks_fix=d['version_checks']/fixes,
                retries=d['version_retries'],
                switches_fix=d['phase_switches']/fixes
            )

        if mode in 'XY':

            names=(
                ['opm_lookup','opm_apply']
                if mode=='X'
                else [
                    'get_read',
                    'get_write',
                    'get_callback'
                ]
            )

            enough=False

            for name in names:

                d=total(name)

                a=d['coarse_n']
                b=d['fine_n']

                keys=main+(
                    'common address io latch '
                    'flight_wait retry map_wait ref_wait'
                ).split()

                inner=sum(d[k] for k in keys)

                ratios=[]

                for w in read(name)[2:-1]:

                    u=int(w['coarse_n'])
                    v=int(w['fine_n'])

                    check(
                        sum(int(w[k]) for k in keys)
                        <=int(w['fine_ticks']),
                        name
                    )

                    if min(u,v)>=100:

                        ratios.append(
                            100*(
                                int(w['fine_ticks'])*u/
                                (int(w['coarse_ticks'])*v)
                                -1
                            )
                        )

                z=dict(
                    round=r,
                    mode=mode,
                    site=name,
                    **d
                )

                if min(a,b)>0:

                    c=d['coarse_ticks']/a
                    f=d['fine_ticks']/b

                    z.update(
                        coarse_call=c,
                        fine_call=f,
                        inner_call=inner/b,
                        io_call=d['io']/b,
                        extra_pct=100*(f/c-1),
                        coverage_pct=100*inner/d['fine_ticks']
                    )

                    z['main_call']=sum(
                        d[k] for k in
                        main+['map_wait','ref_wait']
                    )/b

                    z['windows']=len(ratios)

                    if ratios:
                        z['median_extra_pct']=statistics.median(
                            ratios
                        )

                    enough|=bool(ratios) and inner>0

                    print(
                        name,a,b,
                        'coarse/fine/inner',
                        round(c,2),
                        round(f,2),
                        round(inner/b,2)
                    )

                cross.append(z)

            write('cross',cross)

            check(
                enough,
                '粗细计时样本不足'
            )

        results.append(row)

        write('comparison',results)

        print('[PASS]',row)

    for x,y in (
        'AB','AD','AE',
        'BD','BE','BI',
        'BX','BY','DE'
    ):

        pairs.append(dict(
            round=r,
            base=x,
            test=y,
            tps_loss_pct=100*(1-tps[y]/tps[x])
        ))

    write('pairs',pairs)

print()
print('='*80)
print('吞吐量对照汇总')
print('='*80)

for x,y in (
    'AB','AD','AE',
    'BD','BE','BI',
    'BX','BY','DE'
):

    values=[
        z['tps_loss_pct']
        for z in pairs
        if z['base']==x and z['test']==y
    ]

    print(
        f'{x} -> {y}  '
        f'{statistics.median(values):9.3f}%'
    )

print()
print('='*80)
print('粗粒度时间交叉验证')
print('='*80)

for z in cross:

    if 'coarse_call' not in z:
        continue

    print()
    print('Round',z['round'])
    print('Site',z['site'])
    print(
        'Coarse ticks/call',
        round(z['coarse_call'],3)
    )
    print(
        'Fine ticks/call',
        round(z['fine_call'],3)
    )
    print(
        'Inner ticks/call',
        round(z['inner_call'],3)
    )
    print(
        'Management ticks/call',
        round(z['main_call'],3)
    )
    print(
        'Extra percentage',
        round(z['extra_pct'],3)
    )
    print(
        'Coverage percentage',
        round(z['coverage_pct'],3)
    )

    if 'median_extra_pct' in z:
        print(
            'Median window extra percentage',
            round(z['median_extra_pct'],3)
        )

with zipfile.ZipFile(
    out/'audit.zip',
    'w',
    zipfile.ZIP_DEFLATED
) as z:

    for pattern in (
        '*.csv',
        '*.patch',
        'r*-*/run.log',
        'r*-*/profile/summary/*'
    ):

        for f in out.glob(pattern):

            if f.is_file():
                z.write(f,f.relative_to(out))

print()
print('='*80)
print('[PASS] PrediCache Timer V3 全部实验完成')
print('='*80)
print('实验目录')
print(out)
print()
print('性能汇总')
print(out/'comparison.csv')
print()
print('吞吐损失')
print(out/'pairs.csv')
print()
print('交叉验证')
print(out/'cross.csv')
print()
print('完整审计压缩包')
print(out/'audit.zip')
print()
print('原有六种机制实验结果未修改')
print('='*80)
