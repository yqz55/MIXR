# Windows x64 视频依赖

常规 Cargo 构建使用仓库内 [vendor/ffmpeg](../../vendor/ffmpeg) 的 `MIXR.Codecs.dll` 和 MSVC 导入库 `MIXRCodecs.lib`。[build.rs](../../crates/mixr-media/build.rs) 会把 DLL 放到构建程序旁边，打包器从同一目录收集发行文件。无需另外安装 FFmpeg 或检出其他 MIXR 工程。

需要重新生成这两个文件时，在 x64 Visual Studio 开发者 PowerShell 中，从仓库根目录运行下列命令。环境需提供 `lib.exe`、Windows SDK、MSYS2 UCRT64 的 GCC/G++ 和 pkgconf、oneVPL 开发头文件及其 `vpl.pc`。当前构建使用 oneVPL 2.17 头文件。MSYS2 的工具目录还需有 bash、coreutils、sed、awk、grep、bsdtar 和 curl。

```powershell
./tools/ffmpeg/build.ps1 -Msys C:\msys64
```

[prepare.sh](prepare.sh) 在项目的 `.work/codecs` 中校验归档、提取依赖并生成静态 SDK。首次运行会下载以下固定输入，SHA-256 和具体 URL 见脚本。离线重建可按原始文件名将归档预放在 `.work/codecs/downloads`，脚本仍会核对每个文件的摘要。

- FFmpeg 9.0.3 源码，仅启用所需的 libavcodec、libavutil、libswscale 和相关 H.264、HEVC 编解码能力。
- LizardByte build-deps `v2026.1207.15500` 的 Windows AMD64 编码工具包，提供 x264、x265 和 oneVPL 的静态库，以及 AMF 和 NVENC 等接口头文件。
- MSYS2 make 4.4.1-3、diffutils 3.12-1、NASM 3.02-1。

若已备好使用相同配置编译的 UCRT64 SDK，可用 `-Prefix` 指定其绝对路径，跳过下载和 SDK 编译。SDK 需要包含 FFmpeg 9.0.3 的 `include` 目录及 `lib` 下的 libavcodec、libavutil、libswscale、libvpl、libx264 和 libx265 静态库。工具链和 SDK 的具体版本可能改变最终文件摘要。

```powershell
./tools/ffmpeg/build.ps1 -Msys C:\msys64 -Prefix (Resolve-Path .work/codecs/sdk).Path
```

[fields.c](fields.c) 为 FFmpeg 的 C 结构体提供字段访问函数。[exports.def](exports.def) 指定 DLL 导出的函数。编码器选择、参数设置、硬解回退和帧处理由 [Rust 媒体模块](../../crates/mixr-media/src/platform/codec.rs) 管理。修改 FFmpeg 版本时需同步核对结构体访问器、Rust FFI 签名及导出表。

构建启用了 FFmpeg 的 GPL 组件。分发前请核对 [第三方声明](../../licenses/README.md) 和相应源码、构建材料。打包程序会把组件声明汇入 `Notices/MIXR.txt`。
