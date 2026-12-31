# 界面复验

桌面端使用 eframe / egui，图标使用设计文件导出的 SVG，设备插图和远程桌面预览使用本地图片。实际会话只显示解码结果。资源内嵌到程序，无需运行时访问 Figma。

## 可重复预览

```powershell
cargo run --locked -p mixr-desktop -- --preview --page devices --screenshot target/devices.png
cargo run --locked -p mixr-installer -- --preview --server-preview
```

每次使用新的截图文件名。主窗口按 1120 × 720 逻辑像素实现，紧凑视图为 800 × 540，原生安装向导客户区为 580 × 412，按工作区和系统 DPI 调整。高 DPI 环境中输出图像的物理像素数量会随 Windows 缩放改变。Figma 画板周围的评审背景和外投影不属于窗口客户区。

| 模式 | 可指定的页面 |
| --- | --- |
| 桌面预览 | `devices`、`host`、`network`、`menu`、`visitors`、`dark`、`settings`、`empty`、`compact`、`quality` |
| 显示器标签、窄窗口、深色和分离窗口 | `displays`、`displays-compact`、`displays-dark`、`displays-detached` |
| 全屏悬浮按钮和显示器切换 | `fullscreen-single`、`fullscreen`、`fullscreen-displays` |
| 全屏控制中心、指针、画质 | `fullscreen-controls`、`fullscreen-pointer`、`fullscreen-quality` |
| 会话和文件预览 | `session`、`screen`、`files`、`conflict`、`offline` |
| 调试安装向导 | `--preview`，可选 `--server-preview`、`--english`、`--upgrade`、`--maintenance` 或 `--uninstall` |

## Windows 原生安装向导（0.5.2 起）

[窗口及控件](../apps/installer/src/win.rs) 直接调用 Win32，显示使用系统主题。向导使用标准下拉框、输入框、复选框、进度条和系统字体，不创建 OpenGL 或 Direct3D 设备。单个顶层窗口容纳语言选择、路径、文件夹浏览、选项、许可确认、进度与完成页。Windows 管理员确认由系统负责。窗口主线程处理导航和重绘，[后台任务](../apps/installer/src/worker.rs) 负责预检与安装。

从 0.6.4 起，预检在选项页内进行，检查时可取消。缺失原设备证书时仍需单独确认新身份。向导将各项适用许可合并到安装摘要中，通过下拉列表跳转。只有点击「同意并安装」后才会出现安装进度条。完成页按实际结果提示是否需要重启或恢复 Windows 音频服务。

调试预览仅使用模拟步骤。`--server-preview` 用于复核服务器默认选项，`--missing-identity`、`--reboot-required` 和 `--audio-unavailable` 分别模拟证书缺失、驱动要求重启和音频服务不可用。可用 [Windows 控件测试](../tools/test-wizard.ps1) 复核窗口句柄、目录往返、语言切换、许可跳转与单次安装进度。

## Windows 安装向导 V2 的历史画板（0.5.1）

以下画板仅记录旧版安装向导，当前安装器采用 Windows 原生布局，工作台设计保持不变。

| 页码 | 画板 |
| --- | --- |
| 01 | 首次安装 |
| 02 | 本机检查与系统授权 |
| 03 | 确认安装许可 |
| 04 | 安装任务 |
| 05 | 安装完成 |
| 06 | 升级 · 检测到活动任务 |
| 07 | 等待会话与传输结束 |
| 08 | 更新许可与已撤销权限 |
| 09 | 更新与验证 |
| 10 | 更新完成 |
| 11 | 新设备登记授权过期 |
| 12 | 同版本 · 修复安装 |
| 13 | 阻止降级 |
| 14 | 更新失败 · 已恢复 |
| 15 | 超级屏待修复 |
| 16 | New installation |
| 17 | Local checks and elevation |
| 18 | Review permissions |
| 19 | Installation tasks |
| 20 | Installation complete |
| 21 | 修改设备名称 |
| 22 | 权限详细说明 |
| 23 | 驱动许可协议 |
| 24 | 私人网络连接中 |
| 25 | 修复超级屏组件 |
| 26 | 联网预检失败 · 原地重试 |
| 27 | 更新说明 |
| 28 | 确认修复 |
| 29 | 修复进度 |
| 30 | 修复完成 |
| 31 | Edit device name |
| 32 | Installation details |
| 33 | Driver license |
| 34 | 已复制诊断信息 |
| 35 | 语言选择 · 默认跟随系统 |
| 36 | 更新失败 · 需手动启动 |
| 37 | 管理员确认取消 |
| 38 | 磁盘空间不足 |
| 39 | 登记超时 · 原地重试 |
| 40 | 更新前核验 · 保持旧版运行 |
| 41 | 安装后自检 |

## 桌面画板索引

- 01.1 我的设备 / 在线与离线
- 01.2 这台电脑 / 远程访问与服务
- 01.3 连接详情 / 拓扑与网络地址
- 02.1 设备管理 / 更多操作
- 02.2 来访 / 会话权限
- 02.3 连接详情 / 中继路径
- 03.1 Dark mode / English
- 03.2 设置 / 语言与外观
- 03.3 首次使用 / 自动发现
- 04.1 紧凑视图 / 800 × 540
- 04.2 设备列表 / 来访及活跃会话
- 04.3 整网地址规划 / 预览前
- 05.1 远程会话 / 控制中心
- 05.2 显示屏 / 超级屏与系统缩放
- 05.3 全屏串流 / 浮动栏与性能指标
- 06.1 文件传输 / 双向传输
- 06.2 会话中断 / 保留标签
- 06.3 文件传输 / 同名文件
- 08.01 设置别名
- 08.02 默认应用
- 08.03 删除「书房 Windows」？
- 08.04 已删除的设备
- 08.05 关闭远程访问？
- 08.06 登记本机游戏
- 08.07 串流画质
- 08.08 远控画质
- 08.09 远控设置
- 08.10 鼠标指针
- 08.11 修改本机 IP
- 08.12 确认地址变更
- 08.13 串流设置
- 08.14 性能指标
- 08.15 第三方许可
- 08.16 结束主机游戏？
- 08.17 超级屏分辨率
- 08.18 关闭来访会话？
