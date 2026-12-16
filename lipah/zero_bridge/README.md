# 在 LIPAH 的 YCSB 和 TPC-C 中使用 Zero libsm

本补丁以 LIPAH `e98985850eba801ca1084f3713f150223a723977` 为基线，链接 Zero `2cf0c0e4420c8b87795300aeb71a729451d4f4c9`。LIPAH 的 Rust 负载、装载器和统计入口共用。Zero 提供独立的 B-tree、缓存池、锁和 WAL。Zero 的开关改变的是它自己的原生 swizzling。

`ZeroTxnStorage` 实现 LIPAH 的 `TxnStorageTrait`。`libsm_bridge.cpp` 用 C ABI 封装 C++ 的 `ss_m` 和 `bt_cursor_t`，对 Rust worker 注册 Zero 的线程状态。每个进程打开一个 Zero 实例。适配器保存 `ContainerId → StoreID` 和主表关联，并在同一事务内完成二级索引扫描和回表。装载完成后先同步 Zero WAL，再发布用于重开的 `lipah-zero.catalog`。

## 构建

使用 Linux x86-64、C++14、CMake 3.x、Boost 和 Rust nightly。Ubuntu 上可安装 `build-essential`、`cmake`、`libboost-program-options-dev`、`libboost-filesystem-dev`、`libboost-system-dev`。在 LIPAH 根目录首次准备固定版本的 Zero 源码时，依次应用三个补丁。

```bash
git clone https://github.com/caetanosauer/zero.git ../zero
git -C ../zero switch --detach 2cf0c0e4420c8b87795300aeb71a729451d4f4c9
export ZERO_SOURCE_DIR="$(realpath ../zero)"
git -C "$ZERO_SOURCE_DIR" apply "$PWD/zero_bridge/zero-frame-use.patch"
git -C "$ZERO_SOURCE_DIR" apply "$PWD/zero_bridge/zero-frame-use-cold-start.patch"
git -C "$ZERO_SOURCE_DIR" apply "$PWD/zero_bridge/zero-page-size.patch"
```

实验默认使用 4 KiB。把 `page_kib` 改为 8 或 16 即可构建其他宽度。每种宽度使用自己的 Zero CMake 目录和 Cargo 目标目录，Rust 页大小 feature 必须与原生库一致。

```bash
page_kib=4
export ZERO_SOURCE_DIR="$(realpath ../zero)"
export ZERO_BUILD_DIR="$ZERO_SOURCE_DIR/build-${page_kib}k"
cmake -S "$ZERO_SOURCE_DIR" -B "$ZERO_BUILD_DIR" \
  -DCMAKE_BUILD_TYPE=Release -DCMAKE_POSITION_INDEPENDENT_CODE=ON \
  -DCMAKE_CXX_FLAGS='-include memory -include algorithm' \
  -DSM_PAGESIZE="$((page_kib * 1024))"
cmake --build "$ZERO_BUILD_DIR" --target sm -j 4

rustup toolchain install nightly-2026-06-02 --profile minimal
CARGO_TARGET_DIR="$PWD/target/frame-profile/${page_kib}k/zero-off" \
  cargo +nightly-2026-06-02 build --locked --release \
  --features "zero_backend,bp_clock,no_bp_hint,no_tree_hint,${page_kib}k_page,pt_profile_expand" \
  --bin ycsb --bin tpcc_db_gen --bin tpcc_external
zero_bin="$(realpath "target/frame-profile/${page_kib}k/zero-off/release")"
```

GCC 14 上的旧 Zero 源码需要上述标准库头文件兼容参数。使用自定义 Boost 安装时，可指定 `ZERO_BOOST_INCLUDE_DIR` 和 `ZERO_BOOST_LIB_DIR`，必要时用 `LD_LIBRARY_PATH` 指向运行时动态库。

桥接层在打开数据库前读取 Zero 库的实际页大小并与 Rust 配置核对。新 catalog 会保存页大小，旧格式 `LIPZERO1` 只按 8 KiB 打开。切换页宽时需选择对应二进制，并重新装载该页宽的数据库。

## 运行同一份 LIPAH YCSB-C

```bash
run_dir=$(mktemp -d /tmp/lipah-zero-ycsb.XXXXXX)
for mode in 0 1; do
  LIPAH_BACKEND=zero ZERO_CREATE=1 ZERO_DB_DIR="$run_dir/swizzle-$mode" \
    ZERO_BUFFER_MIB=128 ZERO_SWIZZLE="$mode" \
    "$zero_bin/ycsb" -w C -n 4000 -t 2 -d 1 -D 10 \
    > "$run_dir/swizzle-$mode.log" 2>&1 || break
done
printf 'YCSB logs %s\n' "$run_dir"
```

