python3 -B - <<'PY'
import subprocess as sp,difflib,re
from pathlib import Path as P

def git(*args):
    return sp.check_output(
        ['git',*args],text=True
    ).strip()

if P.cwd()!=P(git('rev-parse','--show-toplevel')):
    raise SystemExit('请在仓库根目录执行')

b=P(git('rev-parse','--absolute-git-dir'))/'light1.patch'

src=P('lipah/src')
p=src/'page_access_profile.rs'

print('='*76)
print('LIGHT1 六种转换机制统计框架兼容修正版')
print('='*76)

if '// LIGHT1' in p.read_text():
    git('apply','-R','--check',str(b))
    print('[PASS] LIGHT1 已安装')
    raise SystemExit

if (
    '// TIMER_V4' not in p.read_text()
    or 'measure_cost: bool' in p.read_text()
):
    raise SystemExit('当前源码不是预期的 TIMER_V4 原始版本，未写入')

s={}

def edit(f,a,v,n=1):
    t=s.get(f,f.read_text())

    if t.count(a)!=n:
        print('='*76)
        print('匹配失败',f)
        print('目标',repr(a))
        print('预期',n,'实际',t.count(a))
        print('未写入任何源码')
        raise SystemExit(1)

    s[f]=t.replace(a,v)

def e(*a):
    edit(p,*a)

edit(
    P('lipah/Cargo.toml'),
    '[features]',
    '[features]\nlight = ["pt_page_access"]'
)

e('const N:usize=END+36;',r'''// LIGHT1
    const L:usize=END+36;
    const N:usize=L+28;

    static WIN:std::sync::atomic::AtomicUsize=
        std::sync::atomic::AtomicUsize::new(0);

    thread_local!{
        static BUSY:Cell<bool>=const{Cell::new(false)};
    }

    #[inline(always)]
    pub fn light(i:usize){
        if cfg!(feature="light") && measuring(){
            inc(L+i,1)
        }
    }

    pub fn slow(i:usize)->PhaseScope {
        if !measuring() || BUSY.with(|v|v.replace(true)){
            return PhaseScope::Off
        }

        PhaseScope::Slow(i,Instant::now())
    }

    #[cfg(feature="light")]
    pub fn time_phase(_:Phase)->PhaseScope {
        PhaseScope::Off
    }

    #[cfg(feature="light")]
    pub fn wait(w:Wait)->PhaseScope {
        note_wait_only();
        slow(w as usize)
    }

    fn cpu()->u64 {
        let mut t=libc::timespec{
            tv_sec:0,
            tv_nsec:0
        };

        assert_eq!(
            unsafe{
                libc::clock_gettime(
                    libc::CLOCK_PROCESS_CPUTIME_ID,
                    &mut t
                )
            },0
        );

        t.tv_sec as u64*1_000_000_000+t.tv_nsec as u64
    }

    type Trace=Vec<(u64,u64)>;

    static JOB:Mutex<Option<(
        mpsc::Sender<()>,
        std::thread::JoinHandle<Trace>
    )>>=Mutex::new(None);

    fn watch(r:&'static Run,epoch:Instant){

        if !cfg!(feature="light"){
            return
        }

        let (send,rx)=mpsc::channel();

        let mut v=vec![(0,cpu())];

        let h=std::thread::spawn(move||{

            for i in 1..=r.n {

                let due=epoch+
                    Duration::from_secs(i as u64*r.step);

                if rx.recv_timeout(
                    due.saturating_duration_since(
                        Instant::now()
                    )
                ).is_ok(){
                    return v
                }

                if r.continuous{
                    WIN.store(i,Relaxed)
                }

                v.push((
                    epoch.elapsed().as_nanos() as u64,
                    cpu()
                ));
            }

            v
        });

        *JOB.lock().unwrap()=Some((send,h))
    }

    fn finish_cpu(){

        if let Some((send,h))=JOB.lock().unwrap().take(){

            let end=cpu();

            let _=send.send(());

            let v=h.join().unwrap();

            let r=RUN.get().unwrap();

            let mut out=File::create(
                r.dir.join("cpu.csv")
            ).unwrap();

            writeln!(
                out,
                "window_id,wall_ns,process_cpu_ns"
            ).unwrap();

            for (i,w) in v.windows(2).enumerate(){

                writeln!(
                    out,
                    "{},{},{}",
                    i+1,
                    w[1].0-w[0].0,
                    w[1].1-w[0].1
                ).unwrap()
            }

            println!(
                "light_process_cpu_ns={}",
                end-v[0].1
            );
        }
    }

    pub struct Pmu(Vec<i32>);

    pub fn pmu()->Pmu {

        let mut v=Vec::new();

        if configured() {

            for (ty,ev) in [
                (0u64,0u64),
                (0,1),
                (3,65538),
                (3,65539)
            ]{

                let mut a=[0u64;8];

                a[0]=(64<<32)|ty;
                a[1]=ev;
                a[4]=3;
                a[5]=96;

                let fd=unsafe{
                    libc::syscall(
                        libc::SYS_perf_event_open,
                        a.as_ptr(),
                        0i32,
                        -1i32,
                        -1i32,
                        0u64
                    )
                } as i32;

                v.push(fd)
            }
        }

        Pmu(v)
    }

    impl Drop for Pmu{

        fn drop(&mut self){

            if self.0.is_empty(){
                return
            }

            let mut line=String::new();

            for fd in self.0.drain(..){

                let mut v=[0u64;3];

                if fd>=0 {

                    unsafe{

                        if libc::read(
                            fd,
                            v.as_mut_ptr().cast(),
                            24
                        )!=24 {
                            v=[0;3]
                        }

                        libc::close(fd);
                    }
                }

                if v[2]>0 && v[2]<=v[1] {

                    line+=&format!(
                        " {:.0}",
                        v[0] as f64
                        *v[1] as f64
                        /v[2] as f64
                    )

                }else{
                    line+=" NA"
                }
            }

            println!("light_pmu{line}")
        }
    }''')

