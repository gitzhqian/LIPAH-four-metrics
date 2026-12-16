#!/usr/bin/env python3
"""Reduce one LIPAH/Zero page-access profile into per-PID and role summaries."""

import argparse
import csv
import heapq
import json
import sqlite3
import tempfile
from collections import Counter, defaultdict
from dataclasses import dataclass
from pathlib import Path

UNKNOWN = (1 << 32) - 1
LEAF_ROLES = {"primary_leaf", "secondary_leaf"}
WAIT_REASONS = ("lock", "read_io", "inflight", "free_frame", "version", "writeback")
COUNTED_WAIT_REASONS = ("lock", "read_io", "inflight", "free_frame", "version")
REQUIRED_COUNTERS = (
    "visits", "tail_visits", "fixes", "direct", "any_jump", "any_wait",
    "jump_indirect", "jump_hint", "jump_predict", "probes", "retries",
    *(f"wait_{reason}" for reason in WAIT_REASONS),
    *(f"wait_ns_{reason}" for reason in WAIT_REASONS),
)
PATH_BREAKDOWN = (
    "path_direct_no_wait", "path_direct_wait", "path_jump_no_wait", "path_jump_wait",
)
UNKNOWN_PATH = ("path_neither_no_wait", "path_neither_wait")
PATH_CLASSES = (*PATH_BREAKDOWN, *UNKNOWN_PATH)
RETRY_BACKOFF_COLUMNS = ("wait_retry_backoff", "wait_ns_retry_backoff")
PATH_FRACTIONS = tuple(f"{field}_fraction" for field in PATH_BREAKDOWN)
RESIDENCY_CLASSES = ("never_resident", "continuous", "single_cycle", "multiple_episodes")
OPTIONAL_COUNTERS = ("direct_no_wait", "failed_fixes", *RETRY_BACKOFF_COLUMNS, *PATH_CLASSES)
COUNTERS = (*REQUIRED_COUNTERS, *OPTIONAL_COUNTERS)
WAIT_TOTAL_COLUMNS = ("wait_io", "wait_ns_io", "wait_events", "wait_ns")
PATH_TOTAL_COLUMNS = (
    "direct_fraction", "direct_no_wait_fraction", "any_jump_fraction", "any_wait_fraction",
    "jump_events", *WAIT_TOTAL_COLUMNS,
)
WORKER_TIME_BUCKETS = ("translation", "jump", "wait", "other")
WORKER_TIME_COLUMNS = ("worker", "requests", "elapsed_ns", *(f"{kind}_ns" for kind in WORKER_TIME_BUCKETS))
WORKER_SHARE_COLUMNS = tuple(f"{kind}_fraction" for kind in WORKER_TIME_BUCKETS)
REQUEST_COUNTS = ("requests", "request_fixes", "request_unique_pages")
REQUEST_AVERAGES = ("avg_page_fixes_per_txn", "avg_unique_pages_per_txn")
LIFE_COUNTS = (
    "loads", "creates", "evicts", "removes", "moves", "moves_to_empty", "swap_moves",
    "reload_to_other_frame", "splits", "splits_involved", "merges", "merges_involved",
    "rebalances", "rebalances_involved", "retires", "reuses",
)
KNOWN_LIFECYCLE = {
    "start", "end", "load", "create", "evict", "remove", "move", "swap_move",
    "split", "merge", "rebalance", "retire", "reuse",
}


@dataclass(slots=True)
class Page:
    counts: list | None = None
    life: Counter | None = None
    role: str = "unknown"
    rank: int | None = None
    tree: int | None = None
    in_catalog: bool = False
    start_frame: int | None = None
    end_frame: int | None = None
    frame: int | None = None
    first_load: int | None = None
    last_evict_frame: int | None = None
    last_event_ns: int = -1
    resident_since: int | None = None
    resident_time_ns: int = 0
    adjacent_request: bool = False
    adjacent_primary_leaf_request: bool = False


def rows(path, required, *, columns=None):
    with path.open(newline="", encoding="utf-8") as source:
        reader = csv.DictReader(source)
        missing = set(required) - set(reader.fieldnames or ())
        if missing:
            raise ValueError(f"{path}: missing columns {', '.join(sorted(missing))}")
        if columns is not None:
            columns.update(reader.fieldnames)
        for row in reader:
            if None in row or any(value is None for value in row.values()):
                raise ValueError(f"{path}:{reader.line_num}: malformed CSV row")
            yield row


def uint(value, name):
    if not isinstance(value, (int, str)) or isinstance(value, bool) or not str(value).isdecimal():
        raise ValueError(f"{name}: expected unsigned integer, got {value!r}")
    return int(value)


def pid_key(row):
    return uint(row["store"], "store"), uint(row["pid"], "pid")


def ratio(num, den):
    return num / den if den else ""


def csv_output(directory, filename, keys, data):
    with (directory / filename).open("w", encoding="utf-8", newline="") as output:
        writer = csv.DictWriter(output, fieldnames=keys)
        writer.writeheader()
        writer.writerows(data)


def read_counts(path, get_page):
    available = set()
    for row in rows(path, ("store", "pid", *REQUIRED_COUNTERS), columns=available):
        page = get_page(pid_key(row))
        if page.counts is None:
            page.counts = [0] * len(COUNTERS)
        if "strict_direct" in row:
            row.setdefault("direct_no_wait", row["strict_direct"])
        for i, field in enumerate(COUNTERS):
            page.counts[i] += uint(row.get(field, "0"), field)
    if "strict_direct" in available:
        available.add("direct_no_wait")
    return available


