# 本地构建

> **对应代码** — `Cargo.toml`、`Cargo.lock`、`rust-toolchain.toml`、`scripts/build-helper.sh`、`scripts/build-helper.ps1`、`scripts/package-windows.ps1`、`scripts/windows.iss`、`scripts/package-macos.sh`、`.github/workflows/desktop.yml`
>
> **维护提示** — 依赖、Rust 版本、构建目录或助手查找规则变化时更新
> **最后验证** — 2026-12-17（构建入口核对，未做安装包验收）

## 一、环境

Rustup 从根目录读取 `1.100.1`。工作区使用 edition 2024、resolver 3，默认包是 `twindesk-desktop`，固定 `gpui-kit = 1.0.0`。系统文件快捷键使用 [global-hotkey 0.11.0](https://crates.io/crates/global-hotkey/0.11.0)。macOS 安装 Xcode 命令行工具；Windows 安装 MSVC C++ 工具和 Windows SDK。准备 CMake 用于编译 TLS 原生依赖 AWS-LC。Node.js 24 用于文档校验、提交说明和 macOS 打包时读取版本，不参与桌面运行。

## 二、命令

在仓库根目录执行。要使用鼠标、键盘和跨屏拖动，先按[助手说明](02-native-helper.md)构建该平台的单设备助手。

```sh
cargo check --locked --workspace
cargo build --locked
cargo run --locked
```

开发产物位于 `target/debug`，助手位于 `target/helpers`。单独复制程序时应把助手随附在程序同目录的 `helpers/` 下。覆盖目录见[环境变量](../03-config/05-environment-variables.md)。

## 三、Windows 统一安装包

在 Windows 安装 [Inno Setup 6.3 或更高版本](https://jrsoftware.org/isinfo.php) 和 [Windows 助手工具链](02-native-helper.md)。执行：

```powershell
rustup target add x86_64-pc-windows-msvc
.\scripts\package-windows.ps1
```

构建入口读取 Cargo 版本，以 release 模式编译 x64 桌面，调用 `build-helper.ps1`，最后用 ISCC 生成 `target/installer/TwinDesk-Rust-<版本>-x64.exe`。可用 `-Iscc` 指定编译器路径，用 `-SourceRoot` 指向包含上游固定提交的本地 Git 仓库。默认包含桌面、助手、Agent、服务、凭据提供程序和许可文件。保留旧 AppId 以便原位升级。构建和安装都不启用服务。安装后见[登录与 UAC](../04-modules/05-professional.md)。签名与实机安装待验证。

## 四、macOS 与 GitHub Actions

在 Apple Silicon 的 Mac 上执行 `sh scripts/package-macos.sh`。可传 `--source-root /path/to/TwinDesk` 从本地上游 3.3.5 检出读取助手和图标。脚本构建 ARM64 桌面和原生助手，装入 `TwinDesk Rust.app`，使用本机临时签名并验证签名结构，再用 `ditto` 生成 `target/installer/TwinDesk-Rust-<版本>-macOS-arm64.zip`。开发包尚未使用 Developer ID 签名和公证。

[Desktop build](../../.github/workflows/desktop.yml) 支持手动触发。向 `rust` 推送工作区代码、根 Cargo 文件、工具链、脚本或工作流变更时也会触发，纯文档改动不触发。同分支构建串行运行。两个平台分别执行文档、格式、Clippy 检查和核心、文件、剪贴板、输入、会话、运行时模块的自动测试，然后打包，成功的任务将产物上传至 [Actions](https://github.com/xjfyt/TwinDesk-Rust/actions/workflows/desktop.yml)，保留 14 天。为缩短迭代时间，CI 使用 release 配置并关闭 LTO。

仅公开仓库 `xjfyt/TwinDesk-Rust` 的 `rust` 分支自动发布。工作区版本指定系列和起始序号，如 `0.1.0-beta.1`；CI 从该系列已有标签取下一序号，使用 `TWINDESK_BUILD_VERSION` 统一两端窗口、包名和标签。本地打包默认使用 Cargo 版本。macOS 的短版本与构建号分别使用数字主版本和 Beta 序号，Windows 安装包数字版本使用四段。

双端都成功后，发布任务校验 ZIP 和 EXE 文件头，生成 `SHA256SUMS.txt`，把两个包放入同一条 [GitHub 预发布](https://github.com/xjfyt/TwinDesk-Rust/releases)，标签指向构建提交。若单端失败，先检查对应任务的日志，修复后再构建。实际安装、启动与双机交互需单独记录。

## 五、维护命令

文档核对、格式化、静态检查和测试分开记录。以下为命令参考，不代表已执行。

```sh
node scripts/check-docs.mjs
cargo fmt --all --check
cargo clippy --locked --workspace -- -D warnings
cargo test --locked --workspace
```
