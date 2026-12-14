# macOS 截图 Connector

外部系统按平台、包名绑定截图节点，提交平台、包名、截图要求和 target 数组。中心创建任务并返回 jobId，之后保存、节点执行和结果通知都使用该 ID，调用方无需传入。Mac 上的 Connector 为每个任务开启独立的 Codex Goal 会话。Codex 自行发现项目、准备模拟器和操作 App，并在同一会话中调用 Connector 提供的校验、截图和回传工具。节点将 PNG 直接上传 OSS，中心保存目标与图片地址的对应关系；任务结束后中心按 Studio capture-v1 协议回传完整结果；通知独立于截图状态。

## 创建节点

管理员在 HTTPS 配置页解锁，打开「截图 Connector 部署」，可新建或选择截图节点并下载该节点的 macOS Apple Silicon（arm64）部署 ZIP。也可通过现有接口创建，省略 `kind` 时仍创建商店 Connector。

```http
POST /v1/connectors
Authorization: Bearer ADMIN_TOKEN
Content-Type: application/json

{"name":"截图 Mac","kind":"screenshot"}
```

管理员也可通过 HTTPS 调用 `GET /v1/connectors/{connectorId}/screenshot-installer` 下载部署 ZIP。ZIP 内包含 worker、启动脚本、公开 CA、说明和带当前节点 Token 的 `connector.json`，请私下交给对应的 Mac。

从程序 `0.2.0` 起，节点在连接中心时上报程序版本，后台显示当前版本、最新版本及是否需要升级。离线保留最后确认版本；旧程序未上报时显示未知，需要先升级一次。以后程序、依赖或安装脚本有变化必须提升程序版本，构建流程会阻止沿用旧号。这里的程序版本与下方自动更新的 Skill 整包 SHA 版本分别管理。

已有和新发放的接入 Token 均可调用全部启用的截图节点。接入系统用同一枚 Token 调用商店和截图接口，并用发起任务的 Token 查询任务状态。通用商店 Token 无法派截图任务。 [接入凭据管理](connector-setup.md)

## 截图 Skill 自动更新

在中心后台「截图 Skill · 自动更新」上传完整技能 ZIP，包括 SKILL.md、脚本、参考资料和 agents 配置。发布前校验结构和大小，版本采用整包 SHA-256，支持切回历史版本。已有截图节点需先安装一次支持 Skill 的新版程序；之后发布 Skill 无需重新安装或重启节点。

每次领取任务时，中心在同一事务中固定最新 Skill 版本。节点先校验缓存；发现新版本则从中心下载、验证摘要并原子切换，再为本任务准备独立 `.agents/skills`。Codex 原生技能列表必须能找到准确名称和路径且已启用，任务才会通过原生 Skill 输入开始，外部原始提示词保持不变。下载、校验或加载失败会明确上报，不静默使用旧版或跳过技能。

运行中的任务继续使用原版本，后续任务才使用更新版本。节点日志记录技能名、版本、SHA、缓存命中与加载错误；任务查询的 `skill` 可核对中心指定版本。中心已发布 Skill 时，旧节点会收到 `screenshot_skill_upgrade_required`，需要先升级一次。新能力不修改全局 Codex 配置或电脑上其他 Skills。

任务按原 target 顺序遍历：首轮每个目标总共最多尝试两次，成功就继续；两次仍无法截图或满足画面要求时，记录原因并暂缓，继续下一个目标。所有目标走完后，再按原顺序修复和补拍欠项；无法修复或执行预算耗尽时才结束为失败。暂缓不删除目标，也不算成功。未知上传／撤销／最终提交仍必须先确认；整单最终提交和回传规则保持。此流程由中心分发的 Skill 指导 Codex 执行，无需更新节点程序，新领取任务自动使用新 Skill。

截图操作以用户要求的目标画面为边界，适用于所有页面：可关闭的非目标弹层优先关闭，画面满足要求即采集并继续，不把无关功能或可选数据检查变成前置条件。只修复实际阻碍目标导航、真实内容加载或明确画面要求的故障；明确要求的功能状态仍需真实达到。此规则随中心 Skill 分发，无需升级节点；运行中任务继续使用其已固定的 Skill 版本。

Skill 默认执行[完整图文内容审核](../packaging/screenshot-skill/references/store-content-review.md)：所有可见封面、背景、卡片、播放器及标题、简介、正文均检查，排除裸露、性暗示、过度亲密／亲吻、暴力、霸凌和明显违法犯罪内容，并检查隐私与误导宣传。该项目保守标准不需要调用方在每次提示词里重复声明；不合格通过真实 UI 换内容重拍，不裁切、打码、改字或修改线上源数据。两次首轮、延后补拍和交付确认保持。

