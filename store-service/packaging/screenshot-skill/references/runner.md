> **跨语言/跨平台任务用 `run --collect-only`：** 每组只采集，不调用批末文件/OCR校验，也不以完整矩阵 status 校验图像。全部选定设备/语言采集完成后单独 `validate`。默认不传此参数仍沿用该次 run 后自动校验的行为。
> **视觉失败补拍用 `run --resume --retake --device ... --language ... --page ... --collect-only`：** 明确一格后重拍并保留旧 PNG 和旧基线；三项过滤必须齐全，防止整轮误重拍。补拍结束统一 validate，再集中看补拍原图。

> 本文只描述 iOS runner；通用四设备流程以 [SKILL.md](../SKILL.md) 为准，安卓见 [android.md](android.md)。
> 新副本每张正式采集在 ready 后至少等待 2 秒；`settle_seconds` 可以设置更长，旧配置小于 2 时仍按 2 秒执行。
> 封面加载成功必须集中检查原图，文件/OCR 通过不能代替；失败图按 [review-and-retake.md](review-and-retake.md) 补拍。

# 执行契约

入口 `scripts/screenshots.py`，依赖 Python 标准库、Xcode 自带 `simctl` 和可执行 AXe。脚本不构建、签名、购买或上传。`plan` 建立冻结计划，`status` 读取本轮记录；`run` 操作明确指定的模拟器和 App，先完成本次选定范围的全部采集，再统一校验；`validate` 只检查已有原图并更新记录，不操作模拟器。

## 页面配置

以下是格式示例，不是用户已确认的页面清单。书名和控件来自用户选择及当前真实 UI：

```json
{
  "schema_version": 1,
  "app": {
    "ui_language_default_key": "app.uiLanguageOverride",
    "expected_info": {
      "CFBundleIdentifier": "com.cfs.amberia",
      "AMBERIA_PACKAGE_PURPOSE": "internal-validation",
      "AMBERIA_API_BASE_URL": "https://api.amberia.app",
      "AMBERIA_DATA_SOURCE": "remote"
    }
  },
  "before_each": [],
  "reject": [{"id": "app-bootstrap-error"}],
  "pages": [
    {
      "id": "01-discover",
      "steps": [],
      "ready": [
        {"id": "discover-screen"},
        {"label_key": "Discover"},
        {"label": "用户选择且当前可见的书名"}
      ],
      "reject": [],
      "settle_seconds": 1.0
    }
  ]
}
```

- `app.expected_info` 必须与计划 `.app` 和实际安装包一致。只证明包内配置；环境持久化 override 仍需运行前核对。
- `ui_language_default_key` 指定 App 自己的语言偏好 key。没有该开关的 App 可省略，语言是否实际生效在批末逐语言核验原图。
- `app.launch_ready_any` 可选非空 selector 数组；冷 launch 返回后、before_each 前等待其中任意一个正向 App 根页面可见，避免把 PID 返回或系统启动屏当作就绪。`app.launch_ready_timeout_seconds` 范围 1…180 秒，默认 120；总 deadline 有限，每次 AX 调用使用 min(45, remaining)。全局 reject 先于任意 ready 判断。失败记 stage=launch_ready 并沿用现场截图/清理流程；缺省该配置保持原有行为。
- `before_each` 是每个 case 冷启动后的公共操作；不默认点击所有权限/业务弹窗的“同意”。
- `pages[].after_each` 与顶层 `after_each` 使用相同 UI 步骤。进程成功启动后，无论导航/截图成功或失败，均依次尝试页面清理和公共清理，用于正常退出阅读器等；清理不清除 App 数据。清理步骤失败会停止本次清理序列，在 attempt.cleanup_error 与 warnings 留痕，已保存的原图仍保留，批末继续校验。
- `pages[].id` 使用唯一 `两位序号-英文slug`，如 `01-discover`、`02-story-detail`，不使用翻译标题命名文件。
- `ready` 是非空 selector 数组，导航结束后等待一次，全部可见再进入稳定等待并保存原图。容器 + 内容 + 本地化标题比单个容器可靠；这是截图时机的必要等待，不是逐图视觉审核。
- `reject` 是禁止出现的 selector，在导航快照和就绪等待中检查；就绪等待合并顶层与该页规则，出现已识别的错误/遮挡 UI 时记录阻塞。稳定等待后不再读取一次 UI 树，因此不声称快门时已排除所有弹窗。
- `settle_seconds` 是 ready 后的稳定时间；结束后直接采集，不重复整套 ready 条件。

Selector 恰好选一个字段：

```json
{"id": "stable-accessibility-identifier"}
{"id_prefix": "discover-ranking-view-all-"}
{"label": "语言不变的指定书名"}
{"label_regex": {"en": "[1-9][0-9]* stories", "ja": "由当前包真实strings生成的完整模式"}}
{"label": {"en": "Discover", "ja": "从真实包核对的日文标题"}}
{"label_key": "Discover"}
```

