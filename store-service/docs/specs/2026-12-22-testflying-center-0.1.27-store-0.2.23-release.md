# Testflying 中心 0.1.27 与商店节点 0.2.23 发布

只提交商店节点白包、iOS/Android 分栏设置、商店密钥在线下发、组件版本和相应文档与测试。保留工作区其他改动。推送 main 后等待同一提交的 Store CI，手动派发中心和商店节点正式 Release。部署已验证的中心程序，并在中心准备三个平台的商店节点下载包。中心和节点安装包生成逻辑需要一起部署，使用现有组合归档上限。商店节点升级由管理员本人在后台点击。生产数据库原位保留。验收不读取线上评论或调用回复接口。

## 产物清单

| Owner | Kind | Exact path/root | Expected bytes | Success cleanup | Failure/full retention |
|---|---|---|---:|---|---|
| Local host run ID | Verification logs and Release download | `ARTIFACT_RUN_ROOT/logs` and `ARTIFACT_RUN_ROOT/tmp/store-center-v0.1.27`、`ARTIFACT_RUN_ROOT/tmp/store-connector-v0.2.23` | 268435456 | Host removes both owned paths and run root | Compact logs and receipts at most seven days |
| GitHub-hosted job | CI compilation and formal release | GitHub Actions per-job RUNNER_TEMP/testflying-release and GitHub Releases store-center-v0.1.27 and store-connector-v0.2.23 | 4294967296 | Hosted jobs dispose runner and managed intermediate artifacts expire after seven days | GitHub Release program, SHA manifest and attestation retained |
| Production deployment | SSH staging | `/opt/testflying-store-api/versions/` direct child with Git commit, release digest and host run ID assigned by deploy_setup.py | 67108864 | Existing deployment script atomically moves to the versioned release directory | Preserve publication for rollback; identity-bound staging investigation if interrupted |

## 进程生命周期

- Process owner: local host run ID, GitHub workflow run ID, existing systemd service for the published API.
- Process group: foreground cargo fmt check, gh status or release download, Python publisher, SSH and remote foreground verification. GitHub owns CI jobs. Systemd supervises the durable API.
- External resources: GitHub Actions and Release; pinned Testflying SSH host; existing systemd, proxy and data directory. No simulator or browser. No test actions that create accounts, app bindings, upgrade batches or tasks.
- Shutdown: TERM verified managed group, bounded wait, KILL verified survivors; automation does not stop the running service except through systemd restart in the switch or rollback.
- Crash recovery: host verifies identity before cleanup. Production publication uses existing symlink rollback on failed checks; examine actual pointer and unit if interrupted. Preserve ambiguous staging/publication.
- Concurrency/lease: host per-run and evidence locks; CI release workflow component concurrency; production deployment checks expected pointer under existing publication lock.

## 容量预算

- Expected bytes: 256 MiB local downloads/logs; GitHub temporary job artifacts 4 GiB; production staging limited to 64 MiB upload plus verified existing connector package copies.
- Run hard limit: trusted 10 GiB or lower local cap; production publisher 64 MiB archive cap.
- Warning threshold: local 70 percent.
- Stop threshold: local 100 percent and production upload cap.
- Free-space reserve: independent 20 GiB locally and validated by production publisher.
- Evidence limits: 20 GiB per project and 50 GiB globally or lower trusted settings.
- Larger-budget request: none.
- Allocated accounting: st_blocks times 512 including directories, deduplicate hard links and conservative COW accounting.
- Logical reservation: reserve logical bytes before copying evidence, including sparse-file expansion.
- Sampling safety: reject unclear symlinks, mounts and block data, respect independent reserve.
- Budget evidence: bounded secret-free host logs/budget-report.json before continuing or stopping.

## 保留策略

- Success: delete owned local temporary artifacts immediately. Keep GitHub Release and versioned deployment for rollback.
- Failure: sanitized bounded compact diagnostics at most seven days. No production account or authentication values in logs.
- Full failure context: only KEEP_TEST_ARTIFACTS=1 and at most 24 hours with caps; not requested here.
- Expiration: use locked artifact-clean and artifact-audit for host evidence with receipts. GitHub intermediate artifacts expire as configured by workflow.
- Secret redaction: tokens, cookies, Authorization and signed URLs stay out of logs and reporting; only publication IDs, hashes, counts, statuses and masked facts are retained.

## 正式交付物

| Owner | Exact final path | Declaration field | Production step | Retention reason | Validation |
|---|---|---|---|---|---|
| Testflying | `docs/setup-deployment-verification.json` under store-service | Existing protected_deliverables | Existing deploy_setup.py writes receipt after success | Preserve provenance and continuity for following deployments | Review receipt and check production program SHA |
| Testflying | GitHub Releases `store-center-v0.1.27` and `store-connector-v0.2.23`, signed manifests, center Linux binary and Store Linux/Windows/Apple Silicon binaries | External release-only delivery, outside local cleanup | Existing workflow using exact CI-passed main commit | Recoverable formal release | Signed GitHub attestation, source and SHA checks |
| Testflying | `/opt/testflying-store-api/versions/` direct child with committed source and release digest | Existing external release-only program path | Existing publisher switches current symlink and systemd | Formal deployment and rollback path | Existing deployment health checks and binary digest |

## 安全边界

