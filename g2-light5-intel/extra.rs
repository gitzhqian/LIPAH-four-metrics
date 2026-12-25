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
            ("dtlb_load_misses",3,65539),("fe_zero_uops",4,0x0400019c),
            ("mem_stalls",4,0x140014a3),("llc_load_misses",3,65538),
            ("l2_misses",4,raw.unwrap_or(0))
        ] {
            if name=="l2_misses" && raw.is_none() {v.push((name,-1,-2));continue}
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
