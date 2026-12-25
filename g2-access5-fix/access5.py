from pathlib import Path as P
import tempfile,shutil

keys="path_direct_no_wait path_chasing_no_wait path_wait_lock path_wait_io path_wait_retry".split()

def one(s,a,b):
    if s.count(a)!=1: raise ValueError(("版本不匹配",a[:70],s.count(a)))
    return s.replace(a,b)

def cut(s,a,b,t):
    i=s.index(a)
    return s[:i]+t+s[s.index(b,i):]

def patch(lib):
    p=lib/"src/page_access_profile.rs"
    s=p.read_text()

    s=cut(s,"// Bits 0..6","thread_local!",'''#[derive(Clone,Copy,Default,PartialEq,Eq,PartialOrd,Ord)]
enum Delay { #[default] None, Retry, Lock, Io }

fn cause(w:Wait)->Delay {
    match w {
        Wait::ReadIo|Wait::Writeback=>Delay::Io,
        Wait::Lock|Wait::InFlight=>Delay::Lock,
        Wait::Version|Wait::FreeFrame|Wait::RetryBackoff=>Delay::Retry
    }
}

fn mark5(f:&mut Fix,d:Delay){
    f.why=f.why.max(d)
}

pub fn wait5(w:Wait){
    with_fix(|f|mark5(f,cause(w)))
}
''')

    s=s.replace("u64,u16,bool","u64,Delay,bool")

    s=cut(s,"fn bits5(","fn finish5(","")

    s=cut(s,"#[cfg(test)]\nmod light5_unit","// User-mode worker", """#[test]
fn access5_priority() {
    for a in [Delay::None,Delay::Retry,Delay::Lock,Delay::Io] {
        for b in [Delay::None,Delay::Retry,Delay::Lock,Delay::Io] {
            let mut f=Fix::default();
            mark5(&mut f,a);
            mark5(&mut f,b);
            mark5(&mut f,a);
            assert!(f.why==a.max(b));
        }
    }
}
""")

    s=cut(
        s,
        "wait_latch_fix,",
        "map_rd,map_wr",
        "path_wait_lock,path_wait_io,path_wait_retry,txn_lock_reject,"
    )

    for a,b in [
        ("wait5(7)","wait5(Wait::Lock)"),
        ("wait5(w as usize)","wait5(w)"),
        ("wait:bool, why:u16","why:Delay"),
        ("self.wait as usize","(self.why!=Delay::None) as usize"),
        ("f.wait = true","mark5(f,Delay::Retry)"),

        ("wait: n % 2 == 1, why:0",
         "why:if n%2==1 {Delay::Retry}else{Delay::None}"),

        ("PageId,usize,usize,u16",
         "PageId,usize,usize,Delay"),

        ("save5(tag:u64,why:u16)",
         "save5(tag:u64,w:Wait)"),

        ("mark5(f,why|64)",
         "mark5(f,cause(w))"),

        ("mark5(f,64)",
         "mark5(f,Delay::Retry)"),

        ("mark5(f,1<<4)",
         "mark5(f,Delay::Retry)"),

        ("mark5(f,1<<(w as usize))",
         "mark5(f,cause(w))"),

        ("fn finish5(f:Fix",
         "fn finish5(mut f:Fix"),

        ("let class = f.classify();",'''if cfg!(feature="bp_predicache") && f.pred5!=0 {
            f.route=Some(f.pred5!=1);
        }
        let class=f.classify();'''),

        ("bits5(row,f.why);",
         "if f.why!=Delay::None {inc5(row,L+37+f.why as usize)}"),

        ("bits5(row, (1|64)&!why);",'''if why<Delay::Lock {
                    if why==Delay::Retry {
                        let n=&row[L+38];
                        n.store(n.load(Relaxed).checked_sub(1).unwrap(),Relaxed);
                    }
                    inc5(row,L+39);
                }'''),

        ('dir.join("light-model"),"light5"',
         'dir.join("light-model"),"access5-v1"'),

        ('_ => csv(&row[start..end]),','''"light"=>csv(&[&row[L..L+38], &[row[L+39],row[L+40],row[L+38],row[L+45]], &row[L+46..N]].concat()),
                    _ => csv(&row[start..end]),''')

    ]:
        s=one(s,a,b)

    p.write_text(s)

    p=lib/"src/bp/lean/pool.rs"

    s=one(
        p.read_text(),
        "pt::save5(tag,1);",
        "pt::save5(tag,Wait::Lock);"
    )

    p.write_text(one(
        s,
        "pt::save5(tag,1<<3);",
        "pt::save5(tag,Wait::FreeFrame);"
    ))

    p=lib/"src/txn_storage/locktable.rs"
    s=p.read_text()

    for op in ("shared","exclusive","upgrade"):

        i=s.index(
            "    pub fn try_"+op+"(",
            s.index("impl ConcurrentLockTable {")
        )

        j=s.index("\n    }",i)

        t=one(
            s[i:j],
            "match self.hashmap.entry(key)",
            "let ok=match self.hashmap.entry(key)"
        )

        s=s[:i]+t+''';
        if !ok {crate::page_access_profile::light(45)}
        ok'''+s[j:]

    p.write_text(s)


