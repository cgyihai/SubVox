# SubVox 开发约定

## 仓库结构

- Rust workspace：
  - `crates/supes-core` — PGS 编码 / 转换 / BDMV 分割核心（唯一副本，勿再复制）
  - `crates/bdnify-core` — BDN/PNG/像素处理核心
  - `crates/subvox-engine` — ASS/SSA/SRT 渲染调度、CSRI、隐藏 worker
  - `crates/supes-cli` — 统一 `supes` CLI
  - 根包 — SubVox GUI（`subvox`）
- 资源集中在 `assets/`：`assets/icon`（应用与 UI 图标）、`assets/Donate`（收款码）、`assets/screenshots`（README 截图）。
  路径大小写敏感（`Donate` 大写 D），Linux CI 会炸，改路径时全局审计引用。

## 关键架构决策（不要回退）

- 左侧导航保持三个独立页面：**字幕渲染 / 字幕编码 / 设置**。用户明确否决过页内切换的伪统一页，不要复活。
- 渲染必须走隔离 worker 进程——VSFilterMod 有跨线程/全局状态隐患，不能同地址空间并行实例化。
- 应用内自动更新通过“当前 exe 的临时副本 + 隐藏 `internal-self-update` 入口”替换安装目录；Windows 的 kill-on-close Job 必须保留 `BREAKAWAY_OK`，更新器 spawn 也必须保留 `CREATE_BREAKAWAY_FROM_JOB`。
- GUI 编码走进程内 `supes_core::cli_runner::run_direct`，不依赖外部 CLI。
- 正式发行版使用可见的 `csri/` 插件目录：Windows/Linux 放在 exe 旁，macOS 放在
  `SubVox.app/Contents/Resources/csri/`；不要恢复隐藏缓存释放或内嵌方案。
  CI 发布物已拆成 GUI zip 与 CLI zip，macOS GUI 必须是 `.app`，不要回退成裸 Mach-O 或合并包。
- 渲染参数区用「先测量再分行」的手动流式布局（`pack_rows`/`flow_fields`，src/pages/avs/options_panel.rs）——
  egui `horizontal_wrapped` 对嵌套横向子布局测量不可靠，会溢出不换行，不要再换回去。
- 第三方依赖一律编译期拉取，不 vendor 上传。imagequant 按提交号锁定 git 依赖（上游无 4.5.0 crates.io 版）。
  改动后必须同步提交 `Cargo.lock`（CI 用 `--locked`）。

## 验证标准流程

```powershell
cargo fmt --all -- --check
cargo check --workspace
cargo test --workspace
cargo build --release
```

- 全绿后把 release 的 `subvox.exe` / `supes.exe` 复制到 `dist/`。
- `dist/` 复制失败报 os error 5 = 有 SubVox 实例在运行占用 exe，先关闭。
- VSFilterMod 插件从 `D:\APP_Developer\VSFilterMod\VSFilterMod_cross-platform`（即 GitHub cgyihai/VSFilterMod）构建。
  本地开发可把产物 `VSFilterMod.dll` 放可执行文件旁或其 `csri/` 子目录；正式包统一用 `csri/`。
  CI 六平台（win x64+arm64 / linux x64+arm64 / mac arm64+x64）自动完成静态插件编译与 `csri/` 打包。

## 截图/窗口捕获注意事项

- 本机高 DPI 缩放下截图链路不可靠，捕获尺寸/裁剪会失真，不要把异常捕获当作真实渲染 bug 的依据。
- README 截图存 `assets/screenshots/`，README 用相对路径引用。

## 许可证

- GPLv3-or-later（SPDX 头 `GPL-3.0-or-later`）+ 商业授权双许可叙事见 README。
- 商业授权联系方式：GitHub issue。
