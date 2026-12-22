# 评审整改记录（2026-12-22）

- 输入：`dev-docs/review/REVIEW_REPORT.md`、`FACTS.md`、`findings.json`。
- 计划：4 份独立方案由 oracle 独立评分（A 88 / B 84 / C 86 / D 90），采用方案 D。
- 已实施范围（P0 阻断项 + 部分 P1/P2）：
  - C-1/C-2/I-7：引擎逐键失败分类（ok/not_found/corrupt/transient/cancelled/local/config），Python 不再调用 mark_absent；只有 404 NoSuchKey 与完整 200 内容校验失败上报；4xx/5xx/超时/截断计入熔断不上报；kvcat report 改为有界队列 + 后台 HEAD/GET 复核后墓碑；配置拒绝 https。
  - C-4/EF-7/C-7/C-9 部分/SE-4：GC 物理字节口径、扣除 pending tomb 字节、单轮一次候选排序批量墓碑、实时 due 删除；DeleteObjects 用 quick-xml 解析 Deleted/Error，只 purge 确认删除或 NoSuchKey；reconcile 不收编 Tomb、仅 404 判无效、后台启动；parse_object_key 短 hash 不 panic。
  - C-3/C-15/C-16/C-13：kvcat 持久化 epoch（_epoch.json，bump 先落盘、启动启动前读取、GET /v1/epoch）；fenced 实例启动先取 epoch 才 ready；仅 drain/fence 后采纳新 epoch；切换重置 Presence/frontier/report；PUT 固定作业起始 ns，跨 ns 丢弃 publish；ns_id 排除 none_hash_fp；首次 none_hash 后重新注册。
  - SE-1：kvcat 默认 127.0.0.1，data/admin token 文件与常量时间比较，engine catalog_token_file 发送 Bearer；模板/IAM/测试配置同步。
  - C-5/ST-2：report/heartbeat 不再嵌套 namespaces/instances 双锁；ensure_ns 读快路径；claims publish/过期清理与 release API；child_count 归零清理；过期 instances 清理；frontier reqs 限 2；delta 日志 8000。
  - C-6/EF-10：熔断探针改为 ListObjectsV2 桶可达性探测，截止期/取消不计错误，PUT 成功/失败按单次尝试采样，p99 需 100 样本，读写熔断分离。
  - SA-1/SA-2/SA-3/C-12/C-10：drain 等 active_jobs==0；close 等 active 后清槽位并 shutdown_timeout；SlotRegion Arc + start 区域长度校验；Python 持有 memoryview 导出且 shutdown 先 drain；catch_unwind 兜底 completion；inflight_write_bytes RAII 与 max_pending 检查；PUT 总 deadline/put_sem 超时/503 退避/claim 语义修正/release；活跃读写上限与读优先。
  - 其他：EF-1 absent 查询读锁化与定时清理、Q_max 下限/唤醒、EF-6 L5 不永久闭锁、I-9 catalog_meta_bucket、I-7/I-10 模板与构建卫生（移除跟踪的 .so、release opt-level=3、bucket-init/rustfs.service/IAM 修正）。
- 明确延后：GET 直写槽位与流式 xxh3（ZC-1/3/4）、二进制快照（ZC-6）、FFI 批量零拷贝（ZC-7）、EF-2/3/5 的完整调度/份额改造、C-11/C-14 完整版、SE-2/3 完整版、I-1/I-2 main 兼容、I-4/I-5/I-6/I-11、C-8/EF-8/EF-9 完整改造、RDMA。
- 本地门禁：cargo fmt --check、clippy -D warnings、cargo test --workspace（common 48+1、engine 28、kvcat 35、mocks3 19）；pytest unit 100% 行+分支覆盖（76 passed）；contract/engine/e2e 26 passed。
- 真机验证（A/B GPU VM + vLLM 0.35.0 + 真实 RustFS 1.0.7）：新版本部署后 A/B 冷读输出逐 token 一致，B 4/4 chunk hits、read_bytes=89,128,960、verify_fail=0、tombstones=0；鉴权矩阵 401/200 符合；断开 B 侧中继导致 promotion 失败 1 次、read_bytes 不增且 kvcat tombstones/delete=0、输出仍正确；恢复中继后新前缀冷读成功（chunk_hits 增加、read_bytes 增加）；直接向 kvcat 报告存在对象的假 absent 被 HEAD 复核拒绝（verify_rejected=1、tombstones=0）。
