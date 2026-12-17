# 本地构建

> **对应代码** — `Cargo.toml`、`Cargo.lock`、`rust-toolchain.toml`、`scripts/build-helper.sh`、`scripts/build-helper.ps1`、`scripts/package-professional.ps1`、`scripts/professional.iss`
>
> **维护提示** — 依赖、Rust 版本、构建目录或助手查找规则变化时更新
> **最后验证** — 2026-12-17（构建入口核对，未做安装包验收）

## 一、环境

Rustup 从根目录读取 `1.100.1`。工作区使用 edition 2024、resolver 3，默认包是 `twindesk-desktop`，固定 `gpui-kit = 1.0.0`。macOS 安装 Xcode 命令行工具；Windows 安装 MSVC C++ 工具和 Windows SDK。准备 CMake 用于编译 TLS 原生依赖 AWS-LC。Node.js 24 用于维护文档和提交说明，不参与桌面运行。

## 二、命令

在仓库根目录执行。要使用鼠标、键盘和跨屏拖动，先按[助手说明](02-native-helper.md)构建该平台的单设备助手。

```sh
cargo check --locked --workspace
cargo build --locked
cargo run --locked
```

开发产物位于 `target/debug`，助手位于 `target/helpers`。单独复制程序时应把助手随附在程序同目录的 `helpers/` 下。覆盖目录见[环境变量](../03-config/05-environment-variables.md)。

## 三、Windows Professional 安装包

在 Windows 安装 [Inno Setup 6.3 或更高版本](https://jrsoftware.org/isinfo.php) 和 [Windows 助手工具链](02-native-helper.md)。执行：

```powershell
rustup target add x86_64-pc-windows-msvc
.\scripts\package-professional.ps1
```

构建入口读取 Cargo 版本，以 release 模式编译 x64 桌面，调用 `build-helper.ps1 -Professional`，最后用 ISCC 生成 `target/installer/TwinDesk-Rust-Professional-<版本>-x64.exe`。可用 `-Iscc` 指定编译器路径，用 `-SourceRoot` 指向包含上游固定提交的本地 Git 仓库。包内只列出指定的桌面、助手、服务和许可文件。构建不运行安装程序，不启用服务。安装后见[登录与 UAC](../04-modules/05-professional.md)。签名与实机安装待验证。

## 四、维护命令

文档核对、格式化、静态检查和测试分开记录。以下为命令参考，不代表已执行。

```sh
node scripts/check-docs.mjs
cargo fmt --all --check
cargo clippy --locked --workspace -- -D warnings
cargo test --locked --workspace
```

GitHub Actions 的 [Desktop compile](../../.github/workflows/desktop.yml) 由维护者手动触发，分别在 macOS 和 Windows 构建桌面和助手。Windows 构建包含 Professional 助手与服务；打包、安装与双机交互需单独记录。
