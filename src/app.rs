// SPDX-License-Identifier: GPL-3.0-or-later
//! 顶层：页面切换、拖入分发、深浅色 / 语言 / 界面缩放。
//!
//! 这里只串联，不画控件：标题栏、侧栏、设置页在 [`crate::ui`] 下，两个工具页在
//! [`crate::pages`] 下。
//!
//! ## 两页同时活着
//!
//! 两个工具页的状态一直都在，不因切页而重建；每帧**两页都收一次后台消息**，
//! 只画当前那一页。所以可以一边在「字幕渲染」里跑一部长片，一边切到「字幕编码」
//! 排下一批——两个 CLI 各跑各的，日志各记各的。
//!
//! ## 设置只有一份
//!
//! 深浅色、语言、缩放都只存在这里（并写进 exe 旁边的 `subvox.ini`）。标题栏右上角
//! 的快捷键与设置页改的是同一份状态，所以两处天然同步，不存在"这边改了那边没变"。

use crate::pages;
use crate::ui::{self, theme};
use egui::ThemePreference;
use std::path::PathBuf;
use subvox::avs::model::job as avs_job;
use subvox::config;
use subvox::i18n::{self, Lang, t};
use subvox::supes::model::job as enc_job;

/// 当前显示的页面。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    /// ASS/SSA/SRT 字幕渲染
    Avs,
    /// BDN+XML / SUP / PES 编码与转换
    Supes,
    /// 设置
    Settings,
}

impl Page {
    /// 侧栏与标题栏上的名字。
    pub fn title(self) -> &'static str {
        match self {
            Self::Avs => t("字幕渲染", "Render"),
            Self::Supes => t("字幕编码", "Encode"),
            Self::Settings => t("设置", "Settings"),
        }
    }

    fn as_key(self) -> &'static str {
        match self {
            Self::Avs => "avs",
            Self::Supes => "supes",
            Self::Settings => "settings",
        }
    }

    fn from_key(s: &str) -> Option<Self> {
        match s {
            "avs" => Some(Self::Avs),
            "supes" => Some(Self::Supes),
            // 短暂的统一页实验配置映射回渲染页；编码页本身仍是 "supes"。
            "process" => Some(Self::Avs),
            "settings" => Some(Self::Settings),
            _ => None,
        }
    }
}

/// 启动时多排一遍版的帧数（见 `update`）。
const STARTUP_FRAMES: u32 = 3;

/// 启动时页面内容晚于窗口多久开始滑入（秒）：让系统的开窗动画先走一段，内容再跟上，
/// 两层动画不挤在同一刻。
const STARTUP_CONTENT_DELAY: f64 = 0.12;

/// 界面缩放的上下限（读配置、Ctrl +/- 时的兜底）。设置页的滑块只停在 [`ZOOM_STEPS`] 上。
pub const ZOOM_RANGE: std::ops::RangeInclusive<f32> = 0.5..=3.0;
/// 设置页滑块的固定档位：与 Windows「缩放」设置同一路的整齐倍率。再小字就读不清，
/// 再大 1080p 屏上窗口就放不下。
pub const ZOOM_STEPS: [f32; 9] = [0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0];

/// 启动前就要知道的设置（语言、缩放决定第一帧和窗口尺寸）。
#[derive(Debug, Clone, Copy)]
pub struct Settings {
    pub theme: ThemePreference,
    pub lang: Lang,
    pub zoom: f32,
    pub page: Page,
    pub accent: theme::Accent,
    /// 侧栏是否收起成一列图标。
    pub collapsed: bool,
    /// 上次关闭时窗口（未最大化时）的内容区尺寸，**不含界面缩放**的系统逻辑像素。
    pub window: Option<[f32; 2]>,
    /// 上次关闭时是否最大化。
    pub maximized: bool,
    /// 云母背景。
    pub mica: bool,
}

