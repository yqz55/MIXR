# 来源和许可说明

MIXR 原创代码以 [AGPL-3.0-only](../LICENSE) 发布。以下上游材料及其许可单独列出。

- 网络核心源自原 MIXR 已维护的 EasyTier 分支，基线 d6a1b6dc5cd66d6fba2771df81a75519587085f5。详见 [网络许可](../network/LICENSE) 和 [网络说明](../network/README.md)。
- [Desktop.proto](../proto/Desktop.proto) 保留原 MIXR 从 RustDesk aeb98a2b8c731cd0dca526701307ea3d734a3bfa 选取的消息编号和扩展。记录由 protox 和 prost-build 生成。
- 视频与输入协议参考原 MIXR 的 Sunshine 3c65730a2bc9bd43eadefb50f72baff948c91644、moonlight-common-c 81cdfa05e980a706c86f153889ac557eff8be814 和 nanors 5438d0e7a3740edd3986b3d844a0988113bfa228 来源记录，保留相应许可。
- Rust 媒体模块调用 `vendor/ffmpeg/MIXR.Codecs.dll`。编解码库的构建入口见 [build.ps1](../tools/ffmpeg/build.ps1)，上游声明见 [FFmpeg](FFmpeg.md)、[x264](x264.txt)、[x265](x265.txt)、[GPL 2.0](GPL-2.0.txt) 和 [LGPL 2.1](LGPL-2.1.txt)。
- 硬件编码接口和运行库的声明见 [NVENC](NVENC.txt)、[oneVPL](oneVPL.txt)、[AMF](AMF.txt)、[GCC Runtime](GCC-Runtime.txt) 和 [WinPthreads](WinPthreads.txt)。
- 图标来自 MIXR 设计文件内的 Lucide 组件，原声明见 [Lucide.txt](Lucide.txt)。品牌与插图保留 MIXR 项目设计资源。
- 字体使用 [Geist](../assets/fonts/Geist-OFL.txt) 和 [Noto Sans SC](../assets/fonts/NotoSansSC-OFL.txt)，各自附带 SIL Open Font License。
- [Wintun 许可](../network/drivers/wintun/LICENSE.txt) 与 [Amyuni 许可](Amyuni.txt) 随驱动分发。Windows 发布包中的 Notices 目录还包含构建器根据实际依赖整理的声明。
- VB-Audio 的标准版 [VB-CABLE](https://www.vb-cable.com/) 是捐赠软件，欢迎捐赠或购买许可。随附的 [Pack 46](../apps/xtask/drivers/Audio/VBCABLE_Driver_Pack46.zip) 保留[官方下载包](https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack46.zip)的原始字节。[用户许可](VB-CABLE.txt)取自压缩包中的 `readme.txt`。静默安装和再分发条件见[厂商许可页](https://vb-audio.com/Services/licensing.htm)，专业部署请核对适用的许可数量。未包含 A+B 或 C+D 版。
