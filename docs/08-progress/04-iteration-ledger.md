# 迭代条目台账

> **维护提示** — 立项、交付范围、验证证据和发布状态变化时同步
> **最后验证** — 2026-12-17（研发状态核对）

## 一、事项

同一事项内各提交沿用相同编号。实现、验证与发行分别记录。

| 编号 | 事项 | 当前状态 | 计划与证据 |
|---|---|---|---|
| TD-001 | 双平台一对一桌面共享 | 已有 Beta，开发中 | [实施计划](../09-archive/plans/2026-12-17-desktop.md) · [模块](../04-modules/01-overview.md) · [验收矩阵](../05-maintenance/01-coding-standards.md) |
| TD-002 | Windows 登录与 UAC | 已登录模式已接线，后续并入 TD-005 | [实施计划](../09-archive/plans/2026-12-17-professional.md) · [通道与权限](../04-modules/05-professional.md) · [安装包](../06-build/01-local-build.md) |
| TD-003 | 公开构建与开箱共享 | 已公开，首轮两端打包成功 | [首次运行](https://github.com/xjfyt/TwinDesk-Rust/actions/runs/50022379682) · [默认配置](../03-config/05-environment-variables.md) |
| TD-004 | 一对一共享补齐与稳定性复查 | 开发中，待双机验收 | [连接](../04-modules/02-link.md) · [键鼠与拖放](../04-modules/03-input.md) · [剪贴板与传输](../04-modules/04-sharing.md) |
| TD-005 | 六项桌面增强与 Windows 统一安装包 | 双端打包通过，待真机验收 | [常驻与界面](../11-hosts/01-desktop/01-overview.md) · [快速通道](../04-modules/02-link.md) · [文件协作](../04-modules/04-sharing.md) · [登录与 UAC](../04-modules/05-professional.md) |
| TD-006 | 断点撤销复查与双平台 Beta 自动发布 | 已发布并核验下载包 | [构建说明](../06-build/01-local-build.md) · [v0.1.0-beta.1](https://github.com/xjfyt/TwinDesk-Rust/releases/tag/v0.1.0-beta.1) |

## 二、当前证据与差距

2026-12-17，macOS ARM64，Rust 1.100.1。工作区编译检查、`cargo fmt --all --check` 和 `cargo clippy --locked --workspace -- -D warnings` 通过。代码包含八个 crate 和两端助手构建入口。

TD-002 增加 Windows 专属第六页与已登录模式服务通道。TD-003 的 `ab721222` 已由 GitHub Actions 在 Windows x64 和 macOS ARM64 编译、打包并上传两个产物。此结论只覆盖该次运行，不代表已安装、启动或通过真机验收。

TD-004 在 macOS ARM64 运行 `cargo test --locked -p twindesk-core --test parity`，5 项通过，含多屏偏移与返回、剪贴板时序、分块、取消与路径约束。另运行 `cargo test --locked -p twindesk-files -p twindesk-clipboard --lib --tests`，文件队列的协商暂停与旧版续发回归通过，Windows 位图测试只在 Windows 执行。文件粘贴可用按钮或本机系统快捷键，目标是已选接收目录。

TD-004 的 `c2db0157` 已通过[双平台构建](https://github.com/xjfyt/TwinDesk-Rust/actions/runs/50031152009)，其中 Windows 仍为旧包名。此记录不覆盖 TD-005。

TD-005 在 macOS ARM64 通过工作区检查、全目标 Clippy 及 34 项测试（核心 5、文件 9、输入 9、会话 9、运行时 2）。回环测试以临时身份配对，实际经过 TLS 和双向 fx2，核对分段与完整摘要；另用本机 UDP 验证移动与按键顺序及可靠副本去重。生物识别测试覆盖拒绝登记和服务失联时的状态清理，未调用指纹硬件。

本机用上游固定提交执行 `CARGO_PROFILE_RELEASE_LTO=false sh scripts/package-macos.sh --source-root ../TwinDesk`，生成 Apple Silicon ZIP，`plutil` 和临时签名校验通过。Windows 目标的输入、会话、文件和运行时使用跳过 AWS-LC 原生构建的配置完成 Rust 交叉静态检查；已核对固定源码的七处替换。

TD-006 在 macOS ARM64 通过格式检查、工作区全目标 Clippy 和 35 项自动测试。文件模块新增连续撤销与恢复后新任务的回归。Windows 四个模块沿用上述交叉静态检查。工作流通过 actionlint 1.7.12，版本分配覆盖空标签与多位序号。

`a6d5498e` 的 [Desktop build #3](https://github.com/xjfyt/TwinDesk-Rust/actions/runs/50038042037) 完成版本分配、双平台编译测试、打包和预发布。Windows x64 通过 34 项，Inno Setup 6.7.1 打包桌面、普通助手、Agent、服务与 `TwinDeskUnlock.dll`；上游 `Ble.cs:803` 的异步关闭提示 CS4014，当前桌面未接入蓝牙通道。macOS ARM64 通过 35 项。已从预发布重新下载两个包并核对 `SHA256SUMS.txt`；Mac ZIP 解压后的应用及助手通过 `codesign --verify --deep --strict`。尚未安装或运行预发布包。

## 三、待验证

两端助手权限、互连、系统文件落点、输入恢复、Windows 安全桌面、性能和窗口逐页对照均待记录。后续验收按具体提交附证据。

## 四、仍未覆盖的能力

| 方向 | 当前边界 | 后续工作 |
|---|---|---|
| 文件协作 | 前台文件夹、同进程同设备断点、历史和预计时间 | 第三方应用直接粘贴、跨进程续传 |
| 日常常驻 | 菜单栏、托盘、登录启动和关窗后台 | 实机权限、签名、升级回退与原版视觉对照 |
| 输入与大文件性能 | tdv2、fx/fx2、移动合并、输入法与手势 | 原版互通、双机性能与长稳测量 |
| Windows 登录 | 统一包、已登录服务、仅键鼠的登录节点、Mac Touch ID 锁屏解锁 | 实机验证注销与交接、取消登记及恢复；手机和多设备另列 |
| 扩展共享 | Windows 与 Mac 一对一 | 多设备、屏幕和音频、摄像头、应用窗口与移动端 |
