//! Four bounded buffer management metrics shared by TPC-C and YCSB.
use crate::bp::mem_pool_trait::PageKey;

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct PageId {
    pub store: u32,
    pub pid: u32,
}

impl PageId {
    #[inline]
    pub fn native(key: PageKey) -> Self {
        Self {
            store: (u32::from(key.c_key.db_id()) << 16) | u32::from(key.c_key.c_id()),
            pid: key.page_id,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Life {
    Load,
    Create,
    Evict,
    Remove,
    Move,
    SwapMove,
    Start,
    End,
}

#[derive(Clone, Copy)]
pub enum Jump {
    Indirect,
    Hint,
    Predict,
}

#[derive(Clone, Copy)]
pub enum HintEvent { FrameHit, TableFallback, SlotHit, SlotMiss }

#[derive(Clone, Copy)]
pub enum Wait {
    Lock,
    ReadIo,
    InFlight,
    FreeFrame,
    Version,
    Writeback,
    RetryBackoff,
}

#[derive(Clone, Copy, PartialEq, PartialOrd)]
pub enum Phase {
    Alloc, Mapping, Reference, Move, Translation, Validate,
    Other, Wait,
    Common, Address, Io, Latch, FlightWait, Retry,
    MapWait, RefWait,
}

#[cfg(not(feature = "pt_page_access"))]
mod disabled {
    pub fn pre_event(_:usize) {}
    pub fn light(_:usize) {}
    pub fn opm_scope(_:usize) {}
    use super::*;

    pub fn page_io(_: bool) {}

    pub fn batch_done(_: usize) {}

    impl FixScope {
        pub fn finish_node(
            self, _:PageId, _:impl FnOnce()->bool
        ) {}
    }
    pub struct FixScope;
    pub struct WaitScope;
    pub struct PhaseScope;

    impl FixScope {
        #[inline(always)]
        pub fn finish(self, _: PageId, _: u32) {}
    }
    #[inline(always)]
    pub fn life(_: Life, _: PageId, _: u32, _: u32) {}
    #[inline(always)]
    pub fn move_pair(_: PageId, _: u32, _: u32, _: PageId, _: u32, _: u32) {}
    #[inline(always)]
    pub fn begin_fix() -> FixScope {
        FixScope
    }
    #[inline(always)]
    pub fn hint_event(_: HintEvent) {}
    #[inline(always)]
    pub fn jump(_: Jump) {}
    #[inline(always)]
    pub fn direct_route() {}
    #[inline(always)]
    pub fn set_retry_reason(_: Wait) {}
    #[inline(always)]
    pub fn take_retry_reason() -> Option<Wait> {
        None
    }
    #[inline(always)]
    pub fn note_wait_only() {}
    pub fn wait(_: Wait) -> WaitScope {
        WaitScope
    }
    #[inline(always)]
    pub fn time_phase(_: Phase) -> PhaseScope {
        PhaseScope
    }
}

#[cfg(not(feature = "pt_page_access"))]
pub use disabled::*;


#[inline]
pub fn mapping_contention() -> PhaseScope {
    #[cfg(not(feature="light"))] note_wait_only();
    #[cfg(feature="light")] {light(48);wait5(7);slow(7)}
    #[cfg(not(feature="light"))] time_phase(Phase::MapWait)
}
#[cfg(feature = "pt_page_access")]
mod enabled {
    use super::*;
    use std::{
        cell::{Cell, RefCell},
        collections::{HashMap, HashSet},
        fs::{self, File},
        io::{self, BufRead, BufReader, Write},
        path::{Path, PathBuf},
        sync::{
            atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
            Arc, Mutex, OnceLock,
        },
        time::Instant,
    };
    const CYCLES:&str="alloc_cycles,mapping_cycles,reference_cycles,move_cycles,translation_cycles,validate_cycles";
    #[cfg(feature="zero_backend")]
    unsafe extern "C" {
        fn zero7_begin(n:u64,step:u64)->i32;
        fn zero7_stop();
        fn zero7_collect(dst:*mut u64,count:usize)->i32;
    }
    #[cfg(feature="zero_backend")]
    fn start_zero(r:&Run) {
        if r.backend.starts_with("zero-") {
            if std::env::var("COST71_ZERO_TIMERS").as_deref()==Ok("off") {return;}
            assert_eq!(unsafe { zero7_begin(r.n as u64, if r.continuous {r.step} else {0}) },0);
        }
    }
    const PATHS: &str =
        "path_direct_no_wait,path_direct_wait,path_chasing_no_wait,path_chasing_wait";
    const RES:&str="residency_never_resident_pids,residency_continuous_pids,residency_single_cycle_pids,residency_multiple_episodes_pids";
    // Counters 16..20 are reserved for the original hint instrumentation.
    const LEAN_START: usize = 20;
    #[cfg(feature = "lean_backend")]
    const DETAIL_START: usize = LEAN_START + 9;
    #[cfg(not(feature = "lean_backend"))]
    const DETAIL_START: usize = LEAN_START;

    // PRE_AUDIT_V2
    const D:usize=NODE+6;
    // TIMER_V3
    const X:usize=D+13;
    const W:usize=41;
    // TIMER_V4
    const END:usize=X+5*W;
    // LIGHT1
    const L:usize=END+36;
    const N:usize=L+67;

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
        wait5(w as usize);slow(w as usize)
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

    // LIGHT5. A worker owns its rows. The collector reads them only after join.
// Bits 0..6 follow Wait, bit 7 records contended translation-table locks.
#[inline]
fn mark5(f: &mut Fix, bits: u16) {
    f.why |= bits;
    f.wait |= bits != 0;
}
pub fn wait5(kind: usize) {
    with_fix(|f| mark5(f, 1 << kind));
}
thread_local! {
    static LAST5: Cell<Option<(PageId,usize,usize,u16)>> = const {Cell::new(None)};
    static RETRY5: Cell<Option<(u64,u16,bool)>> = const {Cell::new(None)};
}
#[inline]
fn inc5(row: &Row, idx:usize) {
    row[idx].store(row[idx].load(Relaxed)+1,Relaxed)
}
fn bits5(row: &Row, mut why:u16) {
    while why != 0 {
        inc5(row,L+38+why.trailing_zeros() as usize);
        why &= why-1;
    }
}
fn finish5(f:Fix,p:PageId,leaf:bool) {
    let r = RUN.get().unwrap();
    let window = r.window();
    let class = f.classify();
    LOCAL.with(|local| {
        let row=&local.get_or_init(||worker_rows(r))[window];
        inc5(row,class);
        inc5(row,NODE+leaf as usize);
        bits5(row,f.why);
        if cfg!(feature="bp_predicache") {
            inc5(row,L+match f.pred5 {1=>63,2=>64,3=>65,_=>66});
        }
        if r.backend=="lipah" && class!=11 {
            inc5(row,L+if class<9 {57} else {58});
        }
    });
    if !cfg!(feature="lean_backend") {
        LAST5.set(leaf.then_some((p,window,class,f.why)));
    }
}
// A failed upgrade belongs to the current leaf. Never charge the next root.
// Preserve completed visits during retraversal and the original interval.
pub fn upgrade5(p:PageId) {
    if !measuring(){return}
    if let Some((id,w,k,why))=LAST5.take() {
        if id==p && k<11 {
            LOCAL.with(|c| {
                let row=&c.get().unwrap()[w];
                if k==7 || k==9 {
                    row[k].store(row[k].load(Relaxed)-1,Relaxed);
                    inc5(row,k+1);
                }
                bits5(row, (1|64)&!why);
                inc5(row,L+59);
            });
            return;
        }
    }
    light(60);
}
// A failed optimistic descent may restart at the root. Keep the failed
// edge local to this operation and reattach only on the same tagged edge.
pub struct Trail5(Option<(u64,u16,bool)>);
pub fn trail5()->Trail5 { Trail5(RETRY5.take()) }
impl Drop for Trail5 {
    fn drop(&mut self) {
        if RETRY5.replace(self.0).is_some(){light(60)}
    }
}
pub fn save5(tag:u64,why:u16) {
    if !measuring(){return}
    with_fix(|f|{
        mark5(f,why|64);
        if RETRY5.replace(Some((tag,f.why,f.route==Some(true)))).is_some(){light(60)}
    })
}
pub fn resume5(tag:u64) {
    if let Some((old,why,jump))=RETRY5.get() {
        if old==tag {
            RETRY5.take();
            with_fix(|f| {
                mark5(f,why);
                if jump { f.route=Some(true) }
            });
            light(61);
        }
    }
}
pub fn restart5() {
    if !measuring(){return}
    with_fix(|f|mark5(f,64));
}
#[cfg(test)]
mod light5_unit {
    use super::*;
    #[test]
    fn sticky_route_and_reasons() {
        let mut f=Fix::default();
        f.route=Some(false);
        assert_eq!(f.classify(),7);
        mark5(&mut f,2);
        assert_eq!(f.classify(),8);
        f.route=Some(true);
        f.route.get_or_insert(false);
        mark5(&mut f,2|128);
        assert_eq!(f.classify(),10);
        let row:Row=std::array::from_fn(|_|AtomicU64::new(0));
        bits5(&row,f.why);
        assert_eq!(row[L+39].load(Relaxed),1);
        assert_eq!(row[L+45].load(Relaxed),1);
        assert_eq!(row.iter().map(|v|v.load(Relaxed)).sum::<u64>(),2);
    }
}
// User-mode worker events, not TSC timings. Group cycles and instructions.
// perf_event_attr v0. read_format = TOTAL_TIME_ENABLED | TOTAL_TIME_RUNNING.
pub struct Pmu(Vec<(&'static str,i32,i32)>);
pub fn pmu()->Pmu {
    let mut v=Vec::new();
    if configured() {
        let raw=std::env::var("G2_L2_RAW").ok()
            .and_then(|s|u64::from_str_radix(s.trim_start_matches("0x"),16).ok());
        let mut cycles=-1i32;
        for (name,ty,ev) in [
            ("cycles",0u64,0u64),("instructions",0,1),("branch_misses",0,5),
            ("dtlb_load_misses",3,65539),("frontend_stalls",0,7),
            ("backend_stalls",0,8),("llc_load_misses",3,65538),
            ("l2_misses",4,raw.unwrap_or(0))
        ] {
            if ty==4 && raw.is_none() {v.push((name,-1,-2));continue}
            let mut attr=[0u64;8];
            attr[0]=(64<<32)|ty; attr[1]=ev; attr[4]=3; attr[5]=97;
            let member=name=="instructions" && cycles>=0;
            if member {attr[5]=96}
            let group=if member {cycles} else {-1};
            let fd=unsafe{libc::syscall(libc::SYS_perf_event_open,attr.as_ptr(),0i32,-1i32,group,0u64)} as i32;
            let err=if fd<0 {io::Error::last_os_error().raw_os_error().unwrap_or(-1)}else{0};
            if name=="cycles" {cycles=fd}
            v.push((name,fd,err));
        }
        for (name,fd,err) in &mut v {
            if *fd>=0 && !(*name=="instructions" && cycles>=0) &&
                unsafe{libc::ioctl(*fd,0x2400,1)}<0 {
                *err=io::Error::last_os_error().raw_os_error().unwrap_or(-1);
            }
        }
    }
    Pmu(v)
}
impl Drop for Pmu{
    fn drop(&mut self) {
        if self.0.is_empty(){return}
        for (_,fd,_) in &self.0 {
            if *fd>=0 {unsafe{libc::ioctl(*fd,0x2401,1);}}
        }
        let mut line=String::new();
        for (n,fd,mut err) in self.0.drain(..){
            let mut a=[0u64;3];
            if fd>=0 {unsafe {
                if libc::read(fd,a.as_mut_ptr().cast(),24)!=24 {err=-3}
                libc::close(fd);
            }}
            line+=&format!(" {n}={},{},{},{}",a[0],a[1],a[2],err);
        }
        println!("g2_pmu tid={}{line}",unsafe{libc::syscall(libc::SYS_gettid)});
    }
}
thread_local! { static PREF5:Cell<bool>=const{Cell::new(false)}; }
pub fn prefetch5(){if measuring(){PREF5.set(true)}}
fn lookup5(){
    let r=RUN.get().unwrap();
    LOCAL.with(|c| {
        let row=&c.get_or_init(||worker_rows(r))[r.window()];
        inc5(row,D+2);
        if PREF5.take(){inc5(row,L+50)}
    })
}
#[cfg(feature="lean_backend")]
pub fn read_tree5<T>(x:&std::sync::RwLock<T>)->std::sync::RwLockReadGuard<'_,T>{
    if measuring(){
        if let Ok(g)=x.try_read(){return g}
        light(62);
        let _w=wait(Wait::Lock);
        return x.read().unwrap()
    }
    x.read().unwrap()
}
#[cfg(feature="lean_backend")]
pub fn write_tree5<T>(x:&std::sync::RwLock<T>)->std::sync::RwLockWriteGuard<'_,T>{
    if measuring(){
        if let Ok(g)=x.try_write(){return g}
        light(62);
        let _w=wait(Wait::Lock);
        return x.write().unwrap()
    }
    x.write().unwrap()
}

// Outcome of the last successful ordinary read/write. A miss can join an
// already-running fault. The separate load counter counts actual admissions.
pub fn prediction5(v:u8) {
    with_fix(|f| {
        f.pred5=v;
        f.route=Some(true);
    })
}

    const ALL:usize=12;
    const MISS:usize=13;
    static SINGLE:AtomicBool=AtomicBool::new(false);
    thread_local!{
        static PICK:Cell<usize>=const{Cell::new(ALL)};
        static PLAN:Cell<Option<usize>>=const{Cell::new(None)};
        static SPANS:Cell<u64>=const{Cell::new(0)};
        static IO_SEEN:Cell<bool>=const{Cell::new(false)};
    }
    #[inline]
    fn group(p:Phase)->usize {
        match p {
            Phase::MapWait=>1, Phase::RefWait=>2,
            Phase::Other|Phase::Wait=>MISS,
            p if p>=Phase::Common=>6+p as usize-Phase::Common as usize,
            _=>p as usize,
        }
    }
    fn six()->usize {
        loop {
            let x=(draw()>>61) as usize;
            if x<6{return x}
        }
    }
    fn plan(n:u64)->usize {
        match draw() & (n-1) {
            0=>six(), 1=>6+six(), _=>MISS
        }
    }


    const FIELDS:&str="coarse_n,coarse_ticks,fine_n,fine_ticks,alloc,mapping,reference,move,translation,validate,common,address,io,latch,flight_wait,retry,map_wait,ref_wait,n_alloc,n_mapping,n_reference,n_move,n_translation,n_validate,outer_alloc,outer_mapping,outer_reference,outer_move,outer_translation,outer_validate,hit_alloc,hit_mapping,hit_reference,hit_move,hit_translation,hit_validate,spans,c_io_n,c_io_ticks,f_io_n,f_io_ticks";

    static WHOLE:AtomicBool=AtomicBool::new(false);
    static CROSS:AtomicBool=AtomicBool::new(false);

    thread_local! {
        static ARM:Cell<bool>=const{Cell::new(false)};
        static BIN:[Cell<u64>;NODE]=const{
            [const{Cell::new(0)};NODE]
        };
    }

    const HEAD:&str="prediction_attempts,prediction_hits,opm_lookups,version_checks,version_retries,fallback_lookups,promotion_attempts,promotion_successes,phase_switches,slow_relookups,coarse_calls,coarse_ticks,sampled_roots";

    static RATE:AtomicU64=AtomicU64::new(1);
    static DIAG:AtomicBool=AtomicBool::new(false);
    static COARSE:AtomicBool=AtomicBool::new(false);

    thread_local! {
        static SKIP:Cell<bool>=const{Cell::new(false)};
        static RAND:Cell<u64>=Cell::new(ticks()|1);
    }

    #[inline]
    pub fn pre_event(i:usize) {
        if (cfg!(feature="light") || DIAG.load(Relaxed)) && measuring(){
            if cfg!(feature="light") && i==2 {lookup5()} else {inc(D+i,1)}
        }
    }

    fn draw()->u64 {
        RAND.with(|r|{
            let mut x=r.get();
            x^=x<<13;
            x^=x>>7;
            x^=x<<17;
            r.set(x);
            x
        })
    }

    fn sample_root()->bool {
        if SINGLE.load(Relaxed){
            let g=PLAN.with(Cell::get).unwrap_or_else(||plan(RATE.load(Relaxed)));
            PICK.with(|x|x.set(g));
            return g!=MISS
        }
        let n=RATE.load(Relaxed);
        if n==1 {return true}
        if draw() & (n-1)!=0 {return false}
        true
    }

    // Publish all exclusive spans once per completed sample.
    fn flush(probe:Option<(usize,bool,u64)>) {
        let run=RUN.get().unwrap();

        LOCAL.with(|c|{
            let row=&c.get_or_init(
                ||worker_rows(run)
            )[run.window()];

            let add=|i:usize,v:u64|{
                let a=&row[i];
                a.store(
                    a.load(Relaxed).checked_add(v).unwrap(),
                    Relaxed
                );
            };

            let g=PICK.with(Cell::get);
            let spans=SPANS.with(Cell::take);
            if let Some((base,fine,elapsed))=probe {
                if IO_SEEN.with(Cell::get) {
                    let k=base+37+2*(fine as usize);
                    add(k,1);add(k+1,elapsed);
                }
                if fine {
                    add(base+18+g,1);
                    add(base+24+g,elapsed);
                    add(base+30+g,(spans>0) as u64);
                    add(base+36,spans);
                }
                let k=base+2*(fine as usize);
                add(k,1);
                add(k+1,elapsed);
                if !fine {return}
            }

            let mut scale=RATE.load(Relaxed);
            if probe.is_none() && SINGLE.load(Relaxed){
                scale*=6;
                add(END+g,1);
                add(END+12+g,(spans>0) as u64);
                add(END+24+g,spans);
            }

            if probe.is_none() && scale>1 {
                add(D+12,1)
            }

            BIN.with(|bins|{
                for (j,i) in (0..6)
                    .chain(DETAIL_START..NODE)
                    .enumerate()
                {
                    let v=bins[i].replace(0);
                    if v==0 {continue}

                    if let Some((base,_,_))=probe {
                        // Cross-validation uses raw sampled ticks.
                        add(base+4+j,v);
                    } else {
                        // Expand normal samples exactly once.
                        add(i,v.checked_mul(scale).unwrap());
                    }
                }
            })
        })
    }

    pub struct Opm(Option<(usize,bool,u64)>);

    #[inline]
    pub fn opm_scope(site:usize)->Opm {
        if cfg!(feature="light") || !COARSE.load(Relaxed) || !measuring(){
            return Opm(None)
        }

        if (site>=2)!=WHOLE.load(Relaxed){
            return Opm(None)
        }

        if !CROSS.load(Relaxed){
            return Opm(Some((0,false,ticks())))
        }

        let n=RATE.load(Relaxed);
        let x=draw();

        if x & (n-1)!=0 {
            return Opm(None)
        }

        let fine=x & n !=0;
        IO_SEEN.with(|v|v.set(false));
        if fine {
            PICK.with(|v|v.set(if site<2 {4+(draw()>>63) as usize}else{six()}));
        }
        let base=X+W*site;

        if fine {
            assert!(
                PHASE.with(|c|
                    c.replace(Some((Phase::Wait,0)))
                ).is_none()
            );
            ARM.with(|a|a.set(true));
        }

        Opm(Some((base,fine,ticks())))
    }

    impl Drop for Opm {
        fn drop(&mut self){
            if let Some((base,fine,t))=self.0 {
                let d=ticks().checked_sub(t)
                    .expect("TSC regression");

                if base==0 {
                    pair(D+10,D+11,d);
                    return
                }

                if fine {
                    ARM.with(|a|a.set(false));

                    assert!(matches!(
                        PHASE.with(Cell::take),
                        Some((Phase::Wait,_))
                    ));
                }

                flush(Some((base,fine,d)));
            }
        }
    }
    const NODE: usize = DETAIL_START
        + Phase::RefWait as usize
        - Phase::Common as usize + 1;

    const DETAIL: &str = "common_frame_cycles,direct_address_cycles,io_cycles,page_latch_cycles,flight_wait_cycles,retry_cycles,mapping_contention_cycles,reference_contention_cycles";

    const fn counter(p: Phase) -> usize {
        if p as usize >= Phase::Common as usize {
            DETAIL_START + p as usize - Phase::Common as usize
        } else {
            p as usize
        }
    }
    #[derive(Default, Clone, Copy)]
    struct State {
        live: u64,
        frames: [u64; 2],
        pages: [u64; 4],
    }
    #[derive(Default)]
    struct LifeData {
        // Four states plus occupied bit. Sparse chunks avoid allocating through max PID.
        pages: HashMap<(u32, u32), Box<[u8; 4096]>>,
        slots: HashMap<u32, Box<[u8; 4096]>>,
        state: State,
        points: Vec<State>,
        invalid: u64,
    }
    fn key(p: PageId) -> (u32, u32) {
        (p.store, p.pid >> 12)
    }
    fn off(p: PageId) -> usize {
        p.pid as usize & 4095
    }
    impl LifeData {
        fn snapshot(&mut self, n: usize) {
            if n > self.points.len() {
                self.points.resize(n, self.state)
            }
        }
        fn apply(&mut self, k: Life, id: PageId, f: u32, to: u32, known: bool) {
            let p = &mut self
                .pages
                .entry(key(id))
                .or_insert_with(|| Box::new([0; 4096]))[off(id)];
            let old = *p & 3;
            let live = *p & 4 != 0;
            let dest = match k {
                Life::Start | Life::Load | Life::Create if !live => {
                    self.state.live += 1;
                    *p = 4 | if old == 0 { 1 } else { 3 };
                    Some(f)
                }
                Life::Evict | Life::Remove if live => {
                    self.state.live -= 1;
                    *p = if old == 1 { 2 } else { 3 };
                    None
                }
                Life::Move | Life::SwapMove if live => {
                    if f != to {
                        Some(to)
                    } else {
                        None
                    }
                }
                Life::End => return,
                _ => {
                    self.invalid += 1;
                    return;
                }
            };
            if known && old != (*p & 3) {
                self.state.pages[old as usize] -= 1;
                self.state.pages[(*p & 3) as usize] += 1;
            }
            if let Some(frame) = dest {
                let slot = &mut self
                    .slots
                    .entry(frame >> 12)
                    .or_insert_with(|| Box::new([0; 4096]))[frame as usize & 4095];
                match *slot {
                    0 => self.state.frames[0] += 1,
                    1 => {
                        self.state.frames[0] -= 1;
                        self.state.frames[1] += 1
                    }
                    _ => {}
                }
                *slot = (*slot + 1).min(2);
            }
        }
    }
    #[derive(Default)]
    struct Catalog {
        bits: HashMap<(u32, u32), Box<[u64; 64]>>,
        stores: HashSet<u32>,
        len: u64,
    }
    impl Catalog {
        fn contains(&self, p: PageId) -> bool {
            self.bits
                .get(&key(p))
                .is_some_and(|v| v[off(p) / 64] & (1 << (p.pid % 64)) != 0)
        }
        fn add(&mut self, p: PageId) -> io::Result<()> {
            if self.contains(p) {
                return Err(io::Error::other("duplicate (store,pid)"));
            }
            self.stores.insert(p.store);
            self.bits.entry(key(p)).or_insert_with(|| Box::new([0; 64]))[off(p) / 64] |=
                1 << (p.pid % 64);
            self.len += 1;
            Ok(())
        }
        fn read(path: &Path) -> io::Result<Self> {
            let mut cat = Self::default();
            let mut lines = BufReader::new(File::open(path)?).lines();
            if !lines
                .next()
                .transpose()?
                .is_some_and(|l| l.starts_with("store,pid,"))
            {
                return Err(io::Error::other("invalid page catalogue"));
            }
            for line in lines {
                let line = line?;
                let mut cells = line.split(',');
                let mut id = || {
                    cells
                        .next()
                        .and_then(|s| s.parse().ok())
                        .ok_or_else(|| io::Error::other("bad page id"))
                };
                cat.add(PageId {
                    store: id()?,
                    pid: id()?,
                })?;
            }
            if cat.len == 0 {
                return Err(io::Error::other("empty catalogue"));
            }
            Ok(cat)
        }
    }
    type Row = [AtomicU64; N];
    struct Run {
        dir: PathBuf,
        backend: &'static str,
        space: &'static str,
        frames: u64,
        catalog: Catalog,
        created: Mutex<HashSet<PageId>>,
        life: Mutex<LifeData>,
        seconds: u64,
        step: u64,
        n: usize,
        continuous: bool,
        clock: OnceLock<Instant>,
        workers: Mutex<Vec<Arc<Vec<Row>>>>,
        errors: AtomicU64,
    }
    static RUN: OnceLock<Run> = OnceLock::new();
    static ACTIVE: AtomicBool = AtomicBool::new(false);
    impl Run {
        fn window(&self) -> usize {
            if !self.continuous {
                return 0;
            }
            if cfg!(feature="light"){return WIN.load(Relaxed)}
            self.clock.get().map_or(0, |t| {
                (t.elapsed().as_secs() / self.step).min(self.n as u64) as usize
            })
        }
        fn known(&self, p: PageId) -> bool {
            self.catalog.contains(p) || self.created.lock().unwrap().contains(&p)
        }
    }
    thread_local! {
     static LOCAL:std::cell::OnceCell<Arc<Vec<Row>>>=const{std::cell::OnceCell::new()};
     static STACK:RefCell<Vec<Fix>>=const{RefCell::new(Vec::new())};
     static PHASE:Cell<Option<(Phase,u64)>>=const{Cell::new(None)};
    }
    #[cfg(feature="lean_backend")]
    pub fn lean_event(id:usize){if measuring(){inc(LEAN_START + id, 1)}}
    fn worker_rows(r:&Run)->Arc<Vec<Row>> {
                let w = Arc::new(
                    (0..=r.n)
                        .map(|_| std::array::from_fn(|_| AtomicU64::new(0)))
                        .collect::<Vec<Row>>(),
                );
                r.workers.lock().unwrap().push(w.clone());
                w
            }

    fn pair(i:usize, j:usize, value:u64) {
        let run = RUN.get().unwrap();

        LOCAL.with(|c| {
            let row = &c.get_or_init(
                || worker_rows(run)
            )[run.window()];

            row[i].store(row[i].load(Relaxed)+1,Relaxed);
            row[j].store(row[j].load(Relaxed)+value,Relaxed);
        });
    }

    pub fn page_io(write:bool) {
        if WHOLE.load(Relaxed){IO_SEEN.with(|v|v.set(true));}
        if measuring() {
            inc(NODE+2+write as usize,1);
        }
    }

    pub fn batch_done(freed:usize) {
        if measuring() {
            pair(NODE+4,NODE+5,freed as u64);
        }
    }

    pub static TPCC_COMMITS: OnceLock<u64> = OnceLock::new();

    fn inc(i: usize, v: u64) {
        let r = RUN.get().unwrap();
        LOCAL.with(|c| {
            let a = c.get_or_init(|| worker_rows(r));
            // One writer per worker. The final reader runs after join.
            let slot = &a[r.window()][i];
            slot.store(slot.load(Relaxed) + v, Relaxed);
        });
    }
    pub fn configure(
        dir: &Path,
        backend: &'static str,
        space: &'static str,
        catalog: &Path,
        seconds: u64,
        frames: usize,
        interval: Option<u64>,
    ) -> io::Result<()> {
        #[cfg(feature="lean_backend")]
        let txn_only=backend.starts_with("lean-") && std::env::var("LEAN_PROFILE").as_deref()==Ok("txn");
        #[cfg(not(feature="lean_backend"))]
        let txn_only=false;
        configure_tpcc(dir, backend, space, catalog, seconds, frames, interval, txn_only)
    }
    pub fn configure_tpcc(
        dir: &Path,
        backend: &'static str,
        space: &'static str,
        catalog: &Path,
        seconds: u64,
        frames: usize,
        interval: Option<u64>,
        txn_only: bool,
    ) -> io::Result<()> {
        let policy=std::env::var("PT_TIMER").unwrap_or_else(|_|"single".into());
        assert!(matches!(policy.as_str(),"single"|"full"));
        let single=!cfg!(feature="light") && policy=="single" && backend!="test" && !txn_only &&
            std::env::var("TPCC_MANAGEMENT_TIMING").as_deref()!=Ok("0");
        SINGLE.store(single,Relaxed);
        let n=std::env::var("PT_SAMPLE")
            .unwrap_or_else(|_|if single {"32".into()}else{"1".into()})
            .parse::<u64>().unwrap();

        assert!(n.is_power_of_two() && n<=256);

        RATE.store(n,Relaxed);

        let mode=std::env::var("PT_AUDIT")
            .unwrap_or_else(|_|"off".into());

        if cfg!(feature="light"){assert_eq!(mode,"off")}
        if mode!="off" {
            assert!(
                backend=="predicache" && !txn_only &&
                std::env::var("TPCC_MANAGEMENT_TIMING")
                    .as_deref()==Ok("0"),
                "audit requires PrediCache page stats on and management timing off"
            );

            match mode.as_str(){
                "diag"=>{
                    assert_eq!(n,1);
                    DIAG.store(true,Relaxed);
                }
                "coarse"|"cross"|"whole"=>{
                    COARSE.store(true,Relaxed);
                    CROSS.store(mode!="coarse",Relaxed);
                    WHOLE.store(mode=="whole",Relaxed);
                }
                _=>panic!("bad PT_AUDIT")
            }
        }
        let step = interval.unwrap_or(seconds);
        if frames == 0 || step == 0 || seconds == 0 || seconds % step != 0 || seconds / step > 10000
        {
            return Err(io::Error::other("bad frames or window size"));
        }
        let catalog=if txn_only{Catalog::default()}else{Catalog::read(catalog)?};
        let mut data = LifeData::default();
        data.state.pages[0] = catalog.len;
        fs::create_dir(dir)?;
        RUN.set(Run {
            dir: dir.into(),
            backend,
            space,
            frames: frames as u64,
            catalog,
            created: Default::default(),
            life: Mutex::new(data),
            seconds,
            step,
            n: (seconds / step) as usize,
            continuous: interval.is_some(),
            clock: OnceLock::new(),
            workers: Default::default(),
            errors: AtomicU64::new(0),
        })
        .map_err(|_| io::Error::other("already configured"))
    }
    pub fn configured() -> bool {
        RUN.get().is_some()
    }
    pub fn collecting_page_details() -> bool {
        RUN.get().is_some_and(|run| run.catalog.len != 0)
    }
    pub fn start() {
        #[cfg(feature="zero_backend")]
        if let Some(r)=RUN.get().filter(|r| !r.continuous) { start_zero(r); }
        if let Some(r)=RUN.get().filter(|r| !r.continuous) { let now=Instant::now();watch(r,now);start_space(r,now); }
        ACTIVE.store(RUN.get().is_some_and(|r|r.catalog.len>0), Relaxed)
    }
    pub fn stop() {
        #[cfg(feature="zero_backend")]
        if RUN.get().is_some_and(|r|r.backend.starts_with("zero-")) { unsafe { zero7_stop() }; }
        ACTIVE.store(false, Relaxed);
        finish_cpu();
        stop_space();
    }
    pub fn measuring() -> bool { ACTIVE.load(Relaxed) }
    pub fn worker_timing_enabled() -> bool {
        configured()
    }
    fn events(batch: &[(Life, PageId, u32, u32)]) {
        let Some(r) = RUN.get() else { return };
        if !ACTIVE.load(Relaxed) && batch[0].0 != Life::Start {
            return;
        }
        let _pause = time_phase(Phase::Wait);
        let mut a = r.life.lock().unwrap();
        a.snapshot(r.window());
        for &(k, p, f, to) in batch {
            if k == Life::Create
                && !r.catalog.contains(p)
                && r.catalog.stores.contains(&p.store)
                && r.created.lock().unwrap().insert(p)
            {
                a.state.pages[0] += 1
            }
            a.apply(k, p, f, to, r.known(p));
        }
    }
    pub fn life(k: Life, p: PageId, f: u32, to: u32) {
        if matches!(
            k,
            Life::Start
                | Life::Load
                | Life::Create
                | Life::Evict
                | Life::Remove
                | Life::Move
                | Life::SwapMove
        ) {
            events(&[(k, p, f, to)])
        }
    }
    pub fn move_pair(a: PageId, f: u32, t: u32, b: PageId, g: u32, u: u32) {
        events(&[(Life::SwapMove, a, f, t), (Life::SwapMove, b, g, u)])
    }

    // Ordered reference ticks, never convert elapsed nanoseconds to fictitious cycles.
    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    fn ticks() -> u64 {
        unsafe {
            use std::arch::x86_64::*;
            _mm_lfence();
            let t = _rdtsc();
            _mm_lfence();
            t
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    compile_error!("pt_page_access needs x86_64 TSC");
    pub enum PhaseScope { Off, Skipped, Timed(Option<Phase>), Slow(usize,Instant) }

    pub fn calibrate(){
        use std::hint::black_box as bb;
        ACTIVE.store(true,Relaxed);
        PHASE.with(|x|x.set(Some((Phase::Wait,0))));
        PICK.with(|x|x.set(4));
        println!("batch,pair,tls,draw,plan,empty,other,split,inner_empty,inner_split");
        fn bench(mut f:impl FnMut()){
            let a=ticks();
            for _ in 0..20000 { f(); }
            print!(",{:.4}",(ticks()-a) as f64/20000.);
        }
        for i in 0..32 {
            print!("{i}");
            bench(||{bb(ticks());bb(ticks());});
            bench(||BIN.with(|x|{let v=&x[4];v.set(bb(v.get()+1));}));
            bench(||{bb(draw());});
            bench(||{bb(plan(bb(32)));});
            let empty=|p|{let _a=time_phase(bb(p));bb(());};
            let take=|| BIN.with(|x|x[4].replace(0)) as f64/20000.;
            take();
            bench(||empty(Phase::Translation));
            let a=take();
            assert_eq!(SPANS.with(Cell::take),20000);
            bench(||empty(Phase::Validate));
            bench(||{let _a=time_phase(bb(Phase::Translation));empty(Phase::Validate);bb(());});
            let b=take();
            assert_eq!(SPANS.with(Cell::take),40000);
            assert_eq!(BIN.with(|x|x[5].get()),0);
            println!(",{a:.4},{b:.4}");
        }
    }

    // Count exclusive spans. Restore the exact parent when a child closes.
    fn switch(next:Option<Phase>)->Option<Phase>{
        PHASE.with(|c|{
            let prev=c.get();
            let old=prev.map(|x|x.0);

            // Diagnostic mode maintains only the phase stack.
            if DIAG.load(Relaxed) {
                pre_event(8);
                c.set(next.map(|p|(p,0)));
                return old
            }

            let g=PICK.with(Cell::get);
            let selected=|p| p!=Phase::Wait && (g==ALL || group(p)==g);
            let before=prev.filter(|&(p,_)|selected(p));
            let after=next.is_some_and(selected);
            let now=if before.is_some()||after {
                ticks()
            } else {
                0
            };

            if let Some((p,t))=before {
                if let Some(d)=now.checked_sub(t){
                    BIN.with(|a|{
                        let v=&a[counter(p)];
                        v.set(v.get()+d);
                        if g!=ALL {SPANS.with(|x|x.set(x.get()+1));}
                    });
                }else{
                    RUN.get().unwrap()
                        .errors.fetch_add(1,Relaxed);
                }
            }

            c.set(next.map(|p|(p,now)));

            if next.is_none(){
                flush(None)
            }

            old
        })
    }

    #[inline]
    #[cfg(not(feature="light"))]
    pub fn time_phase(p: Phase) -> PhaseScope {
        if !ACTIVE.load(Relaxed) {
            if !measuring() ||
                !(DIAG.load(Relaxed)||ARM.with(Cell::get))
            {
                return PhaseScope::Off
            }
        }

        if COARSE.load(Relaxed) && !ARM.with(Cell::get){
            return PhaseScope::Off
        }
        // Zero owns its timers in C++. Keep Rust lifecycle and route counters.
        #[cfg(feature="zero_backend")]
        if RUN.get().unwrap().backend.starts_with("zero-") {return PhaseScope::Off;}
        let p = if p == Phase::Other { Phase::Wait } else { p };
        if SKIP.with(Cell::get) {
            return PhaseScope::Off
        }

        let current=PHASE.with(Cell::get);

        if current.map(|v|v.0)==Some(p) {
            return PhaseScope::Off
        }

        if current.is_none() && !sample_root(){
            SKIP.with(|s|s.set(true));
            return PhaseScope::Skipped
        }

        PhaseScope::Timed(switch(Some(p)))
    }
    impl Drop for PhaseScope {
        fn drop(&mut self) {
            match self {
                Self::Off=>(),
                Self::Slow(i,t)=>{
                    let ns=t.elapsed().as_nanos() as u64;
                    BUSY.with(|v|v.set(false));
                    pair(L+10+*i,L+19+*i,ns)
                }
                Self::Skipped=>SKIP.with(|s|s.set(false)),
                Self::Timed(old)=>{switch(*old);},
            }
        }
    }
    #[derive(Default)]
    struct Fix {
        route: Option<bool>,
        wait:bool, why:u16, pred5:u8, reason:Option<Wait>,
    }
    impl Fix {
        fn classify(&self) -> usize {
            self.route
                .map_or(11, |jump| 7 + 2 * jump as usize + self.wait as usize)
        }
    }
    pub struct FixScope(bool,bool);
    pub fn begin_fix() -> FixScope {
        let active = ACTIVE.load(Relaxed);
        if active {
            STACK.with(|s| s.borrow_mut().push(Fix::default()))
        }
        let owner=active && SINGLE.load(Relaxed) && PLAN.with(|x|{
            if x.get().is_some(){return false}
            let g=if SKIP.with(Cell::get){MISS}
                else if PHASE.with(Cell::get).is_some(){PICK.with(Cell::get)}
                else{plan(RATE.load(Relaxed))};
            x.set(Some(g)); true
        });
        FixScope(active,owner)
    }
    fn with_fix(f: impl FnOnce(&mut Fix)) {
        if ACTIVE.load(Relaxed) {
            STACK.with(|s| {
                if let Some(x) = s.borrow_mut().last_mut() {
                    f(x)
                }
            })
        }
    }
    impl FixScope {
        pub fn finish(self, p: PageId, _: u32) {
            self.finish_node(p, || false)
        }

        pub fn finish_node(
            mut self, p:PageId, leaf:impl FnOnce()->bool
        ) {
            if self.0 {
                self.0 = false;
                let fix = STACK.with(|s| s.borrow_mut().pop().unwrap());
                if RUN.get().unwrap().known(p) {
                    if cfg!(feature="light") {finish5(fix,p,leaf())}
                    else {pair(fix.classify(), NODE+leaf() as usize, 1)}
                }
            }
        }
    }
    impl Drop for FixScope {
        fn drop(&mut self) {
            if self.1 {PLAN.with(|x|x.set(None));}
            if self.0 {
                STACK.with(|s| {
                    s.borrow_mut().pop();
                });
            }
        }
    }
    pub fn direct_route() {
        with_fix(|f| {
            f.route.get_or_insert(false);
        })
    }
    pub fn hint_event(event: HintEvent) {
        if ACTIVE.load(Relaxed) {
            inc(16 + event as usize, 1);
        }
    }
    pub fn jump(_: Jump) {
        with_fix(|f| f.route = Some(true))
    }
    pub fn note_wait_only() { with_fix(|f| mark5(f,1<<4)); }
    #[cfg(not(feature="light"))]
    pub fn wait(reason: Wait) -> PhaseScope {
        note_wait_only();
        time_phase(match reason {
            Wait::ReadIo | Wait::Writeback => Phase::Io,
            Wait::InFlight => Phase::FlightWait,
            Wait::RetryBackoff | Wait::FreeFrame | Wait::Version =>
                Phase::Retry,
            Wait::Lock if PHASE.with(|p|
                matches!(p.get(), Some((Phase::Reference, _)))
            ) => Phase::RefWait,
            Wait::Lock => Phase::Latch,
        })
    }
    pub fn set_retry_reason(w: Wait) {
        with_fix(|f| {
            f.reason=Some(w); mark5(f,1<<(w as usize))
        })
    }
    pub fn take_retry_reason() -> Option<Wait> {
        let mut v = None;
        with_fix(|f| v = f.reason.take());
        v
    }

    #[derive(Default)]
    pub struct Space {
        pub map: usize, pub desc: usize, pub aux: usize,
        pub inflight: usize, pub reverse: usize, pub segments: usize, pub ever: usize, pub blocks: usize, pub va: usize,
    }
    pub fn dash_bytes<K: Eq + std::hash::Hash, V>(map: &dashmap::DashMap<K,V>) -> usize {
        let shards = map.shards();
        std::mem::size_of_val(shards) + shards.iter()
            .map(|s| s.read().allocation_info().1.size()).sum::<usize>()
    }
    include!("space_sampler.rs");
    pub mod monitor {
        use super::*;
        pub fn configured() -> bool {
            RUN.get().is_some_and(|r| r.continuous)
        }
        pub fn start() {
            let r=RUN.get().unwrap();
            r.clock.set(Instant::now()).unwrap();
            watch(r,*r.clock.get().unwrap());
            start_space(r, *r.clock.get().unwrap());
            #[cfg(feature="zero_backend")]
            start_zero(r);
        }
        pub fn logical_start() -> Option<u64> {
            let r = RUN.get()?;
            let d = r.clock.get()?.elapsed();
            (d.as_secs() < r.seconds).then_some(d.as_nanos() as u64)
        }
        pub fn verify_ycsb_attempts(commits: u64, aborts: u64) {
            let Some(r) = RUN.get().filter(|r| r.continuous) else { return };
            let mut counts = [0u64; 4];
            for worker in r.workers.lock().unwrap().iter() {
                for window in worker.iter() {
                    for (count, cell) in counts.iter_mut().zip(&window[12..16]) {
                        *count += cell.load(Relaxed);
                    }
                }
            }
            assert_eq!(counts, [commits, aborts, 0, 0], "YCSB windows plus drain disagree with worker totals");
        }
        pub enum Outcome {
            Commit,
            SystemAbort,
            UserAbort,
            Bug,
        }
        pub fn record(o: Outcome) {
            inc(12 + o as usize, 1)
        }
    }
    #[cfg(feature = "zero_backend")]
    pub extern "C" fn zero_event(kind: u32, _: u32, pid: u32, frame: u32, aux: u32, value: u64) {
        thread_local! {
        static FIX:RefCell<Vec<FixScope>>=const{RefCell::new(Vec::new())};

        }
        let p = PageId { store: 0, pid };
        match kind {
            1..=5 => life(
                [
                    Life::Load,
                    Life::Create,
                    Life::Evict,
                    Life::Remove,
                    Life::Start,
                ][kind as usize - 1],
                p,
                frame,
                0,
            ),
            11 => FIX.with(|s| s.borrow_mut().push(begin_fix())),
            7 => {
                if let Some(scope) = FIX.with(|s| s.borrow_mut().pop()) {
                    if aux == 0 || aux == 6 {
                        return;
                    }
                    if value as u32 != 0 || matches!(aux, 1 | 2) {
                        jump(Jump::Indirect)
                    } else if matches!(aux, 3..=5) {
                        direct_route()
                    }
                    scope.finish(p, frame);
                }
            }
            8 if matches!(aux, 2 | 3 | 4 | 6 | 8) => with_fix(|f| f.wait = true),
            _ => {}
        }
    }
    fn csv(v: &[u64]) -> String {
        v.iter().map(u64::to_string).collect::<Vec<_>>().join(",")
    }
    #[cfg(feature="lean_backend")]
    pub fn verify_lean_live(residents:impl Iterator<Item=PageId>)->io::Result<()>{
        let r=RUN.get().unwrap();
        let a=r.life.lock().unwrap();
        let mut physical=HashSet::new();
        for p in residents{
            if !physical.insert(p) || !a.pages.get(&key(p)).is_some_and(|v|v[off(p)]&4!=0){
                return Err(io::Error::other(format!("resident descriptor / lifecycle mismatch {p:?}")))
            }
        }
        let tracked=a.pages.values().map(|v|v.iter().filter(|x|**x&4!=0).count()).sum::<usize>();
        if tracked!=physical.len(){return Err(io::Error::other("lifecycle contains an extra resident PID"))}
        fs::write(r.dir.join("lean-end-residency.csv"),format!("descriptor_live,tracker_live\n{},{tracked}\n",physical.len()))
    }
    pub fn write_lean_txn_only()->io::Result<()>{
        let r=RUN.get().unwrap();let dir=r.dir.join("summary");fs::create_dir(&dir)?;
        fs::write(dir.join("profile-mode"),"txn-only\n")?;
        if r.continuous{
            let mut out=File::create(dir.join("transactions.csv"))?;
            writeln!(out,"backend,scope,window_id,commits,sys_aborts,user_aborts,bugs")?;
            let workers=r.workers.lock().unwrap();
            for i in 0..=r.n{
                let mut sums=[0;4];
                for w in workers.iter(){for (sum,cell) in sums.iter_mut().zip(&w[i][12..16]){*sum+=cell.load(Relaxed)}}
                writeln!(out,"{},{},{},{}",r.backend,if i==r.n{"drain"}else{"interval"},i+1,csv(&sums))?;
            }
        }Ok(())
    }
    pub fn write_results(_: bool, _: bool) -> io::Result<()> {
        let space_csv = SPACE_RESULT.lock().unwrap().take();
        let r = RUN.get().unwrap();
        let mut a = r.life.lock().unwrap();
        a.snapshot(r.n);
        let mut rows = vec![[0u64; N]; r.n + 1];
        let mut sum = [0; N];
        for t in r.workers.lock().unwrap().iter() {
            for (row, source) in rows.iter_mut().zip(t.iter()) {
                for (i, v) in source.iter().enumerate() {
                    let n = v.load(Relaxed);
                    row[i] += n;
                    sum[i] += n;
                }
            }
        }
        #[cfg(feature="zero_backend")]
        if r.backend.starts_with("zero-") {
            let mut data=vec![0u64;rows.len()*7];
            let rc=unsafe {zero7_collect(data.as_mut_ptr(),data.len())};
            if rc!=0 {return Err(io::Error::other(format!("C++ cost collection failed {rc}")));}
            for (dst,src) in rows.iter_mut().zip(data.chunks_exact(7)) {
                if dst[..7].iter().any(|&n|n!=0) {return Err(io::Error::other("duplicate Zero timers"));}
                dst[..7].copy_from_slice(src);
                for i in 0..7 {sum[i]+=src[i];}
            }
        }
        // Contention is a subset of Mapping or Reference.
        // Fold it into the parent exactly once.
        for row in rows.iter_mut().chain(std::iter::once(&mut sum)) {
            if cfg!(feature="light") {
                if r.backend=="predicache" {
                    row[L+30]+=row[L+37];
                    let moved=row[L+30]
                        +row[L+31]
                        +2*row[L+32];
                    row[D+7]=moved;
                    row[L+33]=moved+row[L+32];
                }
                if r.backend=="vmcache" {
                    row[L+34]=row[L];
                    row[L]+=row[L+9]+row[L+53];
                }
                row[L+3]+=row[D+7];
                row[L+4]+=row[D+2];
                row[L+51]=row[L+4].checked_sub(row[L+50]).expect("prefetch has no OPM");
                row[L+52]=row[L+1];
                row[L+1]+=row[L+46]+row[L+47]; // contention is a subset
                row[L+49]=row[D+4];
                row[L+5]+=row[D]+row[D+3];
            }
            row[counter(Phase::Mapping)] +=
                row[counter(Phase::MapWait)];
            row[counter(Phase::Reference)] +=
                row[counter(Phase::RefWait)];
        }
        let dir = r.dir.join("summary");
        fs::create_dir(&dir)?;
        if let Some(data) = space_csv {
            let fixes:Vec<u64>=rows.iter().map(|row| row[7..11].iter().sum()).collect();
            data.export(r,&dir,&fixes)?;
        }
        if let Some(&commits) = TPCC_COMMITS.get()
            .filter(|_| !r.backend.starts_with("zero-"))
        {
            if r.continuous && commits != sum[12] {
                return Err(io::Error::other(
                    "TPC-C commit count mismatch"
                ));
            }

            let mut out = File::create(
                dir.join("node_io.csv")
            )?;

            writeln!(out,"backend,scope,window_id,commits,internal_fixes,leaf_fixes,page_reads,page_writes,clock_batches,clock_freed,internal_per_commit,leaf_per_commit,reads_per_commit,writes_per_commit,freed_per_batch")?;

            let ratio = |v:u64,d:u64| {
                if d==0 {
                    String::new()
                } else {
                    format!("{:.8}",v as f64/d as f64)
                }
            };

            let mut emit = |
                scope:&str,
                id:usize,
                c:u64,
                row:&[u64;N]
            | -> io::Result<()> {
                let x = &row[NODE..D];

                if x[0]+x[1] != row[7..11].iter().sum::<u64>()
                    || x[5] > x[4]*crate::bp::CLOCK_TARGET as u64
                {
                    return Err(io::Error::other(
                        "node counts or CLOCK limit inconsistent"
                    ));
                }

                writeln!(
                    out,
                    "{},{scope},{id},{c},{},{},{},{},{},{}",
                    r.backend,
                    csv(x),
                    ratio(x[0],c),
                    ratio(x[1],c),
                    ratio(x[2],c),
                    ratio(x[3],c),
                    ratio(x[5],x[4])
                )
            };

            emit("total",0,commits,&sum)?;

            if r.continuous {
                for (i,row) in rows.iter().enumerate() {
                    emit(
                        if i==r.n {"drain"} else {"interval"},
                        i+1,
                        row[12],
                        row
                    )?;
                }
            }
        }

        let ticks_errors = r.errors.load(Relaxed);
        let total = a.state.pages.iter().sum::<u64>();
        let expected = r.catalog.len + r.created.lock().unwrap().len() as u64;
        fs::write(dir.join("audit.csv"),format!("backend,invalid_lifecycle,unknown_routes,tsc_regressions,catalog_plus_created,pages,bugs\n{},{},{},{},{},{},{}\n",r.backend,a.invalid,sum[11],ticks_errors,expected,total,sum[15]))?;
        if a.invalid + sum[11] + ticks_errors + sum[15] != 0
            || total != expected
            || sum[7..11].iter().sum::<u64>() == 0
            || sum[..6].iter().sum::<u64>() == 0
                && !cfg!(feature="light") && sum[DETAIL_START..NODE].iter().all(|&x| x == 0)
        {
            return Err(io::Error::other(
                "invalid measurement, see summary/audit.csv",
            ));
        }
        for (name, head, start, end) in [
            ("light","alloc,mapping,reference,move,translation,validate,dir_probe,segment_switch,flight_lookup,vm_discard,lock_n,read_n,flight_n,free_n,version_n,write_n,retry_n,map_n,txn_n,lock_ns,read_ns,flight_ns,free_ns,version_ns,write_ns,retry_ns,map_ns,txn_ns,pre_load_home,pre_load_busy,pre_displace,pre_promote_free,pre_swap,pre_copies,vm_meta_alloc,vm_admit,vm_unlink,pre_displace_home,wait_latch_fix,wait_read_fix,wait_flight_fix,wait_free_fix,wait_version_fix,wait_write_fix,wait_retry_fix,wait_map_fix,map_rd,map_wr,map_contended,map_olc_retry,trans_prefetch,trans_serial,map_maint,vm_page_in,pre_rehome,pre_create_home,pre_create_busy,hint_direct_fix,hint_fallback_fix,upgrade_blocked,retry_unmatched,retry_matched,structure_busy,pre_confirmed_fix,pre_redirect_fix,pre_opm_miss_fix,pre_unknown_fix",L,N),
            ("pre_counts","predict,hit,opm,versions,retries,fallback,promote_attempt,moved,switches,relookup",D,D+10),
            ("opm_lookup",FIELDS,X,X+W),
            ("opm_apply",FIELDS,X+W,X+2*W),
            ("get_read",FIELDS,X+2*W,X+3*W),
            ("get_write",FIELDS,X+3*W,X+4*W),
            ("get_callback",FIELDS,X+4*W,END),
            ("phase_samples","n_alloc,n_mapping,n_reference,n_move,n_translation,n_validate,n_common,n_address,n_io,n_latch,n_flight,n_retry,hit_alloc,hit_mapping,hit_reference,hit_move,hit_translation,hit_validate,hit_common,hit_address,hit_io,hit_latch,hit_flight,hit_retry,spans_alloc,spans_mapping,spans_reference,spans_move,spans_translation,spans_validate,spans_common,spans_address,spans_io,spans_latch,spans_flight,spans_retry",END,L),
            ("pre_diag", HEAD, D, X),
            ("frame_use", "frames_total,unused,used_once,reused", 0, 0),
            ("page_residency", RES, 0, 0),
            ("access_method", PATHS, 7, 11),
            ("manage_overhead", CYCLES, 0, 6),
            ("management_detail", DETAIL, DETAIL_START, NODE),
            ("hint_usage", "bp_frame_hits,bp_table_fallbacks,slot_hits,slot_misses", 16, 20),
        ] {
            if name=="light" && !cfg!(feature="light"){continue}
            if name=="pre_counts" && !(cfg!(feature="light") && r.backend=="predicache"){continue}
            if cfg!(feature="light") && name=="pre_diag"{
                fs::write(dir.join("light-model"),"light5")?;
                continue
            }
            if name == "management_detail"
                && (r.backend.starts_with("zero-")
                    || (sum[..6].iter().all(|&x| x == 0)
                    && sum[DETAIL_START..NODE].iter().all(|&x| x == 0)))
            {
                continue;
            }
            if name=="phase_samples" && !SINGLE.load(Relaxed){continue}
            if (X..END).contains(&start) && (!CROSS.load(Relaxed) ||
                (start>=X+2*W)!=WHOLE.load(Relaxed)) {
                continue
            }
            if name=="pre_diag" {
                let n=RATE.load(Relaxed);
                let diag=DIAG.load(Relaxed);
                let coarse=COARSE.load(Relaxed);

                fs::write(
                    dir.join("timing-policy.csv"),
                    format!(
                        "model,denominator,diag,coarse,sampled_roots,single,weight\ntimer-v4,{n},{diag},{coarse},{},{},{}\n",
                        sum[D+12], SINGLE.load(Relaxed), if coarse{1}else if SINGLE.load(Relaxed){6*n}else{n}
                    )
                )?;

                if !diag && (!coarse || CROSS.load(Relaxed)) {
                    continue
                }
            }

            if cfg!(feature="light") && name=="manage_overhead"{continue}
            if name == "hint_usage" && !matches!(r.backend, "hash" | "hash-spin" | "lipah") { continue; }
            if name == "management_detail" {
                fs::write(
                    dir.join("management-model"),
                    if r.backend == "predicache" { "pre-split-v1\n" } else { "seven-exclusive-v1\n" },
                )?;
            }
            let mut out = File::create(dir.join(format!("{name}.csv")))?;
            writeln!(out, "backend,frame_space,scope,window_id,end_s,{head}")?;
            let mut emit = |label: &str,
                            id: usize,
                            end_s: String,
                            state: State,
                            row: &[u64]|
             -> io::Result<()> {
                let values = match name {
                    "frame_use" => {
                        let [once, many] = state.frames;
                        let unused = r
                            .frames
                            .checked_sub(once + many)
                            .ok_or_else(|| io::Error::other("frame count out of range"))?;
                        csv(&[r.frames, unused, once, many])
                    }
                    "page_residency" => csv(&state.pages),
                    _ => csv(&row[start..end]),
                };
                writeln!(
                    out,
                    "{},{},{label},{id},{end_s},{values}",
                    r.backend, r.space
                )
            };
            emit("total", 0, String::new(), a.state, &sum)?;
            if r.continuous {
                for i in 0..r.n {
                    emit(
                        if end == 0 { "snapshot" } else { "interval" },
                        i + 1,
                        ((i + 1) as u64 * r.step).to_string(),
                        a.points[i],
                        &rows[i],
                    )?
                }
                if end != 0 {
                    emit("drain", r.n + 1, String::new(), a.state, &rows[r.n])?
                }
            }
        }
        #[cfg(feature="lean_backend")]
        if r.backend.starts_with("lean-") {
            let mut out=File::create(dir.join("lean_events.csv"))?;
            writeln!(out,"backend,scope,window_id,hot_or_reheated_direct,cool,reheat,evict,inflight_join,page_write,page_read,structural_or_reservation_retries,optimistic_read_fallbacks")?;
            writeln!(out,"{},total,0,{}",r.backend,csv(&sum[LEAN_START..DETAIL_START]))?;
            if r.continuous {
                for (i,row) in rows.iter().enumerate(){
                    writeln!(out,"{},{},{},{}",r.backend,if i==r.n{"drain"}else{"interval"},i+1,csv(&row[LEAN_START..DETAIL_START]))?;
                }
            }
        }
        if r.continuous && sum[12..16].iter().sum::<u64>() > 0 {
            let mut out = File::create(dir.join("transactions.csv"))?;
            writeln!(
                out,
                "backend,scope,window_id,commits,sys_aborts,user_aborts,bugs"
            )?;
            for (i, row) in rows.iter().enumerate() {
                writeln!(
                    out,
                    "{},{},{},{}",
                    r.backend,
                    if i == r.n { "drain" } else { "interval" },
                    i + 1,
                    csv(&row[12..16])
                )?
            }
        }
        Ok(())
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn stores_reentry_and_migration() {
            let a = PageId { store: 1, pid: 4 };
            let b = PageId { store: 2, ..a };
            let mut c = Catalog::default();
            c.add(a).unwrap();
            assert!(!c.contains(b));
            c.add(b).unwrap();
            assert!(c.add(a).is_err());
            let mut d = LifeData::default();
            d.state.pages[0] = c.len;
            d.apply(Life::Start, a, 1, 0, true);
            d.snapshot(1);
            d.apply(Life::Evict, a, 1, 0, true);
            assert_eq!(d.state.pages, [1, 0, 1, 0]);
            d.apply(Life::Load, a, 1, 0, true);
            d.apply(Life::Move, a, 1, 2, true);
            assert_eq!(d.state.pages, [1, 0, 0, 1]);
            assert_eq!(d.state.frames, [1, 1]);
            assert_eq!(d.points[0].pages, [1, 1, 0, 0]);
            d.apply(Life::Load, b, 1, 0, true);
            assert_eq!(d.state.pages, [0, 1, 0, 1]);
            d.apply(Life::Load, b, 1, 0, true);
            assert_eq!(d.invalid, 1);
        }
        #[test]
        fn routes() {
            for n in 0..4 {
                assert_eq!(
                    Fix {
                        route: Some(n >= 2),
                        wait: n % 2 == 1, why:0, pred5:0, reason: None
                    }
                    .classify(),
                    7 + n
                )
            }
            assert_eq!(Fix::default().classify(), 11)
        }
        #[test]
        #[cfg(feature="light")]
        fn light_accounting(){

            let dir=std::env::temp_dir().join(
                format!("light-{}",std::process::id())
            );

            let cat=dir.with_extension("csv");

            fs::write(
                &cat,
                "store,pid,role,rank\n1,2,primary_leaf,1\n"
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
        fn phase_accounting() {
            let dir = std::env::temp_dir().join(format!("lipah-cycle-{}", std::process::id()));
            let cat = dir.with_extension("csv");
            fs::write(&cat, "store,pid,role,rank\n1,2,primary_leaf,1\n").unwrap();
            configure(&dir, "test", "buffer_frames", &cat, 2, 2, Some(1)).unwrap();
            start();
            monitor::start();
            let id = PageId { store: 1, pid: 2 };
            life(Life::Load, id, 0, 0);
            let fix = begin_fix();
            jump(Jump::Indirect);
            direct_route();
            {
                let _a = time_phase(Phase::Other);
                let _b = time_phase(Phase::Translation);
                let _c = wait(Wait::Lock);
                let _d = wait(Wait::Version);
                let _io = wait(Wait::ReadIo);
                PHASE.with(|x| assert!(matches!(x.get(), Some((Phase::Io, _)))));
            }
            {
                let _remove = time_phase(Phase::Reference);
                {
                    let _contended = wait(Wait::Lock);
                }
                let _map = time_phase(Phase::Mapping);
                let _blocked = mapping_contention();
            }
            fix.finish(id, 0);
            stop();
            write_results(true, true).unwrap();
            let m = fs::read_to_string(dir.join("summary/manage_overhead.csv")).unwrap();
            assert_eq!(m.lines().count(), 5);
            let r = m
                .lines()
                .nth(1)
                .unwrap()
                .split(',')
                .skip(5)
                .map(|x| x.parse::<u64>().unwrap())
                .collect::<Vec<_>>();
            assert!(r[4] > 0);
            let detail = fs::read_to_string(
                dir.join("summary/management_detail.csv")
            ).unwrap();

            let d: Vec<u64> = detail.lines()
                .nth(1).unwrap()
                .split(',')
                .skip(5)
                .map(|x| x.parse().unwrap())
                .collect();

            assert_eq!(d.len(), 8);
            assert!(d[2] > 0 && d[3] > 0 && d[5] > 0);
            assert!(d[6] > 0 && d[6] <= r[1]);
            assert!(d[7] > 0 && d[7] <= r[2]);

            let expected = [1, 2, 4];
            for (i, ticks) in r.iter().enumerate() {
                assert_eq!(*ticks > 0, expected.contains(&i), "counter {i}");
            }
            assert!(fs::read_to_string(dir.join("summary/access_method.csv"))
                .unwrap()
                .contains("total,0,,0,0,0,1"));
            fs::remove_dir_all(dir).unwrap();
            fs::remove_file(cat).unwrap();
        }
    }
}
#[cfg(feature = "pt_page_access")]
pub use enabled::*;
