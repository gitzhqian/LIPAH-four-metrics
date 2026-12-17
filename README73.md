# Cost73
安装到独立目录。python3 LIPAH-cost73.zip 默认从 ~/LIPAH-cost72 复制到 ~/LIPAH-cost73。源码及改动脚本位于包内 files/。
执行 bash run-w40-cost73.sh [运行秒数 [采样秒数]]。默认值分别为 90 和 10。W40、2 GiB、3 worker、4 KiB、六种机制各一次。结果路径可用 COST73_RESULTS 设置。
主表 totals.csv 使用所有正式窗口的六项总 TSC ticks 除以相同窗口的四类成功 Fix 数。costs.csv 保留各窗口及含收尾的原始总计。收尾不计入主表。后台工作和失败尝试的计时可进入摊销分子。主表 TPS 来自现有事务运行器的提交吞吐量。
管理计时只输出六列。未纳入的旧 Other 区间用暂停处理。vmcache 的驱逐批次归类为迁移，嵌套的回收相关锁存与物理回收归类为空间分配与回收，显式读写盘调用暂停计时。触页探针包含地址转换与缓存、内存访问延迟。
