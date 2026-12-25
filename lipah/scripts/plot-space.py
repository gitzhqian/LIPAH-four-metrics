from pathlib import Path
from collections import defaultdict
import argparse,csv,math

import matplotlib
matplotlib.use("Agg")

import matplotlib.pyplot as plt
import numpy as np

from space_metrics import read,windows


B="hash calico lipah predicache vmcache lean-swip".split()

L="Hash-slice Calico LIPAH PrediCache vmcache lean-swip".split()

C=[
    "#0072B2",
    "#009E73",
    "#D55E00",
    "#CC79A7",
    "#E69F00",
    "#333333"
]

M=1048576


spec={

    "frame_use":(
        "unused used_once reused".split(),
        ["Unused","Used once","Reused"]
    ),

    "page_residency":(
        [
            "residency_"+x+"_pids"
            for x in
            "never_resident continuous single_cycle multiple_episodes".split()
        ],
        [
            "Never resident",
            "Continuous",
            "Single cycle",
            "Multiple episodes"
        ]
    ),

    "access_method":(
        [
            "path_"+x
            for x in
            "direct_no_wait direct_wait chasing_no_wait chasing_wait".split()
        ],
        [
            "Direct / no wait",
            "Direct / wait",
            "Chasing / no wait",
            "Chasing / wait"
        ]
    ),

    "manage_overhead":(
        [
            x+"_cycles"
            for x in
            "alloc mapping reference move translation validate".split()
        ],
        "Alloc Mapping Reference Move Translation Validate".split()
    )
}


def check(ok,p):

    if not ok:
        raise ValueError(f"数据缺失或不一致 {p}")


