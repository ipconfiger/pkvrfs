#!/usr/bin/env python3
"""Generate SUMMARY.json, FACTS.md, REVIEW_REPORT.md and README.md."""
from __future__ import annotations

import json
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def load(path: Path):
    return json.loads(path.read_text(encoding="utf-8"))


def main() -> int:
    raw = load(ROOT / "raw" / "all_findings.json")
    stage1 = load(ROOT / "dedupe" / "stage1_claims.json")
    claims = load(ROOT / "dedupe" / "claims_deduped.json")
    verdicts = load(ROOT / "fact_audit" / "verdicts.json")
    global_merge = load(ROOT / "dedupe" / "global_merge.json")

    claim_by_id = {c["id"]: c for c in claims}
    verdict_counts = Counter(v["verdict"] for v in verdicts.values())
    sev_after = Counter(v["severity_assessment"] for v in verdicts.values())
    sev_orig = Counter(c["severity"] for c in claims)
    raw_by_reviewer = Counter(x["id"].split("-")[0] for x in raw)
    merged_groups = len(global_merge["duplicate_groups"])
    merged_extra = sum(len(g["duplicate_ids"]) for g in global_merge["duplicate_groups"])

    summary = {
        "head": "c207e92",
        "review_date": "2026-12-30",
        "raw_reviewers": 20,
        "raw_findings": len(raw),
        "raw_findings_by_reviewer": dict(sorted(raw_by_reviewer.items())),
        "stage1_claims": len(stage1),
        "deduped_claims": len(claims),
        "cross_batch_duplicate_groups": merged_groups,
        "cross_batch_duplicates_folded": merged_extra,
        "verdicts": len(verdicts),
        "verdict_counts": dict(verdict_counts),
        "severity_original": dict(sev_orig),
        "severity_after_audit": dict(sev_after),
        "high_after_audit_ids": [cid for cid, v in verdicts.items() if v["severity_assessment"] == "high"],
        "partial_ids": [cid for cid, v in verdicts.items() if v["verdict"] == "PARTIAL"],
        "rejected_ids": [cid for cid, v in verdicts.items() if v["verdict"] == "REJECTED"],
    }
    (ROOT / "SUMMARY.json").write_text(json.dumps(summary, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")

    # FACTS.md
    facts = []
    facts.append("# 对抗性事实审核明细（FACTS）\n")
    facts.append("- 审核对象：`/home/alex/Projects/KVS3`，HEAD `c207e92`，日期 2026-12-30。\n")
    facts.append(f"- 输入：20 份独立 review 报告，{len(raw)} 条原始 finding；一阶段归并 {len(stage1)} 条；全局去重后 {len(claims)} 条 claims。\n")
    facts.append("- 方法：18 个独立 @oracle 批次并行逐条尝试反驳（每批 15 条；个别 provider stream 错误拆成 5 条/1 条批次重试）；审核者独立阅读当前 HEAD 源码/测试，不信任原报告行号。只读静态审查 + 少量定向命令，未运行全量测试，未修改仓库。\n")
    facts.append("\n## 总览\n\n| 状态 | 数量 |\n|---|---:|\n")
    for k in ("CONFIRMED", "PARTIAL", "REJECTED"):
        facts.append(f"| {k} | {verdict_counts.get(k, 0)} |\n")
    facts.append(f"\n- 原始严重度：{dict(sev_orig)}\n- 审核后严重度：{dict(sev_after)}\n")
    facts.append(f"- 跨批归并：{merged_groups} 组，折叠 {merged_extra} 条重复 claim；最终 {len(claims)} 条根因级 claims。\n")
    facts.append("- 原始报告和中间归并文件保留在 `raw/`、`dedupe/`；本文件是逐条判定与证据记录。\n\n")
    facts.append("## 逐条判定\n\n")
    for c in claims:
        cid = c["id"]
        v = verdicts[cid]
        facts.append(f"### {cid} [{v['verdict']}] [{v['severity_assessment']}] {c['title']}\n")
        facts.append(f"- **原始/归并来源**：claims {', '.join(c['source_claim_ids'])}；raw findings {', '.join(c['source_findings'])}\n")
        facts.append(f"- **原始 claim**：{c['claim']}\n")
        facts.append(f"- **审核事实**：{v['fact_check']}\n")
        if v["verdict"] != "CONFIRMED" or v.get("corrected_claim"):
            facts.append(f"- **更正/准确表述**：{v['corrected_claim']}\n")
        facts.append(f"- **核实证据**：{v['evidence']}\n")
        facts.append(f"- **审核备注**：{v['notes']}\n")
        facts.append(f"- **影响**：{c['impact']}\n")
        facts.append(f"- **建议修复**：{c['recommended_fix']}\n")
        facts.append(f"- **初检方式**：{c['verification']}\n")
        if len(c["source_claim_ids"]) > 1:
            facts.append(f"- **归并原因**：{c['merge_reason']}\n")
        facts.append("\n")
    (ROOT / "FACTS.md").write_text("".join(facts), encoding="utf-8")

    # REVIEW_REPORT.md
    r = []
    r.append("# KVS3 R5 当前实现代码评审报告（20 个独立子代理 + 对抗性事实审核）\n\n")
    r.append("- 评审对象：`/home/alex/Projects/KVS3`，HEAD `c207e92`（main，2026-12-30）；工作区干净。\n")
    r.append("- 报告日期：2026-12-30。\n")
    r.append("- 评审流程：20 个独立只读 reviewer 子代理并行 review（覆盖引擎读写/生命周期、common/S3/RDMA、kvcat 状态/持久化/API/舰队、Python tier/配置/gateway/工具、部署/IAM/CI/fuzz、mocks/bench/loadgen、测试/claims 与跨层架构 20 个视角）→ 分领域根因级归并 → 跨批全局归并 → 独立 @oracle 对抗性事实审核（尝试反驳每条 claim）→ 本报告落档。\n")
    r.append("- 归档说明：20 份原始报告完整保存在 [raw/](raw/)；中间合并、全局映射在 [dedupe/](dedupe/)；逐条事实审核在 [FACTS.md](FACTS.md) 与 [fact_audit/](fact_audit/)；本报告只做归档，不改实现代码。\n")
    r.append("- 方法局限：review 与事实审核以只读静态检查为主，审核者只做了少量定向 grep/命令，没有重跑完整测试/压测/真机；所有行号基于 HEAD `c207e92`；本次未修复任何条目。联机/外部证据缺口已在条目中单独标注，不能把本报告当作修复完成的证明。\n\n")
    r.append("## 0. 结论摘要\n\n")
    r.append("### 0.1 数量与审核结果\n\n")
    r.append("| 项目 | 数量 |\n|---|---:|\n")
    r.append(f"| 独立 reviewer 子代理 | 20 |\n| 原始 finding | {len(raw)} |\n| 一阶段归并 claim | {len(stage1)} |\n| 跨批归并组 / 折叠条数 | {merged_groups} / {merged_extra} |\n| 全局去重后根因级 claim | {len(claims)} |\n")
    r.append(f"| CONFIRMED | {verdict_counts.get('CONFIRMED', 0)} |\n| PARTIAL | {verdict_counts.get('PARTIAL', 0)} |\n| REJECTED | {verdict_counts.get('REJECTED', 0)} |\n")
    r.append(f"| 审核后 high / medium / low / critical | {sev_after.get('high',0)} / {sev_after.get('medium',0)} / {sev_after.get('low',0)} / {sev_after.get('critical',0)} |\n\n")
    r.append(f"原始报告严重度为 critical {sev_orig.get('critical',0)} / high {sev_orig.get('high',0)} / medium {sev_orig.get('medium',0)} / low {sev_orig.get('low',0)}；@oracle 独立重估后下调了部分 critical/high，最终无 critical、high {sev_after.get('high',0)} 条。审核确认率 {verdict_counts.get('CONFIRMED',0)}/{len(claims)}，PARTIAL {verdict_counts.get('PARTIAL',0)} 条、REJECTED {verdict_counts.get('REJECTED',0)} 条（见 [FACTS.md](FACTS.md)）。\n\n")
    r.append("### 0.2 关键判断（经审核交叉确认）\n\n")
    r.append("1. **kvcat 是最高风险面，多个 P0/P1 路径会丢数据或把不可信状态当权威。** GC 物理删除绕过 `delete_checked` 的 audit/quarantine 保护（C081），删除计划对状态/代际不敏感，DELETE 期间 re-publish 会被物理删除（C082）；reconcile 仍会盲删 HEAD-404/非法元数据对象（C084）；takeover 在权威 reload 完成前就以 Active 接受写入（C132）。v2 持久化也尚未闭合：没有生产 v2 WAL/FENCE 写入（C099），空 shard 跳过会让 purge 对象重启复活（C096），recover 静默忽略缺失 shard（C102），MANIFEST CAS 冲突会丢弃待提交更新（C101），state_format/role/life/fence 守卫缺失（C108/C109/C267）。\n")
    r.append("2. **引擎读/写/生命周期存在确定的竞态、死锁与槽位安全问题。** v2 读执行器的端点集与 S3Store 认证探针/连接池清空脱节（C003），缺少首字节/header 看门狗导致黑洞端点不 eject（C004），rate meter 用行完成字节而不是接收字节（C005）；stale pooled connection 会在 RDMA native transfer 可能尚未结束时重发到同一槽位（C018）；segment 读在配置 `mac_key` 时对空 `row.mac` fail-open（C026）；默认 v1 submit 忽略 closed/draining/FAILED 导致 post-close 作业挂起（C042）；start/close 的生命周期锁跨 `allow_threads` 持有，可造成 GIL 死锁（C043）；取消/关闭会丢失在途 publish/release 批次（C047）。另外指标累计值每次 scrape 被再次当增量累加（C051），presence delta 批量应用可被并发 ns switch/snapshot 破坏（C054），EndpointSet 混用三套时钟导致 idle probe 判定恒零（C064）。\n")
    r.append("3. **Python tier/gateway/tools 有多处会直接影响线上或给出虚假健康结论。** 非 ASCII/孤立代理 `sig`/tenant 触发异常而不是拒绝 hint（C147）；默认 v1 tentative 在 HIT 后抑制等待、却允许 RETRY 后继续 HIT（C148）；`sync_chain`/`prefix_info` 缓存漏掉同长度 position 重写且 main 路径使用 `id(ctx)`（C150）；CS-05/DP-16 所需 FFI 缺失且 weights_version JSON 与 engine 原始文本读取不兼容（C050）；gateway 接受 captured signed hints 且空 API key 可绕过（C173/C174）；doctor 的 RealContext 多项输入永不填充、多个探针与真实协议不符（C188-C192）；容器 rootfs 与 package 的 serve/probe/drain/state 语义互不兼容（C198-C202/C205/C209）。\n")
    r.append("4. **部署、IAM、发布链路中有“默认即坏”的问题。** 实例 IAM 缺 `AbortMultipartUpload` 与 segment 权限（C027/C028）；`iam-init --rotate` 只建新账号不撤销旧账号（C213）；token/credential 文档要求 root:root 0600 但 kvcat 服务以 `kvs3-kvcat` 非 root 运行（C211），Docker 内容与 rootfs/stop 脚本也存在用户/状态路径不一致（C212）；release workflow 的 publish job 未 checkout 却调用仓库脚本（C222）、未安装 cosign（C223）、artifact zip 下载丢可执行位（C224）；`kvcat rebuild`/restore/rotate-token 是空实现或不可用（C264）。\n")
    r.append("5. **验证门禁与 handoff 存在明显 false-green / 过度声明。** 覆盖率 ratchet 未进 CI 且无报告时退出 0（C255）；EN-24 验收未达成（C256）；handoff 宣称的 `kvs3-sim`/EN-20/29/33 运行器不存在（C257）；chaos runner 从不评估 scenario checks（C258）；nightly RustFS/contract 未走 gate.py 统一 verdict 与 manifest（C227/C252）；若干测试用假对象/选项掩盖真实缺口（C183/C205/C245 等）。这些不是“已经验证通过”，而是需要补门禁或修正文档声明。\n")
    r.append("6. **并非全是坏消息：** 20 份报告也确认了既有工程基础（单测数量与 CI graph、s3/http1 流式校验与零拷贝设计、kvcat 状态/WAL/GC 分模块、Python tier 规划器与配置校验分层等）在多个场景工作；但上述经审核的缺陷说明“所有 P1–P3 已闭合且门禁全绿”的结论只能代表当前测试/静态门禁通过，不能代表这些生产路径已正确闭环。\n\n")
    r.append("### 0.3 建议修复顺序（基于审核后严重度）\n\n")
    r.append("**P0（默认启用、灰度或生产写入前必须关闭）**：kvcat 数据完整性/GC/reconcile/takeover（C081/C082/C084/C132；并联动 C096/C101/C102/C108/C109/C267）；引擎生命周期/竞态/槽位/读重试（C018/C026/C042/C043/C047/C001/C003/C004）；指标与日志正确性（C051/C054）；部署凭据与发布链路（C211/C212/C213/C222/C223/C224）。\n\n")
    r.append("**P1（生产化前）**：endpoint health/回路统一与时钟（C064/C133 等）、CS-05/FFI/weights_version（C050）、Python gateway/hints/tier 核心（C147/C148/C150/C173/C174）、kvcat 管理面/TLS/身份绑定（C118/C119/C120/C121/C124/C136/C139）、CI 验证真实化（C227/C252/C255-C260）。\n\n")
    r.append("**P2（质量/运维/性能）**：其余 medium/low 条目：性能与资源上限、文档/配置漂移、测试覆盖与工具一致性；逐条见 FACTS.md。\n\n")
    r.append("## 1. 审核后高严重度条目（44 条）\n\n")
    for cid in summary["high_after_audit_ids"]:
        c = claim_by_id[cid]
        v = verdicts[cid]
        r.append(f"### {cid} [{v['verdict']}] {c['title']}\n")
        r.append(f"- **审核事实**：{v['fact_check']}\n")
        r.append(f"- **核实证据**：{v['evidence']}\n")
        r.append(f"- **建议修复**：{c['recommended_fix']}\n")
        if v["verdict"] != "CONFIRMED":
            r.append(f"- **更正/准确表述**：{v['corrected_claim']}\n")
        r.append(f"- **来源**：raw {', '.join(c['source_findings'])} / claims {', '.join(c['source_claim_ids'])}\n\n")
    r.append("## 2. 全部条目索引\n\n")
    r.append("按最终根因级 claim ID 排序；`审核` 列为 oracle verdict，`严重度` 为审核后严重度。每条完整事实、证据、影响与修复见 [FACTS.md](FACTS.md) 与 [dedupe/claims_deduped.json](dedupe/claims_deduped.json)。\n\n")
    r.append("| ID | 审核 | 严重度 | 标题 |\n|---|---|---|---|\n")
    for c in claims:
        cid = c["id"]
        v = verdicts[cid]
        title = c["title"].replace("|", "\\|")
        r.append(f"| {cid} | {v['verdict']} | {v['severity_assessment']} | {title} |\n")
    r.append("\n## 3. PARTIAL / REJECTED 明细\n\n")
    r.append("### 3.1 PARTIAL\n\n| ID | 标题 | 审核修正摘要 |\n|---|---|---|\n")
    for cid in summary["partial_ids"]:
        c = claim_by_id[cid]
        v = verdicts[cid]
        fix = v["corrected_claim"].replace("\n", " ").replace("|", "\\|")
        title = c["title"].replace("|", "\\|")
        r.append(f"| {cid} | {title} | {fix[:600]} |\n")
    r.append("\n### 3.2 REJECTED\n\n")
    for cid in summary["rejected_ids"]:
        c = claim_by_id[cid]
        v = verdicts[cid]
        r.append(f"- **{cid} — {c['title']}**\n  - 审核事实：{v['fact_check']}\n  - 备注：{v['notes']}\n  - 原报告 claim：{c['claim']}\n\n")
    r.append("## 4. 归档索引与复现\n\n")
    r.append("- `raw/reviewer-01..20.{md,json}`：20 份独立 reviewer 原始报告，`raw/all_findings.json` 为 336 条原始 finding 汇总。\n")
    r.append("- `dedupe/merge-B*.json`：分领域一阶段归并；`dedupe/global_merge.json`：跨批重复组；`dedupe/stage1_claims.json`（321 条）与 `dedupe/claims_deduped.json`（270 条）。\n")
    r.append("- `fact_audit/batches/`：18 批（F02 因 provider stream 错误拆为 5 条/1 条重试）审核输入；`fact_audit/F*.json`：每批原始 verdict；`fact_audit/verdicts.json`：270 条统一 verdict。\n")
    r.append("- `support/build_report.py`：生成本报告/`FACTS.md`/`SUMMARY.json`；`support/verify_archive.py`：校验 20 reviewers → 336 raw findings → 321 stage1 → 270 deduped → 270 verdicts 的覆盖一致性；校验结果在 `support/audit_checks.json`。\n")
    r.append("- 复现命令（在仓库根）：`python3 dev-docs/review_r5/code-review-2026-12-30/support/verify_archive.py`（应 exit 0，`ok: true`）。本次归档生成时已执行；`audit_checks.json` 记录各计数与错误列表。\n")
    (ROOT / "REVIEW_REPORT.md").write_text("".join(r), encoding="utf-8")

    readme = """# KVS3 R5 code review archive (2026-12-30)

- Review target: `/home/alex/Projects/KVS3` HEAD `c207e92`.
- Process: 20 independent read-only reviewer subagents -> root-cause merge -> global dedupe -> independent adversarial @oracle fact audit -> archive.
- Key outputs:
  - [REVIEW_REPORT.md](REVIEW_REPORT.md) — merged review report and fix-order summary.
  - [FACTS.md](FACTS.md) — all 270 audited claims with per-claim CONFIRMED/PARTIAL/REJECTED verdict, corrected statement and evidence.
  - [SUMMARY.json](SUMMARY.json) — machine-readable counts and ID lists.
  - [raw/](raw/) — 20 original reviewer reports and `all_findings.json` (336 raw findings).
  - [dedupe/](dedupe/) — first-stage merges, global duplicate mapping, stage1/decoded claims.
  - [fact_audit/](fact_audit/) — oracle batches and verdict files; `verdicts.json` is the aggregated 270-claim result.
  - [support/verify_archive.py](support/verify_archive.py) — mechanical coverage/count verifier; result in `support/audit_checks.json`.

Run `python3 dev-docs/review_r5/code-review-2026-12-30/support/verify_archive.py` from the repository root to verify archive consistency. Do not treat this archive as proof of fixes: no implementation changes were made by this review.
"""
    (ROOT / "README.md").write_text(readme, encoding="utf-8")
    print(json.dumps(summary, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())