print('[OK] 线程本地事件计数')
print('[OK] CPU 与 PMU 监视器')
print('[OK] 独立统计窗口')

e(
    '    pub fn pre_event(_:usize) {}',
    '    pub fn pre_event(_:usize) {}\n    pub fn light(_:usize) {}'
)

e(
    '    time_phase(Phase::MapWait)',
    '    #[cfg(feature="light")] {slow(7)}\n'
    '    #[cfg(not(feature="light"))] time_phase(Phase::MapWait)'
)

e(
    '    pub enum PhaseScope { Off, Skipped, Timed(Option<Phase>) }',
    '    pub enum PhaseScope { Off, Skipped, Timed(Option<Phase>), Slow(usize,Instant) }'
)

e(
    '                Self::Skipped=>',
    r'''                Self::Slow(i,t)=>{
                    let ns=t.elapsed().as_nanos() as u64;
                    BUSY.with(|v|v.set(false));
                    pair(L+10+*i,L+19+*i,ns)
                }
                Self::Skipped=>'''
)

for k in (
    'pub fn time_phase(p: Phase) -> PhaseScope {',
    'pub fn wait(reason: Wait) -> PhaseScope {'
):
    e(
        '    '+k,
        '    #[cfg(not(feature="light"))]\n    '+k
    )

e(
    '        if DIAG.load(Relaxed) && measuring(){',
    '        if (cfg!(feature="light") || DIAG.load(Relaxed)) && measuring(){'
)

e(
    'if !COARSE.load(Relaxed) || !measuring()',
    'if cfg!(feature="light") || !COARSE.load(Relaxed) || !measuring()'
)

e(
    'let single=policy==',
    'let single=!cfg!(feature="light") && policy=='
)

e(
    '        if mode!="off" {',
    '        if cfg!(feature="light"){assert_eq!(mode,"off")}\n'
    '        if mode!="off" {'
)

e(
    '            self.clock.get().map_or',
    '            if cfg!(feature="light"){return WIN.load(Relaxed)}\n'
    '            self.clock.get().map_or'
)

e(
    'start_space(r, Instant::now());',
    'let now=Instant::now();watch(r,now);start_space(r,now);'
)

e(
    '            start_space(r, *r.clock',
    '            watch(r,*r.clock.get().unwrap());\n'
    '            start_space(r, *r.clock'
)

