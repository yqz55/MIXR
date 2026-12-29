# MIXR Rust 迁移与本机复验

## 交付边界

迁移基线为原 MIXR 工作目录的实际源码，包含尚未提交的模块。原工程中的 build、release、个人安装包、临时目录、密钥和历史补丁没有作为应用依赖带入。交付源码中需要保留的非 Rust 输入包括 Protobuf 消息定义、图标和插画、systemd 配置、许可及厂商驱动。构建时由 Rust 生成桌面记录、图标与版本资源。

| 原实现 | 新位置和行为 |
| --- | --- |
| WPF 工作台和 XAML | [桌面应用](../apps/desktop/src/main.rs) 中的 Rust 窗口。保留设备、主机、拓扑、设置、托盘、文件与视频工作区。 |
| C# Core / Application | [设备与偏好](../crates/mixr-core/src/devices.rs)、[一次性授权](../crates/mixr-core/src/access.rs)、[运行时协调](../crates/mixr-runtime/src/runtime.rs) |
| C# 证书、入站服务、对端协议 | [本机记录](../crates/mixr-runtime/src/vault.rs)、[旧身份导入](../crates/mixr-runtime/src/legacy.rs)、[TLS 通道](../crates/mixr-runtime/src/link.rs)、[数据会话](../crates/mixr-runtime/src/stream.rs) |
| C# 文件、剪贴板与消息转换 | [文件状态机](../crates/mixr-transfer/src/lib.rs)、[路径约束](../crates/mixr-transfer/src/paths.rs)、[剪贴板](../crates/mixr-clipboard/src/lib.rs)。保留原 Protobuf 字段编号。 |
| C++ 媒体、输入及分片 | [Windows 媒体实现](../crates/mixr-media/src/platform/)、[输入记录](../crates/mixr-media/src/input.rs)、[UDP 探测](../crates/mixr-media/src/game.rs)、[RTP 及纠错](../crates/mixr-media/src/rtp.rs) |
| 显示控制、服务和 C 回调 | [租约与恢复](../crates/mixr-display/src/server.rs)、[专用服务](../crates/mixr-display/src/win/service.rs)、[虚拟设备](../crates/mixr-display/src/win/device.rs)、[旧设备检查](../crates/mixr-display/src/win/legacy.rs) |
| Go 宿主、租约、登记和 Linux 中继 | [原生网络工作区](../network/README.md)。复用已有 Rust 路由与隧道实现，直接从 Rust 提供系统接口。 |
| C# 向导及 PowerShell / Python 构建流程 | [向导](../apps/installer/src/main.rs)、[安装事务](../crates/mixr-setup/src/lib.rs)、[打包工具](../apps/xtask/src/main.rs)。管理员工作限于明确进入安装或维护流程。 |

## 身份和运行约定

1. 首次登记需要有效的个人授权。旧用户资料的导入先由同一 Windows 用户解开 DPAPI 记录，再读取单证书 PFX 并核对原登记指纹。新版桌面身份、独立网络租约身份和配置写入新用户目录。旧记录不删除。身份缺失或不匹配会阻止接管。
2. 组网服务负责系统适配器和租约。桌面每次建立连接时核验本机地址、网卡标识、当前路由和名册。服务状态新鲜期为 12 秒，名册有效期为 60 秒。设备重分配 IP 时，授权仍绑定证书。删除本地卡片不会注销服务器成员。
3. 控制连接通过 TCP 21119 上的双向 TLS，控制消息上限 65,536 字节。入站控制和数据会话上限分别为 6 和 12。每张会话票据绑定设备、地址、模式，60 秒到期，成功消费后不可重复使用。文件通道不能用于输入控制或启动应用。
4. 视频优先使用 Windows DXGI / Media Foundation，保留 GDI 及纯 Rust H.264 高位深和全色度路径。音频通过 WASAPI 和 Rust Opus。游戏链路通过已认证连接协商 UDP，失败时使用可靠通道。手柄输出要求主机安装兼容驱动。10 位解码结果会映射到当前 RGBA8 显示缓冲。
5. 虚拟屏由本机专用服务按授权创建，服务端验证调用方和设备归属。更改地址后需从托盘的本机维护重启组网服务。旧 ROOT 设备维护要求本机管理员、交互控制台、已安装程序、设备双重标记及其他可用实体显示器，且要求本地再次确认。

## 0.5.3 旧版服务升级与安装器文字

[服务识别测试](../crates/mixr-setup/src/network_image.rs) 覆盖 Windows Server 2025 反馈的 `"C:\Program Files\MIXR Network\mixr-net.exe" service`、当前程序名、未知目录、额外参数、账户或启动方式不符、登记记录缺失、文件替换与回滚。对本机服务只执行配置读取。旧版命令在隔离数据中复验，未停止、删除或改写云端服务。

