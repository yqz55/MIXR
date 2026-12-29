# MIXR 媒体模块

每个视频会话自行创建采集器、编码器、解码器、声音端点和输入状态。桌面端在 [mixr-runtime](../mixr-runtime/src/stream.rs) 验证设备、权限与活动标签，再调用这里的接口。文件传输只复用 [帧格式](src/wire.rs)。剪贴板与指针记录由 [mixr-clipboard](../mixr-clipboard/src/lib.rs) 处理。

## 画面

- [采集](src/platform/capture.rs) 根据显示器名称找到 DXGI 输出，读取桌面复制纹理。SDR 可回退到 GDI。每次采集和输入前都要确认当前线程仍在活动的交互桌面。
- [系统编解码](src/platform/codec.rs) 通过 Windows Media Foundation 处理 H.264 和可用的 HEVC Main10。解码时按有效画面矩形去掉编码器添加的对齐行。
- [软件编解码](src/platform/software.rs) 使用 Rust 的 oxideav-h264。全色度请求直接采用 4:4:4。系统编码器无法初始化时可回退到 H.264，十位画面使用 High 10 或 High 4:4:4。高规格软件编码根据目标码率选择固定量化参数，实际码率取决于画面复杂度。单轴最大 8176 像素。
- [HDR 处理](src/platform/hdr.rs) 需要系统开启 HDR，并能复制 scRGB 纹理。发送前转换到 BT.2020 与 PQ。当前控制端用色调映射输出 8 位 RGBA。游戏高帧率、HDR 实机显示和旋转屏幕需按硬件验证。

## 声音和输入

[WASAPI](src/platform/sound.rs) 只采集默认播放设备的回环声音，每包 10 毫秒、48 kHz。[Opus](src/audio.rs) 采用 2、6 或 8 声道，保留离散扬声器顺序。输入用 [固定记录](src/input.rs)，控制端通过 XInput 读取单个手柄。主机需要已安装的兼容 ViGEmBus 驱动。会话释放时仅松开本会话按下的按键与鼠标按钮。

## 传输

[游戏视频](src/game.rs) 只连接已认证 TCP 会话两端的相同地址和端口。每次新会话单独生成密钥和探测随机数，经过上层 TLS 通道交换。每个 [RTP 数据报](src/rtp.rs) 长 1088 字节，1024 字节有效载荷，每组最多 200 个数据片，另加 20% 冗余，最多四组。认证失败、过期、重复的分片不得推进播放进度。超过 819192 字节的单帧或连续恢复失败会让上层转回可靠通道。纠错系数与原版 nanors 的 GameStream 布局一致，见 [归属说明](../../licenses/Recovery-LICENSE.txt)。

## 本地测试

在工作区根目录执行以下命令。常规测试使用合成图像、离线声音样本、本机回环套接字和测试专用管道。不会读取桌面帧、写入系统剪贴板、安装驱动或切换显示模式。

```powershell
cargo test --locked -p mixr-media -p mixr-clipboard -p mixr-display
```

可选测试要求系统已注册 HEVC Main10 编码器和解码器。

```powershell
cargo test --locked -p mixr-media hevc_system_roundtrip -- --ignored
```
