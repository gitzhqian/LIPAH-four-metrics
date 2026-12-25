import csv,math
from pathlib import Path as P
M="hash calico lipah predicache vmcache lean-swip".split()
paths=['path_direct_no_wait', 'path_chasing_no_wait', 'path_wait_lock', 'path_wait_io', 'path_wait_retry']
phases="translation mapping alloc reference move validate".split()
hw="cycles instructions branch_misses dtlb_load_misses fe_zero_uops mem_stalls llc_load_misses l2_misses".split()
def check(x,msg):
    if not x:raise ValueError(str(msg))
def read(p):
    with p.open(encoding="utf-8-sig",newline="") as f:return list(csv.DictReader(f))
def save(path,data):
    if not data:return
    t=path.with_suffix(".new")
    with t.open("w",newline="") as f:
        w=csv.DictWriter(f,fieldnames=list(dict.fromkeys(k for row in data for k in row)))
        w.writeheader();w.writerows(data)
    t.replace(path)
def ratio(a,b):
    return a/b if isinstance(a,(float,int)) and isinstance(b,(float,int)) and b else "NA"
def pmu(m,worker,n,fix,c):
    out=dict(backend=m,scope="workers_full_including_drain",fixes=fix,commits=c)
    samples=[]
    check(len(worker)==n and len(set(w["tid"] for w in worker))==n,(m,"PMU worker count",worker))
    for k in hw:
        scaled=[];fracs=[]
        for w in worker:
            count,enabled,running,errno=map(int,w[k].split(","))
            valid=not errno and 0<running<=enabled
            frac=running/enabled if valid else 0
            value=count/frac if valid and frac>=0.10 else "NA"
            samples.append(dict(backend=m,tid=w["tid"],event=k,count=count if valid else "NA",
                enabled_ns=enabled,running_ns=running,errno=errno,running_fraction=frac if valid else "NA",scaled=value))
            if value!="NA":scaled.append(value)
            fracs.append(frac)
        v=sum(scaled) if len(scaled)==n else "NA"
        out[k]=v;out[k+"_per_fix"]=ratio(v,fix);out[k+"_per_commit"]=ratio(v,c)
        out[k+"_min_coverage"]=min(fracs) if min(fracs)>0 else "NA"
    out["ipc"]=ratio(out["instructions"],out["cycles"])
    for k in ["fe_zero_uops","mem_stalls"]:
        out[k+"_per_cycle"]=ratio(out[k],out["cycles"])
    return out,samples
