# MIXR 私有网络和登记

本目录是独立 Cargo 工作区。桌面复用 [mixr-auth](auth/src/lib.rs)，网络服务和中继直接使用本仓库中的 Rust 隧道、路由源码。Windows 与 Linux 都使用 Tokio 宿主，不需要 Go、WASI、外部 protoc 或预编译隧道。Protobuf 编译由 [protox 构建脚本](mixr-routing/build/main.rs) 完成。

| 位置 | 用途 |
| --- | --- |
| [service/src/lib.rs](service/src/lib.rs) | 读取配置、装配加密隧道、提取路由和首跳延迟、验证数据包边界 |
| [service/src/sockets.rs](service/src/sockets.rs) | 原生 TCP、UDP、接口地址快照和网络变化检测 |
| [service/src/windows](service/src/windows/) | SCM 服务、开机租约、Wintun、按地址规划收窄控制端防火墙规则 |
| [service/src/relay.rs](service/src/relay.rs) | Linux 中继和网段切换确认 |
| [auth](auth/src/) | rustls 和 RustCrypto 提供的双向 TLS，证书指纹校验，有限长度的 HTTP/1 请求 |
| [enroll](enroll/src/) | 登记、设备撤销、名册、租约、地址规划、命令行管理 |
| [mixr-tunnel](mixr-tunnel/) 和 [mixr-routing](mixr-routing/) | 原项目已维护的 Rust 网络核心与协议，保留 [EasyTier 许可](LICENSE) |
| [drivers/wintun](drivers/wintun/) | 原厂 Wintun 0.14.1 x64 驱动和原始许可 |
| [deploy](deploy/) | 与既有目录布局相符的 systemd 单元及可选整网规划配置 |

本目录中的 MIXR 原创代码采用仓库根目录的 [AGPL-3.0](../LICENSE)。`network/LICENSE` 适用于 EasyTier 派生的隧道和路由模块。驱动继续使用厂商提供的许可。

## 本地构建

在 `network` 目录执行。使用 Rust 1.95 或兼容工具链，Windows 需 x64 MSVC 链接器与 Windows SDK，Linux 需所选 Rust 目标的系统链接器。

```text
cargo build --locked
cargo test --locked
cargo test --workspace --locked
cargo tree --locked --edges normal,build
```

默认测试覆盖配置校验、三节点真实回环传包、证书拒绝、设备领取和重试、并发占址、旧版登记文件读写、规划提交与回滚。全工作区测试另外覆盖隧道与协议库。测试只用合成身份和独立测试状态，不启动系统服务、不创建设备、不连接线上登记服务。

可用 `cargo tree` 查看本机目标实际参与编译的依赖。产品使用 RustCrypto 提供 TLS，隧道选取 AES-GCM、配置和 TCP 穿透功能。继承的上游清单含其他平台和可选功能，锁文件可能包含未启用的软件包。请按产品的默认构建命令复验。驱动由系统安装或加载，保持原始签名。

## 部署配置

仓库中的 [example.conf](auth/deployment/example.conf) 使用文档示例地址和全零指纹，适合本地测试。要接入自建服务，在 `network` 目录复制一份配置文件。

```powershell
Copy-Item auth/deployment/example.conf auth/deployment/local.conf
```

Linux 上可用 `cp auth/deployment/example.conf auth/deployment/local.conf`。若已有 `local.conf`，直接编辑原文件即可。

| 字段 | 填写内容 |
| --- | --- |
| `AUTHORITY` | 客户端能访问的登记服务 IPv4 和端口，默认端口为 `13132` |
| `RELAY` | 下发给设备的中继 IPv4 和端口，默认端口为 `13131`，支持 TCP 和 UDP |
| `LEGACY_RELAY` | 升级时识别的历史中继地址。全新部署可保留示例值 |
| `PIN` | 登记服务叶证书 DER 内容的 SHA-256 指纹，64 位十六进制，不含冒号 |

在持有登记服务证书的主机上，可以用以下命令读取指纹。`PIN` 只填等号后的十六进制字符，去掉冒号。不要把私钥放入配置文件。

