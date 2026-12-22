# 商店节点白包与凭据下发

安装包按系统复用程序，每个节点注入独立连接身份。上线后由后台分平台下发凭据，兼容现有节点本地配置。同账号轮换由节点验证候选后持久化并替换运行时网关，已经开始的请求持有原网关。管理员授权、节点身份和一次性挑战绑定到现有加密配置链路。中心保存节点配置状态，凭据保存在节点。本次使用隔离测试，不发布、不访问真实商店账号。

## 产物清单

| Owner | Kind | Exact path/root | Expected bytes | Success cleanup | Failure/full retention |
|---|---|---|---:|---|---|
| Managed run ID | Rust test compiler outputs and dependencies | ARTIFACT_RUN_ROOT/tmp/cargo-target and ARTIFACT_RUN_ROOT/tmp/cargo-home | 5368709120 | Host removes owned temporary files | Compact sanitized evidence seven days |
| Managed run ID | Test logs and fixtures | ARTIFACT_RUN_ROOT/logs and managed TMPDIR | 8388608 | Host removes owned temporary logs and fixtures | Compact sanitized evidence seven days |
| Managed run ID | jsdom test dependencies | ARTIFACT_RUN_ROOT/tmp/navigation and ARTIFACT_RUN_ROOT/tmp/npm-cache | 67108864 | Host removes npm cache and test dependencies | Compact sanitized evidence seven days |

## 进程生命周期

- Process owner: host-generated run ID.
- Process group: foreground Cargo, rustc, local fake APIs, npm client and Node test runner. No persistent daemon.
- External resources: public crates and npm registries and loopback connections only. No simulator, browser process, mount, production connection or persistent cache.
- Shutdown: verified process group TERM, bounded wait, verified KILL if necessary, then resource cleanup.
- Crash recovery: use trusted artifact-recover on the verified run manifest and quarantine any ambiguous ownership.
- Concurrency/lease: host per-run and shared evidence locks, fail closed if unavailable.

## 容量预算

- Expected bytes: 5 GiB Rust build and dependency outputs, 64 MiB navigation fixtures and 8 MiB diagnostics.
- Run hard limit: 10 GiB or the host's lower cap.
- Warning threshold: 70 percent.
- Stop threshold: 100 percent.
- Free-space reserve: 20 GiB.
- Evidence limits: 20 GiB per project and 50 GiB globally or lower trusted caps.
- Larger-budget request: none.
- Allocated accounting: st_blocks times 512, count directory blocks, deduplicate hard links, account conservatively for COW.
- Logical reservation: check prospective copy limits before materializing sparse data.
- Sampling safety: reject unknown block accounting, symlinks and mount changes.
- Budget evidence: host writes bounded, sanitized logs/budget-report.json before warning continuation or stop.

## 保留策略

- Success: immediately delete owned compiler artifacts, fixtures and temporary logs.
- Failure: compact sanitized evidence retained at most seven days.
- Full failure context: only explicit KEEP_TEST_ARTIFACTS=1, capped at 24 hours, unused here.
- Expiration: locked artifact-clean and artifact-audit checks with recorded receipts.
- Secret redaction: fixtures only, no real credentials, tokens, cookies, auth headers or signed URLs in logs.

## 正式交付物

| Owner | Exact final path | Declaration field | Production step | Retention reason | Validation |
|---|---|---|---|---|---|
| Testflying | Cargo.lock | Existing protected_deliverables | Component version maintenance | Dependency and component identity | Locked Cargo resolution |
| Testflying | docs/verification.json | Existing deliverables | Validation receipt when required by host | Formal validation record | Exact command and result |
| Testflying | Source in crates/store-api, crates/store-connector, crates/store-provider and required dependencies, plus docs/connector-setup.md | Project source outside run cleanup | Source patches | Feature and operator workflow | Focused regression and diff review |

## 安全边界

- Protected data: all source, Git, user documents, production resources, browser profiles, model assets, formal evidence and releases.
- Formal-path overlap: validate both directions against owned roots before any deletion, with zero deletions on error.
- Owned roots: exact trusted ARTIFACT_RUN_ROOT with ARTIFACT_RUN_OWNERSHIP_MARKER; temporary descendants only.
- Identity: check run ID, owner, PID group and start time, and resource or mount identity.
- Untrusted input: project declarations only, no cleanup actions, bypass, extra fields or cap increases.
- Fail closed: report and quarantine ambiguous paths, identity, lock, state or policy.
- Managed project script: host overrides inherited ARTIFACT_RUN_ROOT and ARTIFACT_RUN_OWNERSHIP_MARKER. Verify canonical absolute existing external root, exact read-only marker via no-follow, owner, mode, link count, schema, run and project IDs, and stable identity before any output.

## 生命周期验证

- Validation commands: run '/Users/admin/Library/Application Support/CodexArtifactLifecycle/bin/artifact-run' --adapter generic --project '/Users/admin/ai_project/apps/testflying/store-service' -- /usr/bin/python3 -B -c VERIFIED_RUNNER with focused Node setup tests and locked Cargo tests for store-api, store-connector and store-provider within the managed directories. For navigation, use the same wrapped runner to install pinned jsdom into tmp/navigation with its cache in tmp/npm-cache, then run node scripts/verify_setup_navigation.mjs against fixture data.
- Success assertion: white package excludes store credentials, legacy install preserves local credentials, rotation checks platform and identity, and no temporary artifact or process remains.
- Failure assertion: retain only compact sanitized evidence, verify ownership and expiration.
- Crash assertion: trusted recovery uses the exact manifest and quarantines ambiguous state without deleting it.
- Budget assertion: self-check confirms active installation, host enforces warning, hard cap, free-space and evidence limits.
- Cleanup evidence: run ID, status, released bytes, evidence and expiry, remaining resources and audit findings.

## 验证和清理回执

| 受管运行 | 结果 | 清理 | 失败证据到期（UTC） |
|---|---|---|---|
| `1d268368cd174a7eb3480a2d83ecece6` | 旧安装页断言仍预期平台勾选框，已更新断言 | 已删除运行目录 | 2026-12-29 08:44:56 |
| `58426a672b634d3d90c276bc046ca672` | 同一旧断言失败，Node 测试通过 | 已删除运行目录 | 2026-12-29 08:50:01 |
| `89d528ce920e4d4e9ba10b527d49834f` | Android 模拟路由未匹配编码后的包名，已改由路径参数解码 | 已删除运行目录 | 2026-12-29 08:58:32 |
| `dac0fc32f4ac497782fea682d96cabe8` | UI 回归发现 iOS 换 Key 后重复渲染报表应用列表，已修复 | 已删除运行目录 | 2026-12-29 08:57:23 |
| `4a1a055ee30a4583ba52fd59a71683a1` | UI 回归通过，版本检查使用的 Python 3.9 缺少 tomllib，已改用 Python 3.11 | 已删除运行目录 | 2026-12-29 08:58:24 |
| `cea131cdec924c5199ad292851f32231` | 314 个 Rust 测试、18 个 Node 测试、界面交互模拟、组件发布规则检查和格式检查通过 | 已删除运行目录，无剩余托管进程或外部资源 | 成功运行无须保留失败证据 |

失败证据由宿主管理在 `~/Library/Caches/CodexArtifactLifecycle/evidence/store-service-a59b33aca240/<run-id>/`。运行器的清理回执记录删除路径，未计量实际释放字节。

宿主审计另外列出既有未结任务。本次六次运行均已完成清理，未被隔离。真实商店账号、Windows 后台服务和服务器部署未纳入本地验证。