label/identifier 精确匹配可见元素。`id_prefix` 匹配可见标识的前缀，适用于服务端动态 ID；点击时从当次可见快照解析匹配节点，使用其有效 frame 中心进行物理坐标点击。匹配范围应足够窄；多个匹配时优先 Button/RadioButton，再取 AX 树中的首个有效 frame 节点。可见性包含 Application/Window/ScrollView 裁剪，屏幕外元素不满足条件。`label_key` 从当前语言的 `Localizable.strings` 读取；英语回退会记录 warning，需视觉审核。语言映射没有当前语言且没有显式 `default` 时记录阻塞，不沿用上一种语言。只支持其他 strings table/xcstrings 动态键的 App，应由执行者添加对应适配或提供已核验 label 映射，不能伪称自动解析成功。

`label_regex` 接受非空模式字符串或与 label 相同的语言映射，计划校验时编译每一个模式；非法模式立即拒绝。运行时用 Python `re.fullmatch` 匹配可见 AXLabel/label，须整段匹配，不做子串搜索。语言映射缺少当前语言且没有 default 仍阻塞。动态计数模式应根据本轮包中真实本地化格式生成，转义静态文本并明确排除零值；不可猜格式或用任意文字通配冒充数据已加载。可用于 ready/wait、reject、tap 或 near；tap 使用当次匹配节点 frame 中心，OCR contains 仍只接受 label/label_key。

步骤：

```json
{"action": "tap", "id": "discover-search"}
{"action": "tap", "label_key": "Back", "timeout_seconds": 30}
{"action": "tap", "label_key": "View all", "near": {"label": {"en": "Chosen for you", "ja": "ランキング🏆"}}, "near_axis": "y", "max_distance_points": 100}
{"action": "tap_if_present", "id": "reader-guide-complete"}
{"action": "tap_point", "x_fraction": 0.5, "y_fraction": 0.5}
{"action": "swipe_until", "id_prefix": "discover-ranking-view-all-", "direction": "up", "max_swipes": 5, "timeout_seconds": 20}
{"action": "wait", "id": "story-detail-screen", "timeout_seconds": 20}
{"action": "swipe", "direction": "up"}
{"action": "open_url", "url": "用户给定或当前源码已证实的完整App路由"}
```

- `tap`/`wait` 等待指定元素可见，tap 复用刚获得的真实 UI 树选取节点 frame 中心，调用 `axe tap -x/-y --tap-style physical`，避免 AXe 再次查询相同树；没有有效 frame 就阻塞，不回退到猜测坐标。`timeout_seconds` 默认 20、最大 120 秒；tap 的等待也使用该值。
- `tap`/`tap_if_present` 可用 `near` 指定同类 id/id_prefix/label/label_key 参考选择器，用于多个“View all”按钮的歧义消除。仅支持 `near_axis: "y"`（默认）；在当前 UI 树的可见且有效 frame 中，仅从 Button/RadioButton 目标选择距参考中心 y 最近者，不回退 Text。`max_distance_points` 默认 100，范围 1…1000；超过距离、无参考或无按钮均阻塞。忽略水平距离，适用于 iPad 同一 HStack 两端的标题与按钮，坐标仍来自真实 frame。参考出现多个匹配时使用到任一可见参考的最小 y 距离，配置应足够精确。
- `open_url` 仅遇 `simctl openurl` 返回 CommandError 60 时，先读取一次当前 UI（仍应用 reject），再对完全相同的 URL 有界重试一次，记录 `open_url retried after Simulator timeout (60)` warning。二次调用失败保留首次错误；其他命令/错误码均不重试。若稳定快照发现已知禁止 UI 则阻塞，不发第二次 URL。
- `tap_if_present` 只读取一次真实 UI 快照：存在可见目标才点击，不存在直接跳过；不等待后来出现的引导。需要时先用 `wait` 等待所在页面稳定。快照命令失败不会当作“未出现”。
- `tap_point` 使用当前真实 Application frame（无 Application 时取 Window），按 0…1 比例换算物理点位；找不到可见 frame 则阻塞，不猜固定设备尺寸。适合点击正文中央唤出阅读工具栏。
- `swipe_until` 在每次滚动前检查目标，最多执行 `max_swipes`（默认 5，范围 0…30）次；每次用 `axe swipe --start-x/--start-y/--end-x/--end-y` 在真实 frame 中央从 60% 拖到 40%（反向为 40% 到 60%），总距离为对应方向尺寸的 20%，时长 0.4 秒，支持 frame 原点偏移。AXe 的 `--delta` 是相邻触点的采样间距，gesture 限制为 1…200 像素，不代表总拖动距离；此处保留默认采样间距，不传 delta。目标已可见不滚动，耗尽次数则阻塞。`timeout_seconds` 限制单次快照命令，整体上限由次数与各命令有限超时共同约束。
- `ready_timeout_seconds` 可按页面配置为 1…120 秒，默认 20 秒，用于截图前唯一一次 ready 等待。

