# YCSB page activity and fetch paths

Set `YCSB_PAGE_ACCESS=1` on the normal build-and-run command. The runner builds
`pt_page_access`, enumerates the persisted primary B-tree in a separate process,
then starts the cold run. YCSB loads one application table with a primary
B-tree. Reads use primary-key point lookups and updates target the same table.
The engines still keep the metadata required to open the database. TPC-C keeps
its existing schema.

All YCSB datasets created by this version have `schema=primary-only`. Old
two-index images remain on disk and require a fresh primary-only load for these
tests. The runner keeps its new cache under `ycsb-datasets/v2/primary-only`.
Run a pilot and use `data_file_bytes` and `data_to_pool_ratio` in `summary.csv`
to recalibrate key counts for footprint targets such as 1.25× and 2.5×.

A 4 KiB, 1 GiB Small Uniform example follows.

```bash
YCSB_PAGE_ACCESS=1 YCSB_ISOLATE_SNAPSHOT=1 \
YCSB_SIZE=small YCSB_KEY_PATTERN=uniform \
YCSB_THREADS=3 YCSB_BUFFER_MIB=1024 YCSB_DURATION_S=60 \
bash scripts/test-ycsb-translation.sh predicache "$PWD/ycsb-page-access" "$HOME/lipah-ssd-scratch" 4
```

For Zero, apply `zero_bridge/zero-pid-profile.patch` after the frame-use,
page-size, bulk-load WAL and swizzled-eviction patches. Apply
`zero_bridge/zero-worker-time.patch` after the PID patch and rebuild
`libsm` to collect A1. Existing Zero installations with the PID patch can
collect A2 and B1–B3 with `YCSB_PAGE_ACCESS_TIMING=0`.

```bash
repo=$(git rev-parse --show-toplevel)
git -C "$ZERO_SOURCE_DIR" apply --check "$repo/zero_bridge/zero-pid-profile.patch"
git -C "$ZERO_SOURCE_DIR" apply "$repo/zero_bridge/zero-pid-profile.patch"
git -C "$ZERO_SOURCE_DIR" apply --check "$repo/zero_bridge/zero-worker-time.patch"
git -C "$ZERO_SOURCE_DIR" apply "$repo/zero_bridge/zero-worker-time.patch"
cmake --build "$ZERO_BUILD_DIR" --target sm -j 4

YCSB_PAGE_ACCESS=1 YCSB_ISOLATE_SNAPSHOT=1 ZERO_LOAD_WAL=0 \
YCSB_SIZE=small YCSB_KEY_PATTERN=uniform \
YCSB_THREADS=3 YCSB_BUFFER_MIB=1024 YCSB_DURATION_S=60 \
bash scripts/test-ycsb-translation.sh zero-on "$PWD/ycsb-page-access" "$HOME/lipah-ssd-scratch" 4
```

`YCSB_ISOLATE_SNAPSHOT=1` gives each run its own working copy. This is useful for
Zero or PrediCache-like when close or writeback changes the working data file.
The runner audits the source image and records the copy's before/after file
metadata in the run log. The catalogue scan and snapshot copying run outside
the timed window.

## Output

Each workload has a `*-page-access` directory with the raw catalogue,
lifecycle events, per-worker counts, interval sample, and run manifest. Its
`summary/` contains `by_pid.csv`, `role_summary.csv`, `path_summary.csv` and
`quality.json`. Worker timing also writes `worker_time_summary.csv`.
`evaluation_summary.csv` reports the full database data-page population.
The census covers all reachable table B-trees, including internal and leaf
pages. Free slots, retired pages, engine metadata and WAL are outside the
data-page census. The per-role summaries retain the internal and leaf
breakdowns. The runner's outer `summary.csv` reports the dataset schema,
throughput, latency and frame use.

The default dataset sizes are 786,432, 1,310,720, 4,194,304 and 56,000,000
records for Small, Medium, Large and Extra Large.
`YCSB_PAGE_ACCESS_CATALOG_MODE=observed` skips the census and reports the observed
PID population. Complete-catalog 0/1/2+ fractions require a complete lifecycle trace.

