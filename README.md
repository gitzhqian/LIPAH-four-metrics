# LIPAH 统一版四项插桩

适用于统一包 LIPAH 1940b05、Zero 2cf0c0e，目标平台 Linux x86-64，4 KiB 页。安装脚本根据文件哈希识别 eager 或 lazy vmcache，保留原实现。changes 放置实际修改后的源码，vm-eager.rs 和 vm-lazy.rs 二选一，patch 供审阅。不要在现有版本上先打补丁再安装。

## 安装和验证

在解压后的 LIPAH-four 目录执行。使用原统一版的 Rust nightly、CMake、Boost 和编译环境。原有二进制不能混用。安装不写原仓库，不复制旧实验、构建产物或旧入口。

```bash
bash install.sh "$HOME/LIPAH-tpcc-unified-1940b05" "$HOME/LIPAH-four-1940b05"
cd "$HOME/LIPAH-four-1940b05"
bash build-four.sh
export SSD="$HOME/lipah-ssd-scratch"
mountpoint -q "/media/$USER/My Passport" || { echo "请先挂载移动盘"; exit 1; }
export RESULTS="/media/$USER/My Passport/24ubuntu/lipah-four"
bash run-four.sh smoke hash
bash run-four.sh smoke
```

build-four 编译 Zero 和六种机制的两个 release 入口，运行计数单测和统一事务自测。smoke 用单线程每组 2 秒，间隔 1 秒，运行 YCSB-C 3000 条 Uniform 和 TPC-C W1，运行缓冲池 96 MiB。不会自动启动正式实验。eager vmcache 即使缩小缓冲池也会预分配大量槽元数据，请沿用之前验证过的内存环境。不能在对比中只给部分轮次切换元数据版本。

## 正式实验

每条命令独立运行。第二参数省略时运行全部六种机制，也可以写 hash、calico、lipah、predicache、vmcache 或 zero-on。沿用统一事务入口、No-Wait 2PL、延迟写回、事务选择、随机选仓、线程亲和性和冷启动。YCSB 沿用自己的只读入口。下列是之前采用的规模，可用环境变量指定 YCSB 规模和模式。

```bash
# W40 / 2 GiB / 3 workers / 90 秒，每 10 秒一窗，默认一轮
bash run-four.sh w40
# W3、W40、W100 / 6 GiB / 3 workers / 60 秒，默认三轮
bash run-four.sh scale
# YCSB-C 四规模和五种访问模式，默认每组一次
YCSB_SIZE=all YCSB_KEY_PATTERN=all YCSB_BUFFER_MIB=1024 YCSB_THREADS=3 YCSB_DURATION_S=60 bash run-four.sh ycsb
# 只测试某个配置
YCSB_SIZE=extra-large YCSB_EXTRA_LARGE_KEYS=36000000 YCSB_MONITOR_INTERVAL_S=10 bash run-four.sh ycsb predicache
```

YCSB 默认 320000、1310720、4194304 和 36000000 条记录。YCSB_MONITOR_INTERVAL_S 必须整除时长。沿用原有共享快照选项时应核对数据集参数。不要使用旧版 round-profile.py、run-unified.sh 或 summarize-page-access.py 解析新结果，它们依赖已经去掉的旧表。每批新建目录，可用 python3 collect-four.py "本次结果目录" 重新合并已生成的表。合并不代表计划批次齐全，TPC-C 另查 coverage.csv。

## 输出与统计对象

每个场景的 profile/summary（YCSB 为 *-page-access/summary）以及每批 four-tables 下提供同名 CSV。合并表用 case 保留规模、访问模式或重复编号。性能仍可从各套件 summary.csv 和 run.log 读取。continuous 旧目录、逐页轨迹、时间分解、事务关联、距离、位置变化、资源和 I/O 序列不再生成。audit.csv 和连续 TPC-C 的 transactions.csv 用于核对，无额外的管理开销类别。

* frame_use.csv 统计全部页框的占用事件。初始已占用计一次，新建、换入和迁入目标框各计一次。逐出后同页回原框也算再次占用。Zero 编号 0 保留。vmcache 使用虚拟槽号，不能解释为物理页框数。独立的原生 FrameUseTracker 与 Zero 框计数保留用于交叉核验。
* page_residency.csv 以完整可达目录和同一容器中新建的页为总体，含主、次索引叶页和内部页。原生键为 (db_id, container_id, pid)，Zero 单卷按全局 PID。起始驻留视为一次逻辑换入，Create 计首次驻留，Remove 计终止驻留。迁移和交换不切断驻留期。以从未驻留、连续驻留、单次换出、多次驻留四态和当前在位位标记累计，非法重复换入和空页换出均报错。PID 复用沿用原口径，不另分代。
* access_method.csv 以目录内成功的逻辑 Fix 为分母，重试合并，失败和新分配不计。Hash、Calico、LIPAH 包括 Hint 命中均为 chasing。vmcache 直达。PrediCache 仍执行辅助表查询，确认预测位置为 direct，回退为 chasing。Zero 的 swizzled、cached_root 和 refix 未查表时为 direct，经过目录查询为 chasing。等待在同一个 Fix 内累积，含可观察的页闩冲突、读盘、在途读、空闲帧等待、实际版本争用等待、写回阻塞和重试退避。无等待的事务锁拒绝计系统中止，不追溯归给某页。未分类路径使校验失败。独立的内核缺页和库内部未暴露的锁等待不能由这些钩子逐项识别。
* manage_overhead.csv 记录实测的 12 个互斥区间汇总。覆盖运行期缓冲管理操作，包括最终放弃的尝试、分配和驱逐工作，分母不同于成功 Fix。建议报告每类原始值、占 12 项总和的比例和按完成工作量归一化的成本。不要将各项之和当作事务总耗时。