e(
    '        stop_space();',
    '        finish_cpu();\n        stop_space();'
)

print('[OK] 取消高频嵌套计时')
print('[OK] 慢路径防重复计时')

e(
    '            row[counter(Phase::Mapping)] +=',
    '''            if cfg!(feature="light") {
                row[L+3]+=row[D+7];
                row[L+4]+=row[D+2];
                row[L+5]+=row[D]+row[D+3];
            }
            row[counter(Phase::Mapping)] +='''
)

wait='lock read flight free version write retry map txn'.split()

fields=(
    'alloc,mapping,reference,move,translation,validate,'
    'dir_probe,segment_switch,flight_lookup,vm_discard'
)

fields+=','+','.join(
    x+'_'+y for y in ['n','ns'] for x in wait
)

e(
    '            ("opm_lookup",',
    f'''            ("light","{fields}",L,N),
            ("pre_counts","predict,hit,opm,versions,retries,fallback,promote_attempt,moved,switches,relookup",D,D+10),
            ("opm_lookup",'''
)

e('",END,N),','",END,L),')

e(
    '            if name == "management_detail"\n',
    '''            if name=="light" && !cfg!(feature="light"){continue}
            if name=="pre_counts" && !(cfg!(feature="light") && r.backend=="predicache"){continue}
            if cfg!(feature="light") && name=="pre_diag"{
                fs::write(dir.join("light-model"),"light1")?;
                continue
            }
            if name == "management_detail"
'''
)

e(
    '                && sum[DETAIL_START..NODE].iter().all(|&x| x == 0)\n        {',
    '                && !cfg!(feature="light") && sum[DETAIL_START..NODE].iter().all(|&x| x == 0)\n        {'
)

e(
    '            if name == "hint_usage" &&',
    '            if cfg!(feature="light") && name=="manage_overhead"{continue}\n'
    '            if name == "hint_usage" &&'
)

print('[OK] LIGHT CSV')
print('[OK] PrediCache 诊断计数')

e(
    '        fn phase_accounting() {',
    '''        #[cfg(feature="light")]
        fn light_accounting(){

            let dir=std::env::temp_dir().join(
                format!("light-{}",std::process::id())
            );

            let cat=dir.with_extension("csv");

            fs::write(
                &cat,
                "store,pid,role,rank\\n1,2,primary_leaf,1\\n"
            ).unwrap();

            configure(
                &dir,"test","test",&cat,2,2,None
            ).unwrap();

            start();

            std::thread::scope(|s|{

                for _ in 0..4 {

                    s.spawn(||{

                        let _a=time_phase(Phase::Translation);

                        assert!(matches!(_a,PhaseScope::Off));

                        for _ in 0..10000 {
                            light(4)
                        }

                        let _outer=wait(Wait::ReadIo);
                        let _inner=wait(Wait::Lock);
                    });
                }
            });

            stop();

            let workers=RUN.get().unwrap()
                .workers.lock().unwrap();

            assert_eq!(workers.len(),4);

            for w in workers.iter(){

                assert_eq!(w[0][L+4].load(Relaxed),10000);
                assert_eq!(w[0][L+11].load(Relaxed),1);
                assert_eq!(w[0][L+10].load(Relaxed),0);
            }

            fs::remove_dir_all(dir).unwrap();
            fs::remove_file(cat).unwrap();
        }

        #[test]
        #[cfg(not(feature="light"))]
        fn phase_accounting() {'''
)

print('[OK] 线程本地计数单元测试')

f=src/'bin/ycsb.rs'

edit(
    f,
    '    let requests = histogram.len();',
    '''    let requests = histogram.len();
    #[cfg(feature="light")]
    if pt::collecting_page_details(){
        pt::TPCC_COMMITS.set(requests).unwrap();
    }'''
)

for name in ['tpcc','ycsb']:

    f=src/name/'txn_utils.rs'

    for a,v in [
        (
            'while flag.load(Ordering::Acquire) {',
            'let _pmu=crate::page_access_profile::pmu();'
        ),
        (
            'std::thread::sleep(Duration::from_nanos(',
            'let _backoff=crate::page_access_profile::slow(8);'
        )
    ]:
        edit(
            f,a,
            '#[cfg(feature="light")] '+v+'\n        '+a
        )

