# MIXR

[![CI](https://github.com/yqz55/MIXR/actions/workflows/ci.yml/badge.svg)](https://github.com/yqz55/MIXR/actions/workflows/ci.yml)
[构建与测试](#构建与测试) · [自建服务](network/README.md#部署配置) · [安装与升级](apps/xtask/README.md) · [参与贡献](CONTRIBUTING.md) · [AGPL-3.0](LICENSE)

MIXR 用 Rust 实现远程桌面、游戏串流和双向文件传输。你可以在 Windows x64 工作台查看设备在线状态、选择主机和显示器，并为文件传输和远程控制分别授权。Linux x86_64 服务负责设备登记、地址分配和中继。

![MIXR 设备页预览，两台在线设备分别通过中继和点对点直连访问](docs/images/devices.png)

*预览使用模拟设备和示例地址。*

## 快速预览

在 Windows x64 上安装 Rust 1.95.0（MSVC 工具链）、Visual Studio C++ 构建工具和 Windows SDK。运行以下命令即可体验界面，无需管理员权限、登记票据或自建服务器。

```powershell
git clone https://github.com/yqz55/MIXR.git
cd MIXR
cargo run --locked -p mixr-desktop -- --preview
```

还可以直接打开会话页、文件窗口或调试版安装向导。

```powershell
cargo run --locked -p mixr-desktop -- --preview --page session
cargo run --locked -p mixr-desktop -- --preview --page files
cargo run --locked -p mixr-installer -- --preview
cargo run --locked -p mixr-installer -- --preview --server-preview
```

预览跳过个人配置、真实私网和系统托盘。安装向导只在调试构建中接受预览参数。更多页面见[界面预览说明](docs/design.md)。

## 连接自己的设备

公开源码默认使用 `192.0.2.1` 和全零证书指纹，仅供构建、测试与预览。要使用真实设备，请按顺序完成以下步骤。

1. 准备 Linux 登记和中继服务。按[部署配置](network/README.md#部署配置)填写自己的服务地址与证书指纹，在两端使用相同配置重新构建。
2. 在自己的登记服务上签发个人票据，按[打包说明](apps/xtask/README.md#授权与校验)生成首次安装用的个人包。票据、签发回执和个人包均应私下保存。
3. 在两台 Windows 设备上完成登记，在主机允许相应的来访权限，再从设备页发起连接。

## 运行与升级

- Windows x64 版使用单文件 EXE。**首次登记需要个人包**。请私下保存带有登记授权的安装包。普通包供已登记设备升级与修复。打包器只接受已有票据和签发回执，回执为 `0` 时表示永久授权。
- 单文件 EXE 使用 Rust 和 Windows 原生控件。启动时按系统提示确认管理员权限，依次选择语言、目录和选项，核对信息后安装。浏览目录、返回和进度显示都在同一个窗口完成。已有 Rust 安装沿用原目录，系统服务始终放在受保护的系统目录。
- Windows Server 桌面体验版首次安装默认跳过虚拟显示驱动。主程序在服务器和远程会话优先使用 Direct3D 12，可用 `MIXR.exe --software` 强制使用系统软件渲染。请查看[启动诊断和服务器说明](apps/xtask/README.md#服务器与启动诊断)。
- 登记使用 HTTPS 13132，中继使用 TCP/UDP 13131，私网控制使用 TCP 21119。
- 登记前先退出旧应用并保存工作。安装时检查账户、包内容和本机设备身份。新版在 `%LocalAppData%\MIXR-Rust` 保存个人资料，旧版目录保留。工作台和安装器分别使用普通用户权限和管理员权限。
- 已登记的两端需要有可达的私网路由和有效的名册。若仅复制桌面程序到其他电脑，Windows 系统服务、驱动和本机登记不会随文件迁移。
- 关闭来访不影响主动连接。文件与视频会话分别授权。托盘提供采集显示器、本机维护与退出入口。维护可以重启组网服务或撤销显示许可。
- [安装、升级与打包](apps/xtask/README.md) · [Linux 登记和中继](network/README.md) · [迁移对照和复验](docs/verification.md) · [界面与画板](docs/design.md)

## 构建与测试

Windows 使用 Rust 1.95、Cargo、x64 MSVC 链接器和 Windows SDK。首次构建会下载 Cargo 依赖。仓库包含两个工作区及各自的锁文件。Windows 和 Linux 共用 `network/auth`。桌面与系统隧道分开构建，避免把整套系统网络代码链接进图形应用。

```powershell
cargo fmt --all -- --check
cargo fmt --manifest-path network/Cargo.toml --all -- --check
cargo build --locked --workspace
cargo test --locked --workspace
cargo test --locked --manifest-path network/Cargo.toml --workspace
cargo run --locked -p xtask -- package --release
```

打包命令会输出 `dist` 中可直接启动的 EXE 路径。同一向导进程校验内嵌清单和载荷。普通 Cargo 构建生成的向导不包含安装载荷。

应用、构建逻辑、安装和协议生成都用 Rust 编写。桌面层通过 Windows 的图形、媒体、音频、输入、DPAPI、SCM 和显示 API 工作。原厂 Wintun 和 Amyuni 驱动保留签名及文件名。单手柄需主机已有兼容的虚拟控制器驱动。激活的目标依赖审查方法和硬件限制见[复验记录](docs/verification.md)。

## 项目结构

| 目录 | 主要职责 |
| --- | --- |
| [apps/desktop](apps/desktop/src/main.rs) | 工作台、设备卡片、网络拓扑、本机来访、会话标签、双栏文件窗口、托盘 |
| [apps/installer](apps/installer/src/main.rs) | 安装向导、升级、维护与卸载界面 |
| [apps/xtask](apps/xtask/src/main.rs) | 构建各模块、校验原厂文件、汇总许可、生成并复核安装载荷 |
| [crates/mixr-core](crates/mixr-core/src/lib.rs) | 设备身份、名册、偏好、拓扑投影、票据、媒体参数和控制协议 |
| [crates/mixr-runtime](crates/mixr-runtime/src/lib.rs) | 组装业务、设备登记、旧资料导入、双向 TLS、主客端连接、会话生命周期 |
| [crates/mixr-transfer](crates/mixr-transfer/src/lib.rs) | Protobuf 文件协议、本地路径约束、分块顺序、冲突和原子提交 |
| [crates/mixr-media](crates/mixr-media/src/lib.rs) | 采集、转换、编码、解码、音频、手柄、输入、UDP 与纠错 |
| [crates/mixr-clipboard](crates/mixr-clipboard/src/lib.rs) | 受授权的文本和 PNG 同步、指针位置与状态 |
| [crates/mixr-display](crates/mixr-display/src/lib.rs) | 屏幕选择、显示租约、DPI、原布局恢复与专用服务 |
| [crates/mixr-setup](crates/mixr-setup/src/lib.rs) | 本机安装事务、权限校验、系统服务、快捷方式和回滚 |
| [network](network/README.md) | Rust 隧道、路由、Windows 网络服务、Linux 登记与中继 |
| [proto](proto/Desktop.proto) · [assets](assets) · [build-support](build-support) · [licenses](licenses) | 消息定义、设计资源、Windows 资源生成和上游声明 |

## 贡献与安全

提交变更前请阅读[贡献指南](CONTRIBUTING.md)。普通问题可通过 [Issues](https://github.com/yqz55/MIXR/issues) 反馈。涉及凭据、越权或数据泄露的问题，请使用[私密报告渠道](SECURITY.md)。

## 许可证

MIXR 原创代码采用 [GNU AGPL v3.0](LICENSE)（`AGPL-3.0-only`）。EasyTier 派生模块、协议、驱动、字体与图标等第三方内容保留各自的许可，详见[来源和许可说明](licenses/README.md)。