impl Settings {
    /// 从 `subvox.ini` 读；缺项或读不出来就用出厂值。
    pub fn load() -> Self {
        Self {
            theme: config::get("theme")
                .and_then(|v| theme_from_key(&v))
                // 出厂跟随系统：第一次打开就和桌面其它程序一个深浅
                .unwrap_or(ThemePreference::System),
            lang: config::get("lang")
                .and_then(|v| Lang::from_key(&v))
                .unwrap_or(Lang::Zh),
            zoom: config::get("zoom")
                .and_then(|v| v.trim().trim_end_matches('%').parse::<f32>().ok())
                .map(|z| if z > 10.0 { z / 100.0 } else { z }) // 手写成 125 也认
                .filter(|z| z.is_finite())
                .map(|z| z.clamp(*ZOOM_RANGE.start(), *ZOOM_RANGE.end()))
                .unwrap_or(1.0),
            page: config::get("page")
                .and_then(|v| Page::from_key(&v))
                .filter(|p| *p != Page::Settings) // 设置页不作为启动页
                .unwrap_or(Page::Avs),
            // 出厂灰色：中性、不抢内容
            accent: config::get("accent")
                .and_then(|v| theme::Accent::from_key(&v))
                .unwrap_or(theme::Accent::Gray),
            collapsed: config::get("sidebar").as_deref() == Some("collapsed"),
            window: config::get("window_size").and_then(|v| {
                let (w, h) = v.split_once(',')?;
                let (w, h) = (w.trim().parse::<f32>().ok()?, h.trim().parse::<f32>().ok()?);
                (w.is_finite() && h.is_finite() && w > 100.0 && h > 100.0).then_some([w, h])
            }),
            maximized: config::get("window_maximized").as_deref() == Some("1"),
            // 出厂开着（只在支持的平台上）
            mica: ui::mica::Mica::SUPPORTED && config::get("mica").as_deref() != Some("0"),
        }
    }
}

fn theme_key(p: ThemePreference) -> &'static str {
    match p {
        ThemePreference::System => "system",
        ThemePreference::Dark => "dark",
        ThemePreference::Light => "light",
    }
}

fn theme_from_key(s: &str) -> Option<ThemePreference> {
    match s.trim() {
        "system" => Some(ThemePreference::System),
        "dark" => Some(ThemePreference::Dark),
        "light" => Some(ThemePreference::Light),
        _ => None,
    }
}

pub struct App {
    /// egui 上下文的句柄（它本身就是 `Arc`，克隆很便宜）。切页动画要用，
    /// 而 `set_page` 被侧栏与拖入分发两处调用，不必各自再传一次。
    ctx: egui::Context,
    pub page: Page,
    /// 最近一个**工具**页。在设置页上拖进文件夹时，交给它。
    last_tool: Page,
    pub avs: pages::avs::App,
    pub supes: pages::supes::App,
    /// 深浅色偏好：跟随系统 / 固定深色 / 固定浅色。
    ///
    /// 存下来才能画出"现在是跟随还是固定"——只调 `ctx.set_theme` 的话，界面只
    /// 知道当下是深是浅，不知道这是系统给的还是用户钉的。
    pub theme: ThemePreference,
    /// 已生效并已保存的界面缩放。
    pub zoom: f32,
    /// 设置页滑块拖动中的值。松手才生效——边拖边缩放的话，滑块自己也跟着变大
    /// 变小，指针底下的位置一直在跑，根本拖不准。
    pub zoom_draft: Option<f32>,
    /// 上一帧看到的 `ctx.zoom_factor()`。与它不同就说明缩放刚变过（设置页、
    /// Ctrl +/-、Ctrl+滚轮都走这里），要记进配置、要让窗口跟上。
    seen_zoom: f32,
    /// 已经画了几帧。启动头几帧要多排一遍版，见 `update`。
    frames: u32,
    /// 当前强调色。
    pub accent: theme::Accent,
    /// 侧栏是否收起成一列图标。
    pub collapsed: bool,
    /// 设置页里正打开着的「参数信息」弹窗：`(标题, CLI 的完整帮助)`。
    pub cli_help: Option<ui::cli_help::CliHelp>,
    /// 正在进行的应用内更新下载；有值时外层画下载弹窗。
    pub updater: Option<crate::update::Download>,
    /// 最近一次**未最大化**时的窗口尺寸（egui 点，含缩放）。关窗时写进配置——最大化
    /// 状态下关掉的，下次仍要按最大化之前的尺寸还原。
    normal_size: Option<egui::Vec2>,
    /// 云母背景是否开着，以及它的状态（壁纸纹理等）。
    pub mica_on: bool,
    mica: ui::mica::Mica,
}

