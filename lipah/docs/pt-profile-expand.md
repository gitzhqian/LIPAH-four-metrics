# 测量窗口内的页框使用统计

`pt_profile_expand` 是独立的 Cargo feature。YCSB 和 `tpcc_external` 在测量事务开始前启动统计，等测量线程退出后输出一行。

```text
pt_profile_expand frame_space=buffer_frames frames_total=... unused=... used_once=... reused=...
```

| 字段 | 定义 |
|---|---|
| `unused` | 计入的驻留次数为 0 的页框数 |
| `used_once` | 计入的驻留次数为 1 的页框数 |
| `reused` | 计入的驻留次数至少为 2 的页框数 |

新页建成、从存储成功读入、或因放置策略移动到目标页框时，为实际接收页面的页框计一次。交换时两个目标页框各计一次。同一 PID 淘汰后重新进入同一个页框，也属于一次新占用。统计覆盖缓冲池中的各种页面，包括 B-tree 内部页。命中访问、淘汰动作本身，以及失败的装入尝试不会增加计数。三类数量相加等于 `frames_total`。

`frame_space=buffer_frames` 的分母是引擎可用的缓冲池页框数。Zero 的保留 frame 0 不计入。VMCache 输出 `frame_space=vmcache_virtual_slots`，分母为全部 `PAGE_ENTRIES` 虚拟槽位，配置的内存容量另行记录。比较这些结果时保留 `frame_space`，引擎页框比例与虚拟槽位比例各自解释。

## 冷启动的测量边界

两个前端指定 `--cold-start` 后都会跳过预热。YCSB 矩阵将装载和每次测量放在不同进程中。

1. **原生 LIPAH**。YCSB 装载进程写回并同步数据后退出。TPC-C 先用 `tpcc_db_gen` 装载并写回。测量进程重开数据库并取得表句柄，在开始统计前调用 `flush_all_and_reset` 同步数据，清理引擎内的页映射和驻留页。统计启动时校验驻留页数为 0。测量事务随后按需读入页面。
2. **Zero**。YCSB 从 `ZERO_CREATE=1` 新库装载，调用 `finish_load` 同步 WAL 并写出 catalog，干净关闭后重开同一个库。TPC-C 的生成进程完成装载、写回和干净关闭，测量进程用 `ZERO_CREATE=0` 打开同一份初始快照。重新打开 Zero 时可能读入启动元数据，起点审计记录这部分驻留，冷启动直方图从测量期间的占用事件开始计数。

冷启动开始会输出审计行。原生 LIPAH 的 `resident_at_start` 应为 0。Zero 允许启动元数据驻留，字段为实测值。

```text
pt_profile_expand_start mode=cold frame_space=... frames_total=... resident_at_start=...
```

省略 `--cold-start` 时沿用原测量流程，窗口起点的驻留页按页框各计一次。`-d 0` 单独使用只会跳过预热，装载或打开数据库留下的驻留页仍可命中。YCSB 的五种原生配置使用 `ContainerManager` 的 `O_DIRECT` 文件路径。vmcache-like 的 mmap 区域是匿名页框地址空间，磁盘页仍由该文件路径读取。Zero 的 YCSB 入口显式设置 `sm_vol_o_direct=true`。CSV 的 `data_io=direct` 描述数据库文件的 I/O 模式。Zero WAL 和 archive 沿用引擎配置，SSD 内部缓存由设备管理。

## 页大小与构建

YCSB 矩阵默认采用 4 KiB 页，也支持 8 KiB 和 16 KiB。构建脚本显式选择一个页大小 feature，Cargo 未指定页大小时仍采用 16 KiB。Zero 原生库、Rust 二进制和数据库文件都按所选页大小配套。每种宽度重新装载相同记录数和 key/value 长度，YCSB 的数据库清单会核验页宽和装载参数。

| 页大小 | Cargo feature | 1 GiB 对应的标称页框数 |
|---|---|---:|
| 4 KiB | `4k_page` | 262,144 |
| 8 KiB | `8k_page` | 131,072 |
| 16 KiB | `16k_page` | 65,536 |

缓冲池预算固定为字节容量。实际分母使用日志的 `frames_total`，Zero 扣除保留 frame 0，VMCache 报告虚拟槽位数。

