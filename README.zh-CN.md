<div align="center">

<img src="assets/icon/top.png" alt="SubVox" height="72">

# SubVox

**蓝光字幕渲染与编码一体化工具 —— 图形界面与命令行双形态。**

[![构建](https://github.com/cgyihai/SubVox/actions/workflows/build.yml/badge.svg)](https://github.com/cgyihai/SubVox/actions/workflows/build.yml)
[![许可证: GPL v3](https://img.shields.io/badge/License-GPLv3-blue.svg)](LICENSE)
[![平台](https://img.shields.io/badge/platform-Windows%20%7C%20Linux%20%7C%20macOS-lightgrey)](#下载)

[English](README.md) · **简体中文** · [日本語](README.ja.md) · [한국어](README.ko.md)

</div>

---

## SubVox 是什么？

SubVox 把字幕成品变成蓝光制作可用的素材，一条龙完成：

- **渲染**：用真正的 **VSFilterMod** 渲染器把 ASS/SSA/SRT 字幕渲染成 BDN+XML + PNG 位图——逐帧精确、各平台输出一致——并可继续编码成蓝光 PGS 流（SUP / PES + MUI）。
- **编码与转换**：BDN+XML、SUP、PES+MUI 之间互转，流信息检查，BDMV 拆分与重打包。
- **两种用法随你选**：交互操作用图形界面（`subvox`），批处理与流水线用统一命令行（`supes`）。

渲染插件**以可见的 CSRI 模块随包发行**——CI 编译跨平台的 [cgyihai/VSFilterMod](https://github.com/cgyihai/VSFilterMod)，并放进每个程序的 `csri` 文件夹。不需要再单独安装渲染器。

## 软件截图

| 字幕渲染 | 字幕编码 | 设置 |
| --- | --- | --- |
| <picture><source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/CN04.jpg"><img src="assets/screenshots/CN01.jpg" alt="字幕渲染"></picture> | <picture><source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/CN05.jpg"><img src="assets/screenshots/CN02.jpg" alt="字幕编码"></picture> | <picture><source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/CN06.jpg"><img src="assets/screenshots/CN03.jpg" alt="设置"></picture> |

## 功能特性

- **逐帧精确的渲染**——VSFilterMod 渲染引擎运行在隔离的工作进程中，多任务并行既快又稳。
- **类型感知的工作区**——拖入 `.ass`/`.ssa`/`.srt` 走渲染，拖入 `.xml`/`.sup`/`.pes` 或蓝光原盘文件夹走编码；不适用的选项自动锁定，适用的才会亮起。
- **开箱即用的默认值**——覆盖策略、调度、进度输出全部按实战调好；生成的命令行始终可见可复制，进阶用户随取随用。
- **ISO 639-2 语言选择器**——可输入也可下拉选择完整语言表（T/B 两套代码齐全），常用语种按界面语言本地化。
- **自适应界面**——中英双语、浅色/深色/跟随系统主题、强调色、Win11 云母效果、界面缩放；参数面板随窗口宽窄自动重排，绝不溢出。
- **真正的跨平台**——CI 为每个发行版构建 Windows x86_64/aarch64、Linux x86_64/aarch64、macOS arm64/x86_64 六个目标；macOS 保留原生红绿灯窗口按钮。
- **一个 CLI 管全部**——`supes` 覆盖编码、转换、渲染、比对；GUI 与 CLI 共用同一份核心，结果逐位一致。
- **内置自动更新**——新版本可在软件内直接下载，带进度与完整性校验；始终保留手动下载入口，完成后自动关闭、替换并重启。

## 下载

从 [**Releases**](https://github.com/cgyihai/SubVox/releases) 下载对应平台的压缩包。GUI 与 CLI 已拆成独立发行物：

- `SubVox-GUI-<平台>.zip`——图形界面。Windows / Linux 请让 `subvox` 与 `csri` 文件夹保持在一起；macOS 是可双击的 `SubVox.app`，启动时不会再打开终端。
- `SUPes-CLI-<平台>.zip`——统一命令行工具 `supes`。

两类压缩包都带有匹配的 `csri/` 渲染模块。Windows / Linux 请让它留在可执行文件旁边；macOS 则已放进 `SubVox.app` 内。解压即用，无需安装。

## 图形界面用法

1. **添加字幕**——双击文件列表，或把 `.ass`/`.ssa`/`.srt` 文件（或整个文件夹）拖进窗口渲染；拖入 `.xml`/`.sup`/`.pes` 或蓝光文件夹则进入编码。文件会自动分流到正确的页面。
2. **调整参数**——分辨率、帧率、语言代码、位图模式、PNG 格式、蓝光流、色彩空间，全部一键设置；其余参数使用经过验证的默认值。
3. **开始处理**——进度与日志实时可见，任务运行中可以继续排队下一批；需要复现某次任务时，完整命令行一键复制。

## 命令行用法

```bash
# 渲染 ASS/SSA/SRT 字幕为 BDN+XML（可选继续编码 PGS）
supes render-ass movie.ass

# BDN+XML / SUP / PES+MUI 编码与转换（原 SUPes 语法）
supes -i movie.xml -o movie
supes encode -i movie.xml -o movie   # 显式别名，完全等价

# 比对两份 BDN+XML 工程
supes bdn-diff left.xml right.xml
```

每个子命令都自带文档——`supes render-ass --help`、`supes encode --help`——GUI 的「设置 → 参数信息」里有完整参考。

## 从源码构建

需要稳定的 Rust 工具链；编译渲染插件还需要 Python + Meson + Ninja。

```bash
git clone https://github.com/cgyihai/SubVox.git
cd SubVox
cargo build --release          # GUI：target/release/subvox · CLI：target/release/supes
cargo test --workspace
```

VSFilterMod 插件是独立的姊妹项目：要打出完整包，先构建 [cgyihai/VSFilterMod](https://github.com/cgyihai/VSFilterMod)，把产物 `VSFilterMod.dll` / `vsfiltermod.so` / `vsfiltermod.dylib` 放进可执行文件旁边的 `csri` 文件夹；macOS `.app` 则放在 `Contents/Resources/csri`。[CI 工作流](.github/workflows/build.yml)对六个平台做的就是这件事，可直接当作参考流程。

第三方依赖全部由 Cargo 在编译期拉取（含按提交号锁定的 [libimagequant](https://github.com/ImageOptim/libimagequant)），仓库本身不携带任何第三方库的 vendored 副本。

## 许可证

SubVox 是自由软件，采用 [GNU 通用公共许可证 v3.0](LICENSE)（或您自行选择的更新版本）。

用大白话说：

- **随便用、随便学、随便改、随便分享**——都是自由的。
- **开源传染**——分发 SubVox 或其衍生作品时，必须以相同许可证公开您的源代码。开源的，永远开源。
- **商业使用**——遵守 GPL 的前提下商用没有问题；如果想把 SubVox 用于**闭源商业产品**或其他不符合 GPL 条款的场景，请联系作者取得商业授权——在 [GitHub 仓库](https://github.com/cgyihai/SubVox) 开 issue 即可，我们很好说话，尽管来问。

SubVox 随附的 [VSFilterMod](https://github.com/cgyihai/VSFilterMod) 与编译期依赖的 [libimagequant](https://github.com/ImageOptim/libimagequant) 各自保留其原有许可证。界面使用的 Fluent UI System Icons 遵循 MIT 许可证。

## 支持这个项目

SubVox 是作者在业余时间用爱发电的开源项目。如果它帮你省下了字幕制作的功夫，不妨请作者喝一杯咖啡——每一杯都是实实在在的鼓励，也是更新继续下去的动力。先谢过了！❤

| 支付宝 | 微信支付 |
| --- | --- |
| <img src="assets/Donate/alipay.jpg" alt="支付宝" width="240"> | <img src="assets/Donate/weixin.jpg" alt="微信支付" width="240"> |

## 致谢

- [VSFilterMod](https://github.com/cgyihai/VSFilterMod)——SubVox 的跨平台字幕渲染核心。
- xy-VSFilter、libass、libimagequant、egui 与 Rust 生态的作者们——站在巨人的肩膀上。
