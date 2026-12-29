# 参与 MIXR

欢迎提交问题、复现步骤、文档和代码。涉及权限、凭据或数据泄露的问题请先阅读[安全说明](SECURITY.md)。

## 开发环境

Windows 桌面和安装向导使用 Rust 1.95.0、x64 MSVC 工具链与 Windows SDK。Linux x86_64 可单独构建和测试 [network 工作区](network/README.md)。两个工作区各有一份 `Cargo.lock`，更改依赖时请检查相应锁文件。

从项目根目录运行下面的命令。预览使用示例设备，不要求管理员权限或登记信息。

```powershell
cargo run --locked -p mixr-desktop -- --preview
cargo run --locked -p mixr-installer -- --preview
```

## 验证改动

| 范围 | 检查命令 |
| --- | --- |
| 桌面工作区格式 | `cargo fmt --all -- --check` |
| 桌面、安装器与打包工具 | `cargo test --workspace --locked` |
| 网络工作区格式 | `cargo fmt --manifest-path network/Cargo.toml --all -- --check` |
| 网络服务、登记、路由与隧道 | `cargo test --manifest-path network/Cargo.toml --workspace --locked` |
| Linux 登记与中继 | `cargo build --manifest-path network/Cargo.toml --locked -p mixr-enroll -p mixr-network-service` |

涉及 `network/auth` 的改动需要检查两个工作区。界面改动请使用[预览模式](docs/design.md)提供前后对比。驱动安装、系统服务变更和跨设备测试应在有授权的测试机上进行，在提交说明中列出尚未验证的场景。

## 提交前

- 说明问题、复现方法和验证结果。修复缺陷时尽量补充回归测试。
- 用 `git diff --cached` 检查提交内容。配置示例请使用文档地址和模拟数据。不要提交本机配置、票据、个人安装包、设备名册、证书私钥或真实连接日志。
- 引入第三方材料时请更新[来源说明](licenses/README.md)，保留原有许可与厂商签名。