```sh
openssl x509 -in cert.pem -noout -fingerprint -sha256
```

[构建脚本](auth/build.rs) 优先读取 Git 忽略的 `auth/deployment/local.conf`，缺少该文件时读取示例。Windows 和 Linux 构建机都要放置相同的本地配置。修改地址或更换证书后请重新构建两端。**本地配置会编译进程序**，公开分发前应检查使用的配置和安装包类型。

## Windows 组网服务

从项目根目录运行 `cargo run -p xtask -- package --release`，打包器将 `mixr-network-service.exe` 放入 `modules/Network/MIXR.NetworkService.exe`，同时校验原厂驱动。普通包只供已经登记的设备升级。首次登记需要由运营者向自己的设备发放个人包，详见 [打包说明](../apps/xtask/README.md)。

本地可安全检查 `target\debug\mixr-network-service.exe version`。实际运行由安装器将服务名 `MIXRNetwork` 注册为自动启动，命令为系统程序目录下的 `"MIXR.NetworkService.exe" service`。升级早期版本时，服务可保留原有的 `"mixr-net.exe" service` 命令与注册路径，安装器将该文件原位更新为 Rust 服务。程序不支持在 Windows 下以普通命令行打开网卡、中继或调试入口。登录后工作台通过当前用户的 `Run\MIXR` 值以 `--tray` 启动，系统服务的开机租约与桌面是否打开无关。

- `%ProgramFiles%\MIXR Network` 保存受管理员和 SYSTEM 保护的服务与 `wintun.dll`。运行时再次校验驱动的 SHA-256 后创建名为 MIXR 的适配器。IPv4 MTU 为 1380，无默认网关。只收发本机虚拟地址与目标 /24 之间的数据包。
- `%ProgramData%\MIXR-System\node.json` 只有管理员和 SYSTEM 可读写。配置含 Address、Network、Secret、Server、Hostname、LeaseCert、LeaseKey。可解析旧版小驼峰字段名。新版 LeaseKey 保存机器级 DPAPI 保护后的 PKCS#8 数据，LeaseCert 为 DER 证书，两者以 Base64 编码。不要手工复制旧版明文服务私钥文件覆盖新配置。
- `status.json` 原子更新，已登记用户只读。address 是当前真实租约地址，state 可为 starting、blocked、ready、online、error。routes 包含 address、hostname、path、hops 和可用的 nextHop、latencyMs、firstHopMs、loss。中继的首跳时延不作为端到端时延。status 文件不包含登记票据或组网凭据。
- 地址段采用 RFC 1918 私有 IPv4 /24。网关和中继使用 .1，设备使用 .2 至 .254。登记走 HTTPS 13132，组网入口使用 TCP/UDP 13131，私网控制和可靠业务流使用 TCP 21119。地址发现只向配置中的中继发起。

向导导入旧版本机资料时会将 `LEGACY_RELAY` 更新为 `RELAY`。已有 Rust 登记通过原设备证书重新核对，成功后写入新的登记回执、用户资料和服务配置。Windows 服务读取尚未更新的旧配置时也能识别上述旧入口。新登记只接受新中继地址，不会尝试连接旧端口。

每次启动服务，使用独立租约证书和新的随机 Instance 请求地址。网络故障重试沿用同一 Instance。自动地址在新的启动请求上可变化，原地址保留 120 秒。静态地址和管理员分配的后缀在后续启动保留。手动改回自动时，下一次启动先沿用刚分配的地址。管理员修改的计划通过 15 秒一次的计划同步确认。物理网卡变化时重新建立隧道并保留当前租约。桌面需要取得对应的新名册和路由后才能接纳会话。

## Linux 登记与中继

在 Linux x86_64 构建两种角色。Windows 端交叉检查使用 `cargo check --target x86_64-unknown-linux-gnu --locked`，需要额外安装该目标标准库，不能替代 Linux 链接和服务验收。

```text
cargo build --release --locked -p mixr-network-service -p mixr-enroll
```

