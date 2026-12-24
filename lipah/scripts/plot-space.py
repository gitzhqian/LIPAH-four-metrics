"""Compare a single complete g2-on suite. All bars are means of per-run values."""
import argparse
import csv
import math
from pathlib import Path
import matplotlib
matplotlib.use("Agg")
import matplotlib.pyplot as plt
import numpy as np
from space_metrics import PARTS, windows, read

LABELS = {"hash":"Hash", "hash-spin":"Hash-spin", "calico":"Calico", "lipah":"LIPAH",
          "predicache":"PrediCache", "vmcache":"vmcache", "lean-pid":"lean-pid", "lean-swip":"lean-swip"}
LEGEND = ["Mapping and links", "Page / frame descriptors", "Allocation and replacement"]
COLORS = ["#2279B2", "#139B83", "#EC8020"]


def load(source):
    data = {}
    cases = list(source.glob("w*/*/r*/profile/summary"))
    if not cases:
        raise ValueError(f"没有找到 G2 插桩数据 {source}")
    if len({p.parents[3] for p in cases}) != 1:
        raise ValueError("一次只能绘制一种仓库规模")
    expected = None
    for p in cases:
        mode, rep = p.parents[2].name, p.parents[1].name
        if mode not in LABELS or (mode,rep) in data:
            raise ValueError(str(p))
        rows = windows(p)
        bounds = [(a,b) for m,a,b,n,parts in rows]
        if not rows or any(m != mode for m,*_ in rows) or (expected and expected != bounds):
            raise ValueError(f"机制或窗口不一致 {p}")
        expected = bounds
        data[mode,rep] = rows
    modes = [m for m in LABELS if any(b==m for b,r in data)]
    reps = sorted({r for b,r in data})
    if len(data) != len(modes)*len(reps):
        raise ValueError("各机制的重复轮次不一致")
    return modes,reps,expected,data


def plot(source, dest):
    modes,reps,bounds,data = load(source)
    dest.mkdir(parents=True,exist_ok=True)
    for metric,title,unit in [("management_space","Management Space","Mean metadata (MiB)"),
                              ("space_overhead","Space Overhead","Byte·seconds / successful fix")]:
        absolute = metric == "management_space"
        cols = min(5,len(bounds))
        lines = math.ceil(len(bounds)/cols)
        fig, axes = plt.subplots(lines,cols,figsize=(4.5*cols,3.6*lines+1.2),sharey=True,squeeze=False)
        with (dest/(metric+"-plotted.csv")).open("w",newline="") as f:
            writer = csv.writer(f)
            writer.writerow(["backend","start_s","end_s",*PARTS,"total","mean_fixes_s","repeats","unit"])
            for i,(left,right) in enumerate(bounds):
                ax=axes.flat[i]
                bars=[]
                for mode in modes:
                    values=[]
                    rates=[]
                    for rep in reps:
                        _,_,_,n,area=data[mode,rep][i]
                        denominator=(right-left)*2**20 if absolute else n
                        values.append(np.array(area)/denominator if denominator else np.full(3,np.nan))
                        rates.append(n/(right-left))
                    mean=np.mean(values,axis=0)
                    writer.writerow([mode,left,right,*mean,mean.sum(),np.mean(rates),len(reps),unit])
                    bars.append(mean)
                base=np.zeros(len(modes))
                for vals,color,label in zip(np.array(bars).T,COLORS,LEGEND):
                    ax.bar(range(len(modes)),vals,bottom=base,color=color,label=label,width=.73)
                    base+=vals
                for x,y in enumerate(base):
                    ax.annotate(f"{y:.3g}" if np.isfinite(y) else "N/A",(x,y if np.isfinite(y) else 0),
                                xytext=(0,4),textcoords="offset points",ha="center",fontsize=8)
                ax.set_title(f"{left:g}–{right:g} s",fontsize=12)
                ax.set_xticks(range(len(modes)),[LABELS[m] for m in modes],rotation=50,ha="right")
                ax.grid(axis="y",alpha=.2)
                ax.set_axisbelow(True)
                if i%cols==0:
                    ax.set_ylabel(unit)
        for ax in list(axes.flat)[len(bounds):]:
            ax.set_visible(False)
        axes.flat[0].set_ylim(0,max(axes.flat[0].get_ylim()[1]*1.12,1e-9))
        fig.suptitle("TPC-C  |  "+title,fontsize=16,y=.99)
        fig.legend(*axes.flat[0].get_legend_handles_labels(),loc="upper center",bbox_to_anchor=(.5,.93),ncol=3 if cols>=3 else 1,frameon=False,fontsize=10)
        fig.tight_layout(rect=(0,0,1,.83 if cols>=3 else .68))
        for ext in ("png","pdf"):
            fig.savefig(dest/(metric+"."+ext),dpi=180,bbox_inches="tight")
        plt.close(fig)
    print(dest)


def main():
    parser=argparse.ArgumentParser()
    parser.add_argument("source",type=Path,help="g2-on.* directory or tpcc-seven root")
    parser.add_argument("-o","--output",type=Path)
    args=parser.parse_args()
    root=args.source.resolve()
    if not list(root.glob("w*/*/r*/profile/summary")):
        options=[]
        for file in root.rglob("g2-on.*/performance.csv"):
            rows=read(file)
            runs={(r["backend"],"r"+r["repeat"]) for r in rows}
            if len({m for m,r in runs})<7 or len(runs)!=len(rows):
                continue
            if all(r.get("cc")=="lipah_native_nowait_2pl_v1" and
                   (file.parent/("w"+r["warehouses"])/r["backend"]/("r"+r["repeat"])/"profile/summary/space_samples.csv").is_file() for r in rows):
                options.append(file)
        if not options:
            raise SystemExit("没有新版完整 g2-on 结果，请先运行开启插桩的 G2。")
        root=max(options,key=lambda p:p.stat().st_mtime).parent
    print("G2",root)
    plot(root,args.output or root/"figures-space")


if __name__=="__main__":
    main()
