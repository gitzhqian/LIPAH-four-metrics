#!/usr/bin/env python3
"""Validate one profile and optionally append its TPC-C totals to a suite."""
import csv,sys,re
from pathlib import Path
def check(ok,why):
    if not ok: raise ValueError(why)

PHASES = "alloc mapping reference move translation validate".split()

ALLOWED = {
    "hash": {"mapping", "translation"},
    "hash-slice": {"mapping", "translation"},
    "hash-spin": {"mapping", "translation"},

    "calico": {
        "alloc", "mapping", "translation"
    },

    "lipah": {
        "alloc", "mapping", "reference",
        "translation", "validate"
    },

    "lean-swip": {
        "alloc", "reference", "validate"
    },

    "vmcache": {
        "alloc", "move"
    },

    "predicache": {
        "alloc", "mapping", "move", "validate"
    },
}

DETAIL = (
    "common_frame direct_address io page_latch "
    "flight_wait retry mapping_contention "
    "reference_contention"
).split()


def check_management(root, costs, routes):
    rules = ALLOWED.copy()
    model = root/'summary/management-model'
    if model.is_file() and model.read_text().strip() == 'pre-split-v1':
        check(costs[0]['backend']=='predicache','unexpected backend')
        rules['predicache'] = rules['predicache'] | {'translation'}
        for k in ('translation_cycles','validate_cycles'):
            check(int(costs[0][k])>0,'missing '+k)
    detail_path = root / "summary/management_detail.csv"

    with detail_path.open(newline="") as f:
        reader = csv.DictReader(f)

        check(
            reader.fieldnames ==
            list(costs[0])[:5] + [k+"_cycles" for k in DETAIL],
            "management_detail schema"
        )

        details = list(reader)

    check(
        len(details) == len(costs) == len(routes),
        "management row count"
    )

    backend = costs[0]["backend"]
    fields = list(costs[0])[:5]

    for i, (cost, extra, path) in enumerate(
        zip(costs, details, routes)
    ):
        label = (
            f"{backend} {cost['scope']} "
            f"{cost['window_id']}"
        )

        check(
            all(extra[k] == cost[k] == path[k] for k in fields),
            label+" window keys"
        )

        check(
            cost["backend"] == backend,
            label+" backend"
        )

        expected = (
            "total" if not i
            else ("drain" if i == len(costs)-1
                  else "interval")
        )

        check(
            cost["scope"] == expected
            and int(cost["window_id"]) == i,
            label+" scope"
        )

        forbidden = (
            set(PHASES)
            - rules.get(backend, set(PHASES))
        )

        for phase in forbidden:
            check(
                int(cost[phase+"_cycles"]) == 0,
                label+" unsupported "+phase
            )

        for k in DETAIL:
            check(
                int(extra[k+"_cycles"]) >= 0,
                label+" negative "+k
            )

        for k in ("mapping", "reference"):
            check(
                int(extra[k+"_contention_cycles"])
                <= int(cost[k+"_cycles"]),
                label+" contention exceeds "+k
            )

    if len(details) > 1:
        for k in DETAIL:
            key = k+"_cycles"

            check(
                int(details[0][key])
                == sum(int(r[key]) for r in details[1:]),
                "management_detail intervals + drain "+k
            )
def validate(root):
    result={}
    intervals=None
    detail = (
        root/'summary/management_detail.csv'
    ).exists()

    if (root/'summary/management-model').exists():
        check(
            detail and
            (root/'summary/management-model')
                .read_text().strip() in ('seven-exclusive-v1','pre-split-v1'),
            'missing management_detail or unknown model'
        )

    if (root/'summary/management-timing-disabled').exists():
        check(
            not detail,
            'management_detail present with timing disabled'
        )
    for name in ('frame_use','page_residency','access_method','manage_overhead'):
        with (root/'summary'/f'{name}.csv').open() as f:
            rows=list(csv.DictReader(f))
        keys=list(rows[0])[5:]
        if name == 'access_method':
            routes = rows
        if name=='manage_overhead':
            fields = PHASES
            check(keys==[k+'_cycles' for k in fields],'cost7 schema')
            if detail:
                check_management(root, rows, routes)
            b=rows[0]['backend']
            forbidden=[] if b in ('vmcache','predicache') else ['move']
            if b in ('hash','vmcache'): forbidden+=['reference','validate']
            if b=='calico': forbidden+=['validate']
            if b=='vmcache': forbidden+=['mapping']
            check(all(int(r[k+'_cycles'])==0 for r in rows for k in forbidden),'unsupported cost '+b)
        data=[{k:int(r[k]) for k in keys} for r in rows]
        check(rows[0]['scope']=='total' and all(v>=0 for d in data for v in d.values()),name)
        if result:check(rows[0]['backend']==result['backend'],'backend')
        result.update(backend=rows[0]['backend'],frame_space=rows[0]['frame_space'],**data[0])
        series=[(r['window_id'],r['end_s']) for r in rows if r['scope'] in ('snapshot','interval')]
        if intervals is None:intervals=series
        check(series==intervals and [int(a) for a,b in series]==list(range(1,len(series)+1)),'windows')
        if name=='frame_use':
            for d in data:check(d['unused']+d['used_once']+d['reused']==d['frames_total'],'frames')
        if name=='page_residency':
            with (root/'summary/audit.csv').open() as f:a=next(csv.DictReader(f))
            check(all(int(a[k])==0 for k in ['invalid_lifecycle','unknown_routes','tsc_regressions','bugs']),'audit failed')
            check(sum(data[0].values())==int(a['catalog_plus_created'])>0,'catalogue')
        if name in ('access_method','manage_overhead'):
            check(
                len(keys) == (
                    4 if name == 'access_method' else 6
                )
                and (
                    sum(data[0].values()) > 0
                    or (
                        detail
                        and name == 'manage_overhead'
                        and b == 'vmcache'
                    )
                ),
                name
            )
            if intervals:
                check(rows[-1]['scope']=='drain' and all(d==sum(r[k] for r in data[1:]) for k,d in data[0].items()),'windows + drain')
    log = root.parent/('run.log' if root.name=='profile' else root.name.removesuffix('-page-access')+'.log')
    if log.exists():
        line=next(l for l in log.read_text().splitlines() if l.startswith('pt_profile_expand '))
        frame=dict(re.findall(r'(\w+)=(\S+)',line))
        for key in ('frames_total','unused','used_once','reused'):
            check(int(frame[key])==result[key], 'frame cross-check failed '+key)
    return result
if __name__=='__main__':
    root=Path(sys.argv[1])
    d=validate(root)
    if len(sys.argv)>2:
        output,backend,cc,w,rep,dur,buf,threads=sys.argv[2:]
        check(d.pop('backend')==backend,'backend mismatch')
        log=(root.parent/'run.log').read_text()
        perf=dict(re.findall(r'(\w+)=(\S+)',next(l for l in log.splitlines() if l.startswith('tpcc_metrics '))))
        tx=root/'summary/transactions.csv'
        if tx.exists():
            with tx.open() as f:rows=list(csv.DictReader(f))
            for k in ('commits','sys_aborts','user_aborts'):check(sum(int(x[k]) for x in rows)==int(perf[k]),k)
        row=dict(warehouses=w,backend=backend,repetition=rep,cc=cc,duration_s=dur,buffer_mib=buf,threads=threads,**perf,**d)
        with open(output,'a',newline='') as f:
            writer=csv.DictWriter(f,list(row))
            if not f.tell():writer.writeheader()
            writer.writerow(row)
    print('PASS',root)