def wait_totals(counts):
    return dict(
        wait_io=counts["wait_read_io"] + counts["wait_inflight"],
        wait_ns_io=counts["wait_ns_read_io"] + counts["wait_ns_inflight"],
        wait_events=sum(counts[f"wait_{reason}"] for reason in COUNTED_WAIT_REASONS)
        + counts.get("wait_retry_backoff", 0),
        wait_ns=sum(counts[f"wait_ns_{reason}"] for reason in COUNTED_WAIT_REASONS)
        + counts.get("wait_ns_retry_backoff", 0),
    )


def read_worker_time(path, issues, evidence):
    if not path.is_file():
        return None
    workers = {}
    for row in rows(path, WORKER_TIME_COLUMNS):
        counts = {field: uint(row[field], field) for field in WORKER_TIME_COLUMNS}
        worker = counts.pop("worker")
        if worker in workers:
            issues["duplicate_worker_time"] += 1
        if counts["elapsed_ns"] != sum(counts[f"{kind}_ns"] for kind in WORKER_TIME_BUCKETS):
            issues["worker_time_partition_mismatch"] += 1
        workers[worker] = counts
    evidence["worker_time_rows"] = len(workers)
    return workers


def worker_time_rows(workers):
    total = Counter()
    for worker, counts in sorted(workers.items()):
        total.update(counts)
        yield dict(worker=worker, **counts, **worker_time_fractions(counts))
    if workers:
        yield dict(worker="all", **total, **worker_time_fractions(total))


def worker_time_fractions(counts):
    return {f"{kind}_fraction": ratio(counts[f"{kind}_ns"], counts["elapsed_ns"])
            for kind in WORKER_TIME_BUCKETS}


def request_association(profile, output):
    association = profile / "request_association.csv"
    distances = profile / "request_frame_distances.csv"
    if not association.is_file() and not distances.is_file():
        return {}
    fields = ("transitions", "repeat_opportunities", "repeats", "distance_sum",
              "consecutive_fixes", "same_page_fixes")
    workers = {}
    columns = set()
    for row in rows(association, ("worker", *fields), columns=columns):
        worker = uint(row["worker"], "worker")
        counts = Counter({key: uint(row[key], key) for key in fields})
        if (worker in workers or counts["repeats"] > counts["repeat_opportunities"]
                or counts["same_page_fixes"] > counts["consecutive_fixes"]):
            raise ValueError(f"{association}: invalid worker row {worker}")
        if set(REQUEST_COUNTS) & columns:
            if not set(REQUEST_COUNTS) <= columns:
                raise ValueError(f"{association}: incomplete per-request count columns")
            counts.update({key: uint(row[key], key) for key in REQUEST_COUNTS})
            if (counts["transitions"] != max(0, counts["requests"] - 1)
                    or counts["request_unique_pages"] > counts["request_fixes"]):
                raise ValueError(f"{association}: invalid per-request totals for worker {worker}")
        workers[worker] = counts
    has_request_counts = set(REQUEST_COUNTS) <= columns
    histogram = Counter()
    for row in rows(distances, ("worker", "min_slots", "max_slots", "pairs")):
        worker, lo, hi, pairs = (uint(row[key], key)
                                 for key in ("worker", "min_slots", "max_slots", "pairs"))
        if worker not in workers or lo > hi:
            raise ValueError(f"{distances}: invalid histogram row")
        histogram[lo, hi] += pairs
        counts = workers[worker]
        counts["distance_pairs"] += pairs
        counts["distance_lower_sum"] += lo * pairs
        counts["distance_upper_sum"] += hi * pairs

    def result(worker, counts):
        return dict(worker=worker, **{k: counts[k] for k in (*fields, "distance_pairs")},
                    next_request_page_overlap=ratio(counts["repeats"], counts["repeat_opportunities"]),
                    next_fix_same_page_probability=ratio(counts["same_page_fixes"], counts["consecutive_fixes"]),
                    mean_frame_distance=ratio(counts["distance_sum"], counts["distance_pairs"]),
                    **{key: counts[key] if has_request_counts else "" for key in REQUEST_COUNTS},
                    **{name: ratio(counts[count], counts["requests"]) if has_request_counts else ""
                       for name, count in zip(REQUEST_AVERAGES, REQUEST_COUNTS[1:])})

    total = Counter()
    for counts in workers.values():
        if not counts["distance_lower_sum"] <= counts["distance_sum"] <= counts["distance_upper_sum"]:
            raise ValueError(f"{distances}: exact distance sum outside histogram bounds")
        total.update(counts)
    overall = result("all", total)
    csv_output(output, "association_summary.csv", tuple(overall),
               [*(result(worker, counts) for worker, counts in sorted(workers.items())), overall])
    csv_output(output, "frame_distance_histogram.csv", ("min_slots", "max_slots", "pairs"),
               (dict(min_slots=lo, max_slots=hi, pairs=n) for (lo, hi), n in sorted(histogram.items())))
    return {k: v for k, v in overall.items() if k != "worker"}


def residency_class(start_resident, life):
    episodes = start_resident + life["loads"] + life["creates"]
    if episodes == 0:
        return "never_resident"
    if episodes > 1:
        return "multiple_episodes"
    return "single_cycle" if life["evicts"] or life["removes"] else "continuous"


