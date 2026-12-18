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

## 更新

设置页可选择“官方源”或“镜像源”，更新日志从仓库根目录的 `update.json` 获取。镜像源通过 gh-proxy.com 访问 GitHub Raw。工具箱下载并校验新版后会替换原文件，完全退出后从原入口重新打开即可。每次启动也会检查并补回被删除的桌面快捷方式。

## 许可

本项目使用 MIT License，详见 [LICENSE](LICENSE)。