在 LIPAH 仓库根目录用构建脚本编译各后端，得到带 `pt_profile_expand` 的 YCSB 二进制。

| 标签 | 附加 feature | 页地址翻译与替换 |
|---|---|---|
| `hash` | `bp_clock,no_bp_hint,no_tree_hint` | 容器和 PID 经 DashMap 定位页框，与 Calico-style 共用 CLOCK |
| `lipah` | `bp_clock` | 先验证页框提示，失效时经 DashMap 定位。树层叶页提示也开启 |
| `predicache` | `bp_predicache,no_tree_hint` | 对页键哈希以预测页框，当前 YCSB 读路径也探测版本化哈希表 |
| `calico` | `bp_array,no_bp_hint,no_tree_hint` | 选中数组段后用 PID 槽定位页框 |
| `vmcache` | `vmcache,no_tree_hint` | 容器和 PID 直接计算虚拟地址槽位，检查驻留后访问 |
| `zero-on`（`zero`） | `bp_clock,zero_backend,no_bp_hint,no_tree_hint` | `ZERO_SWIZZLE=1`，测量时启用 Zero 原生指针 swizzling |

`bp_predicache` 和 `vmcache` 的 Cargo 定义自动启用 `no_bp_hint`。`no_bp_hint` 控制缓冲池是否尝试软件页框提示，`no_tree_hint` 控制树层的叶页和槽位提示捷径。`lipah` 与 `hash` 的差异包含这两层。`hash` 与 `calico` 两组关闭相同的提示并使用 CLOCK，便于对照翻译目录。Zero 行的两个 Rust 提示开关用于统一前端构建，Zero 原生 swizzling 由 `ZERO_SWIZZLE` 控制。

```bash
rustup toolchain install nightly-2026-06-02 --profile minimal
page_kib=4  # 也可设为 8 或 16
for impl in hash lipah predicache calico vmcache; do
  bash scripts/build-ycsb-frame-profile.sh "$impl" "$page_kib" || break
done
```

<a name="运行六组冷启动-ycsb-c"></a>

## 冷启动 YCSB-C 矩阵

在 4 核、32 GB 内存的服务器上，每组用 3 个事务 worker、1 GiB 数据缓冲池和 60 秒测量。所有组使用 YCSB-C 点读，key 为 8 字节，value 为 512 字节。脚本为每种容量执行一次 `--phase load`，落盘后为每个选定模式通过 `--phase run --cold-start` 重新打开同一个数据库。默认矩阵包含四个容量和五种访问模式，每个后端共二十组。

| `YCSB_SIZE` | 记录数 | 默认热区键数 |
|---|---:|---:|
| `small` | 786,432 | 7,864 |
| `medium` | 1,310,720 | 13,107 |
| `large` | 4,194,304 | 41,943 |
| `extra-large` | 56,000,000 | 560,000 |

各引擎和页宽采用相同记录数，数据大小用实际分配字节数 `data_allocated_bytes` 和它除以缓冲池预算所得的 `data_to_pool_ratio` 核对。`data_file_span_pages` 是表观文件长度按页宽折算的跨度，稀疏文件的跨度包括空洞。可以通过 `YCSB_SMALL_KEYS`、`YCSB_MEDIUM_KEYS`、`YCSB_LARGE_KEYS`、`YCSB_EXTRA_LARGE_KEYS` 缩小记录数进行冒烟测试。

| 负载 | 键选择规则 |
|---|---|
| `uniform` | 全键空间均匀采样 |
| `zipf-contiguous` | Zipf 排名直接对应序号，热键集中在连续区间 |
| `zipf-scattered` | 使用同样的 Zipf 排名和种子，将排名一对一映射到分散键 |
| `hot-region-sequential` | 在 1% 连续键区间内点读。每个 worker 从错开的起点按键递增，到达区间末端后循环 |
| `hot-region-random` | 在相同的 1% 连续键区间内点读。每次请求均匀随机选键，允许重复 |

两种热区都执行 YCSB-C 点读，每次请求访问一个 key。顺序指逻辑键值的顺序，实际页号及页框顺序取决于树布局和缓冲池。若热区从 `start` 开始、包含 `keys` 个键，访问范围为 `[start, start + keys)`。顺序组的 worker 从 `start + floor(worker_id × keys / worker_count)` 起步。随机组沿用每个 worker 的种子。两组中一次请求重试时都使用该请求原先选定的 key。