def read_lifecycle(path, get_page, begin, end, issues, evidence):
    previous_seq = -1
    for row in rows(path, ("seq", "ts_ns", "kind", "store", "pid", "frame", "aux")):
        seq = uint(row["seq"], "seq")
        ts = uint(row["ts_ns"], "ts_ns")
        kind = row["kind"]
        key = pid_key(row)
        frame = uint(row["frame"], "frame")
        aux = uint(row["aux"], "aux")
        if seq <= previous_seq:
            raise ValueError(f"{path}: seq must be strictly increasing ({seq} after {previous_seq})")
        previous_seq = seq
        if kind not in KNOWN_LIFECYCLE:
            raise ValueError(f"{path}: unexpected lifecycle kind {kind!r}")
        if kind not in {"start", "end"} and not (begin <= ts < end):
            evidence["lifecycle_events_outside_window"] += 1
            continue

        page = get_page(key)
        if kind == "start":
            evidence["start_snapshot_rows"] += 1
            if page.start_frame is not None or page.frame is not None:
                issues["duplicate_or_late_start_binding"] += 1
            page.start_frame = page.frame = frame
            page.resident_since = begin
            continue
        if kind == "end":
            evidence["end_snapshot_rows"] += 1
            if page.end_frame is not None:
                issues["duplicate_end_binding"] += 1
            page.end_frame = frame
            continue

        if ts < page.last_event_ns:
            issues["pid_timestamp_regression"] += 1
        page.last_event_ns = ts
        if page.life is None:
            page.life = Counter()
        life = page.life
        if kind in {"load", "create"}:
            if page.frame is not None:
                issues["admit_without_release"] += 1
            if kind == "load":
                life["loads"] += 1
                if page.first_load is None:
                    page.first_load = ts
                if frame != UNKNOWN and page.last_evict_frame not in {None, UNKNOWN, frame}:
                    life["reload_to_other_frame"] += 1
            else:
                life["creates"] += 1
            page.frame = frame
            page.resident_since = ts
            page.last_evict_frame = None
        elif kind in {"evict", "remove"}:
            if (page.frame is None or
                (page.frame != UNKNOWN and frame != UNKNOWN and page.frame != frame)):
                issues["release_without_matching_binding"] += 1
            life["evicts" if kind == "evict" else "removes"] += 1
            page.last_evict_frame = frame if kind == "evict" else None
            page.frame = None
            if page.resident_since is not None:
                page.resident_time_ns += ts - page.resident_since
                page.resident_since = None
        elif kind in {"move", "swap_move"}:
            if (page.frame is None or
                (page.frame != UNKNOWN and frame != UNKNOWN and page.frame != frame)):
                issues["move_without_matching_binding"] += 1
            if UNKNOWN in (frame, aux):
                issues["unknown_move_endpoint"] += 1
            elif aux == frame:
                evidence["zero_delta_move_rows"] += 1
            else:
                life["moves"] += 1
                life["swap_moves" if kind == "swap_move" else "moves_to_empty"] += 1
            page.frame = aux
        else:
            life[f"{kind}s"] += 1
            if kind in {"split", "merge", "rebalance"}:
                life[f"{kind}s_involved"] += 1
                if aux not in {UNKNOWN, key[1]}:
                    target = get_page((key[0], aux))
                    if target.life is None:
                        target.life = Counter()
                    target.life[f"{kind}s_involved"] += 1
            if kind in {"retire", "reuse"}:
                page.last_evict_frame = None


def read_intervals(path, get_page, begin, end):
    visits = []
    for row in rows(path, ("start_ns", "end_ns", "worker", "store", "pid", "frame")):
        raw_start = uint(row["start_ns"], "start_ns")
        raw_end = uint(row["end_ns"], "end_ns")
        if raw_end < raw_start:
            raise ValueError(f"{path}: interval end precedes start")
        start, stop = max(raw_start, begin), min(raw_end, end)
        if start >= stop:
            continue
        key = pid_key(row)
        get_page(key)
        visits.append((start, stop, uint(row["worker"], "worker"), key, uint(row["frame"], "frame")))
    visits.sort(key=lambda row: row[0])
    return visits


def concurrent_adjacent(visits, pages):
    frame_active, key_active = defaultdict(Counter), defaultdict(Counter)
    frame_pages, key_pages = set(), set()
    sampled, framed, ranked = set(), set(), set()
    ending = []

    def add(active, location, neighbors, token, hits):
        if location is None:
            return
        page_key, worker = token
        for neighbor in neighbors:
            for other_pid, other_worker in active.get(neighbor, ()):
                if other_worker != worker and other_pid != page_key:
                    hits.add(page_key)
                    hits.add(other_pid)
        active[location][token] += 1

    def remove(active, location, token):
        if location is not None:
            bucket = active[location]
            bucket[token] -= 1
            if not bucket[token]:
                del bucket[token]
            if not bucket:
                del active[location]

    for ordinal, (start, stop, worker, key, frame) in enumerate(visits):
        while ending and ending[0][0] <= start:
            _, _, token, old_frame, old_position = heapq.heappop(ending)
            remove(frame_active, old_frame, token)
            remove(key_active, old_position, token)
        page, token = pages[key], (key, worker)
        sampled.add(key)
        if frame != UNKNOWN:
            add(frame_active, frame, (frame - 1, frame + 1), token, frame_pages)
            framed.add(key)
        else:
            frame = None
        position = None
        if page.rank is not None and page.role in LEAF_ROLES:
            tree = page.tree if page.tree is not None else key[0]
            position = tree, page.rank
            neighbors = ((tree, page.rank - 1), (tree, page.rank + 1))
            add(key_active, position, neighbors, token, key_pages)
            ranked.add(key)
        heapq.heappush(ending, (stop, ordinal, token, frame, position))
    return frame_pages, key_pages, sampled, framed, ranked


def read_catalog(path, inventory, pages):
    inventory.execute(
        "CREATE TABLE catalog(store INTEGER,pid INTEGER,role TEXT,rank INTEGER,tree INTEGER,"
        "PRIMARY KEY(store,pid)) WITHOUT ROWID"
    )
    for row in rows(path, ("store", "pid", "role", "rank")):
        key = pid_key(row)
        role = row["role"] or "unknown"
        rank = uint(row["rank"], "rank") if row["rank"] else None
        tree = uint(row["tree"], "tree") if row.get("tree") else None
        try:
            inventory.execute("INSERT INTO catalog VALUES(?,?,?,?,?)", (*key, role, rank, tree))
        except sqlite3.IntegrityError as error:
            raise ValueError(f"{path}: duplicate PID {key}") from error
        page = pages.get(key)
        if page is not None:
            page.role, page.rank, page.tree, page.in_catalog = role, rank, tree, True
    inventory.commit()