impl App {
    /// 处理页由 `main` 在后台线程里提前建好（见那里的说明）。
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        s: Settings,
        avs: pages::avs::App,
        supes: pages::supes::App,
    ) -> Self {
        theme::install(&cc.egui_ctx);
        if let Some(c) = config::get("accent_rgb").and_then(|v| theme::from_hex(&v)) {
            theme::set_custom_color(&cc.egui_ctx, c);
        }
        theme::set_accent(&cc.egui_ctx, s.accent);
        theme::set_mica(&cc.egui_ctx, s.mica);
        theme::apply(&cc.egui_ctx, s.theme);
        // 直接写进 options，而不是 `set_zoom_factor`：后者要等**第一帧画完**才生效，
        // 于是第一帧按 100% 画、第二帧跳到保存的比例，启动时整屏闪一下。写进
        // options 的值在第一帧开始时就用上。
        cc.egui_ctx.options_mut(|o| o.zoom_factor = s.zoom);
        Self {
            ctx: cc.egui_ctx.clone(),
            accent: s.accent,
            collapsed: s.collapsed,
            cli_help: None,
            updater: None,
            normal_size: None,
            mica_on: s.mica,
            mica: ui::mica::Mica::default(),
            page: s.page,
            last_tool: s.page,
            avs,
            supes,
            theme: s.theme,
            zoom: s.zoom,
            zoom_draft: None,
            // 故意与实际缩放不同：第一帧就走一遍"缩放变了"，把窗口下限按显示器校正
            seen_zoom: f32::NAN,
            frames: 0,
        }
    }

    // ---------- 设置（标题栏快捷键与设置页共用） ----------

    pub fn set_theme(&mut self, ctx: &egui::Context, pref: ThemePreference) {
        self.theme = pref;
        theme::apply(ctx, pref);
        config::set("theme", theme_key(pref));
    }

    pub fn set_accent(&mut self, accent: theme::Accent) {
        self.accent = accent;
        theme::set_accent(&self.ctx, accent);
        config::set("accent", accent.as_key());
    }

    /// 在色环上取色：立即生效；`save` 为真时才写配置（拖动中不必每帧写盘）。
    pub fn set_custom_accent(&mut self, color: egui::Color32, save: bool) {
        theme::set_custom_color(&self.ctx, color);
        if self.accent != theme::Accent::Custom {
            self.accent = theme::Accent::Custom;
            theme::set_accent(&self.ctx, theme::Accent::Custom);
        }
        if save {
            config::set("accent", theme::Accent::Custom.as_key());
            config::set("accent_rgb", &theme::to_hex(color));
        }
    }

    /// 开 / 关云母背景。
    pub fn set_mica(&mut self, on: bool) {
        let on = on && ui::mica::Mica::SUPPORTED;
        self.mica_on = on;
        theme::set_mica(&self.ctx, on);
        config::set("mica", if on { "1" } else { "0" });
    }

    /// 收起 / 展开侧栏。宽度的过渡动画在 `update` 里按目标宽度插值。
    pub fn toggle_sidebar(&mut self) {
        self.collapsed = !self.collapsed;
        config::set(
            "sidebar",
            if self.collapsed {
                "collapsed"
            } else {
                "expanded"
            },
        );
    }

    pub fn set_lang(&mut self, lang: Lang) {
        i18n::set_lang(lang);
        config::set("lang", lang.as_key());
    }

    /// 设定界面缩放。下一帧生效；生效后由 [`Self::track_zoom`] 记进配置并调整窗口。
    pub fn set_zoom(&mut self, ctx: &egui::Context, zoom: f32) {
        let z = zoom.clamp(*ZOOM_RANGE.start(), *ZOOM_RANGE.end());
        ctx.set_zoom_factor((z * 100.0).round() / 100.0);
    }

    pub fn set_page(&mut self, page: Page) {
        if page == self.page {
            return;
        }
        self.page = page;
        ui::anim::page_switched(&self.ctx);
        if page != Page::Settings {
            self.last_tool = page;
            config::set("page", page.as_key());
        }
    }

    /// 某一页是否正在跑任务。
    pub fn busy(&self, page: Page) -> bool {
        match page {
            Page::Avs => self.avs.is_running(),
            Page::Supes => self.supes.is_running(),
            Page::Settings => false,
        }
    }

    // ---------- 拖入分发 ----------

    /// 把路径分给两页：字幕（.ass/.ssa/.srt）进「字幕渲染」，BDN+XML / SUP / PES
    /// 进「字幕编码」。文件夹看里面有什么，两种都有就两边各收一份。
    ///
    /// 两边都认不出的交给当前页——它会在日志里说清楚为什么没收。当前页一个都没
    /// 收到、另一页收到了，就切过去：拖进来的东西去了哪，用户要看得见。
    pub fn route_paths(&mut self, paths: Vec<PathBuf>) {
        let (split, paths): (Vec<_>, Vec<_>) =
            paths.into_iter().partition(|p| enc_job::is_split_source(p));
        let mut render = Vec::new();
        let mut encode = Vec::new();
        let mut rest = Vec::new();
        for p in paths {
            if p.is_dir() {
                let entries: Vec<_> = std::fs::read_dir(&p)
                    .map(|rd| rd.flatten().map(|e| e.path()).collect())
                    .unwrap_or_default();
                let has_render = entries.iter().any(|e| avs_job::is_subtitle(e));
                let has_encode = entries.iter().any(|e| enc_job::is_input(e));
                if has_render {
                    render.push(p.clone());
                }
                if has_encode {
                    encode.push(p.clone());
                }
                if !has_render && !has_encode {
                    rest.push(p);
                }
            } else if avs_job::is_subtitle(&p) {
                render.push(p);
            } else if enc_job::is_input(&p) {
                encode.push(p);
            } else {
                rest.push(p);
            }
        }

        let got_render = !render.is_empty();
        let got_encode = !encode.is_empty() || !split.is_empty();
        if !split.is_empty() {
            self.supes.accept_split_sources(split);
        }
        if got_render {
            self.avs.accept_paths(render);
        }
        if !encode.is_empty() {
            self.supes.accept_paths(encode);
        }

        // 两边都认不出的交给当前工具页，让它在自己的日志里说明原因；在设置页
        // 拖入时则交给最近使用的工具页。
        let had_rest = !rest.is_empty();
        if had_rest {
            let fallback = if self.page == Page::Settings {
                self.last_tool
            } else {
                self.page
            };
            match fallback {
                Page::Avs => self.avs.accept_paths(rest),
                Page::Supes => self.supes.accept_paths(rest),
                Page::Settings => {}
            }
        }

        // 只有一种输入时直接切到那一页；两种都有时留在当前页，避免拖一次文件夹
        // 就把用户从正在看的队列里拽走。
        match (got_render, got_encode) {
            (true, false) => self.set_page(Page::Avs),
            (false, true) => self.set_page(Page::Supes),
            _ if self.page == Page::Settings && had_rest => {
                self.set_page(self.last_tool);
            }
            _ => {}
        }
    }

    // ---------- 窗口尺寸 ----------

    /// 每帧记下未最大化时的窗口尺寸（只是读一下已有的输入，没有开销）。
    fn track_window_size(&mut self, ctx: &egui::Context) {
        let (inner, maximized) = ctx.input(|i| {
            let v = i.viewport();
            (
                v.inner_rect.map(|r| r.size()),
                v.maximized.unwrap_or(false) || v.fullscreen.unwrap_or(false),
            )
        });
        if !maximized && let Some(size) = inner {
            self.normal_size = Some(size);
        }
    }

    /// 关窗时把尺寸与最大化状态写进配置，下次按它开窗（见 `main`）。
    ///
    /// 存的是**不含界面缩放**的尺寸（egui 点 × 缩放倍率 = 系统逻辑像素）：窗口是在
    /// 缩放生效之前按系统逻辑像素建出来的，这样存、这样用，两边口径一致；之后改了
    /// 缩放比例，窗口的实际大小也不会跟着变。
    fn save_window_size(&self, ctx: &egui::Context) {
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        config::set("window_maximized", if maximized { "1" } else { "0" });
        if let Some(size) = self.normal_size {
            let z = ctx.zoom_factor();
            config::set(
                "window_size",
                &format!("{:.1},{:.1}", size.x * z, size.y * z),
            );
        }
    }

    // ---------- 缩放 ----------

    /// 缩放刚变过：记进配置，让窗口下限跟上。
    fn track_zoom(&mut self, ctx: &egui::Context) {
        let z = ctx.zoom_factor();
        if z == self.seen_zoom {
            return;
        }
        let first = self.seen_zoom.is_nan();
        self.seen_zoom = z;
        if !first && (z - self.zoom).abs() > 1e-4 {
            self.zoom = z;
            config::set("zoom", &format!("{z:.2}"));
        }
        fit_window(ctx);
    }
}

