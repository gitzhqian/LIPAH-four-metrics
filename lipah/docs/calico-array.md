# Calico-style Array+Clock

此实现将 Calico 的分层数组翻译和线程本地路径缓存接入 LIPAH `e989858`。`bp_array` 在 `BufferPoolClock` 中用数组替换哈希映射。两个配置共享 `FrameManager`、CLOCK、页框锁存、页大小、读盘和写回。LIPAH 的 YCSB 和 TPC-C 运行原有的装载及事务代码。Zero 仍用原有 `zero_backend` 适配器。

目录以 `(ContainerKey, PageId / 1024)` 为键，按访问需要分配含 1,024 个原子条目的段。段内按 `PageId % 1024` 索引。线程本地缓存最近使用的段，命中时直接读取数组条目。槽位经历 `EMPTY → LOADING → frame_id`。成功读盘后发布页框，持有页框锁存后校验完整 `PageKey`，换出时只删除仍指向该页框的条目。哈希对照使用相同的缺页发布和回滚流程。

实验标签建议用 **Calico-style Array+Clock**。这一版实现分段数组和路径缓存，段会留存至缓冲池销毁或线程缓存替换。Calico 论文的空段物理回收、组预取和 PostgreSQL 集成属于各自的实验维度。源码参考见 [Calico 论文 §4](https://arxiv.org/html/2604.00423v1#S4) 和 [Caliby 数组实现](https://github.com/zxjcarrot/caliby/blob/4f22ada03f6d4029be1241aadd7a8dc4b96456f4/include/caliby/calico.hpp#L318)。

## 构建两个可对照的二进制组

```bash
for impl in hash array; do
  case "$impl" in
    hash) feature=bp_clock ;;
    array) feature=bp_array ;;
  esac
  CARGO_TARGET_DIR="target/$impl" cargo +nightly-2026-06-02 build --locked --release \
    --features "$feature,no_bp_hint,no_tree_hint,8k_page" \
    --bin ycsb --bin tpcc_db_gen --bin tpcc_external --bin bp_translation_bench || break
done
```

这组对照关闭两种提示，树遍历会经过常规 PID 翻译。如果要测提示打开时的收益，给两组同时启用提示。`8k_page` 与 Zero 的页大小一致，两边也可以用相同的其他页大小来独立比较哈希和数组。日志会打印当前翻译实现。正式吞吐计时用上述 Release 构建，分析物理读写量时可给两组同时加 `stat`。

哈希对照也应从本补丁构建。两组共用改过的缺页处理，驻留命中直接获取页框，缺页才触发空闲页框检查。两组也都在释放页框锁存后把索引归还空闲队列。跨版本比较时请记录这些改动。

哈希对照也应从本补丁构建。两组共用改过的缺页处理，驻留命中直接获取页框，缺页才触发空闲页框检查。两组也都在释放页框锁存后把索引归还空闲队列。跨版本比较时请记录这些改动。

## YCSB-C

```bash
for impl in hash array; do
  env -u LIPAH_BACKEND LIPAH_YCSB_BUFFER_MIB=8 \
    "target/$impl/release/ycsb" -w C -n 30000 -t 2 -d 1 -D 10 \
    > "ycsb-$impl.log" 2>&1 || break
done
```

两组使用相同的 YCSB 源码、规模、并发、缓冲池容量和生成分布。需要逐条重放相同请求时，可额外固定各 worker 的逻辑输入。`LIPAH_YCSB_BUFFER_MIB` 是原生 LIPAH 的容量参数，Zero 继续使用 `ZERO_BUFFER_MIB`。

## TPC-C

```bash
bin_root="$(realpath target)"
run_dir=$(mktemp -d /tmp/lipah-array-tpcc.XXXXXX)
warehouses=1
buffer_gib=1
seconds=10
mkdir "$run_dir/base" "$run_dir/hash" "$run_dir/array"
(
  set -e
  unset LIPAH_BACKEND
  cd "$run_dir/base"
  "$bin_root/hash/release/tpcc_db_gen" -w "$warehouses" -b "$buffer_gib" \
    > "$run_dir/load.log" 2>&1
  for impl in hash array; do
    cp -a --reflink=auto "tpcc_db_w$warehouses" "$run_dir/$impl/"
    (
      cd "$run_dir/$impl"
      "$bin_root/$impl/release/tpcc_external" -w "$warehouses" -b "$buffer_gib" \
        -t 2 -d 0 -D "$seconds" > "$run_dir/tpcc-$impl.log" 2>&1
    )
  done
)
printf 'TPC-C results %s\n' "$run_dir"
```

先用 `warehouses=1` 验证。在有足够磁盘和内存时，可换成 `warehouses=100`、`buffer_gib=8` 和 `seconds=30`。每组从同一初始文件快照运行，分别记录启动阶段和预热稳态。Zero 开关对照仍按 [Zero 说明](../zero_bridge/README.md) 构建和运行，可将 `zero_backend` 与一种原生缓冲池特性同时编译。