截图项目与实际运行的 App 必须使用线上正式环境，核对配置与目标页实际请求 API host，相关 H5／远程配置也核对；不能仅凭 Release 名称判断，不能用测试、预发、开发或 Mock 替代。无法确认时保留具体缺口并按原流程处理，不扩大成无关功能测试。这两项随中心 Skill 更新，新领取任务自动使用，节点程序与三个组件版本不变，无需重新安装；运行中任务继续使用已固定的旧 Skill。

### iPhone Duo 双屏扩展

沿用 `platform=ios`、`target[].device=foldable`，可选 `target[].screen=inner|outer`；省略或 null 则内外屏都截，指定则只采对应屏。其他设备忽略 screen。中心0.1.13按选择展开独立目标，展开后最多256张实际图片（全双屏最多128项、全单屏最多256项）。节点领取仍是原三字段 target，通过 prompt 的中心映射确认每个索引对应的屏幕；已支持多目标和 Skill 自动更新的节点无需重新安装或重启。商店和截图节点版本不变。Skill 发布后新领取任务固定新版，正在运行的任务继续使用原版。

默认同一页、同一语言内外屏都采集：内屏完全展开横屏，外屏关闭竖屏，两张图分别保留、审阅和上传。查询 target、图片 result.target 以及 Studio 回传 items 对 Duo 增加 `screen: "inner" | "outer"`。外部按 `(slot,language,screen)` 区分并在 POST 响应及 GET 核对结果中原样返回 screen；普通设备省略 screen、保持原格式。不能复用同一索引覆盖另一屏或只回传单屏称为完成。

Mac 仍需支持 Duo 的 Xcode 27.1+ 与兼容的 iOS 27.1+ runtime。Codex 按 Skill 准备设备并核对实际输出，不用普通 iPhone／iPad 冒充，不裁切或缩放原图。Skill 包校验及热更新验证不等同于真实 Duo 模拟器截图已经通过；真实设备链路应在具备环境的 Mac 上确认。

## 外部对接文档


