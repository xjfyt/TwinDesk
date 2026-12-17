# 迭代条目台账

> **维护提示** — 立项、交付范围、验证证据和发布状态变化时同步
> **最后验证** — 2026-12-17（研发状态核对）

## 一、事项

同一事项内各提交沿用相同编号。实现、验证与发行分别记录。

| 编号 | 事项 | 当前状态 | 计划与证据 |
|---|---|---|---|
| TD-001 | 双平台一对一桌面共享 | 开发中，未发布 | [实施计划](../09-archive/plans/2026-12-17-desktop.md) · [模块](../04-modules/01-overview.md) · [验收矩阵](../05-maintenance/01-coding-standards.md) |
| TD-002 | Windows Professional 登录与 UAC | 已登录模式已接线，未实测 | [实施计划](../09-archive/plans/2026-12-17-professional.md) · [通道与权限](../04-modules/05-professional.md) · [安装包](../06-build/01-local-build.md) |
| TD-003 | 公开构建与开箱共享 | 已公开，已触发双平台构建 | [首次运行](https://github.com/xjfyt/TwinDesk-Rust/actions/runs/50022379682) · [默认配置](../03-config/05-environment-variables.md) |

## 二、当前证据与差距

2026-12-17，macOS ARM64，Rust 1.100.1。工作区编译检查、`cargo fmt --all --check` 和 `cargo clippy --locked --workspace -- -D warnings` 通过。代码包含八个 crate 和两端助手构建入口。

第一轮采用 v1 传输和五个共享页面。文件粘贴使用窗口按钮和已选接收目录；系统级快捷键与前台目标、tdv2、fx/fx2、断点续传、托盘、开机启动和正式发行尚未完成。未对照确认所有页面和操作与 3.3.5 一致。

TD-002 增加 Windows 专属第六页与服务通道。在 macOS 上对 `x86_64-pc-windows-msvc` 目标检查了键鼠、剪贴板、文件及拖放四个 crate，Rust 编译检查和 Clippy 通过。完整运行时交叉编译在 `aws-lc-sys` 因缺少 Windows SDK 头文件而停止。未运行助手、服务、打包脚本或安装程序。

## 三、待验证

开发阶段暂缓测试。Windows 原生编译、助手构建与权限、两端连接、系统文件落点、输入恢复、性能和窗口逐页对照均待记录。后续验收按具体提交附证据。