print('[OK] TPC-C 与 YCSB 公共事务统计')

def mark(file,table):

    f=src/(file+'.rs')

    for i,terms in table.items():

        for item in terms:

            n,key=(
                item if isinstance(item,tuple)
                else (1,item)
            )

            call='crate::page_access_profile::light('+str(i)+'); '

            edit(f,key,call+key,n)

    print('[OK]',f)

mark('bp/buffer_pool_clock',{
    4:[
        'let _directory = pt::time_phase(pt::Phase::Mapping);',
        'let directory = pt::time_phase(pt::Phase::Mapping);'
    ],
    1:[
        'entry.insert(LOADING);',
        'directory_entry(&pages, key.page_id).insert(frame);',
        'e.remove(); true',
        'let _mapping = pt::time_phase(pt::Phase::Mapping);'
    ],
    5:[
        (4,'let frame_id = key.frame_id();')
    ]
})

mark('bp/array_page_map',{
    0:[
        'Arc::new(Segment {\n                        slots:'
    ],
    1:[
        'segment[index].store(frame',
        'segment[index].compare_exchange(EMPTY,',
        'segment[index].compare_exchange(frame,'
    ],
    4:[
        'let _cost_translation ='
    ],
    6:[
        'let segment = Arc::clone(directory_get',
        'let entry = directory_entry'
    ],
    7:[
        '*cache.borrow_mut() = Some(CachedSegment'
    ]
})

mark('bp/optimistic_page_map',{
    0:[
        (2,'Owned::new(ChainNode {\n                        key,'),
        'guard.defer_destroy(head);',
        'guard.defer_destroy(current);'
    ],
    1:[
        'let _cost_mappinginsert =',
        'let _mapping=pt::time_phase(pt::Phase::Mapping);',
        'let _cost_mappingremove ='
    ]
})

mark('bp/vmcache',{
    0:[
        'let _alloc = pt::time_phase(pt::Phase::Alloc);'
    ],
    9:[
        (2,'let ret = unsafe {\n                madvise(')
    ],
    3:[
        'assert!(self.resident_set.remove(index as u64));'
    ]
})

# Match real operations instead of obsolete timer guards.

def inject(file,regex,code,n=1):

    f=src/(file+'.rs')

    t=s.get(f,f.read_text())

    hits=list(re.finditer(regex,t,re.M))

    expected=[n] if type(n)==int else n

    if len(hits) not in expected:

        print('='*76)
        print('匹配失败',f)
        print('目标表达式',regex)
        print('实际',len(hits),'预期',n)
        print('相关源码如下')
        print('-'*76)

        for j,line in enumerate(t.splitlines(),1):

            if re.search(
                r'read_edge|flights|flight =|page_key\(|'
                r'version.load|hint_check|stale =|'
                r'set_sibling_address|self.pin\(|'
                r'set_edge|native_position|FRAME_MASK',
                line
            ):
                print(j,line.strip()[:180])

        print('-'*76)
        print('未写入任何源码')

        raise SystemExit(1)

    s[f]=re.sub(
        regex,
        lambda m:code.replace('@',m[0]),
        t,
        flags=re.M
    )

def before(file,i,regex,n=1):

    inject(
        file,
        regex,
        'crate::page_access_profile::light(%d); @'%i,
        n
    )

print('='*76)
print('检查 Lean-swip 实际操作位置')
print('='*76)

pool='bp/lean/pool'

before(
    pool,0,
    r'let\s+f\s*=\s*Arc::new\(Flight::default\(\)\)'
)

before(
    pool,0,
    r'\*flight\.done\.lock\(\)\.unwrap\(\)\s*=\s*true'
)

print('[OK] Flight 创建与结束')

before(
    pool,2,
    r'node::set_edge\(&mut p,\s*slot,\s*new\)'
)

before(
    pool,2,
    r'if\s+let\s+Some\(\(p,\s*i\)\)\s*=\s*parent\s*\{'
)