中文采用 Microsoft YaHei UI，正文和标题分别为 13 和 18 逻辑像素。英文保留 Segoe UI 的 14 和 19 逻辑像素。切换语言时更新当前窗口所有控件的字体，底部版本号保持原字号。自动化脚本检查中文路径、选项和单窗口前进返回。

## 0.5.2 原生安装向导

在 Windows x64 调试预览中运行 Win32 控件自动化，检查语言切换、嵌入式目录选择、中文路径、返回后保留数据、选项、进度和退出。验收全程检查顶层窗口句柄。服务器分支使用模拟系统信息，未实际向云服务器安装。另使用 Microsoft Basic Render Driver 启动发布版工作台和文件窗口，确认软件渲染路径可用。未在 Windows Server 2025 目标云主机进行管理员安装。

## 0.5.1 安装器复验

在 Windows x64 运行安装、打包和界面测试。使用 Figma 安装 V2 的 41 张画板核对本地渲染，包括语言选择、许可和英文界面。测试向同一 egui 根窗口发送点击、文本输入和导航事件，确认返回、修改目录、语言切换和完成流程没有创建其他窗口。实际安装会使用当前设备信息。新增路径编辑控件、渲染引擎的字形边缘及 Windows 缩放仍会产生像素差异。

本地登记与组网互通使用隔离身份和 0.5.1 Go 服务，覆盖首次登记、旧 C# 身份迁移、租约重试和双向中继。桌面程序、安装器、网络与显示服务均使用 Rust 构建。个人版沿用已有授权，不会重新签发。

## 0.5.0 迁移基线验证

在 Windows x64 使用 Rust 1.95.0。运行两个工作区的测试，使用隔离目录、合成设备资料和回环连接。源代码若有变更，可以按以下命令复验。

```powershell
cargo fmt --all -- --check
cargo test --workspace --locked
cargo test --manifest-path network/Cargo.toml --workspace --locked
cargo run --locked -p xtask -- package --release
```

| 检查 | 结果 |
| --- | --- |
| 桌面工作区 | 55 项通过。设备与来访授权、窗口交互、文件原子提交、显示服务本地管道、安装回滚和包校验均有测试。 |
| 网络工作区 | 931 项通过。覆盖登记、撤销、租约、规划与回滚、三节点回环中继、路由与协议。3 项上游性能基准默认跳过。 |
| 旧版资料 | 使用 .NET 临时创建的自签名 RSA 设备 PFX、独立租约身份与 DPAPI 登记资料导入成功。重复导入不覆盖新版记录。 |
| 数据链路 | 双向 TLS 先取票再建立数据连接，传输 270,123 字节后比对目标文件。另测空文件、分块边界、重名、中断清理和错误分块。 |
| 媒体 | 通过系统 H.264 合成画面回环、纯 Rust 高位深和全色度回环、2/6/8 声道 Opus、UDP 加密传输及回退、乱序丢片恢复和原版 RTP 参考向量。 |
| 系统 HEVC Main10 | 1 项可选测试默认跳过。单独执行时本机返回 0x80040154，缺少所需系统组件。不能据此确认 HEVC 或真实 HDR 显示效果。 |
| 页面 | [设计索引](design.md) 中的 24 个预览状态已渲染。字体、原生窗口装饰和部分弹窗仍可能与稿件不同。 |
| Linux | 交叉编译 x86_64-unknown-linux-musl 的登记服务与中继。复核 ELF 架构、可执行位、无外部动态加载器及归档内容。尚未部署 Linux 服务。 |

## 依赖复查

```powershell
cargo tree --workspace --locked --edges normal,build --target x86_64-pc-windows-msvc
cargo tree --locked --manifest-path network/Cargo.toml --edges normal,build --target x86_64-pc-windows-msvc
cargo tree --locked --manifest-path network/Cargo.toml --edges normal,build --target x86_64-unknown-linux-musl
```

目标依赖树中没有启用 ring、aws-lc-sys、OpenSSL、FFmpeg、libopus、zstd-sys 或 cc 构建器。锁文件还会记录其他平台或可选功能使用的包。Rust 标准库和编译器使用目标平台运行库。Windows 应用随系统调用媒体、图形和输入接口，编译器运行库按 [Cargo 配置](../.cargo/config.toml) 静态链接。驱动保持厂商原件。

## 仍需在授权环境验证

未使用个人授权访问真实登记服务，未安装、移除驱动或系统服务，未改变当前显示器配置。没有在两台已登记电脑上对公网穿透、跨版本互通、桌面采集、键鼠焦点、手柄反馈、硬件编码、显示借用和恢复逐项实测。部署前应在专用测试机完成安装、升级、重启与卸载，并断开网络检查会话释放和显示恢复。自编译程序未做发布者签名。
