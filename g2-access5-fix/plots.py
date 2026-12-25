"""Recompute charts and CSVs from one raw LIGHT5 round, without executing the DB."""
import os,sys,tempfile
from pathlib import Path as P
from report import M,collect,emit,phases,paths,check,hw
import matplotlib
matplotlib.use("Agg")
import numpy as np
from matplotlib import pyplot as plt
from matplotlib.backends.backend_pdf import PdfPages
from matplotlib.ticker import MaxNLocator
from matplotlib.colors import LinearSegmentedColormap
names=["Hash-slice","Calico","LIPAH","PrediCache","vmcache","Lean-swip"]
short=["Hash","Calico","LIPAH","Pre","vmcache","Lean"]
palette=["#1175ac","#00886b","#c9580a","#b14f84","#db9716","#394653"]
ink="#183046";gray="#546a78"
plt.rcParams.update({"font.family":"DejaVu Sans","font.size":10,"text.color":ink,
    "axes.labelcolor":gray,"axes.edgecolor":"#c4ced6","xtick.color":ink,"ytick.color":gray,
    "axes.spines.top":False,"axes.spines.right":False,"axes.spines.left":False,
    "axes.axisbelow":True,"axes.titlesize":13,"axes.titlepad":12,"axes.titleweight":"bold",
    "pdf.fonttype":42,"axes.formatter.useoffset":False})
def fmt(x):
    if not np.isfinite(x):return "NA"
    if x==0:return "0"
    return f"{x:,.0f}" if abs(x)>=10000 else f"{x:,.1f}" if abs(x)>=100 else f"{x:.2f}" if abs(x)>=.1 else f"{x:.2g}"
def vals(rows,key):
    return np.array([float(r[key]) if r.get(key) not in ("NA",None,"") else np.nan for r in rows])
def style(ax):
    ax.grid(axis="y",color="#dee6eb",lw=.8)
    ax.tick_params(axis="both",length=0,pad=6,labelsize=9)
    ax.yaxis.set_major_locator(MaxNLocator(5,min_n_ticks=3))
def setup(title,scope,shape=(1,1),size=(14,7.2),bottom=.16,top=.78,hspace=.6,wspace=.22):
    fig,a=plt.subplots(*shape,figsize=size,squeeze=False)
    fig.subplots_adjust(left=.065,right=.975,top=top,bottom=bottom,wspace=wspace,hspace=hspace)
    fig.text(.04,.938,title,fontsize=19,weight="bold")
    fig.text(.04,.885,"TPC-C  G2    /    LIGHT5    /    "+scope,color=gray,fontsize=11)
    return fig,a.ravel()
def bars(a,v,title,labels=short):
    style(a);a.set_title(title,loc="left")
    a.set_xticks(range(6),labels,rotation=22,ha="right")
    top=max([x for x in v if np.isfinite(x)]+[1e-10])
    a.set_ylim(0,1.26*top if top>1e-8 else 1)
    if top<1e-8:a.set_yticks([])
    a.bar(range(6),np.nan_to_num(v),width=.67,color=palette)
    for i,x in enumerate(v):
        a.annotate(fmt(x),(i,x if np.isfinite(x) else 0),xytext=(0,4),textcoords="offset points",ha="center",fontsize=9,color=ink if np.isfinite(x) else gray)
def stack(a,series,labels,cols,title,lim=None):
    style(a);a.set_title(title,loc="left")
    base=np.zeros(6)
    for v,lab,col in zip(series,labels,cols):
        a.bar(range(6),v,bottom=base,color=col,width=.67,label=lab)
        base+=v
    a.set_xticks(range(6),short,rotation=23,ha="right")
    a.set_ylim(0,lim or max(.01,max(base))*1.14)
    a.legend(frameon=False,fontsize=8.6,ncol=2 if len(labels)>2 else 1,loc="upper center",bbox_to_anchor=(.5,-.155),columnspacing=1.2,handlelength=1.4)
