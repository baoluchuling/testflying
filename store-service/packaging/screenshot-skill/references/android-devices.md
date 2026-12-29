# 指定 Android 模拟器

Android 截图默认使用以下专用设备；这同时约束设备身份、系统和原始截图尺寸。手机和平板均使用真实竖屏布局。用户明确指定其他设备时才更改本轮矩阵。iOS 设备与流程不受此配置影响。

| 目标 | 固定 AVD 名称 | SDK 硬件 profile / `hw.device.name` | 原始 PNG（宽 × 高） | density | 截图方向 |
| --- | --- | --- | --- | --- | --- |
| `android/phone` | `screenshots_pixel_10_pro_xl_api37_2` | `pixel_10_pro_xl`（Pixel 10 Pro XL） | 1344 × 2992 | 480 dpi | portrait |
| `android/tablet` | `screenshots_pixel_tablet_api37_2_portrait` | `pixel_tablet`（Pixel Tablet） | 1600 × 2560 | 320 dpi | portrait |

两者均使用 `system-images;android-37.2;google_apis_ps16k;arm64-v8a`（Android 17 QPR2 / API 37.2 / Google APIs / 16 KB page size）。这是 Apple Silicon 截图节点配置，不使用 Beta、Canary 或自动漂移的最新版本。本机只有旧镜像时安装该正式镜像，不能静默复用 Pixel 7、API 34 或旧横屏平板 AVD。其他主机架构需要对应镜像时，先记录架构差异，保持机型、API、分辨率、density 与方向约定。

该镜像使用 16 KB 内存页。安装后核对设备 `getconf PAGE_SIZE`，并实际启动已确认 APK；若原生库或其他依赖不兼容，应记录真实安装/启动错误并报告受阻。不能以回退旧系统、替换其他 APK 或修改 App 源码的方式隐藏兼容性问题。只有任务另行授权构建或替代配置时才按该授权处理。

## 查找和创建

从实际 Android SDK 解析 `sdkmanager`、`avdmanager`、`emulator` 和 `adb` 的绝对路径，不依赖历史路径。先运行 `avdmanager list device` 和 `emulator -list-avds`，确认 `pixel_10_pro_xl`、`pixel_tablet` 定义和已有专用 AVD。缺少 profile、API 37.2 镜像索引或兼容的模拟器时，补齐正式 SDK 工具；不回退旧机型或预览镜像。

缺镜像时安装上面的系统镜像。以下变量必须绑定到本机实际工具；仅对不存在的专用 AVD 创建，不传 `--force` 覆盖已有设备：

```bash
"$SDKMANAGER" 'system-images;android-37.2;google_apis_ps16k;arm64-v8a'
"$AVDMANAGER" create avd --name screenshots_pixel_10_pro_xl_api37_2 \
  --package 'system-images;android-37.2;google_apis_ps16k;arm64-v8a' --device pixel_10_pro_xl
"$AVDMANAGER" create avd --name screenshots_pixel_tablet_api37_2_portrait \
  --package 'system-images;android-37.2;google_apis_ps16k;arm64-v8a' --device pixel_tablet
```

创建提示自定义硬件 profile 时选 `no`，保留官方 SDK profile。用 AVD 的 `.ini` 路径定位 `config.ini`，兼容 `ANDROID_AVD_HOME`：

- 手机：`hw.device.name=pixel_10_pro_xl`、`hw.lcd.width=1344`、`hw.lcd.height=2992`、`hw.lcd.density=480`、`hw.initialOrientation=portrait`。480 dpi 对应官方 profile 的 `xxhdpi`，不是实物屏幕的 486 PPI。
- 平板：`hw.device.name=pixel_tablet`、`hw.lcd.width=2560`、`hw.lcd.height=1600`、`hw.lcd.density=320`、`hw.initialOrientation=portrait`。面板参数保留官方自然横屏的 2560 × 1600；通过实际设备旋转获得 1600 × 2560 竖屏截图，不交换面板宽高或修改 `wm size`。
- 两者均核对 `image.sysdir.1=system-images/android-37.2/google_apis_ps16k/arm64-v8a/`、`abi.type=arm64-v8a` 和镜像 tag `google_apis_ps16k`。Android 17 AVD 至少分配 4096 MB RAM；按主机资源串行运行，不为凑并发降低到最低要求以下。

