// SPDX-License-Identifier: GPL-3.0-or-later
//! SubVox —— 字幕渲染（bdnify）与字幕编码（SUPes）合一的图形前端。
//!
//! 版本 1.0.0 · 作者：LINMENG
//!
//! ## 它是什么
//!
//! 原来是两个独立的程序：`avs2bdnxml_gui`（ASS → BDN+XML / SUP / PES）与
//! `supes_gui`（BDN+XML / SUP / PES → 蓝光 PGS）。现在二者共用同一套核心与同一个
//! 外壳，左侧导航分为「字幕渲染」与「字幕编码」两页；两页可同时保持各自任务状态。
//!
//! 渲染与编码核心都直接编进本程序。只有 VSFilterMod 并行渲染
//! 出于隔离需要，会启动**本程序自身的隐藏工作进程副本**；发布版把跨平台
//! VSFilterMod 动态库放在随包的 `csri` 插件目录中。跨平台命令行 `supes` 单独编译发布。
//!
//! ## 分层
//!
//! ```text
//! lib:  avs/  supes/     两个工具的数据层与执行层（参数映射、协议解析）
//!       i18n  config     界面语言、exe 旁边的 subvox.ini
//! bin:  pages/avs/       字幕渲染页（状态 + 面板）
//!       pages/supes/     字幕编码页（状态 + 面板）
//!       ui/              外壳：标题栏、侧栏、设置页，以及共用的主题与窗口外框
//!       app.rs           顶层：页面切换、拖入分发、深浅色 / 语言 / 缩放
//! ```

// Windows 下不要额外弹一个控制台窗口（release 才生效，debug 保留控制台看 panic）。
#![cfg_attr(
    all(not(debug_assertions), target_os = "windows"),
    windows_subsystem = "windows"
)]

mod app;
mod pages;
mod ui;
mod update;

/// 程序名与版本（标题栏、侧栏、设置页的「关于」都用它）。
pub const APP_NAME: &str = "SubVox";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const AUTHOR: &str = "LINMENG";

/// 一个工具页的最小尺寸（逻辑点，不含侧栏与标题栏）。
///
/// 由原来两个独立程序的窗口下限（1040 × 660）而来：参数面板四列、SUPes 选项一行
/// 都是按那个内容宽度排的。页面左侧离导航 14（`theme::PAGE_LEFT`）、右侧 28
/// （`theme::PAGE_MARGIN`），比原来两侧各 8 宽出 26；左上角多了页面标题、底栏下方的安全距离也放宽到 28，高度加 62。
pub const PAGE_SIZE: [f32; 2] = [1066.0, 722.0];

/// 窗口的基准尺寸 = 页面 + 左侧导航 + 标题栏，**也是 100% 缩放下的下限**。
///
/// 界面缩放不是 100% 时，启动尺寸与下限按比例放大（见 [`app::fit_window`]），
/// 保证放大后的界面仍然摆得开。
pub const BASE_WINDOW: [f32; 2] = [
    PAGE_SIZE[0] + ui::sidebar::WIDTH,
    PAGE_SIZE[1] + ui::window_chrome::TITLE_H,
];

/// 窗口图标（标题栏左上角、任务栏预览）。
///
/// 读的是 `assets/icon/icon.png`，和 `build.rs` 打进 Windows 资源段的那份**同一个来源**。
/// 图标在编译期就随二进制走——只拷了 exe 也有图标。
fn app_icon() -> egui::IconData {
    let bytes = include_bytes!("../assets/icon/icon.png");
    match image::load_from_memory_with_format(bytes, image::ImageFormat::Png) {
        Ok(img) => {
            let rgba = img.to_rgba8();
            let (width, height) = rgba.dimensions();
            egui::IconData {
                rgba: rgba.into_raw(),
                width,
                height,
            }
        }
        // 解不出来也不该让程序起不来，给一张空图标即可
        Err(_) => egui::IconData {
            rgba: vec![0; 4],
            width: 1,
            height: 1,
        },
    }
}

/// 标题栏自绘（见 `ui::window_chrome`）。
///
/// macOS：系统标题栏透明、内容铺到顶，**原生红绿灯保留**；
/// 其他平台：去掉系统边框，窗口按钮与缩放全部自己处理。
fn frameless(v: egui::ViewportBuilder) -> egui::ViewportBuilder {
    if ui::window_chrome::IS_MAC {
        v.with_fullsize_content_view(true)
            .with_titlebar_shown(false)
            .with_title_shown(false)
    } else {
        v.with_decorations(false)
    }
}

