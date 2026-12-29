# Android 手机与平板

## 环境及设备准备

先查可用的 Android SDK/platform-tools、Java、已有 AVD 与安装包。缺失时主动补齐并验证；不要仅因没有 adb 就结束。只有需要构建才补对应 Gradle/JDK/SDK/NDK，不为已有 APK 的截图任务重新构建。按 [指定 Android 模拟器](android-devices.md) 准备手机 Pixel 10 Pro XL（AVD `screenshots_pixel_10_pro_xl_api37_2`，1344 × 2992 竖屏，480 dpi）和平板 Pixel Tablet（AVD `screenshots_pixel_tablet_api37_2_portrait`，1600 × 2560 竖屏，320 dpi）；两者均为 Android 17 QPR2 / API 37.2 / Google APIs 16 KB / arm64-v8a。只有实际 AVD 名称、硬件 profile、镜像及显示配置全部匹配才复用，否则创建指定 AVD。镜像页大小与 APK 原生库的兼容性、设备方向及平板布局检查按设备文档执行。明确 serial、AVD/型号、系统版本、物理尺寸和 density；手机与平板分别记录，不能只改输出目录名称冒充设备变化。用户明确指定其他设备时才更新任务矩阵中的设备约定。

使用 `adb -s <serial> ...`，不要依赖“唯一在线设备”的偶然状态。先解决 offline/unauthorized 连接；需要人工确认的物理设备授权或账号无法代取时才明确阻塞。启动 AVD、修改语言、安装及清理前遵循已有授权与工作区规则。

用户要求每次重装时，从已确认 APK 卸载重装；语言切换先在目标设备配置相应系统语言并按要求重新启动，再启动 App，确认实际 UI/内容语言。安装后记录 APK SHA、实际包名、versionName/versionCode、来源 SHA（未知写 `unknown`）及安装时间。安装记录必须来自真实安装和包核对，不能为通过脚本手填虚假身份。

## 导航和就绪

通过当前 UIAutomator/原生 UI 树或原始屏幕观察导航，使用实际 bounds；页面变化后更新定位。标题文字存在不等于点击成功，命令返回成功不等于页面已切换。原生底部返回、横向轮播和下拉刷新按实际页面验证，不套旧坐标。没有稳定语义时使用当前真实 frame 和原生触摸。

进入目标页面后确认正确页面和真实内容就绪，排除错误、loading、引导和登录弹层。然后使用助手捕获，默认额外等待 2 秒；特定页面可用更长等待。助手只检查设备在线、包存在、前台包和安装收据字段匹配；**它不独立验证系统语言、实际安装 APK 字节或就绪状态**，这些由执行者先核对并留证。

## 原始截图助手

`python3 "$SKILL_DIR/scripts/android_screenshots.py" --help`。

```bash
python3 "$SKILL_DIR/scripts/android_screenshots.py" capture \
  --adb "$ADB" --serial "$SERIAL" --form-factor phone \
  --language en --page 01-discover --package-id "$PACKAGE_ID" \
  --expected-size 1344x2992 --install-evidence "$INSTALL_RECEIPT" \
  --settle-seconds 2 --output "$RUN_DIR"
```

所有变量从本轮实际记录取得；平板用 `--form-factor tablet --expected-size 1600x2560`，手机用 `--form-factor phone --expected-size 1344x2992`，两者采集前都确认 App 实际采用竖屏布局。若任务明确指定其他规格，先更新本轮矩阵与预期尺寸。助手没有任意 shell 步骤、安装或导航能力，不能以此命令代替真实 UI 操作。`--settle-seconds` 默认 2，接受 2…120 秒，每张和补拍均在前置核对后紧邻截图等待；按字节保存 `adb exec-out screencap -p`，不缩放或改图。

安装收据 JSON 必需字段，均为字符串：

```json
{
  "serial": "本轮明确的serial",
  "packageId": "实际安装包名",
  "sourceSHA": "完整40位GitSHA或unknown",
  "version": "实际versionName",
  "build": "实际versionCode",
  "packageSHA256": "已核对APK的64位SHA256",
  "installedAt": "带时区的ISO8601真实安装时间"
}
```

输出 `android/{phone|tablet}/{language}/{page}.png` 与 `.capture.json` 冻结基线，标记 collected/visual pending。它会拒绝覆盖原图：补拍前把旧 PNG 与 sidecar 一起移到该轮过程目录的 `superseded/`，保留其路径与失败原因，再重新采集原目标；不要修改冻结 sidecar 的 SHA 来接受新图。

全部采集后：

```bash
python3 "$SKILL_DIR/scripts/android_screenshots.py" validate --output "$RUN_DIR"
```

集中检查原图的 PNG 签名、chunk CRC、尺寸、采集 SHA 与安装身份字段一致性；Pillow 可用时再完整解码，未解码则明确 Not Run。它不验证全任务矩阵完整，也不批准封面/语言/画面，只输出已有 Android 图的文件校验记录。完整分母与视觉检查由 [matrix.md](matrix.md) 和 [review-and-retake.md](review-and-retake.md) 负责。

封面空白、骨架、破图、加载失败或不对应必须补拍。截图黑屏或受截图保护时先查当前包与实际保护策略，使用已授权且同源的可截图配置；不要拼接画面、移除保护或拿其他平台图替代。真实限制无法排除时记缺口。

本导出副本的助手有离线契约测试；导出时没有恢复 Android 设备截图，也不以离线测试宣称真机运行验收。