if __name__=="__main__":

    src=P("g2-light5-intel")
    dst=P("g2-access5-fix")

    files={
        k:(src/k).read_text()
        for k in [
            "base.rs",
            "extra.rs",
            "run.py",
            "report.py",
            "plots.py"
        ]
    }

    files["access5.py"]=P(__file__).read_text()

    print("[OK] LIGHT5 Intel 基线")

    # 在临时副本进行完整匹配检查
    with tempfile.TemporaryDirectory(dir=".") as tmp:

        lib=P(tmp)

        for k in (
            "src/page_access_profile.rs",
            "src/bp/lean/pool.rs",
            "src/txn_storage/locktable.rs"
        ):

            (lib/k).parent.mkdir(
                parents=True,
                exist_ok=True
            )

            shutil.copyfile(P("lipah")/k,lib/k)

        p=lib/"src/page_access_profile.rs"

        p.write_text(
            one(
                p.read_text(),
                files["base.rs"],
                files["extra.rs"]
            )
        )

        patch(lib)

    print("[OK] 公共 Fix 统计框架")
    print("[OK] 取消等待原因位图")
    print("[OK] 五分类独占等待统计")
    print("[OK] PrediCache 预测直达统计")
    print("[OK] Lean-swip 等待传递")
    print("[OK] NoWait 事务锁拒绝统计")

    # 实验执行脚本
    s=one(
        files["run.py"],
        'here/"extra.rs"):',
        'here/"extra.rs",here/"access5.py"):'
    )

    s=one(
        s,
        '        manifest["pmu_intel"]=',
        '''        from access5 import patch as apply5
        apply5(lib)
        manifest["access_method"]="access5-v1"
        manifest["pmu_intel"]='''
    )

    files["run.py"]=s.replace(
        "g2-on.light5.",
        "g2-on.access5."
    )

    print("[OK] G2 单轮执行脚本")

    # 汇总与严格校验
    s=cut(
        files["report.py"],
        'paths="',
        'phases="',
        "paths="+repr(keys)+"\n"
    )

    s=one(
        s,
        'check((d/"light-model").read_text().strip()=="light5",d)',
        '''model=(d/"light-model").read_text().strip()
    check(model=="access5-v1" or (not strict and model=="access8-v1"),(model,d))'''
    )

    s=cut(
        s,
        '        x["waited"]=',
        '        check(x["mapping"]',
        '''        if model=="access8-v1":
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
'''
    )

    s=one(
        s,
        '("hash","calico","predicache")',
        '("hash","calico")'
    )

    files["report.py"]=one(
        s,
        "paths+reasons+",
        "paths+"
    )+'''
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
'''

    print("[OK] 四分类原始校验接口保留")
    print("[OK] 五分类互斥及总数校验")
    print("[OK] access5.csv 汇总")

    # Access Method 单张五分类堆叠柱状图
    s=one(
        files["plots.py"],
        "phases,reasons,paths",
        "phases,paths"
    )

    s=one(
        s,
        '    emit(root,runs)',
        '''    models={(root/(m+"-r1-LIGHT")/"profile/summary/light-model").read_text().strip() for m in M}
    check(len(models)==1,"mixed runs")
    if "access8-v1" in models:
        root=P(tempfile.mkdtemp(dir=root,prefix="redraw-access5-"))
    emit(root,runs)'''
    )

    files["plots.py"]=cut(
        s,
        '        fig,axes=setup("Access method"',
        '        fig,axes=setup("Management events"',
        '''        fig,(a,)=setup("Access method",scope+"    /    successful fixes (%)",(1,1),(13,7.2),.14,.735)

        colors=[
            "#007D73",
            "#375B95",
            "#DF941E",
            "#C94948",
            "#8754A5"
        ]

        labels=[
            "Direct · no wait",
            "Chasing · no wait",
            "Wait · lock / latch",
            "Wait · I/O",
            "Wait · retry"
        ]

        x=np.arange(6)
        b=np.zeros(6)

        style(a)

        for k,col,lab in zip(paths,colors,labels):

            v=100*vals(s,k)/vals(s,"fixes")

            a.bar(
                x,v,
                bottom=b,
                width=.68,
                color=col,
                label=lab
            )

            for i,y in enumerate(v):
                if y>=6:
                    a.text(
                        i,b[i]+y/2,
                        f"{y:.2f}%",
                        ha="center",
                        va="center",
                        color="white",
                        weight="bold"
                    )

            b+=v

        check(np.allclose(b,100),"access5")

        for i,w in enumerate(vals(s,"wait_pct")):
            a.text(
                i,102,
                f"Wait {w:.2f}%",
                ha="center",
                fontsize=10
            )

        a.set(
            ylim=(0,108),
            yticks=range(0,101,20)
        )

        a.set_xticks(x,names)

        a.legend(
            ncol=5,
            loc="lower center",
            bbox_to_anchor=(.5,1.03),
            frameon=False
        )

        save(
            fig,
            "access-method",
            "Each fix counts once. I/O takes priority over lock or latch contention, then retry. Lock includes waiting for an in-flight load."
        )
'''
    )

    print("[OK] Access Method 单张五分类图")
    print("[OK] 保留原有其它指标绘图")

    # 安装前统一检查
    if dst.is_symlink():
        raise SystemExit(str(dst))

    dst.mkdir(exist_ok=True)

    for k,v in files.items():

        if k.endswith(".py"):
            compile(v,k,"exec")

        p=dst/k

        if p.is_symlink() or (
            p.exists() and p.read_text()!=v
        ):
            raise SystemExit("已有不同版本 "+str(p))

    for k,v in files.items():

        if not (dst/k).exists():
            with (dst/k).open("x") as f:
                f.write(v)

    print("="*72)
    print("[PASS] Access Method 五分类修正版安装完成")
    print("安装目录",dst.resolve())
    print("原始 LIGHT5 Intel 文件保持不变")
    print("原始实验数据保持不变")
    print("没有修改 check-four.py")
    print("="*72)

