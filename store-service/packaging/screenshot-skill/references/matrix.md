# 矩阵与保存

工作目录与成品目录分别明确。遵循目标工作区约定；在 `/Users/mac/ai` 下，构建、SDK、AVD、DerivedData、运行日志、脚本、候选图和检查记录放 `.cache/<项目>/<任务>/`，最终审阅通过的原图、ZIP 和必要说明放 `artifacts/<项目>/<任务>/`。成品只由用户手动删除，不纳入笼统的缓存清理。其他机器按其约定映射，不强制创建这两个绝对路径。

最终原图路径：`ios/iphone/en/01-discover.png`、`ios/ipad/en/...`、`android/phone/en/...`、`android/tablet/en/...`，语言与页面来自用户范围。

开始时冻结任务记录：App、版本/build、源码 SHA（未知就标未知）、API 环境、包指纹、明确设备 ID/serial、实际系统/尺寸、语言集、页面及顺序。完整分母为选定设备数 × 选定语言数 × 选定页面数。例如四类设备 × 英语 × 七页 = 28；21 语言 × 八页 × 单个 iPad = 168。

每格记录状态：`pending` → `collected` → `file-checked` → `visual-passed`；失败记录 `needs_recapture`，无法执行记录 `blocked`，仅有用户允许跳过时才记 `skipped-unavailable`。工具错误、空榜、骨架屏、未登录或没找到文件不能视为通过。已采集、文件通过与视觉通过分别计数。

iOS runner 只覆盖其冻结的 iOS 计划；Android 助手只核对已有 Android 捕获文件。它们都不独立证明总矩阵完整；执行者必须对完整任务矩阵合并统计，缺图留在原分母中。

记录每次安装与捕获时间，绑定包版本和指纹。重拍保留原稿与历史，不能重算已变化图片的 SHA 后沿用旧视觉结论。压缩前检查原图，压缩后检查 ZIP CRC、条目集合及每张 PNG SHA 与原图相同。