| Metric | Report | Population and calculation |
|---|---|---|
| A1. Request time | `worker_time_summary.csv` | Nanoseconds and elapsed-time shares for Translation, Jump, Wait and Other, by worker and in total. |
| A2. Direct fix share | `path_summary.csv` | `direct_fraction` divides direct resolutions by successful page fixes in the selected role. |
| B1. Residency | `role_summary.csv`, `by_pid.csv` | Load/eviction buckets, resident time divided by the measurement window, and visit shares for retained pages. The role mean includes zero-time pages in its census. |
| B2. Frame relocation | `role_summary.csv` | `moved_pids_fraction` divides the number of relocated PIDs by the number of PIDs ever resident during measurement. |
| B3. Access association | `association_summary.csv`, `frame_distance_histogram.csv` | Within-request distances and the probability that the next request includes a page from the current request. |

A1 uses worker wall time within logical requests, including attempts and
backoff. The total row weights workers by the sum of their request times.
Translation scopes measure marked address calculation or candidate
validation. Jump scopes measure marked indirect mapping lookups or
fallback. Wait scopes cover instrumented foreground wait sites, including
writeback when it blocks the caller. Wait takes precedence over Jump and
Jump over Translation. Other includes transaction work, backoff and work
outside the marked sites. The timing build adds overhead.

The four requested path columns cross strict direct or observed jump with
presence of a recorded wait. Each successful fix belongs to exactly one
bucket. The two `path_neither_*` columns cover remaining fixes, such as a
deterministic vmcache slot that needs a disk read without a mapping jump.
The six buckets sum to the number of successful fixes.

Residency classes use episodes observed inside the measurement window.
A start snapshot binding is the first episode. A load or page creation
starts an episode, and eviction or removal ends it. PIDs with no episode
are never resident. A single episode is continuous if it has no release,
and single-cycle if it ends in the window. Two or more episodes count as
multiple episodes, including an open final episode.

B2 preserves residency during a frame move. A different frame after eviction
and reload has its own counter. The unchanged and moved fractions share the
ever-resident denominator. `relocations_per_fix` divides the number of
resident moves by the number of successful data-page fixes.

B3 uses successful fixes of catalogue data pages in each logical request,
including retries. Observed mode uses the full observed foreground stream.
The distance histogram includes each pair of distinct PIDs once per
request. Its distance is the absolute difference between their first
observed frame IDs. vmcache-like uses virtual slot IDs. The next-request
metric sums the intersections of consecutive requests' PID sets within
each worker, divided by the sum of the earlier requests' distinct PID counts.
Worker boundaries and requests without a successor contribute no transitions.
`next_fix_same_page_probability` separately tests equality between consecutive
successful fixes on the same worker.

- Loads are successful storage reads followed by a residency install. Creates,
  evictions, explicit removals, resident moves and B-tree record redistribution
  have separate events. A PrediCache promotion to an empty frame or a swap
  within the pool preserves residency.
- `retained_from_single_load` covers each PID from its one load through the end
  of the window with zero evictions or removals. Its visit share uses all
  primary-leaf visits in the same window. `retained_loaded_by_tail` selects
  pages loaded by the tail cutoff and uses tail visits in both numerator and
  denominator. Carry-in pages retained for the whole window have their own group.
- Neighbor overlap uses positive-time overlap of content-use intervals on
  different workers. It reports key-order neighbors and slots one position
  apart. vmcache-like slot IDs are virtual. The default common sample is one
  second at the tail cutoff. Set `YCSB_PAGE_ACCESS_TAIL_S`,
  `YCSB_PAGE_ACCESS_INTERVAL_START_S` and `YCSB_PAGE_ACCESS_INTERVAL_S` to adjust it.
- `direct` includes valid swizzled Zero child hits and resident vmcache slot
  hits that use no mapping, fallback or load. The current PrediCache-like
  path queries the page map even when it finds the preferred frame. LIPAH
  hints, Hash lookups and Calico array lookups are also indirect.
- `wait_lock` records observed data-page latch contention. `wait_io` combines
  read I/O and waiting on an in-flight load and counts at most one per logical
  fetch. `wait_free_frame` counts actual shortage and `wait_version` counts
  actual waits on contended optimistic-map buckets. Ordinary version reads
  count as Translation. Buffers that acquire a frame
  before reading preserve that order. Writeback is a separate diagnostic.
  `any_wait` counts fetches with any recorded wait, including writeback.

Check `quality.json` for buffer drops, endpoint consistency and the interval
sample range before comparing results. Grow
`YCSB_PAGE_ACCESS_EVENT_LIMIT`, `YCSB_PAGE_ACCESS_INTERVAL_LIMIT` or
`YCSB_PAGE_ACCESS_ADJACENCY_LIMIT` for runs whose recorded buffers fill.
Collect throughput and latency with an
instrumentation-disabled build for a performance baseline.
