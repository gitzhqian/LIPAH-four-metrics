"""Run a single TPC-C G2 LIGHT5 round, retaining all original snapshots."""
import os,sys,subprocess as sp,shutil,tempfile,fcntl,zipfile,re,hashlib,json
from pathlib import Path as P
from report import M,check,collect,emit
root=P.cwd()
here=P(__file__).resolve().parent
base=P(os.getenv("G2_ROOT","/media/zhangqian/My Passport/24ubuntu/data/tpcc-seven/2c82154752bd9edd")).resolve()
feat=dict(zip(M,["bp_clock,no_bp_hint,no_tree_hint","bp_array","bp_clock","bp_predicache","vmcache","lean_backend"]))
def run(*args,**opts):
    sp.run(list(map(str,args)),check=True,**opts)
def digest(f):
    with f.open("rb") as stream:
        h=hashlib.sha256()
        for b in iter(lambda:stream.read(1<<20),b""):h.update(b)
        return h.hexdigest()
def event():
    # Use the kernel PMU alias or the installed perf CPU model table.
    # Never substitute generic cache/LLC misses for L2.
    raw=os.environ.get("G2_L2_RAW")
    if raw:
        check(re.fullmatch(r'(?:0x)?[0-9a-fA-F]{1,16}',raw),raw)
        return raw,"manual"
    cpu=P("/proc/cpuinfo").read_text()
    if "GenuineIntel" not in cpu or P("/sys/bus/event_source/devices/cpu_core").exists():
        return "","unavailable"
    def parse(s):
        v=dict(re.findall(r'\b(event|umask)\s*=\s*(0x[\da-f]+|\d+)',s.lower()))
        if len(v)==2 and all(int(x,0)<256 for x in v.values()):
            return hex(int(v["event"],0)+256*int(v["umask"],0))
    path=P("/sys/bus/event_source/devices/cpu/events/l2_rqsts.miss")
    if path.exists():
        x=parse(path.read_text())
        if x:return x,str(path)
    if shutil.which("perf"):
        try:
            q=sp.run(["perf","list","--details","l2_rqsts.miss"],capture_output=True,text=True,timeout=10)
            if q.returncode==0 and "l2_rqsts.miss" in q.stdout.lower():
                lines=[x for x in q.stdout.lower().splitlines() if "event=" in x]
                if len(lines)==1 and not any(y in lines[0] for y in ['cmask=','offcore','inv=','edge=']):
                    x=parse(lines[0])
                    if x:return x,"perf list --details l2_rqsts.miss"
        except (OSError,sp.TimeoutExpired):pass
    return "","unavailable"
