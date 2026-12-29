> 此文为原 Amberia 的版本线索，当前用户要求与 [产品适配](app-adapters.md) 优先。新安装与系统语言重启见 [iOS 准备](ios.md)；仅传语言 launch arguments 不代替这些步骤。

# Amberia 适配

只用于用户明确指向 Amberia / ab 的任务。仓库和产物每次核对，不复用历史机器名、UDID 或包身份作为当前事实。

## 语言

源码 `ios/Sources/Amberia/Core/Localization/L10n.swift`：

- `UILanguage.supportedIdentifiers` 是支持集，`settingsIdentifiers` 是显示顺序。
- UI defaults key：`app.uiLanguageOverride`，优先于系统语言。每次启动明确传 `-app.uiLanguageOverride <language>`，同时传 AppleLanguages/AppleLocale。
- 创建时支持 21 种：`en, da, de, es, fr, hi, id, it, ja, ko, ms, nl, nb, pl, pt, sv, th, fil, tr, vi, zh-Hant`；**以后从源码与包重新提取**，不固定数量。目前不含简体中文。
- 主要 API/H5 语言跟随 UI 的 `serviceIdentifier`，如 `zh-Hant → zh-TW`、`nb → no`、`fil → tl`。不要假设系统、界面、书籍内容语言天然独立；某语言缺线上内容时记录阻塞。

## 可截图的线上包

核对最终安装包 Info.plist：

```json
{
  "CFBundleIdentifier": "com.cfs.amberia",
  "AMBERIA_PACKAGE_PURPOSE": "internal-validation",
  "AMBERIA_API_BASE_URL": "https://api.amberia.app",
  "AMBERIA_DATA_SOURCE": "remote"
}
```

`App/DeveloperEnvironment.swift` 的 `AppProtectionPolicy` 只在 `internal-validation` / `debug-development` 关闭阅读截图保护，`production-distribution` 会开启；Release 或线上 API 都不能代替此开关。商店包隐藏诊断入口的既有要求不因此改变。

同文件的 `amberia.developer.api-host-override` 可能覆盖包内地址。确认安装偏好为空或 production，从实际日志核对 `apiHost=api.amberia.app dataSource=remote`；只读取所需字段，不输出整个偏好或 SDK 密钥。

需要新编译时先执行环境 Apple 授权，再用已确认工程/scheme 本地 Simulator 签名 `CODE_SIGNING_ALLOWED=YES CODE_SIGN_IDENTITY=-`，由 Xcode 生成 `Simulated.xcent`。此前 unsigned Simulator 包可打开却因 Keychain `-34018` 无法创建会话；手工给 `.app` 补 codesign 不能代替完整链接与权限生成。

## 页面线索

下表不是用户已选择的页面，只帮助定位后续给定清单：

| 页面 | accessibility ID | 额外内容条件 |
| --- | --- | --- |
| Discover | `discover-screen`, `discover-scroll-viewport`, `discover-search` | 真实书卡/书名加载完成 |
| Library | `library-screen` | 指定书架/空态/通知状态 |
| Me | `me-screen` | 所需账户状态加载完成 |
| 书籍详情 | `story-detail-screen` | 指定书名与封面/控件 |
| Reader | `reader-screen`, `reader-persistent-title` | 真实正文、引导已关闭、未遮黑 |

`app-bootstrap-error`、`launch-screen` 可辅助排除错误/启动画面；没有统一内容 ready ID，不只等容器就截图。

从 [配置模板](amberia-config.json) 复制后填入用户要求的 `pages`。空数组有意保留；用户尚未选页面时不运行批次。

## 动态计数的就绪条件

`L10n.storyCount` 等格式化计数优先使用包内 `Localizable.stringsdict` 的复数形式，不能只读同名 `.strings`。例如当前日文真实计数为 `%ld 作品`，普通 strings 中同 key 是 `%ld ストーリー`。生成非零计数 `label_regex` 时从实际 stringsdict 的 one/two/few/many/other 提取、转义并保留正整数条件，再以真实 UI 核对。