- Protected data: Git sources, prior local work, existing production database and its sidecars, service/proxy configuration, logs, account and application rows, integrations, release receipts and credentials.
- Formal-path overlap: host checks cleanup roots disjoint in both directions from source and protected delivery destinations; fail closed on drift.
- Owned roots: host-allocated ARTIFACT_RUN_ROOT and exact ARTIFACT_RUN_OWNERSHIP_MARKER. Production staging built by current deployment script using verified commit and managed run ID.
- Identity: verify manifest, path, process group and pinned SSH host. Verify GitHub provenance and live program SHA before declaring success.
- Untrusted input: project declares outputs only, no cleanup roots, trust overrides, budget changes or lifecycle exceptions.
- Fail closed: abort on unexpected SSH pin, release identity, live artifact mismatches or storage budget; retain ambiguity for audit.
- Managed project script: trusted environment replaces inherited ARTIFACT_RUN_ROOT and ARTIFACT_RUN_OWNERSHIP_MARKER; deploy_setup.py checks project identity, canonical external directory and no-follow read-only ownership marker before creating outputs. GitHub owns isolated runner artifacts outside local cleanup.

## 生命周期验证

- Validation commands: `'/Users/admin/Library/Application Support/CodexArtifactLifecycle/bin/artifact-run' --adapter generic --project '/Users/admin/ai_project/apps/testflying/store-service' -- cargo fmt --all -- --check`; exact main CI and two GitHub formal releases via the existing Store Release workflow (GitHub-hosted Rust Linux, Windows and Apple Silicon; no signing services or Apple account); `'/Users/admin/Library/Application Support/CodexArtifactLifecycle/bin/artifact-run' --adapter generic --project '/Users/admin/ai_project/apps/testflying/store-service' -- /opt/homebrew/bin/python3.13 -B scripts/deploy_setup.py --github-release store-center-v0.1.27 --github-release store-connector-v0.2.23`. The standard deploy script authenticates the asset before SSH and validates production data continuity. If needed, perform a bounded managed read-only SSH check with SQLite mode=ro and query_only for database device/inode, aggregate counts, version and batch IDs before/after.
- Success assertion: exact release commit, attestation, binary SHA, HTTPS/HTTP and data continuity verified. No new node upgrade request and no live review mutation. Host cleanup confirms no owned processes or temporary paths outside the running deployed service.
- Failure assertion: contained rollback or no mutation, bounded sanitized evidence, receipt and expiry.
- Crash assertion: recover by manifest and pinned production status if interrupted. No deliberate production crash injection.
- Budget assertion: current host enforcement, independent free-space checks and upload cap.
- Cleanup evidence: report run IDs, outcomes, bytes released when reported, retained evidence and expiry, processes/external resources and quarantine/audit status.

## 发布和部署结果

源码提交为 `135a51ed18a6ad050709c53b9bb5e6bb33046c1b`。[Store CI](https://github.com/baoluchuling/testflying/actions/runs/51018519083) 首次因 GitHub 托管 Apple Silicon runner 容量不足取消该项，重跑该项后整轮通过。[中心发布](https://github.com/baoluchuling/testflying/actions/runs/51023398914) 和 [商店节点发布](https://github.com/baoluchuling/testflying/actions/runs/51023411579) 均归档了来源证明与程序。商店节点的正式包覆盖 Linux x64、Windows x64 和 macOS Apple Silicon。

SSH 切换后的 189 项生产验收通过。HTTP、HTTPS 和已连接节点均恢复。生产注册表文件身份相同，部署前后均为 14 个节点、14 个账号、25 条应用目录记录、1 个接入配置和 7 个升级批次。批次 ID 与类型摘要一致，验收发起的升级请求数为 0。清理重试依据现有保留规则处理了 9 个旧安装包文件。 [部署回执](../setup-deployment-verification.json)

| 受管运行 | 结果 | 清理 | 失败证据到期（UTC） |
|---|---|---|---|
| `68c879c8cf91431ea7065796628557b3` | 正式发布工作流已派发 | 已删除运行目录 | 无 |
| `b7839259e97543e9aee950ede11f689a` | 中心单独预检发现安装包生成逻辑要求组合发布，未进入 SSH 切换 | 已删除运行目录 | 2026-12-29 09:39:29 |
| `eb7a22162ec94e98849925fe48c1c099` | 只读快照预检失败，未进入 SSH 切换 | 已删除运行目录 | 2026-12-29 09:43:14 |
| `7ca83fe94ad04f538a6c8491fa10e592` | 定位到生产 Python 3.6 不支持 subprocess 的 text 参数，改为显式解码后重试 | 已删除运行目录 | 2026-12-29 09:43:51 |
| `779d43ed5ed148e2ad82dc6ef8dc6876` | 组合发布成功，来源证明、生产程序摘要、HTTP/HTTPS 和数据连续性通过 | 已删除运行目录 | 无 |
| `97f90013c0b54bd7b10b7e6c68ae7608` | 旧安装包保留规则重试成功 | 已删除运行目录 | 无 |

失败证据由宿主管理在 `~/Library/Caches/CodexArtifactLifecycle/evidence/store-service-a59b33aca240/<run-id>/`。运行器未计量实际释放字节。上表各运行的清理回执均为已删除，无剩余托管资源或隔离记录。正式 GitHub Release、生产程序和回退记录按发布策略保留。