/// 让窗口在当前缩放下仍然摆得开整个界面。
///
/// 尺寸以 egui 的点为单位，而点已经含了缩放（`pixels_per_point = 缩放 × 系统
/// DPI`），所以下限永远是同一个 [`crate::BASE_WINDOW`]——放大 125% 时它自动就是
/// 1.25 倍的像素。窗口比下限小就撑大到下限；**不超过显示器**，否则 200% 缩放在
/// 小屏上会开出一个伸到屏幕外的窗口。缩小时不去收窄窗口：用户拖出来的大小该留着。
pub fn fit_window(ctx: &egui::Context) {
    let base = egui::vec2(crate::BASE_WINDOW[0], crate::BASE_WINDOW[1]);
    let (monitor, inner, maximized) = ctx.input(|i| {
        let v = i.viewport();
        (
            v.monitor_size,
            v.inner_rect.map(|r| r.size()),
            v.maximized.unwrap_or(false) || v.fullscreen.unwrap_or(false),
        )
    });
    let min = match monitor {
        Some(m) if m.x > 100.0 && m.y > 100.0 => base.min(m * 0.96),
        _ => base,
    };
    ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(min));
    let cur = inner.unwrap_or_else(|| ctx.screen_rect().size());
    if !maximized && (cur.x + 0.5 < min.x || cur.y + 0.5 < min.y) {
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(cur.max(min)));
    }
}