scope=total 为线程全部退出后的整轮值。连续模式中，frame_use 和 page_residency 的 snapshot 是从开始累计到窗末的状态，严禁跨窗求和。access_method、manage_overhead 的 interval 是本窗增量，drain 单列到期后的收尾。区间按完成点入窗，跨窗片段不按比例拆分，TSC 子段分别入账。90 秒曲线取 9 个常规窗口，不把 drain 作为第十窗。未启用连续模式时只输出 total。

## 周期测量边界

使用 LFENCE / RDTSC / LFENCE 读取同一机器的 TSC 参考时钟。计数是真实参考 tick，不能解释为 PMU 的未停机核心周期。每线程独立计数，子阶段暂停父阶段，返回时恢复，显式 I/O、退避和已识别的等待段不计入管理周期。只有缓冲管理作用域内的剩余片段进入 other_cycles。上下文切换、隐式内核操作、时钟读取和 Zero 跨语言回调仍可影响数值。不要使用插桩版作无监测性能排名。

| 字段 | 主测点 |
|---|---|
| alloc_init_cycles | 选取空闲框、新建页、初始化控制块和元数据 |
| mapping_insert_cycles | 领取加载权、发布映射、数组更新、vmcache 驻留登记、Zero 目录插入 |
| reference_init_cycles | Hint 编码、Zero 初次 swizzle 和根指针建立 |
| load_move_cycles | 换入阶段额外迁移。当前六种路径没有独立搬迁，字段为 0，普通读盘不算迁移 |
| translation_cycles | 目录和数组定位、虚拟槽计算、预测、辅助表查询与定位验证 |
| reference_validate_cycles | Hint 有效性、swizzled 指针及根引用检查 |
| reference_update_cycles | Hint 修复和父引用更正，含修复尝试 |
| page_move_cycles | PrediCache 驻留页复制、交换和随之发生的映射更新 |
| mapping_remove_cycles | 撤销映射和 vmcache MADV_DONTNEED 调用 |
| reference_remove_cycles | 主动 unswizzle |
| reclaim_cycles | 释放控制块、重置元数据和归还页框 |
| other_cycles | 已包围的管理操作中尚未细分的部分 |

vmcache 的内核页表建立、分配和释放可能合并在首次触页、读入或 madvise 内，用户态无法将其准确拆开。程序启动预分配和装载阶段不计入测量。表中的 0 仅说明对应测点没有记录到事件，不能证明硬件或内核没有成本。保留的 Zero worker_time ABI 只传递管理阶段边界，不再计算 Worker 时间分解。

## 实测范围和已知问题

* 本次在容器内以 nightly-2026-06-02、Rust dev、Zero CMake 4 KiB、临时内存文件系统进行正确性测试。六种机制的 TPC-C 与 YCSB 入口编译成功，关闭 pt_page_access 的 bp_clock 库也执行了 cargo check。三个单元测试覆盖同 PID 不同容器、原框重复占用、迁移不切断驻留、四类路径和嵌套计时。安装脚本已针对 eager 和 lazy 的源码检查。vmcache 运行验证使用 lazy 版本，未用 eager 做大内存测试。
* verification/smoke 保存一次完整通过的 12 组短测。verification/pressure 保存另外六组 YCSB 两线程、12000 条、4 MiB 运行池、96 MiB 加载池、2 秒 Uniform 的压力检查。六种机制都出现多次驻留，出现驱逐和回收开销。压力检查是开发阶段的验证数据，后续进一步缩小了 Hint 的统计范围。LIPAH 二级索引 Hint 的最终补充测点另做单独复测。不要将这些数据作为论文性能结果。
* TPC-C 的 TPCCOutput::merge 之前以可能未对齐的指针读取 u64，在调试构建触发 panic。现在使用 read_unaligned 读取同一字节序列。没有更改五类业务事务、统一锁管理器、重试策略或索引查找决策。
* 一次 TPC-C Calico 短测曾触发原有 foster_btree_page.rs 的 lower_bound_slot_id 范围断言。完整复跑通过，不能据此认定该问题已经消失。本包未修改索引算法或放宽断言。重现时请保留 run.log、加载快照和回溯，该批无效，建议单独排查范围扫描跨叶及 foster child 的边界。release 模式不会执行 debug_assert，不能用其替代正确性验证。
* 未在用户的 SSD 上执行正式规模、90 秒持续监测、长时间内存或监测开销对照实验。执行后重点核对四类路径、窗口加收尾与整轮守恒、页框独立计数和吞吐影响。
