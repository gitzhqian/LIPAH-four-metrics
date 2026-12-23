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
    Alloc, Mapping, Reference, Move, Translation, Validate, Other, Wait,
}

#[cfg(not(feature = "pt_page_access"))]
mod disabled {
    use super::*;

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
    const N: usize = LEAN_START + 9;
    #[cfg(not(feature = "lean_backend"))]
    const N: usize = LEAN_START;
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
    fn inc(i: usize, v: u64) {
        let r = RUN.get().unwrap();
        LOCAL.with(|c| {
            let a = c.get_or_init(|| {
                let w = Arc::new(
                    (0..=r.n)
                        .map(|_| std::array::from_fn(|_| AtomicU64::new(0)))
                        .collect::<Vec<Row>>(),
                );
                r.workers.lock().unwrap().push(w.clone());
                w
            });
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
        let step = interval.unwrap_or(seconds);
        if frames == 0 || step == 0 || seconds == 0 || seconds % step != 0 || seconds / step > 10000
        {
            return Err(io::Error::other("bad frames or window size"));
        }
        #[cfg(feature="lean_backend")]
        let txn_only=backend.starts_with("lean-") && std::env::var("LEAN_PROFILE").as_deref()==Ok("txn");
        #[cfg(not(feature="lean_backend"))]
        let txn_only=false;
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
        configured()
    }
    pub fn start() {
        #[cfg(feature="zero_backend")]
        if let Some(r)=RUN.get().filter(|r| !r.continuous) { start_zero(r); }
        #[cfg(feature="lean_backend")]
        if RUN.get().is_some_and(|r|!r.continuous){crate::bp::lean::space::start(Instant::now())}
        ACTIVE.store(RUN.get().is_some_and(|r|r.catalog.len>0), Relaxed)
    }
    pub fn stop() {
        #[cfg(feature="zero_backend")]
        if RUN.get().is_some_and(|r|r.backend.starts_with("zero-")) { unsafe { zero7_stop() }; }
        ACTIVE.store(false, Relaxed);
        #[cfg(feature="lean_backend")]
        crate::bp::lean::space::stop()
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
    pub struct PhaseScope(Option<Option<Phase>>);
    // Count exclusive spans. Restore the exact parent when a child closes.
    fn switch(next: Option<Phase>) -> Option<Phase> {
        PHASE.with(|c| {
            let prev = c.take();
            if let Some((p, s)) = prev.filter(|(p, _)| *p != Phase::Wait) {
                if let Some(d) = ticks().checked_sub(s) {
                    inc(p as usize, d)
                } else {
                    RUN.get().unwrap().errors.fetch_add(1, Relaxed);
                }
            }
            c.set(next.map(|p| (p, if p == Phase::Wait {0} else {ticks()})));
            prev.map(|p| p.0)
        })
    }
    #[inline]
    pub fn time_phase(p: Phase) -> PhaseScope {
        if !ACTIVE.load(Relaxed) {
            return PhaseScope(None);
        }
        // Zero owns its timers in C++. Keep Rust lifecycle and route counters.
        #[cfg(feature="zero_backend")]
        if RUN.get().unwrap().backend.starts_with("zero-") {return PhaseScope(None);}
        let p=match p {
            Phase::Reference | Phase::Validate if !(cfg!(feature="lean_backend") && RUN.get().unwrap().backend.starts_with("lean-")) && (cfg!(any(feature="vmcache",feature="bp_array"))
                || (cfg!(feature="no_bp_hint") && !cfg!(feature="bp_predicache"))) => Phase::Other,
            _=>p,
        };
        let p = if p == Phase::Other { Phase::Wait } else { p };
        PhaseScope(Some(switch(Some(p))))
    }
    impl Drop for PhaseScope {
        fn drop(&mut self) {
            if let Some(old) = self.0 {
                switch(old);
            }
        }
    }
    #[derive(Default)]
    struct Fix {
        route: Option<bool>,
        wait: bool,
        reason: Option<Wait>,
    }
    impl Fix {
        fn classify(&self) -> usize {
            self.route
                .map_or(11, |jump| 7 + 2 * jump as usize + self.wait as usize)
        }
    }
    pub struct FixScope(bool);
    pub fn begin_fix() -> FixScope {
        let active = ACTIVE.load(Relaxed);
        if active {
            STACK.with(|s| s.borrow_mut().push(Fix::default()))
        }
        FixScope(active)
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
        pub fn finish(mut self, p: PageId, _: u32) {
            if self.0 {
                self.0 = false;
                let fix = STACK.with(|s| s.borrow_mut().pop().unwrap());
                if RUN.get().unwrap().known(p) {
                    inc(fix.classify(), 1)
                }
            }
        }
    }
    impl Drop for FixScope {
        fn drop(&mut self) {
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
    pub fn note_wait_only() { with_fix(|f| f.wait = true); }
    pub fn wait(reason: Wait) -> PhaseScope {
        note_wait_only();
        time_phase(match reason {
            Wait::Lock | Wait::Version => Phase::Other,
            _ => Phase::Wait,
        })
    }
    pub fn set_retry_reason(w: Wait) {
        with_fix(|f| {
            f.reason = Some(w);
            f.wait = true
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
        pub segments: usize, pub ever: usize, pub blocks: usize, pub va: usize,
    }
    pub fn dash_bytes<K: Eq + std::hash::Hash, V>(map: &dashmap::DashMap<K,V>) -> usize {
        let shards = map.shards();
        std::mem::size_of_val(shards) + shards.iter()
            .map(|s| s.read().allocation_info().1.size()).sum::<usize>()
    }
    type SpaceRead = Box<dyn Fn() -> Space + Send>;
    struct SpaceLog { csv:String, totals:Vec<usize> }
    static SPACE_READ: Mutex<Option<(usize, SpaceRead)>> = Mutex::new(None);
    static SPACE_JOB: Mutex<Option<std::thread::JoinHandle<io::Result<SpaceLog>>>> = Mutex::new(None);
    pub fn register_space(frames: usize, read: impl Fn() -> Space + Send + 'static) {
        *SPACE_READ.lock().unwrap() = Some((frames, Box::new(read)));
    }
    fn start_space(r: &'static Run) {
        let Some((budget, read)) = SPACE_READ.lock().unwrap().take() else {return};
        let epoch = *r.clock.get().unwrap();
        let mut csv = String::from("backend,page_bytes,end_s,begin_s,finish_s,used_frames,frame_budget,frame_pct,mapping_bytes,descriptor_bytes,aux_bytes,management_bytes,calico_segments,calico_slots,calico_live,calico_ever,calico_live_pct,calico_ever_pct,vm_blocks,vm_reserved_bytes\n");
        let mut totals=Vec::with_capacity(r.n+1);
        let sample = move |out: &mut String, totals:&mut Vec<usize>, end: u64| -> io::Result<()> {
            use std::fmt::Write as _;
            let begin = epoch.elapsed().as_secs_f64();
            let used = r.life.lock().unwrap().state.live;
            let v = read();
            let finish = epoch.elapsed().as_secs_f64();
            if finish >= (end + r.step) as f64 {
                return Err(io::Error::other(format!("missed frame_space boundary {end}")));
            }
            let pct = |n:u64,d:usize| if d==0 {String::new()} else {format!("{:.6}",100.0*n as f64/d as f64)};
            let cal = if r.backend=="calico" {
                let slots=v.segments*1024;
                format!("{},{slots},{used},{},{},{}",v.segments,v.ever,pct(used,slots),pct(v.ever as u64,slots))
            } else {",,,,,".into()};
            let vm = if r.backend=="vmcache" {format!("{},{}",v.blocks,v.va)} else {",".into()};
            totals.push(v.map+v.desc+v.aux);
            writeln!(out,"{},{},{end},{begin:.6},{finish:.6},{used},{budget},{},{},{},{},{},{cal},{vm}",
                r.backend,crate::page::PAGE_SIZE,pct(used,budget),v.map,v.desc,v.aux,v.map+v.desc+v.aux).unwrap();
            Ok(())
        };
        // Sample the baseline before releasing the workers.
        let baseline = sample(&mut csv,&mut totals,0);
        *SPACE_JOB.lock().unwrap() = Some(std::thread::spawn(move || {
            baseline?;
            for i in 1..=r.n {
                let end = i as u64*r.step;
                let due = epoch + std::time::Duration::from_secs(end);
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
                sample(&mut csv,&mut totals,end)?;
            }
            Ok(SpaceLog{csv,totals})
        }));
    }
    fn finish_space() -> io::Result<Option<SpaceLog>> {
        SPACE_JOB.lock().unwrap().take().map(|j|
            j.join().map_err(|_| io::Error::other("frame_space sampler panicked"))?
        ).transpose()
    }

    pub mod monitor {
        use super::*;
        pub fn configured() -> bool {
            RUN.get().is_some_and(|r| r.continuous)
        }
        pub fn start() {
            let r=RUN.get().unwrap();
            r.clock.set(Instant::now()).unwrap();
            start_space(r);
            #[cfg(feature="lean_backend")]
            crate::bp::lean::space::start(*r.clock.get().unwrap());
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
    #[cfg(feature="lean_backend")]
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
        let space_csv = finish_space()?;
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
        let dir = r.dir.join("summary");
        fs::create_dir(&dir)?;
        if let Some(data) = space_csv {
            let tmp = dir.join("frame_space.csv.tmp");
            let mut output=String::new();
            for (i,line) in data.csv.lines().enumerate() {
                use std::fmt::Write as _;
                if i==0 {
                    writeln!(output,"{line},bytes_per_resident_page,window_fixes,approx_byte_seconds_per_fix,space-overhead").unwrap();
                    continue
                }
                let n=i-1;
                let used:u64=line.split(',').nth(5).unwrap().parse().unwrap();
                let per_page=if used==0 {String::new()} else {format!("{:.3}",data.totals[n] as f64/used as f64)};
                let mut interval=",,".to_string();
                if n>0 {
                    let fixes:u64=rows[n-1][7..11].iter().sum();
                    let area=(data.totals[n-1] as f64 + data.totals[n] as f64)*0.5*r.step as f64;
                    let per_fix=if fixes==0 {String::new()} else {format!("{:.3}",area/fixes as f64)};
                    interval=format!("{fixes},{per_fix},{per_fix}");
                }
                writeln!(output,"{line},{per_page},{interval}").unwrap();
            }
            fs::write(&tmp, output)?;
            fs::rename(tmp, dir.join("frame_space.csv"))?;
        }
        let ticks_errors = r.errors.load(Relaxed);
        let total = a.state.pages.iter().sum::<u64>();
        let expected = r.catalog.len + r.created.lock().unwrap().len() as u64;
        fs::write(dir.join("audit.csv"),format!("backend,invalid_lifecycle,unknown_routes,tsc_regressions,catalog_plus_created,pages,bugs\n{},{},{},{},{},{},{}\n",r.backend,a.invalid,sum[11],ticks_errors,expected,total,sum[15]))?;
        if a.invalid + sum[11] + ticks_errors + sum[15] != 0
            || total != expected
            || sum[7..11].iter().sum::<u64>() == 0
            || sum[..6].iter().sum::<u64>() == 0
        {
            return Err(io::Error::other(
                "invalid measurement, see summary/audit.csv",
            ));
        }
        for (name, head, start, end) in [
            ("frame_use", "frames_total,unused,used_once,reused", 0, 0),
            ("page_residency", RES, 0, 0),
            ("access_method", PATHS, 7, 11),
            ("manage_overhead", CYCLES, 0, 6),
            ("hint_usage", "bp_frame_hits,bp_table_fallbacks,slot_hits,slot_misses", 16, 20),
        ] {
            if name == "hint_usage" && !matches!(r.backend, "hash" | "lipah") { continue; }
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
            crate::bp::lean::space::export(&dir,r.backend,r.seconds,r.step,r.continuous,&rows.iter().map(|row|row[7..11].iter().sum()).collect::<Vec<_>>())?;
            let mut out=File::create(dir.join("lean_events.csv"))?;
            writeln!(out,"backend,scope,window_id,hot_or_reheated_direct,cool,reheat,evict,inflight_join,page_write,page_read,structural_or_reservation_retries,optimistic_read_fallbacks")?;
            writeln!(out,"{},total,0,{}",r.backend,csv(&sum[LEAN_START..N]))?;
            if r.continuous {
                for (i,row) in rows.iter().enumerate(){
                    writeln!(out,"{},{},{},{}",r.backend,if i==r.n{"drain"}else{"interval"},i+1,csv(&row[LEAN_START..N]))?;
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
                        wait: n % 2 == 1,
                        reason: None
                    }
                    .classify(),
                    7 + n
                )
            }
            assert_eq!(Fix::default().classify(), 11)
        }
        #[test]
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
                PHASE.with(|x| assert!(matches!(x.get(), Some((Phase::Wait, _)))));
            }
            {
                let _remove = time_phase(Phase::Reference);
                let _map = time_phase(Phase::Mapping);
                note_wait_only();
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
            let expected = if cfg!(any(feature="no_bp_hint",feature="vmcache",feature="bp_array")) && !cfg!(feature="bp_predicache") {vec![1,4]} else {vec![1,2,4]};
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