两种 Zipf 的指数默认为 0.99，种子默认为 1。相同种子固定每个 worker 的排名流。固定时长内完成的请求数随吞吐量变化。

单独运行后端且未开启共享时，默认使用临时库。设置 `YCSB_KEEP_DATASETS=1` 后，Small、Medium、Large 完成测量后保留在 SSD 根目录的 `ycsb-datasets/v2/primary-only/` 下。后续相同后端、页大小和装载参数可直接重开，CSV 的 `reused_dataset=1` 标记这个路径。`dataset_schema=primary-only` 表示数据集只含主索引。脚本每组检查数据文件的 inode、长度、块数及修改时间。Zero 的 WAL、归档和构建目录另计 SSD 空间。

使用 `YCSB_SHARE_NATIVE_DATASETS=1` 可让五种原生后端按规模共享落盘库。各次运行指定同一个 SSD 根目录、页宽、记录数、值长度和装载缓冲池。缺少共享库时，先运行 Hash，它把库保存在 `ycsb-datasets/v2/primary-only/shared-native/`。后续后端复用落盘库和已生成的页目录，仍在独立进程中冷启动。CSV 的 `dataset_load_translation` 和 `dataset_load_bp_hint` 记录装载配置，`translation` 和 `bp_hint` 记录测量配置。仅共享 Extra Large 时可沿用 `YCSB_SHARE_EXTRA_LARGE=1`。

Zero 使用自己的落盘格式，每档为五种访问模式装载一次。共享模式下 PrediCache-like 和默认的 Zero-on 从一次性的工作副本读取，原始镜像留给后续模式。SSD 空间应计入当前装载库、工作副本与 Zero 日志。

旧脚本正在运行 Extra Large 时，可在首次打印 `Measuring extra-large/...` 后、测量完成清理前，从另一个终端运行 `bash scripts/save-ycsb-extra-large.sh NATIVE_DB_DIR EXTRA_LARGE_LOAD_LOG SSD_SCRATCH_ROOT`。数据库目录为旧任务 `Scratch:` 路径下的 `extra-large/db`，装载日志为 `Loading extra-large` 行打印的文件。辅助脚本要求文件系统支持 reflink，并快速克隆已落盘文件。普通复制会争用 SSD，影响正在进行的测量。

原生 Foster B-tree 的点读也可能触发结构维护和写回。矩阵用 `--reuse-read-only-dataset` 打开同一份落盘数据。该模式跳过读路径的结构修改，仍允许 LIPAH 校验 hint 并在内存中修复 hint。CSV 标记 `read_maintenance=memory-only`。Zero 使用其原生读路径，标记为 `engine-default`。每组退出后如果数据文件发生变化，脚本停止复用。

```bash
page_kib=4  # 与构建参数一致
ssd_scratch="$HOME/lipah-ssd-scratch"  # 改为 SSD 上的可写目录
for impl in hash lipah predicache calico vmcache; do
  YCSB_PAGE_KIB="$page_kib" YCSB_SHARE_NATIVE_DATASETS=1 bash scripts/run-ycsb-frame-profile.sh \
    "$impl" "target/frame-profile/${page_kib}k/$impl/release/ycsb" \
    "$PWD/ycsb-results" "$ssd_scratch" || break
done
```

`YCSB_LOAD_BUFFER_MIB` 可以单独指定装载容量，测量容量继续由 `YCSB_BUFFER_MIB` 控制，默认为 1024 MiB。YCSB 的 VMCache 预留 `2^27` 个虚拟槽位，支持最多 8 个容器，每个容器最多 `2^24` 页。4 KiB、8 KiB 和 16 KiB 页时，单容器可寻址上限分别为 64、128 和 256 GiB。4 KiB Extra Large 的 Hash 参考总页数为 15,286,360，VMCache 的实际每容器文件页数在装载落盘及重开时分别校验，日志记录 `ycsb_vmcache_capacity`。VMCache 的元数据开销另计。

### 一条命令构建并运行