def ever_resident(page):
    life = page.life or {}
    return page.start_frame is not None or bool(life.get("loads") or life.get("creates"))


def read_request_adjacency(path, pages, catalog, evidence):
    def endpoint(key):
        page = pages.get(key)
        if page is None:
            page = Page()
            if catalog is not None:
                metadata = catalog.execute(
                    "SELECT role,rank,tree FROM catalog WHERE store=? AND pid=?", key
                ).fetchone()
                if metadata is not None:
                    page.role, page.rank, page.tree = metadata
                    page.in_catalog = True
            pages[key] = page
        if not page.adjacent_request and not ever_resident(page):
            evidence["request_adjacency_endpoints_without_residency"] += 1
        return page

    for row in rows(path, ("store_a", "pid_a", "store_b", "pid_b")):
        a = uint(row["store_a"], "store_a"), uint(row["pid_a"], "pid_a")
        b = uint(row["store_b"], "store_b"), uint(row["pid_b"], "pid_b")
        if a >= b:
            raise ValueError(f"{path}: expected distinct endpoints in canonical order, got {a} and {b}")
        first, second = endpoint(a), endpoint(b)
        first.adjacent_request = second.adjacent_request = True
        if first.role == second.role == "primary_leaf":
            first.adjacent_primary_leaf_request = second.adjacent_primary_leaf_request = True
        evidence["request_adjacency_pair_rows"] += 1


def snapshot_known(run, evidence, name):
    flag = run.get(f"{name}_snapshot_complete")
    if flag is None:
        return evidence[f"{name}_snapshot_rows"] > 0
    if not isinstance(flag, bool):
        raise ValueError(f"{name}_snapshot_complete must be a boolean")
    return flag


def audit_paths(counts, issues, version):
    direct_no_wait, direct_wait, jump_no_wait, jump_wait = (
        counts[name] for name in PATH_BREAKDOWN
    )
    unknown_no_wait, unknown_wait = (counts[name] for name in UNKNOWN_PATH)
    if sum(counts[name] for name in PATH_CLASSES) != counts["fixes"]:
        issues["path_partition_mismatch"] += 1
    if version < 2:
        return
    if (
        direct_no_wait != counts["direct_no_wait"]
        or direct_no_wait + direct_wait != counts["direct"]
        or jump_no_wait + jump_wait != counts["any_jump"]
        or direct_wait + jump_wait + unknown_wait != counts["any_wait"]
    ):
        issues["path_counter_mismatch"] += 1
    if unknown_no_wait or unknown_wait:
        issues["unknown_fix_routes"] += unknown_no_wait + unknown_wait


def path_metrics(counts, available):
    fixes = counts["fixes"]
    return dict(
        **wait_totals(counts),
        direct_fraction=ratio(counts["direct"], fixes),
        direct_no_wait_fraction=ratio(counts["direct_no_wait"], fixes)
        if "direct_no_wait" in available else "",
        any_jump_fraction=ratio(counts["any_jump"], fixes),
        any_wait_fraction=ratio(counts["any_wait"], fixes),
        jump_events=sum(counts[f"jump_{kind}"] for kind in ("indirect", "hint", "predict")),
        **{
            f"{field}_fraction": ratio(counts[field], fixes) if field in available else ""
            for field in PATH_BREAKDOWN
        },
    )


def summarize_paths_only(profile, out_dir, run, version):
    required = (*REQUIRED_COUNTERS, "direct_no_wait", *PATH_CLASSES)
    if version >= 2:
        required += RETRY_BACKOFF_COLUMNS
    totals = Counter()
    for row in rows(profile / "path_counts.csv", required):
        totals.update({field: uint(row[field], field) for field in required})

    issues, evidence = Counter(), Counter()
    if not totals["fixes"]:
        issues["no_successful_fixes"] = 1
    audit_paths(totals, issues, version)
    out_dir.mkdir()
    if run.get("worker_time_present"):
        workers = read_worker_time(profile / "worker_time.csv", issues, evidence)
        if not workers:
            issues["worker_time_missing_or_empty"] = 1
        else:
            csv_output(out_dir, "worker_time_summary.csv", (
                *WORKER_TIME_COLUMNS, *WORKER_SHARE_COLUMNS,
            ), worker_time_rows(workers))

    unknown = {name: totals[name] for name in UNKNOWN_PATH}
    complete = run.get("catalog_mode") == "complete"
    quality = dict(
        backend=run["backend"], frame_space=run["frame_space"], access_path_version=version,
        scope="database_catalogue" if complete else "all_completed_foreground_page_fixes",
        fixes=totals["fixes"], fixes_outside_catalogue=uint(
            run.get("path_fixes_outside_catalog", 0), "path_fixes_outside_catalog"
        ),
        unknown_fix_routes=sum(unknown.values()), **unknown,
        failed_fixes=uint(run["failed_fixes"], "failed_fixes"),
        issues=dict(issues),
    )
    (out_dir / "quality.json").write_text(json.dumps(quality, indent=2) + "\n", encoding="utf-8")
    if issues:
        raise ValueError(f"path audit failed; see {out_dir / 'quality.json'}")
    fields = tuple(
        field for field in required
        if field not in (*UNKNOWN_PATH, "visits", "tail_visits")
    )
    row = dict(role="database" if complete else "all",
               access_path_version=version, backend=run["backend"],
               **{field: totals[field] for field in fields}, **path_metrics(totals, required))
    csv_output(out_dir, "path_summary.csv", (
        "role", "access_path_version", "backend", *fields, *PATH_FRACTIONS, *PATH_TOTAL_COLUMNS,
    ), (row,))


