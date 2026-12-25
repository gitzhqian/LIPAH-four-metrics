from pathlib import Path as P
import re,subprocess as sp,os,difflib,sys,tempfile,hashlib
src=P('lipah/src')
base=P(__file__).resolve().parent
def check(b,msg):
    if not b: raise SystemExit('LIGHT5 检查失败，未应用本次补丁。'+str(msg))
def git(*a):return sp.check_output(['git',*a],text=True).strip()
check((src/'page_access_profile.rs').is_file() and P('run-tpcc-unified.sh').is_file(),'请在仓库根目录操作')
g=P(git('rev-parse','--absolute-git-dir'))
patch=g/'g2-light5.patch'
old={}; new={}
def load(name):
    global f,s
    f=src/(name+'.rs')
    s=old[f]=f.read_text()
def save():
    new[f]=s
def sub(regex,t,n=1):
    global s
    out,c=re.subn(regex,t,s,flags=re.S)
    check(c==n,(f,regex[:90],c,n))
    s=out
def lit(x,t,n=1):
    # Tolerate multiline layouts in the two LIGHT3 copies.
    regex=r'\s*'.join(re.escape(k) for k in re.findall(r'\w+|[^\w\s]',x))
    regex=regex.replace(r'\s*\)',r'\s*,?\s*\)')
    sub(regex,lambda m:t,n)
def after(x,t,n=1):
    lit(x,x+t,n)
def before(x,t,n=1):
    lit(x,t+x,n)
load('page_access_profile')
if 'LIGHT5. A worker' in s:
    check(patch.is_file(),patch)
    git('apply','--check','-R',str(patch))
    print('LIGHT5 已安装，源码校验通过')
    sys.exit()
check('pre_load_home' in s and 'vm_discard' in s,'需要最近 audit-light.zip 对应的 LIGHT3 工作树')
fields='wait_latch_fix wait_read_fix wait_flight_fix wait_free_fix wait_version_fix wait_write_fix wait_retry_fix wait_map_fix map_rd map_wr map_contended map_olc_retry trans_prefetch trans_serial map_maint vm_page_in pre_rehome pre_create_home pre_create_busy hint_direct_fix hint_fallback_fix upgrade_blocked retry_unmatched retry_matched structure_busy pre_confirmed_fix pre_redirect_fix pre_opm_miss_fix pre_unknown_fix'.split()
lit('const N:usize=L+38;',f'const N:usize=L+{38+len(fields)};')
lit('pre_displace_home",L,N','pre_displace_home,'+','.join(fields)+'",L,N')
lit('dir.join("light-model"),"light1"','dir.join("light-model"),"light5"')
sub(r'pub struct Pmu\b.*?(?=\s*const ALL\s*:)',lambda m:(base/'extra.rs').read_text())
lit('note_wait_only();slow(w as usize)','wait5(w as usize);slow(w as usize)')
lit('note_wait_only();\n    #[cfg(feature="light")] {slow(7)}','''#[cfg(not(feature="light"))] note_wait_only();
    #[cfg(feature="light")] {light(48);wait5(7);slow(7)}''')
lit('wait: bool, reason: Option<Wait>,','wait:bool, why:u16, pred5:u8, reason:Option<Wait>,')
lit('pair(fix.classify(), NODE+leaf() as usize, 1)','''if cfg!(feature="light") {finish5(fix,p,leaf())}
                    else {pair(fix.classify(), NODE+leaf() as usize, 1)}''')
lit('f.reason = Some(w); f.wait = true','f.reason=Some(w); mark5(f,1<<(w as usize))')
lit('with_fix(|f| f.wait = true);','with_fix(|f| mark5(f,1<<4));')
lit('row[L]+=row[L+9];','row[L]+=row[L+9]+row[L+53];')
after('row[L+4]+=row[D+2];','''
                row[L+51]=row[L+4].checked_sub(row[L+50]).expect("prefetch has no OPM");
                row[L+52]=row[L+1];
                row[L+1]+=row[L+46]+row[L+47]; // contention is a subset
                row[L+49]=row[D+4];''')
save()
load('page_access_profile')
s=new[f]
lit('inc(D+i,1)','if cfg!(feature="light") && i==2 {lookup5()} else {inc(D+i,1)}')
save()
load('bp/buffer_pool_clock')
lit('pt::jump(pt::Jump::Hint);','pt::direct_route();',3)
# Count DashMap shard guard acquisitions, including both levels, once per request.
# lean_backend uses the wrappers for transient flights, which have no resident map.
before('return match map.try_get(key)','if !cfg!(feature="lean_backend"){pt::light(46)}\n        ')
before('return map.try_entry(key).unwrap_or_else','if !cfg!(feature="lean_backend"){pt::light(47)}\n        ')
before('if let Some(entry) = map.try_entry(key)','pt::light(47);\n        ')
# All actual table fixes, including Calico and callback paths, are indirect.
lit('''#[cfg(not(feature = "bp_array"))]
        if EXCLUSIVE_PAGE_TABLE {''','''pt::jump(pt::Jump::Indirect);
        #[cfg(not(feature = "bp_array"))]
        if EXCLUSIVE_PAGE_TABLE {''')