before(
    pool,2,
    r'node::set_edge\(&mut p,\s*i,\s*self\.tag\(child\)\s*\|\s*flag\)'
)

before(
    pool,2,
    r'root\.store\(self\.tag\(pin\.id\),\s*Release\)'
)

print('[OK] Swip 引用建立与维护')

before(
    pool,5,
    r'let\s+k\s*=\s*g\.page_key\(\)\?'
)

print('[OK] Hot read 指针验证')

before(
    pool,5,
    r'if\s+!self\.pin\(id\)'
)

print('[OK] Existing 页框验证')

before(
    pool,5,
    r'if\s+read_edge\s*\(\s*\)\s*!=\s*tag\b'
)

print('[OK] 父页指针复查')

before(
    pool,8,
    r'let\s+flight\s*=\s*match\b'
)

print('[OK] Flight 查询')

inject(
    'bp/lean/tree',
    r'self\.version\.load\(\s*Acquire\s*\)',
    '{crate::page_access_profile::light(5); @}',
    (1,3)
)

print('[OK] Lean 树版本验证')
print('[OK] Lean-swip 全部插桩')

print('='*76)
print('检查 LIPAH 实际操作位置')
print('='*76)

tree='access_method/fbt/foster_btree'

before(
    tree,2,
    r'^[ \t]*match this\.try_upgrade\(false\)\s*\{'
)

before(
    tree,2,
    r'write_guard\.set_sibling_address\(next_page_id,\s*next_frame_id\)'
)

inject(
    tree,
    r'let page\s*=\s*self\.read_page\(\*hint\);',
    '@ crate::page_access_profile::light(5);',
    2
)

before(
    tree,5,
    r'let sib_key\s*=\s*PageFrameKey::new_with_frame_id'
)

inject(
    tree,
    r'std::thread::sleep\(Duration::from_nanos\(\s*(?=gen_truncated_randomized_exponential_backoff)',
    '#[cfg(feature="light")] let _lock=pt::wait(pt::Wait::Lock); @',
    2
)

print('[OK] Foster B-tree Hint 与锁等待')

t='txn_storage/ondisk_2pl/mod'

before(
    t,2,
    r'if frame\s*<=\s*FRAME_MASK'
)

before(
    t,2,
    r'si\.cursor\.opportunistic_update\(&val,\s*moved_page\)'
)

before(
    t,5,
    r'let stale\s*='
)

before(
    t,5,
    r'pt::hint_event\(if valid'
)

inject(
    t,
    r'key\.extend_from_slice\(&RecordHandle::default\(\)\.to_bytes\(\)\)',
    'if SLOT_HINTS {pt::light(0)} @'
)

inject(
    tree+'_page',
    r'self\.set_sibling_address\(u32::MAX,\s*u32::MAX\)',
    '#[cfg(all(feature="bp_clock",not(any(feature="no_bp_hint",feature="no_tree_hint"))))] crate::page_access_profile::light(0); @',
    2
)

print('[OK] Hint 初始化')
print('[OK] Slot Hint 验证与维护')
print('[OK] LIPAH 全部插桩')

patch=''.join(
    ''.join(
        difflib.unified_diff(
            f.read_text().splitlines(True),
            t.splitlines(True),
            'a/'+str(f),
            'b/'+str(f)
        )
    )
    for f,t in s.items()
)

print('='*76)
print('准备写入以下文件')

for f in s:
    print('[待修改]',f)

print('='*76)

sp.run(
    ['git','apply','--check','-'],
    input=patch,
    text=True,
    check=True
)

if b.exists() and b.read_text()!=patch:
    raise SystemExit('已有不同版本补丁备份，未写入源码')

b.write_text(patch)

git('apply',str(b))

git('apply','-R','--check',str(b))

print('='*76)
print('[PASS] LIGHT1 兼容修正版安装完成')
print('修改文件数量',len(s))
print('补丁备份',b)
print('线程本地计数已配置')
print('六项管理事件计数已配置')
print('整体 CPU 成本已配置')
print('页面访问放大已配置')
print('慢路径独占等待计时已配置')
print('未修改原实验数据')
print('未提交或推送代码')
print('='*76)

PY