def summarize(profile, out_dir, threshold):
    run = json.loads((profile / "run.json").read_text(encoding="utf-8"))
    if not isinstance(run, dict):
        raise ValueError("run.json must contain a JSON object")
    begin = uint(run.get("start_ns"), "start_ns")
    end = uint(run.get("end_ns"), "end_ns")
    if begin >= end:
        raise ValueError("run.json: start_ns must precede end_ns")
    access_path_version = uint(run.get("access_path_version", 1), "access_path_version")
    if run.get("path_only"):
        summarize_paths_only(profile, out_dir, run, access_path_version)
        return
    tail = run.get("tail_start_ns")
    if tail is not None:
        tail = uint(tail, "tail_start_ns")
        if not begin <= tail <= end:
            raise ValueError("run.json: tail_start_ns must be inside the measurement window")
    interval_begin = max(begin, min(end, uint(run.get("interval_start_ns", begin), "interval_start_ns")))
    interval_end = max(interval_begin, min(end, uint(run.get("interval_end_ns", end), "interval_end_ns")))
    dropped_lifecycle = uint(run.get("dropped_lifecycle", 0), "dropped_lifecycle")
    dropped_intervals = uint(run.get("dropped_intervals", 0), "dropped_intervals")
    dropped_adjacency = uint(run.get("dropped_request_adjacency", 0), "dropped_request_adjacency")
    duration = end - begin

    pages = {}
    issues, evidence = Counter(), Counter()

    def get_page(key):
        if key not in pages:
            pages[key] = Page()
        return pages[key]

    available_counts = read_counts(profile / "counts.csv", get_page)

    def output_counts(counts):
        return {field: counts[field] if field in available_counts else "" for field in COUNTERS}

    life_file = profile / "lifecycle.csv"
    if life_file.is_file():
        read_lifecycle(life_file, get_page, begin, end, issues, evidence)
    interval_file = profile / "intervals.csv"
    visits = read_intervals(interval_file, get_page, interval_begin, interval_end) if interval_file.is_file() else []
    has_start = snapshot_known(run, evidence, "start")
    has_end = snapshot_known(run, evidence, "end")
    if has_end:
        for page in pages.values():
            if ((page.frame is None) != (page.end_frame is None) or
                (page.frame not in {None, UNKNOWN} and page.end_frame not in {None, UNKNOWN}
                 and page.frame != page.end_frame)):
                issues["end_snapshot_mismatch"] += 1
    life_exact = life_file.is_file() and not dropped_lifecycle and not issues
    residency_exact = life_exact and has_start
    worker_time_file = profile / "worker_time.csv"
    timing_declared = run.get("worker_time_present", worker_time_file.is_file())
    if not isinstance(timing_declared, bool):
        raise ValueError("worker_time_present must be a boolean")
    worker_times = read_worker_time(worker_time_file, issues, evidence) if timing_declared else None
    if timing_declared and worker_times is None:
        issues["worker_time_file_missing"] += 1
    worker_time_exact = bool(worker_times) and not (
        issues["duplicate_worker_time"] or issues["worker_time_partition_mismatch"]
    )
    adjacency_file = profile / "request_adjacency.csv"
    adjacency_present = run.get("request_adjacency_present", adjacency_file.is_file())
    if not isinstance(adjacency_present, bool):
        raise ValueError("request_adjacency_present must be a boolean")
    if adjacency_present and not adjacency_file.is_file():
        issues["request_adjacency_file_missing"] += 1

    catalog_file = profile / "catalog.csv"
    catalog_mode = run.get("catalog_mode") or ("complete" if catalog_file.is_file() else "observed")
    if catalog_mode not in {"complete", "observed", "none"}:
        raise ValueError(f"Unknown catalog_mode {catalog_mode!r}")
    if catalog_mode == "complete" and not catalog_file.is_file():
        raise ValueError("run.json declares a complete catalog but catalog.csv is missing")
    complete = catalog_mode == "complete"
    fractions_exact = complete and life_exact
    role_stats, path_stats = defaultdict(Counter), defaultdict(Counter)
    out_dir.mkdir()
    association = request_association(profile, out_dir)

    with tempfile.TemporaryDirectory(prefix=".inventory-", dir=out_dir) as scratch:
        inventory = sqlite3.connect(Path(scratch) / "catalog.db")
        try:
            if catalog_file.is_file():
                read_catalog(catalog_file, inventory, pages)
            if adjacency_present and adjacency_file.is_file():
                read_request_adjacency(adjacency_file, pages, inventory if catalog_file.is_file() else None, evidence)
            adjacency_exact = (
                adjacency_present and adjacency_file.is_file() and not dropped_adjacency and residency_exact
                and not evidence["request_adjacency_endpoints_without_residency"]
            )
            primary_adjacency_exact = adjacency_exact and complete
            frame_adjacent, key_adjacent, sampled, framed, ranked = concurrent_adjacent(visits, pages)
            evidence["intervals_used"] = len(visits)
            evidence["sampled_pids"] = len(sampled)
            evidence["sampled_pids_with_frame"] = len(framed)
            evidence["sampled_ranked_leaf_pids"] = len(ranked)
            evidence["observed_pids_outside_catalog"] = sum(not page.in_catalog for page in pages.values())

            def catalog_and_observed():
                if catalog_file.is_file():
                    for store, pid, role, rank, tree in inventory.execute(
                        "SELECT store,pid,role,rank,tree FROM catalog ORDER BY store,pid"
                    ):
                        key = store, pid
                        page = pages.get(key)
                        if page is None:
                            page = Page(role=role, rank=rank, tree=tree, in_catalog=True)
                        yield key, page
                for key in sorted(pages):
                    page = pages[key]
                    if not page.in_catalog:
                        yield key, page

            def pid_rows():
                for key, page in catalog_and_observed():
                    counts = dict(zip(COUNTERS, page.counts or [0] * len(COUNTERS)))
                    life = {field: (page.life or {}).get(field, 0) for field in LIFE_COUNTS}
                    eligible = page.in_catalog if complete else True
                    start_resident = page.start_frame is not None
                    end_resident = (page.end_frame if has_end else page.frame) is not None
                    been_resident = ever_resident(page)
                    resident_class = residency_class(start_resident, life)
                    resident_time = page.resident_time_ns
                    if page.resident_since is not None:
                        resident_time += end - page.resident_since
                    retired = bool(life["retires"] or life["reuses"])
                    retained_once = (
                        not start_resident and end_resident and life["loads"] == 1
                        and not (life["evicts"] or life["creates"] or life["removes"] or retired)
                    )
                    retained_by_tail = (retained_once and page.first_load is not None
                                        and tail is not None and page.first_load <= tail)
                    carried = (start_resident and end_resident and not (
                        life["evicts"] or life["loads"] or life["creates"] or life["removes"] or retired
                    ))
                    hot = counts["visits"] >= threshold if threshold is not None else None
                    fields = dict(store=key[0], pid=key[1], role=page.role, rank=page.rank,
                                  tree=page.tree, in_catalog=int(page.in_catalog),
                                  in_denominator=int(eligible), **output_counts(counts),
                                  **wait_totals(counts), **life)
                    fields.update(
                        resident_at_start=int(start_resident) if has_start else "",
                        resident_at_end=int(end_resident) if life_exact else "",
                        first_load_ns=page.first_load,
                        retained_from_single_load=int(retained_once) if residency_exact else "",
                        retained_loaded_by_tail=int(retained_by_tail) if residency_exact and tail is not None else "",
                        carried_through_window=int(carried) if residency_exact else "",
                        sampled_interval=int(key in sampled) if interval_file.is_file() else "",
                        frame_adjacent_concurrent_sampled=int(key in frame_adjacent) if key in framed else "",
                        key_adjacent_concurrent_sampled=int(key in key_adjacent) if key in ranked else "",
                        ever_resident=int(been_resident) if residency_exact else "",
                        residency_class=resident_class if residency_exact else "",
                        resident_time_ns=resident_time if residency_exact else "",
                        resident_time_fraction=ratio(resident_time, duration) if residency_exact else "",
                        frame_adjacent_same_request=int(page.adjacent_request) if adjacency_exact else "",
                        frame_adjacent_same_request_primary_leaf=int(page.adjacent_primary_leaf_request)
                        if primary_adjacency_exact and page.role == "primary_leaf" else "",
                        hot=int(hot) if hot is not None else "",
                    )
                    if eligible:
                        for role in ("all", page.role):
                            stats = role_stats[role]
                            stats["pages"] += 1
                            stats["visits"] += counts["visits"]
                            stats["tail_visits"] += counts["tail_visits"]
                            stats[f"load_{min(life['loads'], 2)}"] += 1
                            stats[f"evict_{min(life['evicts'], 2)}"] += 1
                            stats["moved_pids"] += int(life["moves"] > 0)
                            stats["ever_resident_pids"] += been_resident
                            stats[f"residency_{resident_class}"] += 1
                            stats["resident_relocations"] += life["moves"]
                            stats["page_fixes"] += counts["fixes"]
                            stats["resident_time_ns"] += resident_time
                            stats["frame_adjacent_same_request_pids"] += been_resident and page.adjacent_request
                            stats["frame_adjacent_same_request_primary_leaf_pids"] += (
                                been_resident and page.adjacent_primary_leaf_request
                            )
                            for field in ("moves_to_empty", "swap_moves", "splits_involved", "merges_involved", "rebalances_involved"):
                                stats[f"{field}_pids"] += int(life[field] > 0)
                            stats["reload_to_other_frame_pids"] += int(life["reload_to_other_frame"] > 0)
                            stats["retained_from_single_load_pids"] += retained_once
                            stats["retained_from_single_load_visits"] += counts["visits"] if retained_once else 0
                            stats["retained_loaded_by_tail_pids"] += retained_by_tail
                            stats["retained_loaded_by_tail_visits"] += counts["tail_visits"] if retained_by_tail else 0
                            stats["carried_through_window_pids"] += carried
                            stats["carried_through_window_visits"] += counts["visits"] if carried else 0
                            stats["sampled_pids"] += key in sampled
                            stats["sampled_pids_with_frame"] += key in framed
                            stats["sampled_ranked_leaf_pids"] += key in ranked
                            stats["frame_adjacent_concurrent_pids_sampled"] += key in frame_adjacent
                            stats["key_adjacent_concurrent_pids_sampled"] += key in key_adjacent
                            stats["hot_pids"] += bool(hot)
                    if not eligible:
                        evidence["fixes_outside_database_catalog"] += counts["fixes"]
                    for role in ("all", page.role, *(("database",) if eligible else ())):
                        for field in COUNTERS:
                            path_stats[role][field] += counts[field]
                    yield fields

            csv_output(out_dir, "by_pid.csv", (
                "store", "pid", "role", "rank", "tree", "in_catalog", "in_denominator",
                *COUNTERS, *WAIT_TOTAL_COLUMNS, *LIFE_COUNTS, "resident_at_start", "resident_at_end", "first_load_ns",
                "retained_from_single_load", "retained_loaded_by_tail", "carried_through_window",
                "sampled_interval", "frame_adjacent_concurrent_sampled",
                "key_adjacent_concurrent_sampled", "hot",
                "ever_resident", "residency_class", "resident_time_ns", "resident_time_fraction",
                "frame_adjacent_same_request", "frame_adjacent_same_request_primary_leaf",
            ), pid_rows())
        finally:
            inventory.close()

    movement_columns = (
        "moved_pids", "moves_to_empty_pids", "swap_moves_pids", "splits_involved_pids",
        "merges_involved_pids", "rebalances_involved_pids", "reload_to_other_frame_pids",
    )

    def role_rows():
        for role, counts in sorted(role_stats.items()):
            row = dict(role=role, pages=counts["pages"], visits=counts["visits"],
                       tail_visits=counts["tail_visits"], fractions_exact=int(fractions_exact))
            for action in ("load", "evict"):
                for index, bucket in enumerate(("0", "1", "ge2")):
                    number = counts[f"{action}_{index}"]
                    row[f"{action}_{bucket}_pages"] = number
                    row[f"{action}_{bucket}_fraction"] = ratio(number, counts["pages"]) if fractions_exact else ""
            for field in (*movement_columns, "sampled_pids", "sampled_pids_with_frame",
                          "sampled_ranked_leaf_pids",
                          "frame_adjacent_concurrent_pids_sampled", "key_adjacent_concurrent_pids_sampled"):
                row[field] = counts[field]
            for group in ("retained_from_single_load", "retained_loaded_by_tail", "carried_through_window"):
                known = residency_exact and (group != "retained_loaded_by_tail" or tail is not None)
                denom = counts["tail_visits" if group == "retained_loaded_by_tail" else "visits"]
                row[f"{group}_pids"] = counts[f"{group}_pids"] if known else ""
                row[f"{group}_visits"] = counts[f"{group}_visits"] if known else ""
                row[f"{group}_visit_share"] = ratio(counts[f"{group}_visits"], denom) if known else ""
            row["hot_pids"] = counts["hot_pids"] if threshold is not None else ""
            resident_pids = counts["ever_resident_pids"]
            resident_time = counts["resident_time_ns"]
            row["ever_resident_pids"] = resident_pids if residency_exact else ""
            row["resident_time_ns"] = resident_time if residency_exact else ""
            row["mean_resident_time_fraction"] = (
                ratio(resident_time, counts["pages"] * duration) if residency_exact and complete else ""
            )
            row["moved_pids_fraction"] = ratio(counts["moved_pids"], resident_pids) if residency_exact else ""
            row["position_unchanged_fraction"] = (
                ratio(resident_pids - counts["moved_pids"], resident_pids) if residency_exact else ""
            )
            row["resident_relocations"] = counts["resident_relocations"] if residency_exact else ""
            row["relocations_per_fix"] = (
                ratio(counts["resident_relocations"], counts["page_fixes"]) if residency_exact else ""
            )
            for group in RESIDENCY_CLASSES:
                field = f"residency_{group}"
                row[f"{field}_pids"] = counts[field] if residency_exact else ""
                row[f"{field}_fraction"] = ratio(counts[field], counts["pages"]) if residency_exact and complete else ""
            for group, known in (
                ("frame_adjacent_same_request", adjacency_exact),
                ("frame_adjacent_same_request_primary_leaf", primary_adjacency_exact and role == "primary_leaf"),
            ):
                number = counts[f"{group}_pids"]
                row[f"{group}_pids"] = number if known else ""
                row[f"{group}_fraction"] = ratio(number, resident_pids) if known else ""
            yield row

    roles = list(role_rows())
    csv_output(out_dir, "role_summary.csv", (
        "role", "pages", "visits", "tail_visits", "fractions_exact",
        *(f"{action}_{bucket}_{unit}" for action in ("load", "evict")
          for bucket in ("0", "1", "ge2") for unit in ("pages", "fraction")),
        *movement_columns, "sampled_pids", "sampled_pids_with_frame",
        "sampled_ranked_leaf_pids",
        "frame_adjacent_concurrent_pids_sampled", "key_adjacent_concurrent_pids_sampled",
        "retained_from_single_load_pids", "retained_from_single_load_visits", "retained_from_single_load_visit_share",
        "retained_loaded_by_tail_pids", "retained_loaded_by_tail_visits", "retained_loaded_by_tail_visit_share",
        "carried_through_window_pids", "carried_through_window_visits", "carried_through_window_visit_share",
        "hot_pids",
        "ever_resident_pids", "resident_time_ns", "mean_resident_time_fraction", "moved_pids_fraction",
        "position_unchanged_fraction", "resident_relocations", "relocations_per_fix",
        *(f"residency_{group}_{unit}" for group in RESIDENCY_CLASSES for unit in ("pids", "fraction")),
        "frame_adjacent_same_request_pids", "frame_adjacent_same_request_fraction",
        "frame_adjacent_same_request_primary_leaf_pids", "frame_adjacent_same_request_primary_leaf_fraction",
    ), roles)

    def path_rows():
        has_routes = set(PATH_CLASSES) <= available_counts
        for role, totals in sorted(path_stats.items()):
            if has_routes and role == "all":
                audit_paths(totals, issues, access_path_version)
            yield dict(
                role=role, access_path_version=access_path_version, **output_counts(totals),
                **path_metrics(totals, available_counts),
            )

    paths = list(path_rows())
    csv_output(out_dir, "path_summary.csv", (
        "role", "access_path_version", *COUNTERS, *PATH_FRACTIONS, *PATH_TOTAL_COLUMNS,
    ), paths)

    times = list(worker_time_rows(worker_times)) if worker_time_exact else []
    if times:
        csv_output(out_dir, "worker_time_summary.csv", (
            *WORKER_TIME_COLUMNS, *WORKER_SHARE_COLUMNS,
        ), times)

    # Worker times and association use the foreground request stream.
    # Page-level populations use the complete database data-page catalogue.
    timing_fields = (*WORKER_TIME_COLUMNS[1:], *WORKER_SHARE_COLUMNS)
    path_fields = (
        "fixes", "direct", "direct_fraction", "direct_no_wait", "direct_no_wait_fraction",
        "any_wait", "any_wait_fraction", "wait_io", "wait_ns_io", "wait_lock",
        "wait_ns_lock", "wait_free_frame", "wait_ns_free_frame", "wait_version",
        "wait_ns_version", "wait_writeback", "wait_ns_writeback",
        *PATH_CLASSES,
    )
    bucket_fields = tuple(f"{action}_{bucket}_fraction" for action in ("load", "evict")
                          for bucket in ("0", "1", "ge2"))
    role_fields = (
        "pages", "visits", "ever_resident_pids", *bucket_fields,
        "mean_resident_time_fraction", "retained_from_single_load_pids",
        "retained_from_single_load_visits", "retained_from_single_load_visit_share",
        "carried_through_window_pids", "carried_through_window_visit_share",
        "moved_pids", "moved_pids_fraction",
        "position_unchanged_fraction", "resident_relocations", "relocations_per_fix",
        "frame_adjacent_same_request_pids", "frame_adjacent_same_request_fraction",
        *(f"residency_{group}_{unit}" for group in RESIDENCY_CLASSES for unit in ("pids", "fraction")),
    )
    timing = times[-1] if times else {}
    database_path = next((row for row in paths if row["role"] == "database"), {})
    database_role = next((row for row in roles if row["role"] == "all"), {})
    evaluation = dict(
        backend=run.get("backend"), frame_space=run.get("frame_space"),
        page_role="all_database_pages" if complete else "observed_pages",
        **{f"worker_{field}": timing.get(field, "") for field in timing_fields},
        **{f"worker_{kind}_ns_per_request": ratio(timing[f"{kind}_ns"], timing["requests"])
           if timing else "" for kind in WORKER_TIME_BUCKETS},
        **{field: database_path.get(field, "") for field in path_fields},
        **{f"{field}_fraction": ratio(database_path[field], database_path["fixes"])
           if database_path.get(field, "") != "" else "" for field in PATH_CLASSES},
        **{field: database_role.get(field, "") for field in role_fields},
        **{f"association_{field}": association.get(field, "") for field in (
            "transitions", "repeat_opportunities", "repeats", "distance_sum",
            "distance_pairs", "next_request_page_overlap", "mean_frame_distance",
            "consecutive_fixes", "same_page_fixes", "next_fix_same_page_probability",
            *REQUEST_COUNTS,
        )},
        **{field: association.get(field, "") for field in REQUEST_AVERAGES},
    )
    csv_output(out_dir, "evaluation_summary.csv", tuple(evaluation), [evaluation])

    quality = dict(
        backend=run.get("backend"), frame_space=run.get("frame_space"),
        start_ns=begin, end_ns=end, tail_start_ns=tail,
        catalog_scope="complete_inventory" if complete else "observed_pids",
        lifecycle_present=life_file.is_file(), dropped_lifecycle=dropped_lifecycle,
        lifecycle_counts_exact=life_exact, load_evict_fractions_exact=fractions_exact,
        start_snapshot="captured" if has_start else "unknown",
        end_snapshot="captured" if has_end else ("derived" if residency_exact else "unknown"),
        residency_exact=residency_exact,
        resident_time_exact=residency_exact,
        catalog_mean_resident_time_exact=residency_exact and complete,
        worker_time_present=worker_times is not None,
        worker_time_exact=worker_time_exact,
        request_adjacency_present=adjacency_present and adjacency_file.is_file(),
        dropped_request_adjacency=dropped_adjacency,
        request_adjacency_exact=adjacency_exact,
        primary_leaf_request_adjacency_exact=primary_adjacency_exact,
        request_adjacency_scope="distinct_pids_on_neighbor_slots_in_same_logical_request",
        logical_retirement_coverage=run.get("logical_retirement_coverage", "observed_markers_only"),
        intervals_present=interval_file.is_file(), dropped_intervals=dropped_intervals,
        interval_start_ns=interval_begin if interval_file.is_file() else None,
        interval_end_ns=interval_end if interval_file.is_file() else None,
        interval_scope="observed_guard_intervals_only",
        access_path_version=access_path_version,
        unknown_fix_routes=sum(path_stats["all"][field] for field in UNKNOWN_PATH)
        if set(PATH_CLASSES) <= available_counts else None,
        wait_event_groups=["lock", "io", "free_frame", "version"]
        + (["retry_backoff"] if "wait_retry_backoff" in available_counts else []),
        wait_io_components=["read_io", "inflight"],
        failed_fixes=uint(run["failed_fixes"], "failed_fixes") if "failed_fixes" in run else None,
        optional_count_columns=[field for field in OPTIONAL_COUNTERS if field in available_counts],
        hot_threshold=threshold,
        evidence=dict(evidence), issues=dict(issues),
    )
    (out_dir / "quality.json").write_text(json.dumps(quality, indent=2) + "\n", encoding="utf-8")
    if issues:
        raise ValueError(f"profile audit reported discrepancies; see {out_dir / 'quality.json'}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("profile_dir", type=Path)
    parser.add_argument("--output-dir", type=Path, help="fresh output directory (default PROFILE/summary)")
    parser.add_argument("--hot-threshold", type=int, help="mark PIDs with at least this many visits")
    args = parser.parse_args()
    if args.hot_threshold is not None and args.hot_threshold <= 0:
        parser.error("--hot-threshold must be positive")
    output = args.output_dir or args.profile_dir / "summary"
    try:
        summarize(args.profile_dir, output, args.hot_threshold)
    except (OSError, ValueError, OverflowError, sqlite3.Error) as error:
        parser.exit(1, f"{parser.prog}: {error}\n")
    print(output)


if __name__ == "__main__":
    main()