def collect(case,m,strict=False):
    log=(case/"run.log").read_text().splitlines()
    def fields(name):
        return [dict(k.split("=",1) for k in x.split()[1:]) for x in log if x.startswith(name+" ")]
    cfg,=fields("tpcc_config");mt,=fields("tpcc_metrics")
    check(m==cfg["backend"],cfg)
    p=case/"profile";d=p/"summary"
    model=(d/"light-model").read_text().strip()
    check(model=="access5-v1" or (not strict and model=="access8-v1"),(model,d))
    if strict:
        for k,v in dict(warehouses=8,threads=3,buffer_mib=512,page_size_bytes=16384,seed=73,duration_s=200,
                        warehouse_selection="random-per-attempt",warmup_s=0,lipah_hints="bp+slot" if m=="lipah" else "off").items():
            check(cfg.get(k)==str(v),(k,v,cfg))
    audit,=read(d/"audit.csv")
    check(all(int(audit[k])==0 for k in ("unknown_routes","bugs","tsc_regressions","invalid_lifecycle")),audit)
    tx=read(d/"transactions.csv");cpu=read(p/"cpu.csv");lat=fields("tpcc_window_latency")
    n=len(cpu);step=int(cfg["duration_s"])/n
    check(n>=2 and (not strict or n==10) and len(tx)==len(lat)==n+1,(m,n,len(tx),len(lat)))
    def table(name):
        y=read(d/(name+".csv"))
        check([r["scope"] for r in y]==["total"]+["interval"]*n+["drain"],(m,name))
        check(all(r["backend"]==m and int(r["window_id"])==i for i,r in enumerate(y)),name)
        z=[{k:int(v) for k,v in r.items() if k not in ["backend","frame_space","scope","window_id","end_s"] and "_per_" not in k} for r in y]
        for k in z[0]:check(z[0][k]==sum(r[k] for r in z[1:]),(m,k))
        return z
    tabs=[table(k) for k in ["light","access_method","node_io"]]
    if m=="predicache":tabs.append(table("pre_counts"))
    if m=="lipah":tabs.append(table("hint_usage"))
    rows=[]
    for i,rr in enumerate(zip(*tabs)):
        x={k:v for a in rr for k,v in a.items()}
        x["fixes"]=f=x["internal_fixes"]+x["leaf_fixes"]
        if model=="access8-v1":
            for side,old in [("d_","path_direct_wait"),("c_","path_chasing_wait")]:
                check(sum(x[side+k] for k in ("lock","io","retry"))==x[old],(m,i,side))
            for key,k in zip(paths[2:],("lock","io","retry")):
                x[key]=x["d_"+k]+x["c_"+k]

        check(all(k in x for k in paths),(m,i,"missing columns"))

        x["waited"]=w=sum(x[k] for k in paths[2:])

        check(
            w==x["path_direct_wait"]+x["path_chasing_wait"],
            (m,i,"wait")
        )

        x["direct"]=x[paths[0]]+x["path_direct_wait"]

        check(
            min(x[k] for k in paths)>=0
            and sum(x[k] for k in paths)==f,
            (m,i,"sum")
        )

        check(
            x[paths[0]]<=x["direct"]<=f-x[paths[1]],
            (m,i,"route")
        )

        if m=="predicache":
            check(
                x["direct"]==x["pre_confirmed_fix"],
                (m,i,"prediction")
            )
        check(x["mapping"]==x["map_maint"]+x["map_rd"]+x["map_wr"],(m,i,"map"))
        check(x["translation"]==x["trans_prefetch"]+x["trans_serial"],(m,i,"translation"))
        if m in ("hash","calico"):check(x["direct"]==0,(m,i,"unexpected direct"))
        if m=="lipah":check(x["direct"]==x["hint_direct_fix"] and f==x["hint_fallback_fix"]+x["direct"],(m,i,"hint"))
        if m=="vmcache":check(x["alloc"]==x["vm_meta_alloc"]+x["vm_page_in"]+x["vm_discard"] and x["move"]==0 and x["direct"]==f,(m,i,"VA"))
        if m=="predicache":
            check(f==x["pre_confirmed_fix"]+x["pre_redirect_fix"]+x["pre_opm_miss_fix"]+x["pre_unknown_fix"] and x["pre_unknown_fix"]==0,(m,i,"OPM resolution"))
            check(x["translation"]==x["opm"] and x["move"]==x["moved"]==x["pre_displace"]+x["pre_promote_free"]+2*x["pre_swap"] and x["pre_copies"]==x["move"]+x["pre_swap"],(m,i,"Pre"))
        rows.append(x)
    allx=rows[0];c=int(mt["commits"])
    check(c==allx["commits"]==sum(int(t["commits"]) for t in tx)>0,(m,"commit"))
    if m=="vmcache":check(allx["vm_page_in"]==allx["page_reads"],"page-in count")
    check(allx["map_contended"]<=allx["map_rd"]+allx["map_wr"],(m,"map contention"))
    windows=[];space=[q for q in read(d/"space_efficiency.csv") if q["scope"]=="interval"]
    check(len(space)==n,(d,"space"))
    for i,(u,t,y,v) in enumerate(zip(cpu,tx,lat,space),1):
        x=rows[i]
        check(all(int(q["window_id"])==i for q in [u,t,y,v]) and int(v["successful_fixes"])==x["fixes"] and x["commits"]==int(t["commits"])==int(y["commits"]),(m,i))
        windows.append(dict(backend=m,window=i,end_s=i*step,tps=x["commits"]/step,
            avg_us=float(y["avg_latency_us"] or 0),p99_us=float(y["p99_latency_us"] or 0),sys_aborts=int(t["sys_aborts"]),
            user_aborts=int(t["user_aborts"]),management_byte_seconds=float(v["management_byte_seconds"]),
            process_cpu_ns=int(u["process_cpu_ns"]),**x))
    def pooled(a):
        z={k:sum(v[k] for v in a) for k in list(allx)+["sys_aborts","user_aborts","management_byte_seconds","process_cpu_ns"]}
        ns=sum(v["avg_us"]*v["commits"] for v in a)
        f=z["fixes"];co=z["commits"];w=z["waited"]
        check(f>0 and co>0,("empty interval",m))
        z.update(backend=m,start_s=a[0]["end_s"]-step,end_s=a[-1]["end_s"],tps=co/(len(a)*step),avg_ms=ns/co/1000,
                 abort_pct=100*(z["sys_aborts"]+z["user_aborts"])/(co+z["sys_aborts"]+z["user_aborts"]),
                 wait_pct=100*w/f,direct_pct=100*z["direct"]/f,cpu_us_commit=z["process_cpu_ns"]/co/1000,
                 cpu_ns_fix=z["process_cpu_ns"]/f,io_ms_commit=(z["read_ns"]+z["write_ns"])/co/1e6,
                 kfix_s_mib=ratio(f*1048576/1000,z["management_byte_seconds"]))
        for k in phases+paths+"waited map_maint map_rd map_wr map_contended map_olc_retry trans_prefetch trans_serial dir_probe segment_switch flight_lookup vm_meta_alloc vm_page_in vm_discard upgrade_blocked retry_matched retry_unmatched structure_busy".split():
            z[k+"_1k"]=z[k]*1000/f
        for k in "fixes internal_fixes leaf_fixes page_reads page_writes waited clock_freed".split():
            z[k+"_commit"]=z[k]/co
        if m=="lipah":
            z["bp_hint_raw_hit_pct"]=ratio(100*z["bp_frame_hits"],z["bp_frame_hits"]+z["bp_table_fallbacks"])
            z["bp_hint_direct_fix_pct"]=ratio(100*z["hint_direct_fix"],f)
            z["slot_hint_hit_pct"]=ratio(100*z["slot_hits"],z["slot_hits"]+z["slot_misses"])
        if m=="predicache":
            z["resident_prediction_hit_pct"]=ratio(100*z["pre_confirmed_fix"],z["pre_confirmed_fix"]+z["pre_redirect_fix"])
            z["prediction_hit_pct"]=ratio(100*z["hit"],z["predict"])
            z["home_load_pct"]=ratio(100*z["pre_load_home"],z["pre_load_home"]+z["pre_load_busy"])
        for kind in ["frame_use","page_residency"]:
            v=read(d/(kind+".csv"))
            end=[v for v in v if v["scope"]=="snapshot" and int(v["window_id"])==n]
            check(len(end)==1,kind)
            for k,t in end[0].items():
                if k.startswith(("residency_","frames_total","unused","used_once","reused")):z[k]=int(t)
        return z
    pm,detail=pmu(m,fields("g2_pmu"),int(cfg["threads"]),allx["fixes"],c)
    full=dict(backend=m,tps=float(mt["throughput_ops_s"]),commits=c,elapsed_s=mt["elapsed_s"],
        avg_ms=float(mt["avg_latency_us"])/1000,p99_ms=float(mt["p99_latency_us"])/1000,sys_aborts=mt["sys_aborts"],user_aborts=mt["user_aborts"])
    return full,windows,pm,detail,pooled(windows),pooled(windows[1:])
def emit(out,runs):
    for i,name in enumerate(["performance","performance-windows","microarchitecture","pmu-workers","all-windows","steady"]):
        data=[y for r in runs for y in r[i]] if i in (1,3) else [r[i] for r in runs]
        save(out/(name+".csv"),data)

    data=[]
    for r in runs:
        z=r[-1]
        d={
            k:z[k]
            for k in [
                "backend",
                "start_s",
                "end_s",
                "fixes",
                "direct_pct",
                "wait_pct",
                "txn_lock_reject"
            ]+paths
        }
        d.update({
            k+"_pct":100*z[k]/z["fixes"]
            for k in paths
        })
        data.append(d)

    save(out/"access5.csv",data)
