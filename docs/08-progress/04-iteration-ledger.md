# 迭代条目台账

> **维护提示** — 立项、交付范围、验证证据和发布状态变化时同步
> **最后验证** — 2026-12-17（研发状态核对）

## 一、事项

同一事项内各提交沿用相同编号。实现、验证与发行分别记录。

| 编号 | 事项 | 当前状态 | 计划与证据 |
|---|---|---|---|
| TD-001 | 双平台一对一桌面共享 | 开发中，未发布 | [实施计划](../09-archive/plans/2026-12-17-desktop.md) · [模块](../04-modules/01-overview.md) · [验收矩阵](../05-maintenance/01-coding-standards.md) |
| TD-002 | Windows Professional 登录与 UAC | 已登录模式已接线，未实测 | [实施计划](../09-archive/plans/2026-12-17-professional.md) · [通道与权限](../04-modules/05-professional.md) · [安装包](../06-build/01-local-build.md) |
| TD-003 | 公开构建与开箱共享 | 已公开，首轮两端打包成功 | [首次运行](https://github.com/xjfyt/TwinDesk-Rust/actions/runs/50022379682) · [默认配置](../03-config/05-environment-variables.md) |
| TD-004 | 一对一共享补齐与稳定性复查 | 开发中，待双机验收 | [连接](../04-modules/02-link.md) · [键鼠与拖放](../04-modules/03-input.md) · [剪贴板与传输](../04-modules/04-sharing.md) |

## 二、当前证据与差距

2026-12-17，macOS ARM64，Rust 1.100.1。工作区编译检查、`cargo fmt --all --check` 和 `cargo clippy --locked --workspace -- -D warnings` 通过。代码包含八个 crate 和两端助手构建入口。

TD-002 增加 Windows 专属第六页与已登录模式服务通道。TD-003 的 `ab721222` 已由 GitHub Actions 在 Windows x64 和 macOS ARM64 编译、打包并上传两个产物。此结论只覆盖该次运行，不代表已安装、启动或通过真机验收。

TD-004 在 macOS ARM64 运行 `cargo test --locked -p twindesk-core --test parity`，5 项通过，含多屏偏移与返回、剪贴板时序、分块、取消与路径约束。另运行 `cargo test --locked -p twindesk-files -p twindesk-clipboard --lib --tests`，文件队列的协商暂停与旧版续发回归通过，Windows 位图测试只在 Windows 执行。文件粘贴可用按钮或本机系统快捷键，目标是已选接收目录。

## 三、待验证

两端助手权限、互连、系统文件落点、输入恢复、Windows 安全桌面、性能和窗口逐页对照均待记录。后续验收按具体提交附证据。

## 四、仍未覆盖的能力

| 方向 | 当前边界 | 后续工作 |
|---|---|---|
| 文件协作 | 已有窗口与系统快捷键，使用设置的接收目录 | 前台 Finder / 资源管理器落点、应用内粘贴、跨连接断点续传 |
| 日常常驻 | 关闭最后一个窗口会退出 | 托盘与菜单栏、开机启动、签名与升级回退 |
| 输入与大文件性能 | 一对一 tdv1 与分块传输 | tdv2、fx/fx2、输入法与手势、长稳测量 |
| Windows Professional | 已登录模式，需窗口在运行 | 重启后首次登录、手机生物识别解锁、机器节点管理 |
| 扩展共享 | Windows 与 Mac 一对一 | 多设备、屏幕和音频、摄像头、应用窗口与移动端 |