截图节点列表、按包名绑定、触发和查询任务的唯一对接说明已合并到 [中心统一接口文档](store-api.md#截图节点与截图任务https)。触发只传 platform、bundleIdentifier、prompt 和 target 数组，响应返回中心生成的 jobId；查询仅作排障备用。本页仅保留实体 Mac 部署运维说明。中心保留 prompt 原文，通过 get_capture_task 提供 jobId、应用身份与目标；本轮协议 3 及 Skill 能力需安装最新截图节点程序。

## 在实体 Mac 上运行

从截图节点 `0.2.10` 起，Codex 可按任务需要修改项目源码、依赖和构建配置，保护不相关的用户改动。构建、安装、启动或命令失败后，在同一 Goal 中分析诊断、修复并重试，再继续原截图目标；一次失败不会作为终止理由。只有实际恢复仍无法继续，或动态执行预算耗尽，才结束为失败。修复必须保留真实 App 行为和画面要求。中心发布的截图 Skill 同步说明此流程；节点需要升级至 `0.2.10`，才能去掉旧程序内置的源码只读指令。

截图节点 `0.2.11` 将 Codex App Server 单条 JSONL 消息上限由 1 MiB 提高至 64 MiB。构建输出等较大消息不会再因旧限制截断并误报 `codex_goal_stream_closed`。仍使用原执行预算；真正超过 64 MiB 时日志记录 `codex_message_too_large`，通过既有失败协议回传明确的超限原因，不新增外部错误码或修改中心／商店节点。

将部署 ZIP 解压到 Mac 的私密目录并限制目录访问，将 `connector.json` 设为 `0600`。在这台 Mac 上提前准备专用账号、项目、Codex 登录和可用的模拟器。Codex 根据任务在本机查找项目，访问范围由其本机权限配置决定。Android 的 ADB 服务使用默认本地端口，由部署方启动。Connector 优先使用可选的 `adbPath`，其次查找 Android SDK 和 `PATH` 中的 `adb`。

```json
{
  "kind": "screenshot",
  "connectorId": "11111111-1111-4111-8111-111111111111",
  "token": "NODE_TOKEN_FROM_INSTALLATION",
  "messageKey": "MESSAGE_KEY_FROM_INSTALLATION",
  "serverUrl": "https://store-api.example.com/store-api"
}
```

使用私有 CA 时，通过 `caFile` 指向该 CA 文件。Rust Connector 从安装账号的 `PATH` 找到 Codex CLI，沿用该账号的登录和用户配置。截图 Goal 在 App Server 的 `thread/start` 显式设置 `sandbox:"danger-full-access"`、`approvalPolicy:"never"`，首轮 `turn/start` 同时设置 `sandboxPolicy:{"type":"dangerFullAccess"}`、`approvalPolicy:"never"`；后续 Goal 轮次继承该策略。Codex 可以按部署账号的操作系统权限管理临时目录以外的项目、开发工具与模拟器，无需自定义权限 profile 或修改全局 Codex 配置。该设置不替代 macOS 隐私授权或管理员 requirements 限制。特殊安装可通过 `codexPath` 或 `codexHome` 指定绝对路径。任务的私有临时目录仍用于存放产物，完成、失败或正常停止时清理。[App Server 协议](https://learn.chatgpt.com/docs/app-server#turns)

需要支持 Goal 和 App Server 动态工具的 Codex CLI，已验证 0.139.0 的初始化协议。Connector 为该进程启用 Goal。Codex 自行决定复用、创建或启动模拟器，以及是否构建、安装和启动 App。会话先调用 `get_capture_task` 读取 jobId、应用与 target；`validate_simulator` 检查所选设备，`capture_screenshot` 按 targetIndex 截取该设备并返回 screenshotId，`upload_screenshot` 用相同 targetIndex 上传这张图。可恢复的工具失败会返回给当前 Goal，Codex 可以修复后重试。每张图确认后继续下一个目标，复核任务还需在全部图片合格后调用 finish_capture_task 最终确认，Goal 才完成；旧协议保持最后一张上传确认后自动完成。[OpenAI Docs](https://learn.chatgpt.com/docs/app-server)

将解压目录移到截图账号的 `~/Library/Application Support/` 下，填好配置并设好文件权限后，在该目录执行安装。安装脚本会请求管理员授权，将节点注册为系统 LaunchDaemon，并以截图账号立即启动。开机后服务自动运行，无需保持终端打开。

```sh
chmod 700 .
chmod 600 connector.json
sh ./install.sh
```

启动后，截图节点和商店节点一样主动建立加密 WSS 长连接。中心入队后实时发出任务通知，断线重连后节点会重新检查队列。后台「截图 Connector 部署」的节点下拉框显示连接状态，可点「刷新连接状态」。实际截图仍要求本机对应模拟器可用。

升级已有节点时，把同一节点新版 ZIP 中的 `screenshot-connector`、`run.sh`、`install.sh`、`update-trust.json` 和 `testflying-prod-ca.crt` 覆盖到原安装目录，保留原来的 `connector.json`，再运行 `sh ./install.sh` 重启服务。

### 程序后台升级（0.2.12）

旧截图节点先手动安装一次完整新版包，以加入节点专属的升级信任文件和 `updater/bootstrap` 稳定更新器。之后在中心「节点管理 → 节点升级 → 截图节点」点击升级，无需反复下载完整安装包。发布新版本本身不会触发升级；批次只包含点击时在线且启用的截图节点，离线节点不会后来自动加入。

升级期间中心暂停该节点接新单，当前 Codex 任务与图片上传继续完成。更新器校验签名、节点身份、版本、大小、摘要及 arm64 程序后，在空闲时替换原路径的工作程序，以原账号重启；中心确认目标版本重新连接后才显示成功并删除旧程序。失败恢复旧程序，未知或无归属文件不会被清理。配置、项目、日志、Skill、安装路径、运行账号和 launchd 配置保留；状态及错误码可在升级抽屉查看，本机 `connector.log` 记录 `upgrade.state`。

自动升级只替换工作程序，稳定 bootstrap 协议变化仍需手工安装。权限是否沿用由 macOS 判断，没有稳定 Developer ID 时仍可能要求重新授权；此功能不会绕过系统权限。手动安装、权限操作及真实 Mac 后台升级仍应在对应机器确认，中心发布不会远程替你批准权限。

### 文件夹授权与自动拉起（0.2.5）

本机交互式终端执行安装时，会打开 Finder 定位当前安装目录中的 `screenshot-connector`，并打开「系统设置 → 隐私与安全性 → 完全磁盘访问」。点击“+”，用 Command+Shift+G 输入安装器打印的完整程序路径，添加并开启；系统提供文件夹选择时也可只授权项目需要的目录。完成后回到终端按回车，再进行服务安装或重启。Codex 的完整访问模式不能替代 macOS 这一层授权。

已经安装的节点可以单独补授权：

```sh
sh ./install.sh --permissions
```

确认完成后，脚本请求该节点优雅退出，`launchd` 的 `KeepAlive` 会在退出后自动拉起；系统授权窗口要求当前程序退出时也由同一机制恢复。`RunAtLoad` 保持开机自启动，不需要重启电脑。已经手动授权，只需重启服务时运行 `sh ./install.sh --restart`；未安装的节点不会被这个命令隐式安装。

SSH 远程执行、无本机 GUI 会话或无交互终端时，普通安装只打印手工授权步骤并保留无人值守安装行为；单独执行 `--permissions` 只显示步骤，不打开窗口或重启。交互引导被取消或输入结束时，不安装或重启服务。脚本不会自动批准、读取隐私目录检测授权、修改 TCC 或重置既有权限，也不会申请摄像头、麦克风等无关权限；终端确认只是用户声明完成，实际授权以系统设置为准。后台服务不会弹出授权引导。

当前没有稳定的 Developer ID 签名，升级可能要求重新授权。若旧条目已开启仍拒绝访问，移除旧条目、重新添加当前的 `screenshot-connector` 并开启，然后重启服务；不保证升级后自动保留授权。只手动运行 `run.sh` 的进程没有 `launchd` 自动拉起能力。[Apple 文件访问设置](https://support.apple.com/en-lk/guide/mac-help/mchl211c911f/mac)、[程序身份与系统权限](https://developer.apple.com/forums/thread/678819)。

在安装目录执行 `tail -F connector.log` 即可查看后台日志。按 jobId 查找 `job_claimed`、`codex_goal_started`、`simulator_unavailable`、`image_ready` 或 `result_rejected`，可定位执行阶段。完整提示词用 JSON 字符串保存在领单记录中。日志只保存在 Mac 上，文件权限为 `0600`。服务启动时和运行期间每分钟清理超过 24 小时的记录。原生 Goal 会话历史由安装账号的 Codex 管理。

节点收到通知后通过 `POST /v1/connectors/{id}/screenshot-jobs/claim` 并带 X-Screenshot-Protocol: 3 领取任务，空队列返回 204。执行失败通过 `POST /v1/connectors/{id}/screenshot-jobs/{jobId}/failure` 报告。截图后通过 POST /v1/connectors/{id}/screenshot-jobs/{jobId}/upload-ticket 获取短时上传地址，直接 PUT PNG 到 OSS，再 POST 同一路径下的 complete 确认结果。两次请求均传 targetIndex（从 0 开始）；jobId 与触发响应中的 UUID 相同。图片最大 16 MiB。中心接口要求节点 Bearer Token 和 X-Screenshot-Lease；OSS 请求只携带短时签名及绑定的图片元数据。任务超时后需要由外部显式决定是否创建新任务。

## 上传候选图复核与重拍（0.2.6）

中心和节点都支持复核协议时，Codex 的 `get_capture_task` 返回 `requiresFinalization:true`、当前未上传截图和已上传截图的 ID。每张上传确认后仍可复核；调用 `discard_screenshot`（截图 ID 与 `targetIndex`）可丢弃本地未上传图或确认上传的候选图，然后重拍同一目标。上传状态未知时先重试同一截图确认；撤销状态未知时先重试同一撤销，不能直接换图。丢弃会将旧图移出任务结果，OSS 旧文件暂保留，新图使用新链接。

全部候选图合格后，Codex 调用 `finish_capture_task({})` 最终提交，中心才完成任务和回传；最后一张上传本身不会结束复核任务。提交响应未知时只重试提交，不能再改图；提交成功后和历史完成任务均不支持重拍。任务在提交前失败时，查询保留候选图便于排障，但回调不包含未确认图片。旧节点／旧中心保持原完成方式，原执行预算不因重拍延长。此能力需要截图 Mac 升级至 0.2.6；外部请求字段不变。

## OSS 与外部通知配置

在中心后台「截图上传与结果通知」保存 OSS 和外部通知配置。OSS 凭据加密保存在中心，节点部署包中不包含 AccessKey。截图节点通过中心获取绑定任务、租约与图片摘要的短时 PUT 地址，将原始 PNG 直接上传至 OSS，再通知中心读取对象元数据验证并记录结果。中心不接收该链路图片字节，也不落盘保存图片。OSS 配置缺失不拦截截图执行，在实际上传阶段返回 screenshot_oss_not_configured。

填写 Studio 完整 HTTP 或 HTTPS `/api/hooks/captures` 地址和独立 Bearer Token；中心在任务结束后 POST 完整结果，必要时 GET 同路径后追加 jobId 对账。缺少地址或 Token 为 not_configured，不阻止截图执行；通知状态通过 result.notificationStatus 查看，失败只重试回传、不重新执行采集。图片使用公开 HTTPS PNG 直链，路径为 store-studio/materials/图片ID前两位/32位图片ID.png，不含 jobId。没有主题参数，一单只使用一种设备；多页面、多语言仍支持。完整回传格式与重试规则见统一文档。

本轮需在截图 Mac 重新安装最新 arm64 部署包以升级程序，沿用原节点身份和 Codex 环境。旧程序（包括此前协议 2）不能领取协议 3 的新任务，返回 screenshot_connector_upgrade_required 且任务保留在队列；旧 PNG 回传入口在 OSS 启用后也返回该错误。完整配置 API、公开直链和外部接口见[中心统一文档](store-api.md#截图节点与截图任务https)。