此命令每次新建并装载数据库。`ZERO_CREATE=1` 要求新建目录或空目录。运行六组冷启动 YCSB-C 时，用矩阵脚本将装载和测量拆成两个阶段。构建与运行命令见 [页框使用统计](../docs/pt-profile-expand.md#运行六组冷启动-ycsb-c)。

## 运行同一份 LIPAH TPC-C

先装载一次，再从干净关闭的数据库复制两份。示例使用 1 个仓库和 512 MiB 做验证。确认结果后可以把 `warehouses` 改成 `100`，把 `buffer_mib` 改成 `8192`，`seconds` 改成 `30`。

```bash
run_dir=$(mktemp -d /tmp/lipah-zero-tpcc.XXXXXX)
warehouses=1
buffer_mib=512
seconds=10

LIPAH_BACKEND=zero ZERO_CREATE=1 ZERO_DB_DIR="$run_dir/base" \
  ZERO_BUFFER_MIB="$buffer_mib" ZERO_SWIZZLE=0 \
  "$zero_bin/tpcc_db_gen" -w "$warehouses" > "$run_dir/load.log" 2>&1 && (
  set -e
  for mode in 0 1; do
    cp -a --reflink=auto "$run_dir/base" "$run_dir/swizzle-$mode"
    LIPAH_BACKEND=zero ZERO_CREATE=0 ZERO_DB_DIR="$run_dir/swizzle-$mode" \
      ZERO_BUFFER_MIB="$buffer_mib" ZERO_SWIZZLE="$mode" \
      "$zero_bin/tpcc_external" -w "$warehouses" -t 2 -d 0 -D "$seconds" \
      > "$run_dir/swizzle-$mode.log" 2>&1
  done
)
printf 'TPC-C logs %s\n' "$run_dir"
```

Zero 的容量来自 `ZERO_BUFFER_MIB`。LIPAH 自己的 `-b` 参数仍适用于原生 LIPAH 后端。省略 `LIPAH_BACKEND=zero` 即可运行原生分支。适配器的装载路径对每条原始写入使用一次 Zero lazy commit。大规模 TPC-C 装载可能需要继续优化，装载时间应单独报告。

## 结果口径

同一份驱动下的 Zero `0/1` 对照用来测原生 swizzling。LIPAH 与 Zero 的横向结果包含两边的 B-tree、锁、持久化和 FFI 差异。冒烟测试支持验证调用链、真实提交和重新打开。正式实验仍需执行相同快照、相同 worker 数和重复运行的对照。Zero 的日志可能占用数百 MiB，即使是小规模实验也应预留磁盘空间。

## Zero 页框占用统计

上述构建命令通过 `pt_profile_expand` 启用统计。桥接代码从 Zero 源码的补丁头文件识别支持情况，缓冲池在首次启动统计时才分配计数器。

测量启动时已经驻留的页框计一次，测量期间成功装入或新建页时再计一次。取数时按 0 次、1 次和至少 2 次汇总。Zero 的 frame 0 为保留项，分母为实际页框数减 1。成功装入的页实际占用了内存，随后事务中止仍保留该次占用。

使用 `--cold-start` 时只统计事务窗口内新开始的驻留。装载进程写回并同步数据文件，生成空的恢复检查点，测量进程重开时单独报告启动元数据的驻留量。完整命令见 [冷启动实验](../docs/pt-profile-expand.md)。

## 关闭批量装载的 WAL

在前三个 Zero 补丁之后应用 `zero-bulk-load-no-wal.patch`，再重新构建原生 `libsm`。实验命令使用 `ZERO_LOAD_WAL=0` 关闭新库装载的事务和页面 WAL 记录，保留引擎启动记录和干净关库检查点。默认 `ZERO_LOAD_WAL=1`。

```bash
git -C "$ZERO_SOURCE_DIR" apply --check "$PWD/zero_bridge/zero-bulk-load-no-wal.patch"
git -C "$ZERO_SOURCE_DIR" apply "$PWD/zero_bridge/zero-bulk-load-no-wal.patch"
cmake --build "$ZERO_BUILD_DIR" --target sm -j 4

ZERO_LOAD_WAL=0 YCSB_SIZE=extra-large YCSB_KEY_PATTERN=all \
  bash scripts/test-ycsb-translation.sh zero "$PWD/ycsb-results-zero-no-wal" "$HOME/lipah-ssd-scratch" 4
```

无 WAL 装载使用页版本维护脏页判定，换出可写回，干净关闭时刷完并同步数据卷。装载进程成功退出之后，YCSB 才发布数据集清单。若装载中止，重新创建数据库。正式测量进程仍按正常模式重开已落盘库。装载日志的 `zero_load_wal enabled=0` 与 CSV 的 `zero_load_wal=0` 标记实际选择。保留的小、中、大数据库使用与有 WAL 装载分开的目录。

## Zero swizzling 換出修正與 Extra Large 復用

在上述 Zero 原生補丁後應用 `zero-swizzle-eviction.patch`，重編 `libsm`。發布 swizzled 指標時更新 PID 目錄中的父頁框，換出器避開仍有 swizzled 子指標的父頁。父槽位找不到或無法還原時，換出器釋放鎖存並重新挑選受害者。

設定 `YCSB_KEEP_ZERO_EXTRA_LARGE=1` 時，裝載成功後立即保留 Zero Extra Large。使用同一個 SSD 根目錄、頁寬、鍵數、值長度、裝載容量及 `ZERO_LOAD_WAL`，`zero-off` 和 `zero-on` 可以串行重開同一份庫。保留的位置為 `ycsb-datasets/v1/zero-shared-load-wal-0/` 或 `zero-shared-load-wal-1/`。失敗測量後再次運行會檢查資料檔元資料。

若已有要復用的完整 Zero 資料庫，設定 `YCSB_ZERO_EXISTING_DB` 指向包含 `db`、catalog 和資料集清單的目錄，並以 `YCSB_ZERO_EXISTING_LOAD_LOG` 指向原裝載日誌。只支援 `YCSB_SIZE=extra-large`。輸入缺失時直接退出。測量用正常 Zero 模式重開，Zero 可以更新其日誌。
