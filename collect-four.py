#!/usr/bin/env python3
"""Combine one run without aggregating windows, repetitions or workloads."""
from pathlib import Path
import sys,csv
sys.path.insert(0,str(Path(__file__).resolve().parent/'lipah/scripts'))
from importlib import import_module
validate=import_module('check-four').validate
root=Path(sys.argv[1]).resolve(strict=True)
dirs=sorted(f.parent.parent for f in root.rglob('summary/audit.csv'))
if not dirs: raise SystemExit('没有找到四指标结果')
for d in dirs: validate(d)
out=root/'four-tables'
out.mkdir(exist_ok=True)
for name in ('frame_use','page_residency','access_method','manage_overhead','audit','transactions'):
    with (out/(name+'.csv')).open('w',newline='') as dest:
        writer=None
        for d in dirs:
            path=d/'summary'/(name+'.csv')
            if not path.exists():continue
            with path.open() as f:
                reader=csv.DictReader(f)
                if writer is None:
                    writer=csv.DictWriter(dest,['case']+reader.fieldnames)
                    writer.writeheader()
                for row in reader:writer.writerow(dict(case=str(d.relative_to(root)),**row))
    if writer is None:(out/(name+'.csv')).unlink()
print(len(dirs),'个场景已核对，结果目录',out)
