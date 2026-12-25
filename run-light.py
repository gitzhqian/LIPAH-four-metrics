from pathlib import Path as P
import os,sys,csv,shutil,subprocess as sp,tempfile,fcntl,zipfile
from statistics import geometric_mean,mean

repo=P.cwd()

base=P(
    '/media/zhangqian/My Passport/24ubuntu/data/'
    'tpcc-seven/2c82154752bd9edd'
)

secs=int(os.getenv('DURATION','200'))
rounds=int(os.getenv('ROUNDS','2'))

threads=3
step=20

features={
    'hash':'bp_clock,no_bp_hint,no_tree_hint',
    'calico':'bp_array',
    'lipah':'bp_clock',
    'predicache':'bp_predicache',
    'vmcache':'vmcache',
    'lean-swip':'lean_backend'
}

ph='alloc mapping reference move translation validate'.split()

allowed=dict(zip(
    features,
    ['14','014','01245','01345','0','025']
))

def run(*a,**kw):
    sp.run(a,check=True,**kw)

def read(f):
    with f.open() as h:
        return list(csv.DictReader(h))

def save(name,rows):

    dst=out/(name+'.csv')

    if (
        resume
        and dst.exists()
        and len(read(dst))>len(rows)
    ):
        return

    tmp=dst.with_suffix('.csv.tmp')

    with tmp.open('w',newline='') as h:

        w=csv.DictWriter(
            h,
            list(dict.fromkeys(
                k for x in rows for k in x
            ))
        )

        w.writeheader()
        w.writerows(rows)

    tmp.replace(dst)

def check(b,msg):
    if not b:
        raise ValueError(str(msg))

check(
    secs>=step*2 and secs%step==0 and rounds>0,
    '时长或轮数错误'
)

check(base.is_dir(),f'实验根目录不存在 {base}')

patch=P(
    sp.check_output(
        ['git','rev-parse','--absolute-git-dir'],
        text=True
    ).strip()
)/'light3.patch'

run('git','apply','-R','--check',patch)

lock=(base/'experiment.lock').open('a')
fcntl.flock(lock,fcntl.LOCK_EX|fcntl.LOCK_NB)

# LIGHT_BIN_V2

resume=os.getenv('LIGHT_RESUME','')

if resume:

    if resume=='auto':

        choices=[
            d for d in base.glob('light3.*')
            if (d/'lipah-r1-OFF').is_dir()
            and (d/'build/lipah/tpcc_page_profile').is_file()
            and (d/'comparison.csv').is_file()
            and not (d/'audit-light.zip').exists()
        ]

        check(
            len(choices)==1,
            ('请选择唯一续跑目录',choices)
        )

        out=choices[0]

    else:

        check(
            P(resume).name==resume
            and resume.startswith('light3.'),
            resume
        )

        out=base/resume

    check(
        (out/'change.patch').read_bytes()
        ==patch.read_bytes(),
        'LIGHT 补丁不一致'
    )

    check(
        not (out/'audit-light.zip').exists(),
        '目录中已有最终压缩包'
    )

    report=read(out/'comparison.csv')

    check(
        report and all(
            int(x['round'])<=rounds
            for x in report
        ),
        '轮数不匹配'
    )

    previous={
        f"{x['backend']}-r{x['round']}-{x['mode']}"
        for x in report
    }

    backup=P(
        tempfile.mkdtemp(
            dir=out,
            prefix='before-resume.'
        )
    )

    for f in out.glob('*.csv'):
        shutil.copy2(f,backup/f.name)

    print('='*76)
    print('断点续跑模式')
    print('原实验目录',out)
    print('已有实验记录',len(previous))
    print('原始结果备份',backup)
    print('='*76)

    for name in sorted(previous):
        print('[已有记录]',name)

else:

    out=P(
        tempfile.mkdtemp(
            dir=base,
            prefix='light3.'
        )
    )

    previous=set()

    shutil.copy2(
        patch,
        out/'change.patch'
    )

print('实验目录',out)

stage=out/'build'
lib=stage/'lipah'
bins=stage/'bin'