def main():
    check((root/"lipah/Cargo.toml").exists() and base.is_dir(),("根目录或结果盘未找到",base))
    run(sys.executable,"-c","import matplotlib,numpy")
    patch=P(sp.check_output(["git","rev-parse","--absolute-git-dir"],text=True).strip())/"g2-light5.patch"
    run("git","apply","--check","-R",patch)
    lock=(base/"experiment.lock").open("a")
    fcntl.flock(lock,fcntl.LOCK_EX|fcntl.LOCK_NB)
    out=P(tempfile.mkdtemp(dir=base,prefix="g2-on.access5."))
    print("本轮目录",out,flush=True)
    for p in (patch,here/"run.py",here/"report.py",here/"plots.py",here/"base.rs",here/"extra.rs",here/"access5.py"):
        shutil.copy2(p,out/p.name)
    env={k:v for k,v in os.environ.items() if not k.startswith(("TPCC_","PT_","LEAN_","LIPAH_","COST71_","G2_L2_"))}
    env.update(LIPAH_VM_TOUCH="0",LIPAH_VM_PMU="off",PT_AUDIT="off",TPCC_MANAGEMENT_TIMING="0",
               TPCC_WORKER_SEED="73",TPCC_PAGE_STATS="on",LEAN_PROFILE="full",CARGO_BUILD_JOBS="2")
    check("E-2224G" in P("/proc/cpuinfo").read_text(),"仅适用已核验的 E-2224G")
    raw,where="0x3f24","Intel E-2224G L2_RQSTS.MISS"
    if raw:env["G2_L2_RAW"]=raw
    print("L2",raw or "NA",where,"perf_event_paranoid",P('/proc/sys/kernel/perf_event_paranoid').read_text().strip() if P('/proc/sys/kernel/perf_event_paranoid').exists() else "NA")
    manifest=dict(config="TPC-C G2 LIGHT5 8W 3T 16KiB 512MiB 0+200s seed73",order=M,features=feat,
      patch_sha256=digest(patch),l2_config=raw,l2_source=where,cpuinfo=P("/proc/cpuinfo").read_text().split("\n\n")[0],
      kernel=os.uname().release,executables={},snapshots={})
    def write_meta():
        (out/"experiment.json").write_text(json.dumps(manifest,ensure_ascii=False,indent=2))
    write_meta()
    # Build on an executable local filesystem, including cargo's temporary executables.
    with tempfile.TemporaryDirectory(dir=here,prefix="build.") as stage:
        stage=P(stage)
        lib=stage/"lipah"
        shutil.copytree(root/"lipah",lib,ignore=shutil.ignore_patterns("target",".git","__pycache__"))
        shutil.copy2(root/"build-cost7.sh",stage)
        run("bash",root/"run-tpcc-unified.sh","--prepare-lean-source",stage,"16",env=env)
        p=lib/"src/page_access_profile.rs"
        old=(here/"base.rs").read_text()
        text=p.read_text()
        check(text.count(old)==1,"编译副本中的 LIGHT5 模板不匹配")
        p.write_text(text.replace(old,(here/"extra.rs").read_text()))
        from access5 import patch as apply5
        apply5(lib)
        manifest["access_method"]="access5-v1"
        manifest["pmu_intel"]={"fe_zero_uops":"0x0400019c","mem_stalls":"0x140014a3","l2_misses":raw}
        manifest["profile_sha256"]=digest(p)
        target=stage/"target"
        env.update(CARGO_TARGET_DIR=str(target),TMPDIR=str(stage))
        bins=stage/"bin";bins.mkdir()
        for m in M:
            print("编译",m,flush=True)
            log=out/(m+".build.log")
            with log.open("w") as h:
                try:
                    run("cargo","+nightly-2026-06-02","build","--locked","--release",
                        "--features","light,16k_page,pt_profile_expand,"+feat[m],"--bin","tpcc_page_profile",
                        cwd=lib,env=env,stdout=h,stderr=sp.STDOUT)
                except sp.CalledProcessError:
                    print(log,log.read_text()[-2400:]);raise
            exe=bins/m
            shutil.copy2(target/"release/tpcc_page_profile",exe)
            e=env.copy()
            if m=="lean-swip":e["LIPAH_BACKEND"]=m
            info=sp.check_output([exe,"--print-profile-config"],env=e,text=True).split()
            check("backend="+m in info and "page_size_bytes=16384" in info,info)
            manifest["executables"][m]=digest(exe)
        write_meta()
        snaps={}
        for loader in ["hash","lean-swip"]:
            snap=base/("base-"+loader+"-w8")
            if not snap.exists():
                snap=out/snap.name
                snap.mkdir()
                e=env.copy();e.update(TPCC_PAGE_STATS="off",LEAN_PROFILE="txn")
                if loader=="lean-swip":e["LIPAH_BACKEND"]=loader
                cmd=[bins/loader,"--db-dir",snap/"db","--num-warehouses",8,"--buffer-mib",1024]
                run(*cmd,"--phase","load",env=e)
                run(*cmd,"--phase","catalog","--page-catalog",snap/"pages.csv",env=e)
            check((snap/"db").is_dir() and sum(1 for _ in (snap/"pages.csv").open())>32769,("快照异常",snap))
            snaps[loader]=snap
            manifest["snapshots"][loader]=dict(path=str(snap),catalog=digest(snap/"pages.csv"))
        write_meta()
        allruns=[]
        for i,m in enumerate(M,1):
            print(f"[{i}/6] 开始 {m}，200 秒，单轮",flush=True)
            case=out/(m+"-r1-LIGHT")
            case.mkdir()
            snap=snaps["lean-swip" if m=="lean-swip" else "hash"]
            e=env.copy()
            if m=="lean-swip":e["LIPAH_BACKEND"]=m
            with tempfile.TemporaryDirectory(dir=out,prefix="db-copy.") as tmp:
                image=P(tmp)/"db"
                run("cp","-a","--sparse=always","--reflink=auto",snap/"db",image)
                for f in image.rglob("*"):
                    if f.is_file():
                        with f.open("rb") as h:
                            os.fsync(h.fileno())
                            os.posix_fadvise(h.fileno(),0,0,os.POSIX_FADV_DONTNEED)
                with (case/"run.log").open("w") as h:
                    run(bins/m,"--phase","run","--db-dir",image,"--num-warehouses",8,
                        "--buffer-mib",512,"--num-threads",3,"--warmup-secs",0,"--exec-time",200,
                        "--monitor-interval-s",20,"--page-catalog",snap/"pages.csv",
                        "--profile-dir",case/"profile",env=e,stdout=h,stderr=sp.STDOUT)
            run(sys.executable,lib/"scripts/check-native-profile.py",case,"on")
            run(sys.executable,lib/"scripts/check-four.py",case/"profile")
            result=collect(case,m,strict=True)
            allruns.append(result)
            emit(out,allruns)
            absent=[k for k in ("cycles","instructions","l2_misses","dtlb_load_misses","branch_misses","llc_load_misses","fe_zero_uops","mem_stalls") if result[2][k]=="NA"]
            for k,v in result[2].items():
                if k.endswith("_min_coverage") and v!="NA" and v<0.99:
                    print("[WARN]",m,k,format(v,".2%"))
            if absent:print("本机未获得有效 PMU 数据",", ".join(absent),"详见 pmu-workers.csv",flush=True)
            print("[通过]",m,"TPS",result[0]["tps"],"IPC",result[2]["ipc"],flush=True)
    with zipfile.ZipFile(out/"audit-light5.zip","w",zipfile.ZIP_DEFLATED) as z:
        for f in sorted(out.rglob("*")):
            if f.is_file() and (f.suffix in {".py",".patch",".rs",".json",".csv",".log"} or (not f.suffix and "profile" in f.parts)):
                z.write(f,f.relative_to(out))
    print("本轮数据与校验完成",out,flush=True)
    last=here/"last-result.txt"
    last.write_text(str(out)+"\n")
    run(sys.executable,here/"plots.py",out)
    print("六种机制各一轮，G2-on 全部完成",out/"audit-light5.zip")
if __name__=="__main__":main()