每页执行 `可选 launch_ready_any → before_each → 当前 page.steps → 一次 ready/reject 等待 → settle → 保存原图(collected) → 当前 page.after_each → 公共 after_each`。全部选定页面采集结束后，再统一执行文件检查与可选 OCR，成功改为 `captured`，最后由执行者集中做视觉审核。导航失败继续其他 case，校验失败也继续其他图。默认每页新启进程，但书架、偏好和阅读进度仍保留；步骤必须处理预期恢复状态。不能依赖上一页恰好成功。不支持任意 shell 命令或自动购买操作。

## 可选的截图 OCR 断言

H5 页面若 AX 只暴露 WebView 容器，可以在已有真实 UI 观察与容器 ready 的基础上补充截图 OCR；不能把文字行数当作页面、数据来源或翻译正确的独立证明。

```json
{
  "id": "04-tasks",
  "steps": [],
  "ready": [{"id": "web-container"}],
  "ocr_min_lines": 8,
  "ocr_contains": [{"label": "由当前真实页面核验的文字"}],
  "settle_seconds": 2
}
```

- 两个字段均可省略；出现任一字段则在批末或独立校验时提供 `--ocr /绝对路径/vision-ocr`。缺执行器不阻止采集其他页，已有原图保留，之后可用 `validate --ocr` 补校验。
- `ocr_min_lines` 是非负整数，按识别结果去除空白后的非空行计数；`ocr_contains` 是 label/label_key selector 数组，可使用语言映射，不接受 AX id。所有要求同时满足。
- contains 使用 Unicode NFKC、大小写折叠和连续空白归一化后的子串匹配。识别误差或平台不支持的语言可能造成阻塞，需查原图，不能降低条件冒充正确。
- 全部采集结束后，在已保存原图通过 PNG 检查后执行 OCR。`ocr_timeout_seconds` 可按页面配置为 1…180 秒，默认 45 秒有限命令超时；不满足要求或工具失败都记录具体校验状态，原图保留供复核和重试。页面清理已在采集阶段完成。
- OCR 证据保存行数、文字摘要 SHA、断言数量和通过状态，以及 helper 返回的用途、实际识别语言和请求 UI 语言；不保存或打印识别出的原文。helper stdout 由 runner 在内存消费，不要直接把真实页面 OCR 输出到共享日志。截图本身仍按原图保存。

macOS 原生 helper 源码位于 `scripts/vision_ocr.swift`，使用 Vision `.accurate` 与可用的语言提示。编译到本机临时或缓存目录，不将二进制放进 Skill：

```bash
xcrun swiftc "$SKILL_DIR/scripts/vision_ocr.swift" -O -o /tmp/ios-localized-vision-ocr
python3 "$SKILL_DIR/scripts/screenshots.py" run \
  --plan "$NEW_RUN_DIR/plan.json" --axe "$AXE_EXECUTABLE" \
  --ocr /tmp/ios-localized-vision-ocr --resume

# 仅对已有原图补校验，不启动 App，也不重拍。
python3 "$SKILL_DIR/scripts/screenshots.py" validate \
  --plan "$NEW_RUN_DIR/plan.json" --ocr /tmp/ios-localized-vision-ocr
```

helper 接口为 `vision-ocr IMAGE_PATH [LANGUAGE]`，stdout 为 `{"lines":["..."]}` JSON；失败只输出固定错误，不回显路径或识别内容。它在本机处理已有图片，不操作 Simulator，也不访问业务服务。

## 使用

变量填为当前核对过的绝对路径和明确 UDID；`SKILL_DIR` 指本 Skill 文件夹：

```bash
python3 "$SKILL_DIR/scripts/screenshots.py" plan \
  --app "$SIM_APP" --iphone "$IPHONE_UDID" --ipad "$IPAD_UDID" \
  --pages "$PAGES_JSON" --output "$NEW_RUN_DIR"

python3 "$SKILL_DIR/scripts/screenshots.py" run \
  --plan "$NEW_RUN_DIR/plan.json" --dry-run

python3 "$SKILL_DIR/scripts/screenshots.py" run \
  --plan "$NEW_RUN_DIR/plan.json" --axe "$AXE_EXECUTABLE" \
  --device iphone --language ja --page 01-discover

python3 "$SKILL_DIR/scripts/screenshots.py" run \
  --plan "$NEW_RUN_DIR/plan.json" --axe "$AXE_EXECUTABLE" --resume

python3 "$SKILL_DIR/scripts/screenshots.py" validate \
  --plan "$NEW_RUN_DIR/plan.json"

python3 "$SKILL_DIR/scripts/screenshots.py" status \
  --plan "$NEW_RUN_DIR/plan.json"
```