if not resume:

    shutil.copytree(
        repo/'lipah',
        lib,
        ignore=shutil.ignore_patterns(
            'target','__pycache__'
        )
    )

    shutil.copy2(
        repo/'build-cost7.sh',
        stage
    )

    run(
        'bash',
        repo/'run-tpcc-unified.sh',
        '--prepare-lean-source',
        stage,
        '16'
    )

bins.mkdir(exist_ok=True)

target=stage/'target'

for k in list(os.environ):
    if k.startswith((
        'TPCC_','PT_','LEAN_','LIPAH_','COST71_'
    )):
        os.environ.pop(k)

os.environ.update(
    CARGO_TARGET_DIR=str(target),
    CARGO_BUILD_JOBS='2',
    LIPAH_VM_TOUCH='0',
    LIPAH_VM_PMU='off',
    PT_AUDIT='off',
    TPCC_MANAGEMENT_TIMING='0'
)

for m,feat in features.items():

    exe=bins/m

    if not resume:

        print('编译',m)

        run(
            'cargo',
            '+nightly-2026-06-02',
            'build',
            '--locked',
            '--release',
            '--features',
            'light,16k_page,pt_profile_expand,'+feat,
            '--bin',
            'tpcc_page_profile',
            cwd=lib
        )

        shutil.copy2(
            target/'release/tpcc_page_profile',
            exe
        )

    elif not exe.exists():

        if m=='lipah':
            old=lib/'tpcc_page_profile'
        else:
            old=stage/m

        check(
            old.is_file(),
            ('未找到原可执行文件',old)
        )

        shutil.copy2(old,exe)

        print('[恢复程序]',m,exe)

    check(
        exe.is_file()
        and os.access(exe,os.X_OK),
        exe
    )

    env=dict(os.environ)

    if m=='lean-swip':
        env['LIPAH_BACKEND']=m

    info=sp.check_output(
        [exe,'--print-profile-config'],
        env=env,
        text=True
    ).split()

    check(
        'backend='+m in info
        and 'page_size_bytes=16384' in info,
        (m,info)
    )

    print('[程序检查通过]',exe)

print('='*76)
print('[PASS] 六种转换机制程序检查通过')
print('='*76)

results=[]
pairs=[]
windows=[]

def fields(s):
    return dict(k.split('=',1) for k in s.split()[1:])

def lines(key):
    return [
        fields(x)
        for x in log
        if x.startswith(key+' ')
    ]