impl eframe::App for App {
    /// 清屏色跟随主题底色：卡片之间的缝露出来的就是它。
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        theme::clear_color(visuals)
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // 关窗（关闭键、Alt+F4、任务栏右键关闭都走这里）：不等 eframe 慢慢收尾。
        //
        // eframe 的正常流程是把这一帧画完、再销毁整个 DX12 设备，前后半秒到一秒多，
        // 窗口在这期间一直挂在屏幕上。这里先藏窗，停掉还在跑的 CLI 子进程（它们
        // 不会随本进程自动结束），然后直接退出进程——显卡资源由系统回收。
        // 设置在改动的当下就已写盘，没有需要收尾保存的东西。
        self.track_window_size(ctx);
        if ctx.input(|i| i.viewport().close_requested()) {
            ui::window_chrome::hide_now();
            self.save_window_size(ctx);
            // 先按正常途径停掉 CLI（它们会收到终止）；作业对象是兜底
            self.avs.cancel();
            self.supes.cancel();
            ui::window_chrome::quit();
        }
        // 启动时模块会"闪一下"：面板高度、表格列宽、卡片尺寸都要先量一遍内容才定得
        // 下来，头一两帧画出来的位置和之后的不一样。头几帧每帧都要求 egui 把这一帧
        // **丢掉重排一遍**再画（多排的那一遍不上屏），所以第一帧就已经是最终布局。
        // 只在启动时这么做，平时不多花一遍排版。
        //
        // 窗口第一次显示时由系统播放打开动画（Windows 的 DWM 淡入放大、macOS 与
        // Linux 各自窗口管理器的动画）；页面内容在第一帧就挂上入场动画，窗口淡入之后
        // 内容再从下方滑上来——与原生应用启动的层次一致。
        if self.frames < STARTUP_FRAMES {
            self.frames += 1;
            if self.frames == 1 {
                ui::anim::start_after(ctx, STARTUP_CONTENT_DELAY);
            }
            ctx.request_discard("startup layout");
            ctx.request_repaint();
        }
        // 云母背景画在最底层，后面的面板都叠在它上面
        self.mica.paint(ctx, self.mica_on);