def plot(source,dest):

    root,out=Path(source),Path(dest)

    paths=[
        p for p in root.glob(
            "w[0-9]*/*/r[0-9]*/profile/summary"
        )
        if p.parents[2].name in B
    ]

    check(
        len({p.parents[3] for p in paths})==1,
        root
    )

    reps=sorted({
        p.parents[1].name
        for p in paths
    })

    check(
        len(paths)==6*len(reps),
        "六种机制的重复轮次"
    )

    grid=config=None

    runs,detail=[],[]

    data=defaultdict(list)

    print()
    print("="*65)
    print("Space Efficiency based on successful page fixes")
    print("="*65)


    for p in sorted(paths):

        b=p.parents[2].name
        r=p.parents[1].name

        # Existing sampling validation.
        # Returns measured intervals only.

        w=windows(p)

        g=[
            (x,y)
            for _,x,y,_,_ in w
        ]

        check(
            w
            and grid in (None,g)
            and all(z[0]==b for z in w),
            p
        )

        grid=g

        n=len(w)
        ids=list(range(1,n+1))
        dt=g[-1][1]


        # Transaction windows are used only for
        # performance figures and diagnostic ratios.

        tx=[
            z for z in read(p/"transactions.csv")
            if z["scope"]=="interval"
        ]

        check(
            [int(z["window_id"]) for z in tx]==ids
            and all(
                z["backend"]==b
                and int(z["bugs"])==0
                for z in tx
            ),
            p
        )


        log=(
            p.parents[1]/"run.log"
        ).read_text().splitlines()


        def entries(tag):

            return [
                dict(
                    k.split("=",1)
                    for k in s.split()[1:]
                )
                for s in log
                if s.startswith(tag+" ")
            ]


        cfg,=entries("tpcc_config")

        key=tuple(
            cfg[k]
            for k in
            "cc warehouses threads buffer_mib page_size_bytes duration_s warmup_s".split()
        )

        check(
            cfg["backend"]==b
            and float(cfg["duration_s"])==dt
            and config in (None,key),
            p
        )

        config=key

        lat=entries("tpcc_window_latency")[:n]

        check(
            [
                (z["window_id"],z["commits"])
                for z in lat
            ]
            ==
            [
                (z["window_id"],z["commits"])
                for z in tx
            ],
            p
        )


        # =================================================
        # Successful fix based Space Efficiency
        # =================================================

        F=sum(z[3] for z in w)

        A=math.fsum(
            sum(z[4])
            for z in w
        )

        N=sum(
            int(t["commits"])
            for t in tx
        )

        check(
            all(
                z[3]>=0
                and 0<sum(z[4])<math.inf
                for z in w
            ),
            p
        )

        # F = measured successful fixes
        # A = measured management byte-seconds
        # M = bytes per MiB

        score=F*M/(1000*A)

        runs.append([
            b,
            r,
            dt,
            F,
            A,
            A/M/dt,
            F/dt,
            N,
            F/N if N else "",
            score
        ])

        print(
            f"{b:14s} {r:5s} "
            f"memory={A/M/dt:8.3f} MiB  "
            f"fix/s={F/dt:12.2f}  "
            f"SE={score:8.3f} Kfix/s/MiB"
        )

        verify=[]


        for j,(_,x,y,f,v) in enumerate(w):

            a=sum(v)
            t=y-x

            detail.append([
                b,
                r,
                x,
                y,
                *[h/M/t for h in v],
                a/M/t,
                f,
                a,
                f*M/(1000*a)
            ])

            verify.append((
                "interval",
                j+1,
                t,
                f,
                a
            ))

            c=int(tx[j]["commits"])

            ab=(
                int(tx[j]["sys_aborts"])
                +int(tx[j]["user_aborts"])
            )

            data["perf",b,j].append([

                c/t/1000,

                float(lat[j]["avg_latency_us"])/1000
                if c else np.nan,

                float(lat[j]["p99_latency_us"])/1000
                if c else np.nan,

                ab*100/(ab+c)
                if ab+c else np.nan

            ])


        verify.append((
            "measured",
            0,
            dt,
            F,
            A
        ))


        # New experiment:
        # verify Rust output against independently
        # reconstructed space and fix data.
        #
        # Historical experiment:
        # use the original raw CSV directly.

        raw=p/"space_efficiency.csv"

        if raw.exists():

            rows=read(raw)

            check(
                len(rows)==n+1,
                raw
            )

            for z,(scope,i,t,f,a) in zip(rows,verify):

                check(
                    z["backend"]==b
                    and z["scope"]==scope
                    and int(z["window_id"])==i
                    and int(z["successful_fixes"])==f
                    and all(
                        math.isclose(
                            float(z[k]),
                            v,
                            abs_tol=1e-6
                        )
                        for k,v in zip(
                            "duration_s management_byte_seconds mean_mib kfix_s_mib".split(),
                            [
                                t,
                                a,
                                a/M/t,
                                f*M/(1000*a)
                            ]
                        )
                    ),
                    raw
                )


        # Four existing management figures.

        for k,(fields,labels) in spec.items():

            rows=[
                z for z in read(p/(k+".csv"))
                if z["scope"] in ("interval","snapshot")
            ]

            check(
                [int(z["window_id"]) for z in rows]==ids,
                p/k
            )

            for j,z in enumerate(rows):

                v=np.array([
                    float(z[h])
                    for h in fields
                ])

                check(
                    z["backend"]==b
                    and float(z["end_s"])==grid[j][1]
                    and np.isfinite(v).all()
                    and min(v)>=0,
                    p/k
                )

                if k=="frame_use":

                    check(
                        v.sum()==int(z["frames_total"]),
                        p/k
                    )

                if k=="access_method":

                    check(
                        v.sum()==w[j][3],
                        p/k
                    )

                d=(
                    w[j][3]
                    if k=="manage_overhead"
                    else v.sum()/100
                )

                data[k,b,j].append(
                    v/d if d else v*np.nan
                )


    out.mkdir(
        parents=True,
        exist_ok=True
    )


    def table(k,head,rows):

        with (out/(k+".csv")).open(
            "w",
            newline=""
        ) as f:

            wr=csv.writer(f)

            wr.writerow(head.split())

            wr.writerows(rows)


    def save(fig,k):

        for ext in ("png","pdf"):

            fig.savefig(
                out/(k+"."+ext),
                bbox_inches="tight",
                dpi=180
            )

        plt.close(fig)


    # =====================================================
    # Management Space CSV
    # =====================================================

    table(
        "management_space-runs",
        "backend repeat start_s end_s "
        "mapping_MiB descriptor_MiB aux_MiB "
        "total_MiB successful_fixes "
        "management_byte_seconds kfix_s_mib",
        detail
    )

    avg=[]

    for x,y in grid:

        for b in B:

            v=np.mean([
                z[4:9]
                for z in detail
                if z[0]==b and z[2]==x
            ],axis=0)

            avg.append([
                b,
                x,
                y,
                *v[:4],
                v[4]/(y-x),
                len(reps),
                "MiB"
            ])

    table(
        "management_space-plotted",
        "backend start_s end_s mapping descriptor "
        "aux total mean_fixes_s repeats unit",
        avg
    )


    # =====================================================
    # Space Efficiency CSV
    # =====================================================

    table(
        "space_efficiency-runs",
        "backend repeat seconds successful_fixes "
        "management_byte_seconds mean_mib fixes_s "
        "commits fixes_per_commit kfix_s_mib",
        runs
    )

    ys=[
        np.mean([
            z[-1]
            for z in runs
            if z[0]==b
        ])
        for b in B
    ]

    table(
        "space_efficiency",
        "backend efficiency unit repeats",
        [
            [b,y,"Kfix/s/MiB",len(reps)]
            for b,y in zip(B,ys)
        ]
    )


    # =====================================================
    # Space Efficiency ordinary bar chart
    # =====================================================

    fig,ax=plt.subplots(figsize=(9,4.6))

    ax.bar(
        L,
        ys,
        color=C,
        width=.62
    )

    ax.set(
        title=f"TPC-C   |   Space Efficiency   |   0–{dt:g} s",
        ylabel="Successful fixes (Kfix/s/MiB)",
        ylim=(0,max(ys)*1.18 or 1)
    )

    ax.set_axisbelow(True)

    ax.grid(
        axis="y",
        alpha=.2
    )

    for i,y in enumerate(ys):

        ax.annotate(
            f"{y:.2f}",
            (i,y),
            xytext=(0,5),
            textcoords="offset points",
            ha="center"
        )

    save(fig,"space_efficiency")


    # =====================================================
    # Throughput, latency and abort rate
    # =====================================================

    performance_metrics=[

        ("throughput","Committed throughput (kTPS)"),

        ("avg_latency","Mean latency (ms)"),

        ("p99_latency","P99 latency (ms)"),

        ("abort_rate","Abort rate (%)")

    ]


    for i,(k,label) in enumerate(performance_metrics):

        fig,ax=plt.subplots(figsize=(9,4.6))

        x=[end for start,end in grid]

        for b,l,col,m in zip(B,L,C,"o^DvPX"):

            y=[
                np.mean(
                    data["perf",b,j],
                    axis=0
                )[i]
                for j in range(n)
            ]

            prefix=[] if i else [0]

            ax.plot(
                prefix+x,
                prefix+y,
                color=col,
                marker=m,
                label=l
            )

        ax.set(
            xlabel="Window end (s)",
            ylabel=label,
            xlim=(0,dt),
            ylim=(0,None),
            xticks=[0]+x
        )

        ax.grid(alpha=.2)

        ax.legend(
            ncol=3,
            loc="lower center",
            bbox_to_anchor=(.5,1.02)
        )

        if not i:

            fig.text(
                .5,
                -.05,
                "The origin is a visual reference only.",
                ha="center"
            )

        save(fig,k)


    # =====================================================
    # Frame Use, Page Residency, Access Method,
    # Management Overhead
    # =====================================================

    for k,(_,labels) in spec.items():

        cols=min(n,5)

        nr=math.ceil(n/cols)

        fig,axes=plt.subplots(
            nr,
            cols,
            figsize=(
                max(10,4.3*cols),
                3.7*nr+1.5
            ),
            squeeze=False,
            sharey=True
        )

        cost=k=="manage_overhead"

        colors=(
            [
                "#0072B2",
                "#8C564B",
                "#009E73",
                "#D55E00",
                "#CC79A7",
                "#E69F00"
            ]
            if cost else C
        )


        for j,ax in enumerate(axes.flat):

            if j>=n:
                ax.axis("off")
                continue

            base=np.zeros(6)

            v=np.array([
                np.mean(
                    data[k,b,j],
                    axis=0
                )
                for b in B
            ]).T


            for y,l,col in zip(v,labels,colors):

                ax.bar(
                    L,
                    y,
                    bottom=base,
                    color=col,
                    label=l
                )

                base+=y


            ax.set_title(
                "%g–%g s"%grid[j]
            )

            ax.tick_params(
                axis="x",
                rotation=50
            )

            ax.set_axisbelow(True)

            ax.grid(
                axis="y",
                alpha=.15
            )

            if not cost:

                ax.set_ylim(0,100)

            if j%cols==0:

                ax.set_ylabel(
                    "TSC ticks / successful fix"
                    if cost else
                    "Share (%)"
                )


        fig.suptitle(
            "TPC-C   |   "
            +(
                "Management Overhead"
                if cost else
                k.replace("_"," ").title()
            )
        )

        fig.legend(
            *axes.flat[0].get_legend_handles_labels(),
            ncol=len(labels),
            loc="upper center",
            bbox_to_anchor=(.5,.93)
        )


        if k=="frame_use":

            fig.text(
                .5,
                .01,
                "vmcache counts virtual slots. "
                "Other mechanisms count physical frames.",
                ha="center"
            )

        fig.tight_layout(
            rect=(0,.05,1,.86)
        )

        save(fig,k)


    print()
    print("="*65)
    print("全部绘图完成")
    print(out)
    print("="*65)

    print(
        (out/"space_efficiency.csv").read_text()
    )


if __name__=="__main__":

    cli=argparse.ArgumentParser()

    cli.add_argument(
        "source",
        type=Path
    )

    cli.add_argument(
        "-o",
        "--output",
        type=Path
    )

    args=cli.parse_args()

    plot(
        args.source,
        args.output or args.source/"figures-six-fix"
    )