def tab(name):
    rows=read(s/(name+'.csv'))

    check(
        [x['scope'] for x in rows]
        ==['total']+['interval']*(secs//step)+['drain'],
        name
    )

    check(
        [int(x['window_id']) for x in rows]
        ==list(range(secs//step+2)),
        name
    )

    for k in rows[0]:
        if k in (
            'backend','frame_space','scope',
            'end_s','window_id'
        ) or '_per_' in k:
            continue

        check(
            int(rows[0][k])
            ==sum(int(x[k]) for x in rows[1:]),
            (name,k)
        )

    return rows

def ratio(x,y):
    return x/y if y else ''

for m in features:

    loader='lean-swip' if m=='lean-swip' else 'hash'

    env=dict(os.environ)

    if m=='lean-swip':
        env['LIPAH_BACKEND']=m

    snap=base/f'base-{loader}-w8'

    if not snap.is_dir():

        snap=out/f'base-{loader}-w8'

        if not snap.exists():

            print('初始化数据库',loader)

            snap.mkdir()

            cmd=[
                bins/loader,
                '--db-dir',snap/'db',
                '--num-warehouses','8',
                '--buffer-mib','1024'
            ]

            run(*cmd,'--phase','load',env=env)

            run(
                *cmd,
                '--phase','catalog',
                '--page-catalog',snap/'pages.csv',
                env=env
            )

    pages=snap/'pages.csv'

    check((snap/'db').is_dir(),snap)
    check(sum(1 for _ in pages.open())>32769,pages)

    print('数据库快照',snap)

    for r in range(1,rounds+1):

        both={}

        for on in (
            [False,True] if r%2 else [True,False]
        ):

            mode='LIGHT' if on else 'OFF'

            case=out/f'{m}-r{r}-{mode}'
            reuse=(
                case/'profile/summary/transactions.csv'
            ).is_file()

            check(
                reuse or case.name not in previous,
                ('已有记录缺少原始文件',case)
            )

            print('='*76)

            if reuse:
                print('[复核已有实验]',case.name)
            else:
                print('[开始执行实验]',case.name)

            print('='*76)

            env.update(
                TPCC_PAGE_STATS='on' if on else 'off',
                LEAN_PROFILE='full' if on else 'txn',
                TPCC_WORKER_SEED=str(72+r)
            )

            if not reuse:

                if case.exists():

                    check(bool(resume),case)

                    print(
                        '[保留中断目录]',
                        backup/case.name
                    )

                    case.rename(backup/case.name)

                case.mkdir()

                with tempfile.TemporaryDirectory(dir=out) as tmp:

                    image=P(tmp)/'db'

                    run(
                        'cp',
                        '-a',
                        '--sparse=always',
                        '--reflink=auto',
                        snap/'db',
                        image
                    )

                    for f in image.rglob('*'):
                        if f.is_file():

                            with f.open('rb') as h:
                                os.fsync(h.fileno())

                                os.posix_fadvise(
                                    h.fileno(),
                                    0,
                                    0,
                                    os.POSIX_FADV_DONTNEED
                                )

                    with (case/'run.log').open('w') as h:

                        run(
                            bins/m,
                            '--phase','run',
                            '--db-dir',image,
                            '--num-warehouses','8',
                            '--buffer-mib','512',
                            '--num-threads',str(threads),
                            '--warmup-secs','0',
                            '--exec-time',str(secs),
                            '--monitor-interval-s',str(step),
                            '--page-catalog',pages,
                            '--profile-dir',case/'profile',
                            env=env,
                            stdout=h,
                            stderr=sp.STDOUT
                        )

            run(
                sys.executable,
                lib/'scripts/check-native-profile.py',
                case,
                env['TPCC_PAGE_STATS']
            )

            if on:
                run(
                    sys.executable,
                    lib/'scripts/check-four.py',
                    case/'profile'
                )

            log=(case/'run.log').read_text().splitlines()

            cfg,=lines('tpcc_config')

            for k,v in dict(
                backend=m,
                page_size_bytes=16384,
                warehouses=8,
                threads=threads,
                buffer_mib=512,
                duration_s=secs,
                seed=72+r,
                warmup_s=0
            ).items():
                check(cfg[k]==str(v),k)

            mt,=lines('tpcc_metrics')

            s=case/'profile/summary'

            check(
                (s/'light.csv').exists()==on
                and not (s/'manage_overhead.csv').exists(),
                case
            )

            tx=read(s/'transactions.csv')
            lat=lines('tpcc_window_latency')
            cpu=read(case/'profile/cpu.csv')

            check(
                len(cpu)==secs//step==len(tx)-1==len(lat)-1,
                case
            )

            if on:

                ev,node,path=map(
                    tab,
                    ['light','node_io','access_method']
                )

                if m=='predicache':

                    pc=tab('pre_counts')[0]

                    check(
                        ev[0]['move']==pc['moved']
                        and ev[0]['translation']==pc['opm'],
                        pc
                    )

                    check(
                        int(ev[0]['validate'])
                        ==int(pc['predict'])+int(pc['versions']),
                        'PrediCache Validate mismatch'
                    )

                for e in ev:
                    z=lambda k:int(e[k])

                    if m=='predicache':
                        check(
                            z('pre_displace_home')<=z('pre_displace')
                            and z('move')==
                            z('pre_displace')+
                            z('pre_promote_free')+
                            2*z('pre_swap')
                            and z('pre_copies')==
                            z('move')+z('pre_swap'),
                            case
                        )

                    if m=='vmcache':
                        check(
                            z('move')==0
                            and z('alloc')==
                            z('vm_meta_alloc')+z('vm_discard'),
                            case
                        )
                for i,k in enumerate(ph):

                    if str(i) not in allowed[m]:
                        check(
                            int(ev[0][k])==0,
                            (m,k)
                        )

            key=dict(
                backend=m,
                round=r,
                mode=mode
            )

            def metrics(i,c,ns):

                a=dict(
                    commits=c,
                    process_cpu_ns=ns,
                    cpu_ns_request=ratio(ns,c)
                )

                if on:

                    n=node[i]
                    e=ev[i]

                    fix=(
                        int(n['internal_fixes'])
                        +int(n['leaf_fixes'])
                    )

                    check(
                        fix==sum(
                            int(v)
                            for k,v in path[i].items()
                            if k.startswith('path_')
                        )
                        and int(n['commits'])==c,
                        (m,i,'fix or commit mismatch')
                    )

                    a.update(
                        fixes=fix,
                        fix_request=ratio(fix,c),
                        cpu_ns_fix=ratio(ns,fix)
                    )

                    for k in (
                        'internal_fixes',
                        'leaf_fixes',
                        'page_reads',
                        'page_writes'
                    ):
                        a[k+'_request']=ratio(int(n[k]),c)

                    for j,k in enumerate(ph):

                        a[k+'_1kfix']=(
                            ratio(1000*int(e[k]),fix)
                            if str(j) in allowed[m]
                            else 'NA'
                        )

                    for k in [
                        'dir_probe',
                        'segment_switch',
                        'flight_lookup',
                        'vm_discard'
                    ]:
                        a[k+'_1kfix']=ratio(
                            1000*int(e[k]),fix
                        )

                    a['slow_us_request']=ratio(
                        sum(
                            int(e[k])
                            for k in e
                            if k.endswith('_ns')
                        ),
                        1000*c
                    )

                    for k in e:

                        if k.endswith('_ns'):
                            a[k[:-3]+'_us_request']=ratio(
                                int(e[k]),1000*c
                            )

                return a

            for i,u in enumerate(cpu,1):

                t=tx[i-1]
                v=lat[i-1]
                c=int(t['commits'])

                check(
                    all(
                        int(z['window_id'])==i
                        for z in [u,t,v]
                    )
                    and c==int(v['commits']),
                    i
                )

                windows.append(
                    dict(
                        **key,
                        window=i,
                        end_s=i*step,
                        tps=c/step,
                        avg_us=v['avg_latency_us'],
                        sample_s=int(u['wall_ns'])/1e9,
                        p99_us=v['p99_latency_us'],
                        **metrics(
                            i,c,int(u['process_cpu_ns'])
                        )
                    )
                )

            c=int(mt['commits'])

            check(c>0,(m,'no commits'))

            ns,=[
                int(x.split('=')[1])
                for x in log
                if x.startswith('light_process_cpu_ns=')
            ]

            a=dict(
                **key,
                tps=float(mt['throughput_ops_s']),
                avg_us=float(mt['avg_latency_us']),
                p99_us=int(mt['p99_latency_us']),
                elapsed_s=mt['elapsed_s'],
                sys_aborts=mt['sys_aborts'],
                user_aborts=mt['user_aborts'],
                abort_pct=100*(
                    1-c/(
                        c
                        +int(mt['sys_aborts'])
                        +int(mt['user_aborts'])
                    )
                ),
                steady_tps=sum(
                    int(t['commits'])
                    for t in tx[1:-1]
                )/(secs-step),
                **metrics(0,c,ns)
            )

            pm=[
                x.split()[1:]
                for x in log
                if x.startswith('light_pmu ')
            ]

            check(len(pm)==threads,pm)

            for k,col in zip(
                (
                    'cycles',
                    'instructions',
                    'llc_read_miss',
                    'dtlb_read_miss'
                ),
                zip(*pm)
            ):

                if 'NA' in col:
                    a[k+'_request']='NA'

                else:

                    value=sum(map(int,col))

                    a[k+'_request']=value/c

                    if on:
                        a[k+'_fix']=ratio(
                            value,a['fixes']
                        )

            both[on]=a

            results.append(a)

            save('comparison',results)
            save('windows',windows)

            print('[数据校验通过]',m,mode)

            print(
                'TPS %.3f  稳定窗口 TPS %.3f'
                % (a['tps'],a['steady_tps'])
            )

            print(
                '平均延迟 %.3f us  P99 %.3f us'
                % (a['avg_us'],a['p99_us'])
            )

            print(
                '中止率 %.3f%%  CPU %.3f us/commit'
                % (
                    a['abort_pct'],
                    a['cpu_ns_request']/1000
                )
            )

            if on:

                print(
                    'Fix/commit %.3f  Read/commit %.3f  Write/commit %.3f'
                    % (
                        a['fix_request'],
                        a['page_reads_request'],
                        a['page_writes_request']
                    )
                )

                print(
                    '慢路径累计 %.3f us/commit'
                    % a['slow_us_request']
                )

        x,y=both[False],both[True]

        check(
            x['steady_tps']>0 and y['steady_tps']>0,
            (m,'no steady commits')
        )

        pair=dict(
            backend=m,
            round=r,
            loss_pct=100*(1-y['tps']/x['tps']),
            steady_loss_pct=100*(
                1-y['steady_tps']/x['steady_tps']
            ),
            avg_extra_pct=100*(
                y['avg_us']/x['avg_us']-1
            ),
            p99_extra_pct=100*(
                y['p99_us']/x['p99_us']-1
            ),
            cpu_extra_pct=100*(
                y['cpu_ns_request']
                /x['cpu_ns_request']-1
            )
        )

        pairs.append(pair)

        print('-'*80)

        print(
            '%s 第 %d 轮 吞吐损失 %.3f%% CPU增幅 %.3f%%'
            % (
                m,r,
                pair['loss_pct'],
                pair['cpu_extra_pct']
            )
        )

        print('-'*80)

        save('pairs',pairs)

summary=[]

print('='*80)
print('LIGHT1 对照实验汇总')
print('='*80)

for m in features:

    rows=[
        x for x in results
        if x['backend']==m
    ]

    q=[
        x for x in pairs
        if x['backend']==m
    ]

    losses=[x['loss_pct'] for x in q]

    a=dict(
        backend=m,
        rounds=len(q),
        min_loss_pct=min(losses),
        max_loss_pct=max(losses)
    )

    for k in [
        'tps',
        'steady_tps',
        'avg_us',
        'p99_us',
        'cpu_ns_request'
    ]:

        for mode in ['OFF','LIGHT']:

            a[mode+'_'+k]=mean(
                x[k] for x in rows
                if x['mode']==mode
            )

    for k in [
        'loss_pct',
        'steady_loss_pct',
        'cpu_extra_pct'
    ]:

        sign=1 if k=='cpu_extra_pct' else -1

        a[k]=100*sign*(
            geometric_mean(
                1+sign*x[k]/100
                for x in q
            )-1
        )

    summary.append(a)

    print(
        '%-14s OFF %9.2f LIGHT %9.2f 损失 %8.3f%% CPU增幅 %8.3f%%'
        % (
            m,
            a['OFF_tps'],
            a['LIGHT_tps'],
            a['loss_pct'],
            a['cpu_extra_pct']
        )
    )

save('summary',summary)

with zipfile.ZipFile(
    out/'audit-light.zip',
    'w',
    zipfile.ZIP_DEFLATED
) as z:

    for pat in [
        '*.csv',
        '*.patch',
        '*-r*-*/run.log',
        '*-r*-*/profile/*.csv',
        '*-r*-*/profile/summary/*'
    ]:

        for f in out.glob(pat):

            if f.is_file():
                z.write(f,f.relative_to(out))

    z.write(__file__,'run-light.py')

print('='*80)
print('[PASS] 六种机制 OFF LIGHT 全部对照实验完成')
print('='*80)
print('结果目录',out)
print('汇总结果',out/'summary.csv')
print('详细结果',out/'comparison.csv')
print('配对结果',out/'pairs.csv')
print('窗口结果',out/'windows.csv')
print('完整审计包',out/'audit-light.zip')
print('='*80)