`--device`、`--language`、`--page` 只限制当次子集，完整覆盖分母不会缩小。试跑会使全矩阵仍不完整，此时非零退出是预期结果；不要因此误报试跑图失败。

`--resume` 在采集阶段按已记录状态与原图是否存在决定跳过；原图的 PNG、SHA 和 OCR 统一留到批末检查。此前成功的图若批末才发现损坏，记录失败，下次 `run --resume` 再补拍；也可先执行 `validate` 找出缺口。仅缺 OCR 执行器或执行器异常时保留原图，优先用 `validate --ocr` 补校验。补拍追加 attempt，校验保留历史，不静默覆盖旧证据。计划/包改变则建立新输出目录；`--resume` 与 `validate` 都不会接受已修改的冻结计划。

AXe 可使用本机安装或当前 XcodeBuildMCP 的 bundled executor，路径运行时发现后显式传入。默认 physical tap，适配本轮观察到的 iPad 兼容窗口点位偏差。若版本不支持指定命令，记录环境阻塞并适配实际工具，不盲目重试。

## 输出和结果

- `plan.json`：包/资源指纹、动态语言集、完整页面配置与明确设备。
- `manifest.json`：完整矩阵、具体设备信息、采集与校验历史、状态、指纹/尺寸、待视觉审核状态。
- `index.csv`：可筛选总索引。
- `iphone/<language>/<page>.png`、`ipad/<language>/<page>.png`：原分辨率 PNG。

`collected` 表示原图已保存、自动校验待完成；`captured` 表示文件和配置的自动断言通过，不等于布局、翻译和内容均审核通过。`status` 汇总 collected/captured/failed/blocked/pending，分开显示采集、自动校验与视觉审核的状态；仍有待校验、失败或缺口时返回非零。长批次用可持续取回输出的工具执行；单命令超时和 ready 失败会记录并继续其他 case，不无限重试。

`run` 和 `validate` 共用同一计划的排他锁。离线校验仍核对冻结计划与 `.app` 身份，确保 `label_key` 读到对应版本的本地化资源；不需要已启动的模拟器。已有 SHA/尺寸只用于对比，不能把变化后的图重算成新基线。

`validate --ocr` 对配置了 OCR 的已有原图重新识别；不传 `--ocr` 时可复用与同一图片指纹对应的既有通过证据，缺少可复用证据的页仍记阻塞。`run --resume` 同样复用未变化图片的已有 OCR，不为校验工具缺失重新截图。旧格式 `captured` 的 OCR 证据以原有 SHA/尺寸一致为复用前提。

PNG 自动检查覆盖文件结构、CRC、尺寸与 SHA，不代替完整像素解码和原图视觉审核。

已成功启动 App 的 case 若在导航/ready 等阶段失败，且尚无临时截图，会在 after_each 清理前尝试对该选定 Simulator 截取失败现场并检查基本 PNG 结构。现场图按 failed-attempt 路径保留到 attempt.diagnostic_path，不算成功页。已有临时图不重复截图；启动未成功不采集。诊断截图失败或 PNG 无效只记 attempt.diagnostic_error，保留原失败 error/status。

输出目录不放 DerivedData、依赖缓存、账号口令或 SDK 凭据。截图前确认页面无不应暴露的私人内容；原始截图按用户选择保存，不用修图掩盖错误页面。

`structural_ocr.swift` 可另编译为 `/tmp/amberia-structural-ocr`（同 `xcrun swiftc -O` 方式）：固定 fast/en-US，在内存中对最长边 1200 的缩略图识别，只用于结构就绪行数，原始 PNG 保留不变。其输出标明 `purpose=structural-readiness-only`、实际识别语言 en-US 与请求 UI 语言；非英语文字可能漏识别，语言和翻译必须由原图视觉核验，不得把结构通过称作该语言 OCR/翻译通过。

可显式传 `run --reuse-launch-per-language`：同一设备同一语言连续采集成功的 case 复用已启动进程，但每页仍执行自己的根导航、一次 ready/reject 等待和 after_each；不等待批末校验结果再决定复用。首次、语言变化、上个 case 采集失败或清理失败均重新 terminate/launch/launch_ready；断点跳过不改变本次已启动语言，新一次 run 不假定旧进程可复用。每个 attempt 记录 process_reused 与 launch_policy。默认不加此旗标仍逐页冷启动；使用旗标的结果不得宣称每张都经过冷启动。
