#!/usr/bin/env python3
"""Paired TPC-C runs on the same clean Lean tree image. Linux, Bash, Python 3."""

import argparse
import csv
import fcntl
import hashlib
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[2]
TOOLCHAIN = os.getenv("RUST_TOOLCHAIN", "nightly-2026-06-02")
MODES = ("lean-pid", "lean-swip")


def run(argv, **kw):
    return subprocess.run([str(x) for x in argv], check=True, **kw)


def option(name, default, minimum=1):
    value = int(os.environ.get(name, default))
    if value < minimum:
        raise ValueError(f"{name} must be >= {minimum}")
    return value


def build(out, kib, tests):
    stage = out / f"source-{kib}k"
    shutil.copytree(
        ROOT / "lipah",
        stage / "lipah",
        ignore=shutil.ignore_patterns("target", ".git", "__pycache__", "results"),
    )
    shutil.copy2(ROOT / "build-cost7.sh", stage)
    run(["bash", ROOT / "run-tpcc-unified.sh", "--prepare-lean-source", stage, kib])
    target = Path(
        os.environ.get("CARGO_TARGET_DIR", ROOT / "lipah/target/lean")
    ).resolve()
    flags = [
        "--locked",
        "--features",
        f"lean_backend,{kib}k_page",
        "--target-dir",
        target,
    ]
    tool = ["cargo", f"+{TOOLCHAIN}"]
    profile = os.environ.get("LEAN_BUILD_PROFILE", "release")
    if profile not in ("release", "dev"):
        raise ValueError("LEAN_BUILD_PROFILE must be dev or release")
    if profile == "release":
        flags += ["--release"]
    target.mkdir(parents=True, exist_ok=True)
    # The names under target/{dev,release} are reused by Cargo. Hold the
    # lock through copying both executables so concurrent page-size builds
    # cannot put a 4 KiB YCSB beside a 16 KiB TPC-C binary.
    with (target / ".lean-artifacts.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        if tests:
            run(
                tool
                + ["test"]
                + flags
                + ["--lib", "bp::lean", "--", "--test-threads=1"],
                cwd=stage / "lipah",
            )
        run(
            tool + ["build"] + flags + ["--bin", "tpcc_page_profile", "--bin", "ycsb"],
            cwd=stage / "lipah",
        )
        bindir = out / f"bin-{kib}k"
        bindir.mkdir()
        with (bindir / "SHA256SUMS").open("w") as hashes:
            for name in ("tpcc_page_profile", "ycsb"):
                src = target / ("release" if profile == "release" else "debug") / name
                dst = bindir / name
                if profile == "dev" and shutil.which("strip"):
                    run(["strip", "--strip-debug", "-o", dst, src])
                else:
                    shutil.copy2(src, dst)
                with dst.open("rb") as f:
                    digest = hashlib.sha256()
                    for block in iter(lambda: f.read(1 << 20), b""):
                        digest.update(block)
                print(digest.hexdigest(), name, file=hashes)
    binary = bindir / "tpcc_page_profile"
    for mode in MODES:
        result = run(
            [binary, "--print-profile-config"],
            env=dict(os.environ, LIPAH_BACKEND=mode),
            capture_output=True,
            text=True,
        ).stdout
        if (
            f"page_size_bytes={kib*1024} backend={mode} cc=lipah_unified_nowait_2pl_v1"
            not in result
        ):
            raise ValueError(result)
        yconfig = run(
            [bindir / "ycsb", "--print-profile-config"],
            env=dict(os.environ, LIPAH_BACKEND=mode),
            capture_output=True,
            text=True,
        ).stdout
        if f"page_size_bytes={kib*1024} translation={mode}" not in yconfig:
            raise ValueError(yconfig)
    return binary, stage


def invoke(binary, opts, mode, log, extra=None):
    env = dict(os.environ, LIPAH_BACKEND=mode)
    if extra:
        env.update(extra)
    env.pop("LIPAH_UNIFIED_SELFTEST", None)
    with log.open("x") as f:
        try:
            run([binary] + opts, env=env, stdout=f, stderr=subprocess.STDOUT)
        except subprocess.CalledProcessError:
            print(f"Execution failed. See {log}", file=sys.stderr)
            raise


def snapshot(binary, parent, kib, w, mib):
    parent.mkdir(parents=True, exist_ok=True)
    name = f"lean-btree-v1-{kib}k-w{w}"
    dest = parent / name
    with (parent / (name + ".lock")).open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        if not dest.exists():
            with tempfile.TemporaryDirectory(
                dir=parent, prefix=name + ".loading-"
            ) as temp:
                pending = Path(temp) / "ready"
                pending.mkdir()
                db = pending / "image"
                opts = ["--db-dir", db, "--num-warehouses", w, "--buffer-mib", mib]
                print(f"Loading {w} warehouses, {kib} KiB: {db}", flush=True)
                # Keep diagnostics if loading fails. Only a complete, catalogued
                # image is ever installed under the reusable snapshot name.
                log = parent / (Path(temp).name + ".log")
                invoke(binary, opts + ["--phase", "load"], MODES[1], log)
                shutil.copy2(log, pending / "load.log")
                invoke(
                    binary,
                    opts
                    + ["--phase", "catalog", "--page-catalog", pending / "pages.csv"],
                    MODES[0],
                    pending / "catalog.log",
                )
                pending.rename(dest)
        marker = dest / "image/lipah-tpcc-profile.dataset"
        if (
            marker.read_text()
            != f"tpcc-profile-v2 lean-btree-v1 baseline {w} {kib*1024}\n"
            or not (dest / "pages.csv").is_file()
        ):
            raise ValueError(f"incomplete or incompatible snapshot {dest}")
    return dest


def dict_rows(path):
    with path.open() as f:
        return list(csv.DictReader(f))


def write_row(path, row):
    with path.open("a", newline="") as f:
        w = csv.DictWriter(f, fieldnames=list(row))
        if not f.tell():
            w.writeheader()
        w.writerow(row)


def report(stage, out, case, labels, interval):
    log = (case / "run.log").read_text()
    summary = case / "profile/summary"

    def vals(line):
        return dict(re.findall(r"(\w+)=(\S+)", line))

    perf = vals(next(l for l in log.splitlines() if l.startswith("tpcc_metrics ")))
    if labels["profile"] == "full":
        run([sys.executable, stage / "lipah/scripts/check-four.py", case / "profile"])
        paths = dict_rows(summary / "access_method.csv")
        space = dict_rows(summary / "space_overhead.csv")
        if [(r["scope"], r["window_id"]) for r in paths] != [
            (r["scope"], r["window_id"]) for r in space
        ]:
            raise ValueError("space and fix window boundaries differ")
        for p, s in zip(paths, space):
            n = sum(int(v) for k, v in p.items() if k.startswith("path_"))
            if n != int(s["successful_fixes"]) or (
                n
                and abs(
                    float(s["byte_seconds_per_fix"]) * n
                    - float(s["management_byte_seconds"])
                )
                > max(0.01, n * 1e-8)
            ):
                raise ValueError("space/fix denominator or units disagree")
        events = dict_rows(summary / "lean_events.csv")[0]
        if labels["backend"] == "lean-pid" and int(events["hot_or_reheated_direct"]):
            raise ValueError("PID control unexpectedly used direct Swips")
    aborts = int(perf["sys_aborts"]) + int(perf["user_aborts"])
    row = dict(
        labels, **perf, abort_rate=aborts / max(1, int(perf["commits"]) + aborts)
    )
    if interval:
        tx = dict_rows(summary / "transactions.csv")
        if any(
            sum(int(r[k]) for r in tx) != int(perf[k])
            for k in ("commits", "sys_aborts", "user_aborts")
        ):
            raise ValueError("transaction windows including drain do not sum to totals")
        latency = {
            r["window_id"]: r
            for r in (
                vals(l)
                for l in log.splitlines()
                if l.startswith("tpcc_window_latency ")
            )
        }
        for t in tx:
            r = latency[t["window_id"]]
            if int(t["commits"]) != int(r["commits"]) or int(t["bugs"]):
                raise ValueError("latency histogram / txn mismatch")
            if t["scope"] != "interval":
                continue
            a = int(t["sys_aborts"]) + int(t["user_aborts"])
            n = int(t["commits"])
            write_row(
                out / "performance-windows.csv",
                dict(
                    labels,
                    end_s=int(t["window_id"]) * interval,
                    throughput_ops_s=n / interval,
                    abort_rate=a / max(1, a + n),
                    avg_latency_us=r["avg_latency_us"],
                    p99_latency_us=r["p99_latency_us"],
                ),
            )
    write_row(out / "performance.csv", row)


def main():
    ap = argparse.ArgumentParser(
        description=__doc__,
        epilog=(
            "Use SSD for working images, LEAN_SNAPSHOT_ROOT for reusable clean images, and RESULTS "
            "for output. LEAN_PROFILE=paired (default) records separate txn and full runs. G1 uses "
            "W=T=1,10,20,30,40 with a 30 s warmup and 60 s measurement. G2 uses W500, T40 and "
            "ten 20 s cold-start windows. All benchmark builds default to release."
        ),
    )
    ap.add_argument(
        "group", choices=["check", "smoke", "g1-4k", "g1-16k", "g2-4k", "g2-16k"]
    )
    group = ap.parse_args().group
    results = Path(os.getenv("RESULTS", "/data/results")).resolve()
    results.mkdir(parents=True, exist_ok=True)
    out = Path(tempfile.mkdtemp(prefix=f"tpcc-lean-{group}-", dir=results))
    print(f"Results {out}", flush=True)
    (out / "revision.txt").write_text(
        run(
            ["git", "-C", ROOT, "rev-parse", "HEAD"], text=True, capture_output=True
        ).stdout
    )
    if group == "check":
        for kib in (4, 16):
            build(out, kib, True)
        return
    smoke = group == "smoke"
    g1 = group.startswith("g1")
    kib = 4 if smoke or group.endswith("-4k") else 16
    binary, stage = build(out, kib, False)
    scratch = Path(os.getenv("SSD", "/data/tmp/tpcc-scratch")).resolve()
    scratch.mkdir(parents=True, exist_ok=True)
    base = Path(os.getenv("LEAN_SNAPSHOT_ROOT", scratch / "lean-snapshots")).resolve()
    mib = option("TPCC_BUFFER_MIB", 32 if smoke else 32768)
    load_mib = option("TPCC_LOAD_BUFFER_MIB", mib)
    groups = [1] if smoke else [1, 10, 20, 30, 40] if g1 else [500]
    dur = option(
        "TPCC_G1_DURATION_S" if g1 else "TPCC_G2_DURATION_S",
        2 if smoke else 60 if g1 else 200,
    )
    step = 0 if g1 else option("TPCC_MONITOR_INTERVAL_S", 1 if smoke else 20)
    warm = option("TPCC_G1_WARMUP_S", 30, 0) if g1 else 0
    repeats = option("TPCC_G1_REPEATS" if g1 else "TPCC_G2_REPEATS", 3 if g1 else 1)
    requested = os.getenv("LEAN_PROFILE", "paired")
    profiles = ["txn", "full"] if requested == "paired" else [requested]
    if any(x not in ("txn", "full") for x in profiles) or (step and dur % step):
        raise ValueError(
            "expected LEAN_PROFILE=paired|txn|full and whole monitoring windows"
        )
    base_seed = option("TPCC_WORKER_SEED", 73, 0)
    with (scratch / ".ycsb-frame-profile.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        for w in groups:
            snap = snapshot(binary, base, kib, w, load_mib)
            threads = w if g1 or smoke else 40
            for rep in range(1, repeats + 1):
                seed = (base_seed + rep - 1) % (1 << 64)
                for j, profile in enumerate(profiles):
                    order = MODES if (rep + j) % 2 else MODES[::-1]
                    for mode in order:
                        case = out / profile / f"w{w}" / mode / f"repeat-{rep}"
                        case.mkdir(parents=True)
                        with tempfile.TemporaryDirectory(
                            prefix="lean-working-", dir=scratch
                        ) as temp:
                            db = Path(temp) / "image"
                            run(
                                [
                                    "cp",
                                    "-a",
                                    "--reflink=auto",
                                    "--sparse=always",
                                    "--",
                                    snap / "image",
                                    db,
                                ]
                            )
                            opts = [
                                "--phase",
                                "run",
                                "--db-dir",
                                db,
                                "--page-catalog",
                                snap / "pages.csv",
                                "--profile-dir",
                                case / "profile",
                                "--num-warehouses",
                                w,
                                "--num-threads",
                                threads,
                                "--exec-time",
                                dur,
                                "--buffer-mib",
                                mib,
                                "--warmup-secs",
                                warm,
                            ]
                            if g1:
                                opts += ["--fixed-warehouse-per-thread"]
                            if step:
                                opts += ["--monitor-interval-s", step]
                            env = {
                                "TPCC_WORKER_SEED": str(seed),
                                "LEAN_PROFILE": profile,
                                "TPCC_MANAGEMENT_TIMING": "1",
                            }
                            if step:
                                dev = os.stat(db).st_dev
                                stat = Path(
                                    f"/sys/dev/block/{os.major(dev)}:{os.minor(dev)}/stat"
                                )
                                if stat.is_file():
                                    env.update(
                                        TPCC_IO_STAT_FILE=str(stat),
                                        TPCC_MONITOR_INTERVAL_S=str(step),
                                    )
                            print(
                                f"{group} w{w} {mode} {profile} repeat {rep}",
                                flush=True,
                            )
                            invoke(binary, opts, mode, case / "run.log", env)
                        labels = dict(
                            group=group,
                            backend=mode,
                            profile=profile,
                            warehouses=w,
                            threads=threads,
                            page_kib=kib,
                            buffer_mib=mib,
                            repetition=rep,
                            worker_seed=seed,
                            snapshot=str(snap),
                        )
                        report(stage, out, case, labels, step)
    print(out / "performance.csv")


if __name__ == "__main__":
    main()