def make(root):
    runs=[collect(root/(m+"-r1-LIGHT"),m) for m in M]
    models={(root/(m+"-r1-LIGHT")/"profile/summary/light-model").read_text().strip() for m in M}
    check(len(models)==1,"mixed runs")
    if "access8-v1" in models:
        root=P(tempfile.mkdtemp(dir=root,prefix="redraw-access5-"))
    emit(root,runs)
    s=[r[-1] for r in runs];allw=[r[-2] for r in runs];pm=[r[2] for r in runs]
    out=root/"figures";out.mkdir(exist_ok=True)
    scope=f"{s[0]['start_s']:g}–{s[0]['end_s']:g} s    /    pooled counts"
    with PdfPages(out/"all-figures.pdf") as pdf:
        def save(fig,key,note=""):
            if note:fig.text(.04,.024,note,color=gray,fontsize=9)
            pdf.savefig(fig)
            fig.savefig(out/(key+".png"),dpi=165)
            plt.close(fig)
        def grid(key,title,items,note="",source=s,sub=scope,shape=(2,3)):
            fig,axes=setup(title,sub,shape,(14.9,8.6),.127,.81,.67)
            for ax,(k,label) in zip(axes,items):bars(ax,vals(source,k),label)
            save(fig,key,note)
        fig,(a,)=setup("Access method",scope+"    /    successful fixes (%)",(1,1),(13,7.2),.14,.735)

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
        fig,axes=setup("Management events",scope+"    /    events per 1,000 successful fixes",(2,3),(15,8.6),.12,.813,.67)
        applicable=["tm","tma","tmarv","tmavx","a","arv"]
        for ax,k,key in zip(axes,phases,"tmarxv"):
            v=vals(s,k+"_1k")
            for j in range(6):
                if key not in applicable[j]:
                    check(v[j]==0,(names[j],k,v[j]));v[j]=np.nan
            bars(ax,v,"Validation" if k=="validate" else k.title())
        save(fig,"management-events","Mapping = successful mutations + shared and exclusive lock acquisitions. Contention is a subset. NA = inapplicable. Zero = no recorded event.")
        fig,(a,b,c)=setup("Address lookup and synchronization",scope+"    /    events per 1,000 successful fixes",(1,3),(16,7.3),.255,.76)
        stack(a,[vals(s,k+"_1k") for k in ["trans_serial","trans_prefetch"]],["Serial lookup","Prefetch before lookup"],["#246699","#c7792c"],"a    Translation attempts")
        stack(b,[vals(s,k+"_1k") for k in ["map_maint","map_rd","map_wr"]],["Mutation","Shared","Exclusive"],["#007c72","#508cc4","#945f96"],"b    Mapping operations")
        bars(c,vals(s,"map_contended_1k"),"c    Contended acquisitions")
        save(fig,"translation-mapping","Prefetch marks attempted overlap. PrediCache still depends on the returned frame ID. Optimistic read retries and Calico directory probes are separate diagnostics in steady.csv.")
        fig,(a,b,c)=setup("Prediction and hint outcomes",scope+"    /    percentages within each population",(1,3),(16,7.2),.18,.75,wspace=.49)
        pre=s[3];lip=s[2]
        def outcome(ax,title,records,col):
            ax.set_title(title,loc="left")
            ax.set_xlim(0,100);ax.grid(axis="x",color="#dee6eb")
            ax.set_yticks(range(len(records)),[v[0] for v in records],fontsize=9)
            ax.tick_params(length=0,pad=5);ax.set_xticks([0,25,50,75,100])
            for j,(_,num,den) in enumerate(records):
                pct=num*100/den if den else 0
                ax.barh(j,pct,color=col if j==0 else "#81a6b9",height=.48)
                ax.text(pct-1.5 if pct>=75 else pct+1.5,j,f"{pct:.2f}%" if den else "NA",va="center",ha="right" if pct>=75 else "left",color="white" if pct>=75 else ink,fontsize=10,weight="bold")
            ax.invert_yaxis()
        outcome(a,"a    LIPAH · successful fixes",[
            ("Frame hint",lip["hint_direct_fix"],lip["fixes"]),("Table path",lip["hint_fallback_fix"],lip["fixes"])],palette[2])
        outcome(b,"b    PrediCache · final lookup",[
            ("Confirmed",pre["pre_confirmed_fix"],pre["fixes"]),("Redirect",pre["pre_redirect_fix"],pre["fixes"]),("Missing",pre["pre_opm_miss_fix"],pre["fixes"])],palette[3])
        outcome(c,"c    PrediCache · page-ins",[
            ("Home",pre["pre_load_home"],pre["pre_load_home"]+pre["pre_load_busy"]),
            ("Busy fallback",pre["pre_load_busy"],pre["pre_load_home"]+pre["pre_load_busy"])],palette[3])
        save(fig,"prediction","Confirmed = resident page in its predicted frame. Missing = no entry at the last map lookup. A page placed at home can later be displaced. Slot hints are separate.")
        fig,(a,b)=setup("Transaction performance",f"0–{s[0]['end_s']:g} s    /    interval means",(1,2),(15,7),.16,.73)
        for ax,k,label,scale in [(a,"tps","Committed throughput (kTPS)",.001),(b,"avg_us","Mean latency (ms)",.001)]:
            style(ax);ax.set_title(label,loc="left");ax.set_xlabel("Window end (s)")
            for i,r in enumerate(runs):
                x=[w["end_s"] for w in r[1]];y=[w[k]*scale for w in r[1]]
                if k=="tps":x=[0]+x;y=[0]+y
                ax.plot(x,y,marker="os^DvP"[i],ms=5,color=palette[i],lw=2,label=names[i])
            ax.set_xlim(0,x[-1]*1.015);ax.set_ylim(bottom=0);ax.set_xticks([0]+[w["end_s"] for w in runs[0][1]])
        fig.legend(*a.get_legend_handles_labels(),frameon=False,ncol=6,loc="upper center",bbox_to_anchor=(.5,.86))
        save(fig,"performance","The origin is a visual reference for throughput only. P99 is available per window and for the full run.")
        grid("cpu-io","CPU, page traffic and I/O",[("cpu_us_commit","Process CPU (µs / commit)"),("cpu_ns_fix","Process CPU (ns / fix)"),("io_ms_commit","Read + write calls (ms / commit)"),("internal_fixes_commit","Internal fixes / commit"),("leaf_fixes_commit","Leaf fixes / commit"),("page_reads_commit","Page reads / commit")],"Counts include work by aborted attempts. I/O calls can hit the OS page cache. CPU and elapsed I/O are distinct measures.")
        grid("microarchitecture","Worker microarchitecture",[("cycles_per_fix","Cycles / fix"),("instructions_per_fix","Instructions / fix"),("ipc","Instructions per cycle"),("l2_misses_per_fix","L2 misses / fix"),("dtlb_load_misses_per_fix","dTLB load misses / fix"),("branch_misses_per_fix","Branch misses / fix"),("fe_zero_uops_per_fix","FE zero-uop cycles / fix"),("mem_stalls_per_fix","Memory stall cycles / fix"),("llc_load_misses_per_fix","LLC load misses / fix")],
            "User-mode worker counts include all transaction work. NA = unavailable or insufficient coverage. Per-fix normalization does not isolate the cost of a single lookup.",
            pm,"Full worker lifetime including drain    /    scaled Linux perf counts",(3,3))
        fig,(a,b)=setup("Frame use and page residency",f"Snapshot at {s[0]['end_s']:g} s",(1,2),(13.8,7.1),.26,.76)
        for ax,ks,labels,t in [(a,["unused","used_once","reused"],["Unused","Once","Reused"],"a    Frames (%)"),
             (b,["residency_never_resident_pids","residency_continuous_pids","residency_single_cycle_pids","residency_multiple_episodes_pids"],["Never resident","Continuous","Single cycle","Multiple episodes"],"b    Page IDs (%)")]:
            z=np.array([vals(s,k) for k in ks])
            stack(ax,z*100/z.sum(axis=0),labels,["#c5d3de","#1177a1","#008572","#d67939"],t,100)
        save(fig,"residency","vmcache tracks fixed virtual page slots. Other systems track physical buffer frames. The unused share does not measure free DRAM.")
        fig,aa=setup("Space efficiency",scope,(1,1),(10.8,6.7),.185,.742)
        bars(aa[0],vals(s,"kfix_s_mib"),"Successful kfix / (s · MiB of management space)",names)
        save(fig,"space-efficiency","Total successful fixes divided by integrated management space. Higher values indicate more page accesses per MiB-second.")
    print("绘图完成",out/"all-figures.pdf")
if __name__=="__main__":make(P(sys.argv[1]).resolve())