lit('pt::hint_event(pt::HintEvent::TableFallback); pt::jump(pt::Jump::Indirect);','pt::hint_event(pt::HintEvent::TableFallback);')
# The slow guard sets the route after a hint misses. It also handles
# a missing hint: don't mark the same lookup twice.
lit('pt::jump(jump);','let _=jump;')
lit('if guard.page_key() != Some(key) { return Err(MemPoolStatus::FrameReadLatchGrantFailed);','if guard.page_key()!=Some(key) { pt::set_retry_reason(pt::Wait::Version); return Err(MemPoolStatus::FrameReadLatchGrantFailed);')
save()
load('bp/array_page_map')
# Count successful array transitions. Do not classify a directory probe or a failed CAS as a mutation.
lit('crate::page_access_profile::light(1); segment[index].compare_exchange(EMPTY, LOADING, Ordering::AcqRel, Ordering::Acquire)','''let r=segment[index].compare_exchange(EMPTY,LOADING,Ordering::AcqRel,Ordering::Acquire);
            if r.is_ok(){pt::light(1)}
            r''')
lit('crate::page_access_profile::light(1); segment[index].compare_exchange(frame, EMPTY, Ordering::AcqRel, Ordering::Acquire).is_ok()','''let ok=segment[index].compare_exchange(frame,EMPTY,Ordering::AcqRel,Ordering::Acquire).is_ok();
            if ok {pt::light(1)}
            ok''')
save()
load('bp/optimistic_page_map')
after('fn lock(&self) {','\n        pt::light(47); // Both normal writers and exclusive read fallbacks')
# Every failed optimistic iteration is recorded once. No fictitious shared read latch.
lit('pt::pre_event(4); pt::note_wait_only();','pt::pre_event(4);',2)
lit('pt::pre_event(4);','pt::pre_event(4); pt::note_wait_only();',5)
lit('crate::page_access_profile::light(1); let _cost_mappinginsert','let _cost_mappinginsert')
before('if inlined.is_none() {','pt::light(1);\n            ',2)
# repair_at_bucket already counts an update when it starts, even on overwrite
i=s.index('fn repair_at_bucket')
s=s[:i]+s[i:].replace('pt::light(1);\n            if inlined.is_none()', 'if inlined.is_none()')
lit('crate::page_access_profile::light(1); let _cost_mappingremove','let _cost_mappingremove')
before('return Some(out);','pt::light(1); ',2)
save()
load('bp/vmcache')
# Only successful disk loads, not newly created pages, are page-ins.
after('container.read_page(key.p_key().page_id, &mut guard) } .map(|()| {','\n                        pt::light(53);',2)
save()
load('access_method/fbt/foster_btree')
after('let reason = pt::take_retry_reason();','\n                    #[cfg(feature="light")] pt::restart5();')
# Upgrade failure is a wait on the immediately preceding target leaf.
before('drop(page); #[cfg(feature="light")] let _lock=pt::wait(pt::Wait::Lock);','''#[cfg(feature="light")]
                                    if let Some(k)=page.page_key(){pt::upgrade5(pt::PageId::native(k));}
                                    ''')
before('drop(page); #[cfg(feature = "stat")] inc_exclusive_page_latch_failures(true);','''#[cfg(feature="light")]
                if let Some(k)=page.page_key(){pt::upgrade5(pt::PageId::native(k));}
                ''')
save()
load('bp/lean/pool')
lit('self.frames.try_get_read_guard(id)?','''self.frames.try_get_read_guard(id).or_else(||{
                #[cfg(feature="light")] pt::save5(tag,1);
                None
            })?''')
before('let found = self.existing(tag, c);','#[cfg(feature="light")] pt::resume5(tag);\n            ')
# Reserve retry state before an unsuccessful follow can discard its FixScope.
lit('if let Some(pin) = result? {','''#[cfg(feature="light")]
            if result.as_ref().is_err_and(|e| e.kind()==io::ErrorKind::WouldBlock) {
                pt::save5(tag,1<<3);
            }
            if let Some(pin) = result? {''')
