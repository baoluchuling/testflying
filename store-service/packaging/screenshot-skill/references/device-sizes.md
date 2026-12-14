# 本次任务设备与原图尺寸

以下为本 Skill 的采集预设（宽 × 高），只执行用户选择的设备。普通 iPhone / iPad、安卓手机 / 平板保持竖屏；iPhone Duo 按内外屏和姿态单独选择。普通 iOS 使用指定机型与 27 系列系统；Duo 需要支持该机型的 iOS 27.1 或更新正式 runtime；安卓手机 / 平板使用 Android 17 QPR2（API 37.2）正式镜像。这些是原始 UI 素材预设，不宣称覆盖所有商店上传尺寸，也不要求与最终合成图画布相同。

| 平台/设备 | 机型或类型 | 系统配置 | 原始 PNG 像素 | 布局参照 |
| --- | --- | --- | --- | --- |
| ios/iphone | iPhone 18 Pro Max；Simulator `screenshots_iphone_18_pro_max_ios27` | iOS 27.x Simulator | 1320 × 2868 | 竖屏，440 × 956 points，3× |
| ios/ipad | iPad Pro 13 英寸（M5）；Simulator `screenshots_ipad_pro_13_m5_ipados27` | iPadOS 27.x（CoreSimulator 的 iOS 27.x runtime） | 2064 × 2752 | 竖屏，1032 × 1376 points，2× |
| ios/foldable | iPhone Duo；核对实际 device type 与 UDID | 支持 Duo 的 Xcode 27.1+、iOS 27.1+ 正式 runtime | 读取各显示屏原始 PNG IHDR；商店内屏接受 2007 × 2853／2853 × 2007，外屏接受 1398 × 2034／2034 × 1398，不能把上传规格冒充实际采集结果 | 同一页、同一语言两屏都采集：内屏完全展开横屏，外屏关闭竖屏；明确其他方向则按任务；分别保留和交付 |
| android/phone | Pixel 10 Pro XL；AVD `screenshots_pixel_10_pro_xl_api37_2`；profile `pixel_10_pro_xl` | Android 17 QPR2 / API 37.2 / Google APIs 16 KB / arm64-v8a | 1344 × 2992 | 竖屏，density 480 dpi（官方 profile 的 xxhdpi） |
| android/tablet | Pixel Tablet；AVD `screenshots_pixel_tablet_api37_2_portrait`；profile `pixel_tablet` | Android 17 QPR2 / API 37.2 / Google APIs 16 KB / arm64-v8a | 1600 × 2560 | 竖屏，density 320 dpi |

普通 iPhone / iPad 的创建、启动和复用检查见 [iOS 工具与设备准备](ios.md)；Duo 改读 [iPhone Duo](iphone-duo.md)，不继承普通手机的固定型号、竖屏或尺寸。Android 的创建、启动和复用检查见 [指定 Android 模拟器](android-devices.md)。缺少指定设备或 runtime 时补齐环境，不能把旧设备改名、调整窗口或修改 PNG 当作指定机型。

Pixel Tablet 的硬件自然方向仍是横屏（2560 × 1600）；保留官方 profile 的物理面板参数，让系统和 App 实际旋转到竖屏后输出 1600 × 2560，不能交换面板参数或旋转 PNG 冒充竖屏布局。

每轮记录实际 UDID/serial、AVD/设备类型、系统/runtime、原生显示尺寸、方向和 Android density；Duo 还记录内外屏及姿态。最终读取原始 PNG IHDR 确认尺寸。Android 助手需要显式 `--expected-size`；iOS runner 的结构检查不独立证明符合本表。现有 runner 没有 foldable 设备枚举时，Duo 使用 Connector 的实际截图工具与真实 UI 导航，不改原 target 去套旧 runner。

原图尺寸不符时先核对设备、姿态、方向及截图入口，处理后重新采集；不对 PNG 拉伸、裁切或缩放凑尺寸。实际配置与表中预设不同且用户明确选择其他规格时，记录本轮矩阵与实际尺寸，不把历史截图或商店上传规格当作当前原图证据。