Linux 的 `target/release/mixr-network-service` 是中继程序。[中继单元](deploy/mixr-relay.service) 沿用部署名 `/usr/local/lib/mixr/mixr-relay-amd64`，参数为 `relay CONFIG`。[登记单元](deploy/mixr-enroll.service) 运行 `/usr/local/lib/mixr/mixr-enroll serve`。打包和编译不会上传程序、签发实际凭证或重启云端进程。

两端复用受保护的 `/etc/mixr-network.json`。示例中的名称和占位值必须替换为自己的原有配置，首次生成的共享密钥要使用密码学随机源。

```json
{
  "address": "10.77.84.1/24",
  "server": "0.0.0.0:13131",
  "network": "MIXR-example",
  "secret": "<填写至少 32 字节的独立随机密钥>",
  "hostname": "mixr-cloud"
}
```

登记服务要求 systemd 的 `CREDENTIALS_DIRECTORY` 内有 network.json、cert.pem、key.pem。密钥目录和状态目录禁止普通用户读取。地址和指纹由两端共用的 [mixr-auth](auth/src/lib.rs) 从[部署配置](#部署配置)读取。Linux 中继按配置文件的 `server` 监听，部署时须让该端口与下发地址一致。迁移到其他服务器须核对自己的服务端证书并同步重编客户端和服务端。客户端设备证书必须为单张有效自签 RSA SHA-256 证书，公钥至少 2048 位，具有签名和客户端、服务端双用途扩展。TLS 握手核对持钥证明，名册和管理操作另行按证书授权。

默认登记文件为 `/var/lib/mixr-enroll/slots.json`。在隔离测试环境可将 `MIXR_STATE_DIR` 指向已存在的空目录。修改由同目录 slots.lock 串行化，写入同目录临时文件并同步后原子替换。换版前请备份受保护的状态、服务程序和凭据。正式切换时应只保留一个登记写入服务。不要将真实票据、证书私钥或登记记录提交到源代码仓库。

| 管理入口 | 用途 |
| --- | --- |
| `mixr-enroll list` | 查看已登记设备、证书指纹和保留地址 |
| `mixr-enroll issue-package DAYS` | 生成 1 至 30 天有效的个人登记票据。设置 `MIXR_ISSUE_RECEIPT=1` 后第二行返回 Unix 到期秒数 |
| `mixr-enroll issue ADDRESS DAYS` | 初始网段的单地址旧版登记 |
| `mixr-enroll revoke ADDRESS` | 撤销对应设备登记，操作前核对证书指纹 |
| `mixr-enroll operator FINGERPRINT` 或 `operator off` | 显式授予或撤销整网规划管理权 |
| `mixr-enroll plan-status` | 查看规划修订、成员和待确认状态 |

对外兼容 /v1/join、redeem、roster、lease、address、plan、plan-sync。普通设备只能更改自身地址。整网规划先预览，再使用返回的确认值提交。启用 [规划配置](deploy/mixr-plan.conf) 时，中继通过受限的 Unix socket 每两秒报告当前前缀。只有新前缀的中继监听启动后才提交网段切换。90 秒内未确认会放弃待处理切换，保留一个回退版本。登记服务不可用时已运行的中继继续转发。

## 兼容范围与验收边界

- 兼容已有 Go 登记服务签发的个人包。仅带有 `Permanent: true` 且 `Deadline` 为零的包授权记录表示永久有效。普通限时记录仍按原截止时间验证。
- [旧版数据测试](enroll/src/tests.rs) 使用按 Go 字段生成的合成 slots.json，覆盖原有 PascalCase 成员字段、撤销标记、自动与固定租约、历史规划和原地址保护。旧版文件不要求存在所有可选字段。新版写回的 JSON 字段顺序和空字段可能不同。
- 升级由安装器在用户确认后迁移旧 DPAPI 身份并重建服务配置。旧版机器登记摘要使用组网资料和证书指纹或地址，当前安装记录使用当前证书指纹。升级前会校验受保护的归属记录和服务路径。
- 已在 Windows 完成本地服务构建、三节点回环与登记状态测试。Linux 目标完成编译检查。真实双机 NAT 穿透、管理员安装卸载、系统启动、驱动装载、旧版服务端互通和正式云端切换仍需在授权环境进行。