        // 两页都收消息：不在眼前的那一页也可能正在跑
        self.avs.poll();
        self.supes.poll();
        self.track_zoom(ctx);

        // 拖入：egui 把整帧内落下的文件攒在 raw.dropped_files 里
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if !dropped.is_empty() {
            self.route_paths(dropped);
        }

        // 声明顺序决定从外到内：侧栏最先，从窗口顶一直铺到底；标题栏只盖右边
        // 那一块；余下的区域归当前页。侧栏直接落在窗口底色上，右缘一道细线。
        let target = if self.collapsed {
            ui::sidebar::COLLAPSED_WIDTH
        } else {
            ui::sidebar::WIDTH
        };
        let width = ctx.animate_value_with_time(egui::Id::new("sidebar_width"), target, 0.22);
        egui::SidePanel::left("sidebar")
            .exact_width(width)
            .resizable(false)
            .show_separator_line(false)
            .frame(theme::chrome(ctx))
            .show(ctx, |ui| ui::sidebar::show(self, ui));
        egui::TopBottomPanel::top("title")
            .exact_height(ui::window_chrome::TITLE_H)
            .show_separator_line(false)
            .frame(theme::chrome(ctx))
            .show(ctx, |ui| ui::title_bar::show(self, ui));
        match self.page {
            Page::Avs => self.avs.show(ctx),
            Page::Supes => self.supes.show(ctx),
            Page::Settings => {
                theme::page_header(ctx, "settings", t("设置", "Settings"));
                egui::CentralPanel::default()
                    .frame(theme::gap(theme::PAGE_LEFT, 0, 0, 12))
                    .show(ctx, |ui| {
                        ui::anim::enter(ui, |ui| ui::settings::show(self, ui))
                    });
            }
        }

        // 更新下载弹窗与具体页面无关：下载中切页也不应丢失状态
        ui::updater::show(self, ctx);

        // 拖入悬停时给一层提示，让人知道松手会发生什么
        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            theme::drop_hint(
                ctx,
                t(
                    "松开以导入：.ass / .ssa / .srt → 字幕渲染，.xml / .sup / .pes → 字幕编码",
                    "Drop to import: .ass / .ssa / .srt → Render, .xml / .sup / .pes → Encode",
                ),
            );
        }
        // 四边缩放热区放在最后：光标形状以最后一次设置为准
        ui::window_chrome::resize_edges(ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_theme_keys_round_trip() {
        for p in [
            ThemePreference::System,
            ThemePreference::Dark,
            ThemePreference::Light,
        ] {
            assert_eq!(theme_from_key(theme_key(p)), Some(p));
        }
    }

    #[test]
    fn test_page_keys_round_trip() {
        for p in [Page::Avs, Page::Supes, Page::Settings] {
            assert_eq!(Page::from_key(p.as_key()), Some(p));
        }
    }

    /// 窗口下限必须装得下一个完整的工具页。
    #[test]
    fn test_base_window_holds_a_page() {
        assert!(crate::BASE_WINDOW[0] >= crate::PAGE_SIZE[0] + ui::sidebar::WIDTH);
        assert!(crate::BASE_WINDOW[1] > crate::PAGE_SIZE[1]);
        assert!(ZOOM_STEPS.iter().all(|z| ZOOM_RANGE.contains(z)));
        assert!(ZOOM_STEPS.windows(2).all(|w| w[0] < w[1]), "档位要从小到大");
        assert!(ZOOM_STEPS.contains(&1.0), "100% 必须是一个档位");
    }
}
