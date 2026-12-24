"""Validate and normalize a single sampled profile, including the final drain."""
import csv
import math

PARTS = ("mapping", "descriptor", "aux")


def read(path):
    with path.open(newline="") as f:
        return list(csv.DictReader(f))


def windows(summary):
    def require(ok, reason):
        if not ok:
            raise ValueError(f"{summary}: {reason}")

    samples = read(summary / "space_samples.csv")
    areas = read(summary / "space_overhead.csv")
    paths = read(summary / "access_method.csv")
    frames = read(summary / "frame_space.csv")
    require(areas and paths and samples and frames, "missing space records")
    mode = paths[0]["backend"]
    times = [float(s["elapsed_s"]) for s in samples]
    require(times[0] == 0 and all(a <= b for a,b in zip(times,times[1:])), "sample times")
    for s in samples:
        parts = [int(s[k+"_bytes"]) for k in PARTS]
        require(s["backend"] == mode and min(parts) >= 0 and sum(parts) == int(s["management_bytes"]), "sample accounting")
        require(int(s["reverse_link_bytes"]) <= parts[0] and int(s["inflight_bytes"]) <= parts[2], "subtotals")
    def key(row):
        return row["backend"], row["scope"], int(row["window_id"])
    require(list(map(key, areas)) == list(map(key, paths)), "access/space windows")
    require(len(frames) == 1 + sum(r["scope"] == "interval" for r in paths), "frame windows")
    end = float(areas[0]["duration_s"])
    require(times[-1] <= end and areas[0]["scope"] == "total", "measurement duration")
    times.append(end)
    left = 0.
    cursor = 0
    intervals = []
    for r,p in zip(areas,paths):
        n = sum(int(v) for k,v in p.items() if k.startswith("path_"))
        require(int(r["period_ms"]) == 250 and n == int(r["successful_fixes"]), "period or fixes")
        dt = float(r["duration_s"])
        parts = [float(r[k+"_byte_seconds"]) for k in PARTS]
        total = sum(parts)
        require(math.isclose(total, float(r["management_byte_seconds"]),abs_tol=1e-6), "area sum")
        if n:
            require(math.isclose(total/n,float(r["byte_seconds_per_fix"]),abs_tol=1e-6), "per fix")
        else:
            require(not r["byte_seconds_per_fix"], "undefined per fix")
        if r["scope"] == "total":
            continue
        right = left + dt
        area = [0.,0.,0.]
        while cursor < len(samples) and times[cursor] < right:
            span = min(times[cursor+1],right) - max(times[cursor],left)
            for j,k in enumerate(PARTS):
                area[j] += span * int(samples[cursor][k+"_bytes"])
            if times[cursor+1] > right:
                break
            cursor += 1
        require(all(math.isclose(a,b,rel_tol=1e-7,abs_tol=.001) for a,b in zip(area,parts)), "sample integral")
        if r["scope"] == "interval":
            f = frames[len(intervals)+1]
            require(dt>0 and right == float(p["end_s"]) == float(f["end_s"]) and int(f["window_fixes"]) == n, "window bounds")
            if n:
                require(math.isclose(total/n,float(f["space-overhead"]),abs_tol=1e-6), "frame-space")
            intervals.append((mode, left, right, n, parts))
        left = right
    if intervals:
        require(math.isclose(left,end), "window coverage")
        require(sum(int(r["successful_fixes"]) for r in areas[1:]) == int(areas[0]["successful_fixes"]), "total fixes")
    return intervals
