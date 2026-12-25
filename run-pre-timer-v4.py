from pathlib import Path as P
import os,sys,csv,fcntl,shutil,tempfile,zipfile,statistics as st,subprocess as sp
repo=P.cwd()
base=P('/media/zhangqian/My Passport/24ubuntu/data/tpcc-seven/2c82154752bd9edd')
db=base/'base-hash-w8/db'
pages=db.parent/'pages.csv'
seconds=int(os.getenv('DURATION','200'))
rounds=int(os.getenv('ROUNDS','2'))
step=20
def check(ok,k):
    if not ok:raise RuntimeError(str(k))
def run(*a,**kw):sp.run(a,check=True,**kw)
def read(p):
    with p.open() as f:return list(csv.DictReader(f))
def write(name,a):
    with (out/(name+'.csv')).open('w',newline='') as f:
        w=csv.DictWriter(f,list(dict.fromkeys(k for x in a for k in x)))
        w.writeheader()
        w.writerows(a)
def total(name):
    a=read(s/(name+'.csv'))
    check([x['scope'] for x in a]==['total']+['interval']*(seconds//step)+['drain'],name)
    check([int(x['window_id']) for x in a]==list(range(len(a))),name)
    d={}
    for k in a[0]:
        if k in ('backend','scope','window_id','end_s','frame_space') or '_per_' in k:continue
        check(int(a[0][k])==sum(int(x[k]) for x in a[1:]),k)
        d[k]=sum(int(x[k]) for x in a[2:-1])
    return d
check(seconds>=step*2 and seconds%step==0 and rounds>0,'时长或轮数错误')
check(db.is_dir() and sum(1 for _ in pages.open())>32769,'W8 快照异常')
lock=(base/'experiment.lock').open('a')
fcntl.flock(lock,fcntl.LOCK_EX|fcntl.LOCK_NB)
patch=P(sp.check_output(['git','rev-parse','--absolute-git-dir'],text=True).strip())/'timer-v4.patch'
run('git','apply','--check','-R',patch)
out=P(tempfile.mkdtemp(prefix='pre-v4.',dir=base))
print('输出目录',out)
shutil.copy2(patch,out/'change.patch')
src=out/'build'
lib=src/'lipah'
shutil.copytree(repo/'lipah',lib,ignore=shutil.ignore_patterns('target','__pycache__'))
shutil.copy2(repo/'build-cost7.sh',src)
run('bash',repo/'run-tpcc-unified.sh','--prepare-lean-source',src,'16')
target=out/'target'
for k in ('TPCC_IO_STAT_FILE','LIPAH_BACKEND','LIPAH_UNIFIED_SELFTEST','PT_PROMOTE_PROB_DEMOTE','PT_PROMOTE_PROB_NO_DEMOTE','PT_CALIBRATE'):
    os.environ.pop(k,None)
os.environ.update(CARGO_BUILD_JOBS='2',CARGO_TARGET_DIR=str(target),TPCC_WORKER_SEED='73')
def build(name):
    run('cargo','+nightly-2026-06-02','build','--release','--locked','--features',
        '16k_page,pt_profile_expand,pt_page_access,bp_predicache,no_tree_hint',
        '--bin','tpcc_page_profile',cwd=lib)
    shutil.copy2(target/'release/tpcc_page_profile',out/name)
    run(out/name,'--print-profile-config')
p=lib/'src/page_access_profile.rs'
orig=p.read_text()
check('|| !MEASURE_COST.load(Relaxed)' in orig,'未注入开关')
a=orig.index('    pub fn time_phase(p: Phase)')
j=orig.index('    impl Drop for PhaseScope',a)
ref=orig[:a]+'    pub fn time_phase(_:Phase)->PhaseScope{PhaseScope::Off}\n'+orig[j:]
check(ref.count('let fine=x & n !=0;')==1,'交叉验证版本错误')
try:
    p.write_text(ref.replace('let fine=x & n !=0;','if x & n !=0{return Opm(None)} let fine=false;'))
    build('ref')
finally:p.write_text(orig)
build('pre')
cal=out/'calibration.csv'
with cal.open('w') as f:
    run(out/'pre',env=dict(os.environ,PT_CALIBRATE='1'),stdout=f)
batches=read(cal)[2:]
check(len(batches)==30,'校准批次')
print('='*80)
print('空计时器校准结果')
print('='*80)
print('校准中位数',{k:round(st.median(float(x[k]) for x in batches),2)
      for k in batches[0] if k!='batch'})
ph='alloc mapping reference move translation validate'.split()
results=[];cross=[];pairs=[]
order='ABDSICXY'
for r in range(1,rounds+1):
    rates={}
    for m in (order if r%2 else order[::-1]):
        case=out/f'r{r}-{m}'
        case.mkdir()
        print('='*80)
        print('开始',case)
        print('='*80)
        on='off' if m=='A' else 'on'
        timing=m in 'DS'
        n=32 if m in 'SCXY' else 1
        env=dict(os.environ,TPCC_PAGE_STATS=on,TPCC_MANAGEMENT_TIMING=str(int(timing)),
                 PT_TIMER='single' if m=='S' else 'full',PT_SAMPLE=str(n),
                 PT_AUDIT={'I':'diag','X':'cross','C':'cross','Y':'whole'}.get(m,'off'))
        with tempfile.TemporaryDirectory(dir=out) as t:
            image=P(t)/'db'
            run('cp','-a','--reflink=auto','--sparse=always',db,image)
            for f in image.rglob('*'):
                if f.is_file():
                    with f.open('rb') as h:
                        os.fsync(h.fileno())
                        os.posix_fadvise(h.fileno(),0,0,os.POSIX_FADV_DONTNEED)
            with (case/'run.log').open('w') as log:
                run(out/('ref' if m=='C' else 'pre'),'--phase','run','--db-dir',image,
                    '--buffer-mib','512','--num-warehouses','8','--num-threads','3',
                    '--exec-time',str(seconds),'--warmup-secs','0','--monitor-interval-s',str(step),
                    '--page-catalog',pages,'--profile-dir',case/'profile',env=env,stdout=log,stderr=sp.STDOUT)
        run(sys.executable,lib/'scripts/check-native-profile.py',case,on)
        if m!='A':run(sys.executable,lib/'scripts/check-four.py',case/'profile')
        line,=[x for x in (case/'run.log').read_text().splitlines() if x.startswith('tpcc_config ')]
        cfg=dict(x.split('=',1) for x in line.split()[1:])
        for k,v in dict(backend='predicache',page_size_bytes=16384,warehouses=8,threads=3,
                        buffer_mib=512,seed=73,duration_s=seconds,warmup_s=0).items():check(cfg[k]==str(v),k)
        s=case/'profile/summary'
        tx=[x for x in read(s/'transactions.csv') if x['scope']=='interval']
        check([int(x['window_id']) for x in tx]==list(range(1,seconds//step+1)),case)
        c=sum(int(x['commits']) for x in tx[1:])
        abort=sum(int(x[k]) for x in tx[1:] for k in ('sys_aborts','user_aborts'))
        rates[m]=c/(seconds-step)
        z=dict(round=r,mode=m,tps=rates[m],abort_pct=100*abort/(abort+c))
        for k,flag in [('manage_overhead',timing),('management_detail',timing),
                       ('phase_samples',m=='S'),('pre_diag',m=='I')]:
            check((s/(k+'.csv')).exists()==flag,k)
        if m!='A':
            pol=read(s/'timing-policy.csv')[0]
            check(pol['model']=='timer-v4' and int(pol['denominator'])==n and
                  int(pol['weight'])==(192 if m=='S' else 1),pol)
            node=total('node_io')
            f=node['leaf_fixes']+node['internal_fixes']
            check(f==sum(total('access_method').values()) and node['commits']==c,case)
            z.update(fixes=f,reads_tx=node['page_reads']/c,writes_tx=node['page_writes']/c)
        if timing:
            d=total('manage_overhead')
            z.update({k+'_fix':d[k+'_cycles']/f for k in ph})
            z['ticks_fix']=sum(d.values())/f
            if m=='S':
                samples=total('phase_samples')
                check(all(v%192==0 for v in d.values()),d)
                for k in ph:
                    u,h,l=[samples[prefix+'_'+k] for prefix in ('n','hit','spans')]
                    check(u>=h and l>=h and (h>0)==(d[k+'_cycles']>0),k)
                    z['hits_'+k]=h
                    z['spans_'+k]=l
        if m=='I':
            d=total('pre_diag')
            check(d['phase_switches']>0 and d['coarse_ticks']==0,d)
            z.update(opm_fix=d['opm_lookups']/f,checks_fix=d['version_checks']/f,
                     retries=d['version_retries'],switches_fix=d['phase_switches']/f)
        if m in 'CXY':
            ok=False
            sites=['get_read','get_write','get_callback'] if m=='Y' else ['opm_apply','opm_lookup']
            for site in sites:
                d=total(site)
                check(sum(d['n_'+k] for k in ph)==d['fine_n'] and
                      sum(d['outer_'+k] for k in ph)==d['fine_ticks'],site)
                row=dict(round=r,mode=m,site=site,**d)
                if m=='C':check(d['fine_n']==0,d)
                pct=[]
                for w in read(s/(site+'.csv'))[2:-1]:
                    def clean(side,k):
                        return int(w[side+'_'+k])-int(w[side[0]+'_io_'+k])
                    a,b=[clean(i,'n') for i in ('coarse','fine')]
                    if min(a,b)>=100:
                        pct.append(100*(clean('fine','ticks')*a/(clean('coarse','ticks')*b)-1))
                if pct:row['median_no_io_pct']=st.median(pct)
                for tag in ('all','no_io','io'):
                    def part(side,x):
                        t=d[side+'_'+x];io=d[side[0]+'_io_'+x]
                        return t if tag=='all' else io if tag=='io' else t-io
                    a,b=[part(j,'n') for j in ('coarse','fine')]
                    if a<100:continue
                    v=part('coarse','ticks')/a
                    row[tag+'_coarse']=v
                    if m=='C':ok=True;continue
                    if b<100:continue
                    w=part('fine','ticks')/b
                    row[tag+'_fine']=w
                    row[tag+'_extra_pct']=100*(w/v-1)
                    ok=True
                for k in ph:
                    if d['n_'+k]:
                        ticks=d[k]+d.get({'mapping':'map_wait','reference':'ref_wait'}.get(k,''),0)
                        check(ticks<=d['outer_'+k] and d['hit_'+k]<=d['n_'+k],k)
                        row[k+'_call']=ticks/d['n_'+k]
                if m=='X' and site=='opm_apply':
                    check(d['hit_translation']>0 and d['hit_validate']>0 and
                          d['n_translation']+d['n_validate']==d['fine_n'],site)
                    if abs(row.get('no_io_extra_pct',100))>10:
                        print('警告 OPM 粗细差异超出 10%，请勿直接采用绝对值')
                cross.append(row)
                print(site,row.get('all_coarse'),row.get('all_fine'),row.get('no_io_extra_pct'))
            write('cross',cross)
            check(ok,'有效样本不足')
        results.append(z)
        write('comparison',results)
        print('[PASS]',z)
    for x,y in ('AB','AD','AS','BD','BS','BI','BC','BX','BY','DS'):
        pairs.append(dict(round=r,base=x,test=y,tps_loss_pct=100*(1-rates[y]/rates[x])))
    write('pairs',pairs)
with zipfile.ZipFile(out/'audit-v4.zip','w',zipfile.ZIP_DEFLATED) as z:
    for pattern in ('*.csv','*.patch','r*-*/run.log','r*-*/profile/summary/*'):
        for f in out.glob(pattern):
            if f.is_file():z.write(f,f.relative_to(out))
print('='*80)
print('[PASS] PrediCache Timer V4 全部对照实验完成')
print('='*80)
print('实验目录',out)
print('性能汇总',out/'comparison.csv')
print('吞吐变化',out/'pairs.csv')
print('计时校准',out/'calibration.csv')
print('交叉验证',out/'cross.csv')
print('完整审计压缩包',out/'audit-v4.zip')
print('='*80)
