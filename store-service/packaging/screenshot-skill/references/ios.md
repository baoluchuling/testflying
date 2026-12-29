# iOS 实际工具路径

## 指定设备与系统

默认使用以下机型与系统，不以执行机器当前已有的模拟器限制任务选择：

| 目标 | 机型 | 固定 Simulator 名称 | 系统 | 原始 PNG（宽 × 高） |
| --- | --- | --- | --- | --- |
| `ios/iphone` | iPhone 18 Pro Max | `screenshots_iphone_18_pro_max_ios27` | iOS 27.x | 1320 × 2868，竖屏 |
| `ios/ipad` | iPad Pro 13 英寸（M5） | `screenshots_ipad_pro_13_m5_ipados27` | iPadOS 27.x | 2064 × 2752，竖屏 |

iPad 的产品系统名称为 iPadOS 27；在 CoreSimulator 中使用对应的 iOS 27.x runtime。`27.x` 指正式版 27 系列，不自动改为其他主版本或测试版；一轮任务冻结同一个可用的 27 系列正式 runtime 标识及版本，两类设备一致。用户明确指定补丁版本时按其要求执行。

通过 `xcrun simctl list -j devicetypes` 和 `xcrun simctl list -j runtimes` 取得实际设备类型和 runtime 标识。iPhone 必须匹配 iPhone 18 Pro Max，iPad 必须匹配 iPad Pro 13-inch (M5)，不能仅依据可自定义的设备名称判断。缺少所需设备定义、兼容 Xcode 或 runtime 时先补齐；确实无法取得时报告阻塞，不回退 iPhone 16/17、M4 或 iOS 18/26。

用 `xcrun simctl list -j devices` 检查现有设备的 UDID、`deviceTypeIdentifier` 和所属 runtime。只有固定名称、指定机型和 27 系列 runtime 全部匹配且可用时复用。不存在匹配设备时，以实际发现的标识执行 `xcrun simctl create <上表固定名称> <指定deviceTypeIdentifier> <已冻结runtimeIdentifier>`；不复制历史 UDID，不把旧设备改名视为新机型，不覆盖或删除其他任务的设备。同名冲突时明确处理任务设备归属并记录新 UDID。

启动明确 UDID 并等待 `bootstatus` 完成，记录实际系统版本与机型绑定。每次语言重启后重新核对；安装、导航和截图均传同一个明确 UDID。正式采集前读取该设备原始 PNG 的 IHDR，确认手机 1320 × 2868、平板 2064 × 2752，且均为竖屏；机型、runtime 或尺寸不符就停止该目标，先准备正确设备，不改预期尺寸或缩放原图绕过。

规格来源：[iPhone 18 Pro Max 官方技术规格](https://www.apple.com/iphone-18-pro/specs/)、[iPad Pro 官方技术规格](https://www.apple.com/ipad-pro/specs/)、[iPadOS 27 兼容机型](https://support.apple.com/guide/ipad/ipad-models-compatible-with-ipados-27-ipad213a25b2/ipados)、[App Store 截图规格](https://developer.apple.com/help/app-store-connect/reference/app-information/screenshot-specifications)。上述尺寸属于 Apple 接受的对应 iPhone 大屏与 iPad 13 英寸截图规格；不因此扩大用户请求的设备矩阵。修改或导出 Skill 本身不安装系统、不创建或启动模拟器。

## 工具、应用与采集

先按当前机器发现 Xcode、simctl、所需 Simulator runtime、自动化工具与对应 App；缺失先补环境并验证。构建 `.app` 时走目标环境的 Apple 构建能力和最终命令授权；不要用真机 IPA 安装 Simulator，也不要把主仓切换、重置或丢弃并发修改作为截图准备。可复用隔离工作树和已确认的工具链，将构建产物写进过程目录。

语言切换与新安装沿用用户约定：需要每次重装时，在目标模拟器关机状态配置对应系统语言/地区，启动确认后卸载旧 App、安装本次确认的 `.app`，再启动 App。对实际 AppleLanguages/AppleLocale、包版本、来源 SHA 与包指纹留收据。此动作会重置 App 本地数据，应属于当前已授权截图设备/安装范围。不要清空或删除无关模拟器；只有进程 launch arguments 不证明系统已切换语言。

稳定页面可用 `scripts/screenshots.py` 生成计划与批量执行，配置和 CLI 见 [runner.md](runner.md)。原 runner 不负责系统语言重启或强制全新安装，执行者应在每个语言分组前完成上述准备，再按该组使用 `run --collect-only` 运行；全部设备和语言都采集结束后单独 `validate`。runner 按 App 资源发现全部语言；用户只要部分语言时，先在总任务矩阵冻结选定范围，平台计划与任务范围的差异要显式记录，不能把未选语言算作用户缺图。

工具选择：优先现有 Simulator 原生自动化工具。使用语义 snapshot 时，只点带 tap 动作的当前 elementRef；页面变化后刷新。Flutter 的自定义 GestureDetector 可能只暴露文字，不要因为文字存在就认定其可点击。可退回 AXe physical tap，以当前 AX frame 或刚获取的原生截图定位，保留实际动作记录。Bottom bar 图标与文字可能共享 frame，应按观察到的真实触点点击，而不是沿用旧设备坐标。

AXe 可执行路径每次从实际安装发现，不复制 npx 缓存 hash。某些横向轮播或分页列表普通 swipe 没有移动时，查看该版本 `axe drag --help`，用低层物理 drag：

```text
axe drag --start-x <观察到的起点x> --start-y <起点y> \
  --end-x <终点x> --end-y <终点y> --duration 0.5 --udid <目标UDID>
```

分页需要跨过足够的卡片宽度/页面高度；拖动前后核对实际选中内容变化，不把命令 exit 0 当作成功滑动。不要将旧版 `swipe_until` 的小距离滚动套在整页 PageView 上。工具对该动态页面能力不足时，用真实 UI 工具完成，不伪造可点击节点或修改业务页面。

每页一次就绪等待后至少再等 2 秒；动态图额外选取清晰真实帧。`simctl io <UDID> screenshot --type=png <PATH>` 输出原始 PNG。手动工具采集与 runner 采集都接受相同的批末封面加载、语言、内容、布局及 SHA 检查，失败按 [补拍闭环](review-and-retake.md) 执行。收工或用户暂停后，停止相关工作并关闭本任务启动的设备，保留 App 和数据以便续跑。

当前 runner 的 plan CLI 要求同时提供两个真实 iOS UDID，并依赖包内语言枚举。只需单设备，或 Flutter 包无法可靠枚举 App 语言时，走真实原生工具采集与独立任务矩阵，不填虚构设备或从 SDK 资源猜语言。每张仍执行就绪后至少 2 秒和统一原图验收。