save()
load('bp/lean/tree')
# Limit transfers to one tree operation; never let a failed read pollute another transaction.
before('let mut f = Some(f);','#[cfg(feature="light")] let _trail=pt::trail5();\n        ')
pos=s.index('pt::lean_event(8);')
i=s.index('retry(|| {',pos)+11
# Scope each remaining retry at the call using a wrapper, leaving the point-read scope intact.
s=s[:i]+s[i:].replace('retry(|| {','retry5(|| {')
s+='''
fn retry5<T>(f:impl FnMut()->io::Result<T>)->io::Result<T> {
    #[cfg(feature="light")] let _trail=pt::trail5();
    retry(f)
}
'''
s,c=re.subn(r'self\s*\.structure\s*\.read\(\)\s*\.unwrap\(\)', 'self.structure.read().unwrap()',s)
check(c>0,"Lean read locks")
s=s.replace('self.structure.read().unwrap()','{ #[cfg(feature="light")] {pt::read_tree5(&self.structure)} #[cfg(not(feature="light"))] {self.structure.read().unwrap()} }')
s=s.replace('self.structure.write().unwrap()','{ #[cfg(feature="light")] {pt::write_tree5(&self.structure)} #[cfg(not(feature="light"))] {self.structure.write().unwrap()} }')
save()
load('bp/predicache')
# The predicted cache lines are prefetched before a mandatory OPM read.
# Preserve Direct only in the optional bypass branch, which has no OPM dependency.
before('self.prefetch_predicted_frames(pref);','#[cfg(feature="light")] pt::prefetch5();\n        ',2)
i=s.index('fn get_page_for_read_slow')
j=s.index('fn get_page_for_write_slow',i)
k=s.index('fn read_page_with',j)
a=s[i:k]
a,n=re.subn(r'match\s+result\s*\{',r'''#[cfg(feature="light")]
        pt::prediction5(match &result {
            Some(Some((idx,_)))=>if *idx==pref {1} else {2},
            Some(None)=>0,
            None=>3
        });
        match result {''',a)
check(n==2,('Pre result',n))
s=s[:i]+a+s[k:]
s=s.replace('The route counts whether it','The hit counter records whether it')
j=s.index('fn read_page_with')
k=s.index('#[cfg(feature = "pc_bypass")]',j) if '#[cfg(feature = "pc_bypass")]' in s[j:] else s.index('#[cfg(feature="pc_bypass")]',j)
a=s[:k]
a,n=re.subn(r'pt::pre_event\(1\);\s*pt::direct_route\(\);','pt::pre_event(1); pt::jump(pt::Jump::Indirect);',a)
check(n==3,('Pre routes',n))
s=a+s[k:]
# Share home placement for page-in and creation. On displacement try the
# old page's own empty home once. No latch waiting or recursive eviction.
idx=s.index('pub(crate) fn handle_page_fault_write')
start=s.index('if let Some(mut h) = home {',idx)
stop=s.index('victim = h;',start)
stop=s.index('}',stop)+1
block=s[start:stop]
check('repair_at_bucket' in block and 'Life::Move' in block, 'placement')
block=block.replace('let dst = victim.frame_id();','''let own=self.preferred_frame(&k);
                if own!=preferred && own!=victim.frame_id() {
                    if let Some(empty)=self.try_empty_frame(own) {
                        self.release_empty_frame(victim);
                        victim=empty;
                    }
                }
                let dst = victim.frame_id();
                if dst==own {pt::light(54)}''').replace('let origin = self.preferred_frame(&k);','let origin = own;')
check('let own=' in block,'preferred frame')
s=s[:start]+'''victim=self.place_home5(victim,home,page_key,preferred);
        debug_assert_eq!(target,victim.frame_id());'''+s[stop:]
s=s[:idx]+'''fn place_home5(&self,mut victim:FWGuard,home:Option<FWGuard>,page_key:PageKey,preferred:u32)->FWGuard {
        '''+block+'''
        victim
    }

    '''+s[idx:]
before('self.overflow.insert_at_bucket(page_key, victim.frame_id(), pref as usize);','''if victim.frame_id()!=pref {
            let h=self.try_get_write_guard(pref,false);
            victim=self.place_home5(victim,h,page_key,pref);
        }
        pt::light(if victim.frame_id()==pref{55}else{56});
        ''')
lit('self.overflow.remove(&page_key);','self.overflow.remove_at_bucket(&page_key,preferred as usize);')
save()
lit('assert_eq!(g.frame_id() == preferred, old.is_none()); if old.is_some() { assert_eq!(bp.meta(preferred).key(), old);','''assert_eq!(g.frame_id(),preferred);
            if let Some(k)=old {
                let loc=bp.overflow.lookup_with_bucket(&k,bp.preferred_frame(&k) as usize).unwrap();
                assert_ne!(loc,preferred);
                assert_eq!(bp.meta(loc).key(),Some(k));
                assert!(bp.try_get_read_guard(loc).unwrap().dirty().load(Ordering::Acquire));''')
save()
load('page_access_profile')
s=new[f]
lit('wait: n % 2 == 1, reason: None','wait: n % 2 == 1, why:0, pred5:0, reason: None')
save()
delta=''.join(''.join(difflib.unified_diff(old[p].splitlines(True),v.splitlines(True),'a/'+str(p),'b/'+str(p))) for p,v in new.items())
with tempfile.NamedTemporaryFile(dir=g,mode='w',delete=False) as temp:
    temp.write(delta)
    tmp=P(temp.name)
try:
    git('apply','--check',str(tmp))
    check(not patch.exists() or patch.read_text()==delta,'发现不同版本的 .git/g2-light5.patch')
    tmp.replace(patch)
    git('apply',str(patch))
finally:
    tmp.unlink(missing_ok=True)
print('LIGHT5 已应用，修改',len(new),'个源码文件。逆向补丁',patch)
