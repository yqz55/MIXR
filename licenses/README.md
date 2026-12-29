# 来源和许可说明

MIXR 原创代码以 [AGPL-3.0-only](../LICENSE) 发布。以下上游材料及其许可单独列出。

- 网络核心源自原 MIXR 已维护的 EasyTier 分支，基线 d6a1b6dc5cd66d6fba2771df81a75519587085f5。详见 [网络许可](../network/LICENSE) 和 [网络说明](../network/README.md)。
- [Desktop.proto](../proto/Desktop.proto) 保留原 MIXR 从 RustDesk aeb98a2b8c731cd0dca526701307ea3d734a3bfa 选取的消息编号和扩展。记录由 protox 和 prost-build 生成。
- 视频与输入协议参考原 MIXR 的 Sunshine 3c65730a2bc9bd43eadefb50f72baff948c91644、moonlight-common-c 81cdfa05e980a706c86f153889ac557eff8be814 和 nanors 5438d0e7a3740edd3986b3d844a0988113bfa228 来源记录，保留相应许可。本版媒体模块以 Rust 实现。
- 图标来自 MIXR 设计文件内的 Lucide 组件，原声明见 [Lucide.txt](Lucide.txt)。品牌与插图保留 MIXR 项目设计资源。
- 字体使用 [Geist](../assets/fonts/Geist-OFL.txt) 和 [Noto Sans SC](../assets/fonts/NotoSansSC-OFL.txt)，各自附带 SIL Open Font License。
- [Wintun 许可](../network/drivers/wintun/LICENSE.txt) 与 [Amyuni 许可](Amyuni.txt) 随驱动分发。Windows 发布包中的 Notices 目录还包含构建器根据实际依赖整理的声明。