仅在专用 AVD 停止后调整必要字段。同名但身份或镜像不匹配时保留原配置并处理冲突；不把改名当作迁移，也不覆盖正在执行其他任务的设备。

## 启动和绑定

每次按固定名称启动目标，修改配置后冷启动防止恢复旧快照。设备按任务串行使用：

```bash
"$EMULATOR" -avd screenshots_pixel_10_pro_xl_api37_2 -no-snapshot-load
# 平板目标单独启动：
"$EMULATOR" -avd screenshots_pixel_tablet_api37_2_portrait -no-snapshot-load
```

从 `adb devices -l` 取得当前真实 serial，逐个用 `adb -s <serial> emu avd name` 对应固定 AVD 名称。不得预设 `emulator-5554`，不得直接选第一个在线设备。等待 `sys.boot_completed=1` 后再安装、切语言和导航；系统语言重启后重新核对绑定和实际方向。

## 每轮采集前检查

保存 AVD 名称、profile、镜像、serial 和以下实际结果到本轮设备记录：

- `adb -s <serial> emu avd name`：对应本轮固定 AVD。
- `getprop ro.build.version.release`、`getprop ro.build.version.sdk`、`getprop ro.build.version.sdk_full` 和 `getprop ro.product.cpu.abi`：确认 Android 17 / API 37.2 / `arm64-v8a`。基础 SDK 值 `37` 本身不能证明 minor release 为 37.2；同时核对镜像 `package.xml` 的 API/minor 元数据及实际 build ID。系统属性缺失时保留原始结果，用正式镜像元数据和实际构建对应关系补证，不伪造字段。
- `adb -s <serial> shell wm size` 和 `wm density`：物理面板和 density 匹配上表及配置说明。检查并清理专用设备上遗留的显示覆盖；不能仅通过 `wm size` 把其他设备伪装成指定机型。平板的物理面板可报告 2560 × 1600，最终截图应为 1600 × 2560。
- 用原生设备控制旋转并锁定竖屏，再通过新鲜 UI/显示配置和 PNG 核对。Pixel Tablet 的自然方向是横屏，不能照搬手机的旋转编号；语言重启后、App 启动后和进入每个页面后都核对方向。若 App 自身锁定横屏而无法得到真实竖屏布局，记录目标受阻，不旋转、裁切或缩放 PNG 充数。
- 读取同一 serial 的原始 `adb exec-out screencap -p` PNG IHDR：手机为 1344 × 2992，平板为 1600 × 2560。平板还须用实际配置（如 `dumpsys activity` 的 `sw` 至少 600dp）确认仍是平板布局。

任何设备身份、系统、尺寸、density、方向或布局检查失败时，先准备正确 AVD，再进入采集；不能改输出目录或改预期尺寸绕过失败。截图助手使用手机 `--expected-size 1344x2992`、平板 `--expected-size 1600x2560`，逐张校验原始 PNG。原图用作真实 UI 素材，不强制改成 1080 × 1920 等商店成品画布。

参数依据：[Android 官方 AVD 文档](https://developer.android.com/studio/run/managing-avds)、[官方设备 profile 定义](https://android.googlesource.com/platform/tools/base/+/mirror-goog-studio-main/sdklib/src/main/resources/com/android/sdklib/devices/nexus.xml)、[Android 17 模拟器准备](https://developer.android.com/about/versions/17/get)、[模拟器系统要求和版本说明](https://developer.android.com/studio/releases/emulator)。正式执行时核对实际安装 SDK 中的同名 profile 和镜像元数据；只在实际截图任务中准备设备，修改或导出 Skill 本身不启动模拟器、不安装 App。
