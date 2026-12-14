# iPhone Duo 截图

用于用户明确要求 iPhone Duo，或 Connector 返回 `platform=ios`、`target.device=foldable` 的任务。`foldable` 是接口设备值，不传 `duo`。其他平台的折叠屏不能自动套用此分支。

## 选择画面

- 未指定显示屏或方向：同一页、同一语言**内外屏都采集**。内屏为完全展开（Open）的横屏，外屏为关闭（Closed）的竖屏，分别产生原始图片。目标 App 使用当前可用画面，不进入双 App 分屏或 StandBy。
- 明确要求其他方向或姿态时按原要求操作真实设备。对中心映射要求的每个屏幕分别等待内容就绪、采集、审阅、补拍和上传；要求两屏时不能只完成一屏就结束任务。
- 中心已按调用方 screen 选择展开独立目标；未指定才包含两屏。`get_capture_task` 的 `prompt` 包含中心生成的 `targetIndex`→`screen` 映射：`inner` 内屏、`outer` 外屏。**映射是本单实际采集范围**，只有一屏时不补另一屏；不要凭“默认双屏”扩大目标。节点的 target 保留原 page/locale/device，所以两个条目相同是正常的；按映射逐索引完成，不去重或再次展开。每个索引仍只保存一张图，不更改语言、页面键或索引，不复用同一索引覆盖另一屏。中心负责在查询与外部回传补充 `screen`，Codex 不自行调用外部接口或添加工具参数。旧任务如无屏幕映射，报告真实协议缺口，不猜测命名。
- Duo 是 iPhone，不能把 iPad、普通 iPhone、Android 折叠屏或 resizable simulator 的相似窗口当成 Duo。普通手机和平板的固定竖屏预设不适用于此分支。

## 设备与项目准备

使用支持 iPhone Duo 的 **Xcode 27.1 或更高版本**与兼容的 **iOS 27.1 或更高版本正式 runtime**；用户指定版本时遵循其要求，并核对它是否支持 Duo。选定一套 Xcode 与 runtime 后冻结实际路径和版本，后续 simctl、构建与安装使用同一套工具链。检查实际 `simctl list -j devicetypes`、`runtimes`、`devices` 的设备类型、可用性与实际 UDID，不能仅凭可改的设备名称判断机型。

没有符合要求的设备时，以本机真实发现的 device type 和 runtime 标识创建任务设备，启动并等待就绪；缺少工具链或 runtime 时沿用主 Skill 的环境补齐与预算规则，不因没有现成模拟器就直接失败，也不回退到普通手机。保护其他任务的设备与项目改动。Apple 构建、安装或下载能力服从所在机器已有授权规则。

发现项目、构建、安装、语言切换和线上环境确认沿用主 Skill。Simulator 包必须是对应项目的 Simulator `.app`，不能安装真机 IPA。需要构建或修复时由 Codex 在同一任务内处理；构建失败先排查恢复，不直接结束整单。不要仅为截图强行改 UI、隐藏系统元素或伪造内容。App 的系统兼容布局或留白本身不证明设备选择错误；若实际画面未达到任务要求，再处理真实阻碍。

## 控制姿态与导航

优先使用本机实际支持的设备控制工具；CLI 姿态命令以当前工具帮助为准，不猜测 `simctl` 子命令或参数。没有相应 CLI 时，可通过 Xcode Device Hub 的真实控件选择 Closed、Partially Open 或 Open，并通过当前画面确认结果。改变姿态或方向后重新取得 UI／截图坐标，不复用另一显示屏的 frame。

Xcode 的已知限制可能导致 Duo 在 Device Hub 中无法通过 VoiceOver、Accessibility Inspector 等辅助功能工具提供屏幕内容。AX 树为空或不可用时，在当前真实原生画面上定位并操作，不把 AX 不可用误判为 App 无内容，也不能猜测固定机型坐标。系统权限缺失时仍按真实权限边界处理，不自动绕过授权。

Duo 在启动后数分钟内的截图／录屏可能暂时为黑屏。先在现有准备预算内有界等待图形就绪并重试，核对所选屏幕与实际 App，不上传黑图，也不把一次黑图直接当作构建或业务故障。切换内外屏后如 Shift／Command 等修饰键失效，可先鼠标点击当前显示屏恢复焦点，再检查操作结果；不要原样无限重试。这些恢复占用原任务预算，不延长时限。

## 采集与核对

1. 记录真实 Duo device type／UDID、Xcode、runtime、所选内外屏、姿态、方向、语言和 App 身份。沿用原矩阵，不能因为基础 runner 只认识 iphone／ipad 就把 foldable 改为 phone 或 tablet。
2. 通过真实 UI 进入目标页，按主 Skill 等待内容就绪，随后至少额外稳定 2 秒。姿态变化或补拍后同样执行。
3. Connector 任务使用现有 `validate_simulator({"platform":"ios","deviceId":"实际UDID"})` 与 `capture_screenshot({"platform":"ios","deviceId":"实际UDID","targetIndex":原索引})`，不新增工具参数、不绕过截图 ID 导入外部图片。普通本地任务可使用同一明确 UDID 的原生 simctl 采集；两种场景都保留原始 PNG。
4. 查看**这次采集工具实际生成的原图**，确认它确为所选内外屏、方向、目标页和语言，读取 PNG IHDR 记录真实宽高。不能仅凭 Device Hub 显示正确，就假定采集的是同一屏；若得到错误屏幕或方向，调整真实设备状态后重新采集。若现有工具确实无法得到目标显示屏，记录实际限制并恢复／暂缓，不能以另一屏替代或宣称支持已验证。
5. 系统状态栏、Dynamic Island、工具栏或标签栏可能位于画面侧边，这是 Duo 的正常布局；保留完整系统与 App 画面，不为套用“状态栏必须在顶部”的普通手机布局而旋转、裁切或隐藏。仍执行完整原图与全部可见文字的默认内容审核、原有撤销重拍、上传与最终提交协议。

Apple 当前的 **App Store 上传规格**为内屏 `2007×2853` 或 `2853×2007`，外屏 `1398×2034` 或 `2034×1398`。这是商店接受的尺寸，不把硬件技术规格或上传画布直接当作任意 runtime 的原生采集尺寸。先核对实际 Duo 模拟器输出；尺寸与交付要求不符时处理设备／采集入口并记录事实，**不能拉伸、裁切或旋转 PNG 凑规格**。原始 UI 素材与后续商店合成图继续分开。

## 依据

- [Apple：Duo 开发准备与 Xcode 支持](https://developer.apple.com/iphone-duo/prepare/)
- [Apple：Device Hub 的 Duo 姿态控件](https://developer.apple.com/documentation/xcode/interacting-with-your-app-in-device-hub)
- [Apple：Duo 界面、侧边状态栏与布局](https://developer.apple.com/design/human-interface-guidelines/designing-for-iphone-duo)
- [Apple：Xcode 27.2 已知黑屏、辅助功能及焦点问题](https://developer.apple.com/documentation/xcode-release-notes/xcode-27_2-release-notes)
- [Apple：App Store 截图规格](https://developer.apple.com/help/app-store-connect/reference/app-information/screenshot-specifications)
