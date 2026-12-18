# 绿玩变异工具箱

Windows 11 桌面工具，提供拾取、战斗、飞行、悬浮窗和在线更新设置。

## 构建

安装 Rust stable MSVC 工具链、Visual Studio 的「使用 C++ 的桌面开发」组件和 Windows SDK。在 x64 开发者 PowerShell 中运行以下命令。

```powershell
rustup toolchain install stable-x86_64-pc-windows-msvc
.\test.ps1
cargo +stable-x86_64-pc-windows-msvc build --release --locked
```

测试脚本只修改临时测试副本的权限清单，普通用户即可运行。若终端找不到 Windows SDK 的 `mt.exe`，可通过 `-ManifestTool` 参数指定完整路径。正式版保留管理员权限提示。

构建产物位于 `target/release/game-macro.exe`，版本号取自 `Cargo.toml`。GitHub Release 附件命名为 `LvwanToolbox-v<版本号>.exe`。

## 屏幕准心

在「设置」中选择目标窗口，再打开「屏幕准心」。准心独立于热键和功能悬浮窗，仅在目标应用位于前台时显示。准心对齐窗口客户区中心，自动排除系统标题栏和边框，支持鼠标穿透。

十字和圆点可调整大小、颜色和不透明度。PNG 模式保留透明背景与原图颜色，支持 1%～200% 等比缩放，100% 为原图大小，按图片画布中心对齐。原图宽高各不超过 2048 像素。设置会记住图片路径，移动文件后请重新选择。

## 切枪测试版

在「战斗 → 循环切枪」设置独立热键和 2～7 个主键盘枪位，选中已占用的枪位会交换顺序。每按一次热键模拟一次左键射击，松开模拟左键后等待设定的时间（默认 150 ms），再选下一把枪。可开启按住热键自动攻击并循环切枪，并设置每次完成切换后的冷却时间。

普通左键不触发切枪。手动点左键、切出游戏、检测到 Windows 光标显示或使用其他攻击功能时，会取消待执行的切换，下次从第一把开始。游戏自绘光标可能无法识别，打开背包时请使用普通左键。工具箱按设定顺序发送按键，无法读取游戏中实际装备的武器。空格飞行时仍会正常自动开火。

在项目根目录运行以下命令。单独的构建目录会保留原来的正式版产物。

```powershell
.\test.ps1 -InputTest
cargo +stable-x86_64-pc-windows-msvc build --release --locked --features input-test --target-dir target/input-test
```

完全退出旧版后打开 `target/input-test/release/game-macro.exe`。测试版与正式版共用配置，启动时跳过快捷方式、旧版清理和在线更新检查。建议保持原有热键与动作延迟不变，便于比较。

启动热键后，在「设置 → 输入诊断」可复制本机日志路径。日志按本地时间每 250 ms 汇总各项达到 50 ms 的峰值，不保存按键内容或鼠标坐标。线程超时已扣除正常等待，回调耗时包含后续钩子，动作延后是相对计划执行时间的偏差。单个日志达到 1 MiB 后轮换，保留上一份。未记录异常不能排除游戏或其他输入环节的问题。

## 更新

设置页可选择“官方源”或“镜像源”，更新日志从仓库根目录的 `update.json` 获取。镜像源通过 gh-proxy.com 访问 GitHub Raw。工具箱下载并校验新版后会替换原文件，完全退出后从原入口重新打开即可。每次启动也会检查并补回被删除的桌面快捷方式。

## 许可

本项目使用 MIT License，详见 [LICENSE](LICENSE)。