包装脚本同时调用构建和矩阵运行脚本。同一个后端在各 workload 中使用相同的提示开关。Zero 必须先准备匹配页宽的原生库。命令见 [Zero 构建说明](../zero_bridge/README.md#构建)。

```bash
results="$PWD/ycsb-results"
ssd_scratch="$HOME/lipah-ssd-scratch"  # 改为 SSD 上的可写目录
YCSB_PAGE_ACCESS=1 bash scripts/test-ycsb-translation.sh all "$results" "$ssd_scratch" 4
```

`all` 先运行 Hash，随后运行其他四种原生后端和 Zero-on，并默认开启四档原生库共享。第 4 个参数或者 `YCSB_PAGE_KIB` 可指定 8 或 16 KiB。脚本保留各后端的构建日志、运行日志和已有 CSV。批量运行中单个后端失败后仍会执行后续后端，最后以非零状态报告失败。默认 `YCSB_SIZE=all` 和 `YCSB_KEY_PATTERN=all` 会运行完整矩阵。`YCSB_KEY_PATTERN=hot-region` 只运行顺序和随机两组，也可以传单个模式名。

下面只比较小库同一个热区的两种访问方式。用 `YCSB_SIZE=all` 可对四个容量重复这一对照。

```bash
YCSB_SIZE=small YCSB_KEY_PATTERN=hot-region YCSB_KEEP_DATASETS=1 \
  bash scripts/test-ycsb-translation.sh hash "$results" "$ssd_scratch"
```

`YCSB_HOT_REGION_START` 默认为 0。`YCSB_HOT_REGION_KEYS=0` 取总记录数的 1% 向下取整，最少 1 个键。显式指定起点或长度时，整个区间必须位于键范围内。两种热区模式的 CSV 行会填入校验后的 `hot_region_start` 和 `hot_region_keys`。其他模式这两列留空。

`test-ycsb-translation.sh` 的 `zero` 和 `zero-on` 都测量启用 swizzling 的 Zero。PrediCache-like 使用预测页框，当前 YCSB guard 路径在首选页框命中时仍探测版本化哈希，溢出使用备用映射。Calico-style 先尝试线程本地段缓存，未命中时可能查段目录，再用数组条目取得页框。比较结果时用 CSV 的 `translation`、`bp_hint`、`tree_hint` 和 `zero_swizzle` 确认实际配置。

`summary.csv` 每行对应一组。脚本校验日志里的实际引擎页大小与 `YCSB_PAGE_KIB` 一致，并以 `page_size_bytes` 写入 CSV。`throughput_ops_s` 是成功请求数除以实际运行时间。平均延迟和 P95、P99 都使用微秒。延迟从单次请求开始计到提交成功，包含该请求的重试，预热及装载不进入统计。三个 worker 的直方图先合并，再求分位数。

顺序和随机两组在访问充分时可能经过接近的一组叶页。若这些页很少换出，`unused`、`used_once` 和 `reused` 也可能接近。页框直方图反映占用与复用次数，吞吐和延迟补充反映选键和执行合在一起的端到端差异。要将差异归因于翻译局部性、页框替换或并发争用，还需要对应的事件或计数器。

## 运行冷启动 TPC-C

TPC-C 示例用 1 个 warehouse 和 1 GiB 缓冲池。为所选页宽编译 TPC-C 二进制，装载一次并为每组复制初始数据库。切换页宽需要重新装载。

```bash
page_kib=4
(
  set -e
  for impl in hash lipah predicache calico vmcache; do
    case "$impl" in
      hash) features=bp_clock,no_bp_hint,no_tree_hint ;;
      lipah) features=bp_clock ;;
      predicache) features=bp_predicache,no_tree_hint ;;
      calico) features=bp_array,no_bp_hint,no_tree_hint ;;
      vmcache) features=vmcache,no_tree_hint ;;
    esac
    CARGO_TARGET_DIR="$PWD/target/frame-profile/${page_kib}k/$impl" \
      cargo +nightly-2026-06-02 build --locked --release \
      --features "${page_kib}k_page,pt_profile_expand,$features" \
      --bin tpcc_db_gen --bin tpcc_external
  done
)
bin_root="$(realpath "target/frame-profile/${page_kib}k")"
```

```bash
run_dir="$(mktemp -d /tmp/lipah-frame-tpcc.XXXXXX)"
(
  set -e
  unset LIPAH_BACKEND
  mkdir "$run_dir/base"
  cd "$run_dir/base"
  "$bin_root/hash/release/tpcc_db_gen" -w 1 -b 1 > "$run_dir/load.log" 2>&1
  for impl in hash lipah predicache calico vmcache; do
    mkdir "$run_dir/$impl"
    cp -a --reflink=auto tpcc_db_w1 "$run_dir/$impl/"
    (
      cd "$run_dir/$impl"
      "$bin_root/$impl/release/tpcc_external" -w 1 -b 1 -t 2 --cold-start -d 0 -D 10 \
        > "$run_dir/$impl.log" 2>&1
    )
  done
  grep -E '^pt_profile_expand(_start)? ' "$run_dir/"*.log
)
```

## Zero 原生页框与 swizzling 对照

先将三个原生补丁按顺序应用到固定版本的 Zero 源码，并用 `-DSM_PAGESIZE` 将原生库编译为所选宽度。同时保留各页宽的 Zero 和 Rust 构建目录。完整命令见 [Zero 构建说明](../zero_bridge/README.md#构建)。

```bash
page_kib=4
export ZERO_SOURCE_DIR="$(realpath ../zero)"
export ZERO_BUILD_DIR="$ZERO_SOURCE_DIR/build-${page_kib}k"
bash scripts/build-ycsb-frame-profile.sh zero-on "$page_kib"
```

Zero 在装载阶段以落盘格式初始化。创建库时允许写回脏页以支持数据集大于缓冲池，干净关闭时使用 Zero 的日志截断与检查点选项完成初始化。测量阶段以 `zero-on` 重新打开数据库，启用 swizzling 和 Zero 原生的换出设置。

`zero-on` 在有换出压力的点读试验中可能在 Zero `2cf0c0e` 的 `page_evictioner.cpp` 中触发 `unswizzle` 断言，即使重开时待重做页为 0。脚本保留原始失败日志。可以用 `YCSB_SIZE=small` 单独完成驻留组，将失败的压力组标为引擎错误。

```bash
page_kib=4
ssd_scratch="$HOME/lipah-ssd-scratch"  # 改为 SSD 上的可写目录
YCSB_PAGE_KIB="$page_kib" bash scripts/run-ycsb-frame-profile.sh \
  zero-on "target/frame-profile/${page_kib}k/zero-on/release/ycsb" \
  "$PWD/ycsb-results" "$ssd_scratch"
```

Zero TPC-C 同样先装载一次，再从同一个初始快照运行两种 swizzling 配置。Zero 的缓冲池由 `ZERO_BUFFER_MIB` 控制。使用上一步配置好的 `ZERO_SOURCE_DIR`、`ZERO_BUILD_DIR` 和 `page_kib`。

```bash
CARGO_TARGET_DIR="$PWD/target/frame-profile/${page_kib}k/zero-off" \
  cargo +nightly-2026-06-02 build --locked --release \
  --features "zero_backend,bp_clock,no_bp_hint,no_tree_hint,${page_kib}k_page,pt_profile_expand" \
  --bin tpcc_db_gen --bin tpcc_external
zero_bin="$(realpath "target/frame-profile/${page_kib}k/zero-off/release")"
run_dir="$(mktemp -d /tmp/zero-frame-tpcc.XXXXXX)"
(
  set -e
  export LIPAH_BACKEND=zero ZERO_BUFFER_MIB=1024
  ZERO_CREATE=1 ZERO_DB_DIR="$run_dir/base" ZERO_SWIZZLE=0 \
    "$zero_bin/tpcc_db_gen" -w 1 > "$run_dir/load.log" 2>&1
  for mode in 0 1; do
    cp -a --reflink=auto "$run_dir/base" "$run_dir/swizzle-$mode"
    ZERO_CREATE=0 ZERO_DB_DIR="$run_dir/swizzle-$mode" ZERO_SWIZZLE="$mode" \
      "$zero_bin/tpcc_external" -w 1 -t 2 --cold-start -d 0 -D 10 \
      > "$run_dir/swizzle-$mode.log" 2>&1
  done
  grep -E '^pt_profile_expand(_start)? ' "$run_dir/"*.log
)
```