/// 渲染/编码工作进程入口。
///
/// VSFilterMod 的全局状态不适合在 GUI 进程里并行常驻；同时 GUI 不能再依赖
/// 单独的 CLI 二进制。折中是把统一引擎编进 GUI 本体，并用**当前 exe 的副本**
/// 做隔离工作进程：发布目录里不再需要 `supes.exe` 参与 GUI 运行，崩溃/终止
/// 语义却仍与 CLI 一样可靠。参数协议与 `supes` CLI 完全相同。
fn engine_entry() -> Option<std::process::ExitCode> {
    let mut args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let first = args.get(1)?.to_string_lossy().into_owned();
    if matches!(
        first.as_str(),
        "render-ass" | "render" | "bdn-diff" | "internal-dll-server" | "internal-merge"
    ) {
        return Some(subvox_engine::entry_from(args));
    }
    if first == "encode" {
        args.remove(1);
        return Some(supes_core::cli_runner::entry_from(args));
    }
    // 原 SUPes 语法以 -i/--input 等选项开头；也覆盖 --version/--help。
    if first.starts_with('-') {
        return Some(supes_core::cli_runner::entry_from(args));
    }
    None
}

fn main() -> std::process::ExitCode {
    if let Some(code) = update::helper_entry() {
        return code;
    }
    if let Some(code) = engine_entry() {
        return code;
    }
    match run_gui() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("SubVox 启动失败：{e}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn run_gui() -> eframe::Result<()> {
    // 启动最慢的两件事——显卡驱动初始化、准备内置组件状态——都放到后台线程，
    // 与建事件循环、建窗口同时进行（实测串行时约 0.8 s，窗口出现前一直空等）
    // 先装好"本进程退出时连带结束所有子进程"，再启动任何子进程
    ui::window_chrome::kill_on_exit();
    ui::window_chrome::warm_up_gpu();
    // 设置先读：语言要在第一帧之前定下，窗口尺寸要按保存的缩放比例开
    let settings = app::Settings::load();
    subvox::i18n::set_lang(settings.lang);
    // 开了云母：马上在后台读壁纸、做模糊，与显卡初始化并行，第一帧就是云母
    if settings.mica {
        ui::mica::preload();
    }
    // 两个工具页的初始状态：确认内置核心与渲染插件可用。
    // 启动日志里的文字要按语言写，所以放在设好语言之后
    let pages = std::thread::spawn(|| (pages::avs::App::new(), pages::supes::App::default()));

    // 窗口在 egui 缩放生效**之前**就创建了，那时 1 点 = 1 个系统逻辑像素；
    // 所以这里直接给放大后的尺寸，缩放一生效，它正好就是 BASE_WINDOW 那么多点。
    let z = settings.zoom;
    let min_size = [BASE_WINDOW[0] * z, BASE_WINDOW[1] * z];
    // 上次关闭时的尺寸；比当前缩放下的下限小（比如之后调大了缩放）就撑到下限
    let size = settings
        .window
        .map(|[w, h]| [w.max(min_size[0]), h.max(min_size[1])])
        .unwrap_or(min_size);
    let mut native = eframe::NativeOptions {
        viewport: frameless(
            egui::ViewportBuilder::default()
                .with_inner_size(size)
                .with_min_inner_size(min_size)
                .with_maximized(settings.maximized)
                .with_title(APP_NAME)
                .with_drag_and_drop(true)
                .with_icon(app_icon())
                .with_app_id("subvox"), // Linux (Wayland/X11) 下的窗口归类与图标匹配
        ),
        // 跟随显示器刷新率。egui 按需重绘，静止时不烧 CPU；任务期间由子进程
        // 事件驱动重绘。Windows 上的渲染后端另行配置，见 `window_chrome::renderer`。
        vsync: true,
        ..Default::default()
    };
    // 帧率跟随**窗口所在**显示器的刷新率（Windows 上换成 wgpu + DX12 才做得到）
    ui::window_chrome::renderer(&mut native);
    // 命令行传进来的路径直接入列表：支持"把文件拖到 exe 图标上打开"，也支持从
    // 资源管理器的"打开方式"进来。与拖入窗口走同一条分发逻辑（按扩展名分到两页）。
    let args: Vec<std::path::PathBuf> = std::env::args_os().skip(1).map(Into::into).collect();
    eframe::run_native(
        APP_NAME,
        native,
        Box::new(move |cc| {
            ui::window_chrome::native_frame(cc);
            // Ctrl +/- 与 Ctrl+滚轮整体缩放界面；改动会记进设置，下次按它启动
            cc.egui_ctx.options_mut(|o| {
                o.zoom_with_keyboard = true;
                // 启动那几帧会主动要求重排（见 `App::update`），给足三遍，
                // 表格等自己也要重排的控件不会把名额用光
                o.max_passes = std::num::NonZeroUsize::new(3).unwrap();
            });
            // 后台那份这时早已做完（显卡初始化比它慢得多），join 基本不用等
            let (avs, supes) = pages.join().expect("初始化工具页的线程崩溃");
            update::spawn(cc.egui_ctx.clone());
            let mut app = app::App::new(cc, settings, avs, supes);
            if !args.is_empty() {
                app.route_paths(args);
            }
            Ok(Box::new(app))
        }),
    )
}
