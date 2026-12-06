// SPDX-License-Identifier: GPL-3.0-or-later
//! 自绘窗口外框：标题栏的拖动、窗口按钮、四边缩放。
//!
//! 与 SubView（`SUBView_GUI/src/ui/window_chrome.rs`）是同一份实现，只改了图标
//! 来源和主题函数的调用方式。改其中一处时，另外几处也要跟着改。
//!
//! 系统标题栏的样式由操作系统决定，和界面主题对不上（深色界面顶着一条系统灰）。
//! 所以标题栏自己画，菜单也并进去，省下一整行。两个平台做法不同：
//!
//! * **Windows / Linux**：去掉系统边框，标题栏、最小化 / 最大化 / 关闭全部自绘。
//!   winit 的无边框窗口仍保留 `WS_CAPTION | WS_SIZEBOX` 样式，所以拖到屏幕边缘
//!   分屏、最大化动画这些系统行为都还在；但非客户区被清零后，系统不再提供
//!   拖边缩放，四边的缩放热区由 [`resize_edges`] 补上。
//! * **macOS**：**保留系统原生的红绿灯**，只把系统标题栏设为透明、内容铺到顶。
//!   不自绘红绿灯——原生那组才有全屏、悬停显示符号、按住 Option 变「缩放」
//!   这些系统行为，画出来的只是长得像。左上角让给它们（见侧栏的品牌区）。

use egui::{
    Color32, Context, CursorIcon, PointerButton, Rect, ResizeDirection, Sense, Ui, ViewportCommand,
    vec2,
};
use subvox::i18n::t;

/// 是否 macOS（红绿灯走原生）。
pub const IS_MAC: bool = cfg!(target_os = "macos");

/// 标题栏高度。
///
/// macOS 取 28：原生红绿灯按系统标题栏的标准高度摆放、位置改不了，标题栏
/// 与它同高，菜单和红绿灯才在一条水平线上。
pub const TITLE_H: f32 = if IS_MAC { 28.0 } else { 36.0 };

/// 窗口按钮宽度（与 Windows 11 系统标题栏一致）。
const WIN_BTN_W: f32 = 46.0;

/// 四边缩放热区的宽度；四角放宽一些，斜向拖动才好抓。
const EDGE: f32 = 5.0;
const CORNER: f32 = 12.0;

fn maximized(ctx: &Context) -> bool {
    ctx.input(|i| {
        i.viewport().maximized.unwrap_or(false) || i.viewport().fullscreen.unwrap_or(false)
    })
}

/// 指针当前落在哪条缩放边上（最大化、macOS、指针不在窗口内时为 `None`）。
fn edge_at(ctx: &Context) -> Option<ResizeDirection> {
    if IS_MAC || maximized(ctx) {
        return None;
    }
    let pos = ctx.input(|i| i.pointer.hover_pos())?;
    let r = ctx.screen_rect();
    let (dl, dr, dt, db) = (
        pos.x - r.left(),
        r.right() - pos.x,
        pos.y - r.top(),
        r.bottom() - pos.y,
    );
    use ResizeDirection::*;
    // 先判四角（热区大），再判四边
    Some(match () {
        _ if dl < CORNER && dt < CORNER => NorthWest,
        _ if dr < CORNER && dt < CORNER => NorthEast,
        _ if dl < CORNER && db < CORNER => SouthWest,
        _ if dr < CORNER && db < CORNER => SouthEast,
        _ if dl < EDGE => West,
        _ if dr < EDGE => East,
        _ if dt < EDGE => North,
        _ if db < EDGE => South,
        _ => return None,
    })
}

/// 四边缩放。**每帧最后调用**：光标形状以最后一次设置为准，放在最后才能
/// 盖过边缘处按钮的小手光标。
pub fn resize_edges(ctx: &Context) {
    let Some(dir) = edge_at(ctx) else { return };
    use ResizeDirection::*;
    ctx.set_cursor_icon(match dir {
        North | South => CursorIcon::ResizeVertical,
        East | West => CursorIcon::ResizeHorizontal,
        NorthWest | SouthEast => CursorIcon::ResizeNwSe,
        NorthEast | SouthWest => CursorIcon::ResizeNeSw,
    });
    if ctx.input(|i| i.pointer.primary_pressed()) {
        ctx.send_viewport_cmd(ViewportCommand::BeginResize(dir));
    }
}

/// 标题栏空白处：按住拖动移动窗口，双击最大化 / 还原。
///
/// **必须在标题栏的其他控件之前调用**：egui 里后加的控件压在上面、优先接收
/// 点击，这样菜单和按钮照常可点，只有空白处才是拖动区。
pub fn drag_region(ui: &mut Ui, rect: Rect) {
    let resp = ui.interact(rect, ui.id().with("title_drag"), Sense::click_and_drag());
    let ctx = ui.ctx();
    // 落在缩放热区里的按下归缩放管，这里不能再起一个拖动
    if edge_at(ctx).is_some() {
        return;
    }
    if resp.double_clicked() {
        let max = maximized(ctx);
        ctx.send_viewport_cmd(ViewportCommand::Maximized(!max));
    } else if resp.drag_started_by(PointerButton::Primary) {
        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
    }
}

#[derive(Clone, Copy)]
enum WinBtn {
    Minimize,
    Maximize,
    Close,
}

/// Windows 式的最小化 / 最大化 / 关闭，贴右排。须在 `right_to_left` 布局里调用。
pub fn window_buttons(ui: &mut Ui) {
    if IS_MAC {
        return;
    }
    // right_to_left：先加的在最右
    for b in [WinBtn::Close, WinBtn::Maximize, WinBtn::Minimize] {
        if win_button(ui, b) {
            let ctx = ui.ctx();
            match b {
                WinBtn::Minimize => ctx.send_viewport_cmd(ViewportCommand::Minimized(true)),
                WinBtn::Maximize => {
                    let max = maximized(ctx);
                    ctx.send_viewport_cmd(ViewportCommand::Maximized(!max));
                }
                WinBtn::Close => {
                    // 只发关闭请求，**不**先藏窗：窗口一藏，系统不再给它发绘制消息，
                    // 处理关闭请求的那"下一帧"可能永远不来，进程就在后台一直挂着。
                    // 下一帧（约 16 ms 后）由 `App::update` 藏窗、存窗口尺寸、停掉 CLI、
                    // 结束进程
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                    ctx.request_repaint();
                }
            }
        }
    }
}

fn win_button(ui: &mut Ui, kind: WinBtn) -> bool {
    let (rect, _) = ui.allocate_exact_size(vec2(WIN_BTN_W, TITLE_H), Sense::hover());
    // 按钮画满整格，但**可点的范围避开缩放热区**：右上角正是关闭键，若整格
    // 都能点，在角上拖着缩放、松手时就会被当成一次点击把窗口关掉。
    let hit = if maximized(ui.ctx()) {
        rect
    } else {
        Rect::from_min_max(
            rect.min + vec2(0.0, EDGE),
            rect.max
                - vec2(
                    if matches!(kind, WinBtn::Close) {
                        EDGE
                    } else {
                        0.0
                    },
                    0.0,
                ),
        )
    };
    let resp = ui.interact(hit, ui.id().with(("win_btn", kind as u8)), Sense::click());

    let text = ui.visuals().text_color();
    let (bg, fg) = match (kind, resp.is_pointer_button_down_on(), resp.hovered()) {
        // 关闭键悬停变红：与 Windows 11 系统标题栏同一个红
        (WinBtn::Close, true, _) => (Some(Color32::from_rgb(0x94, 0x1E, 0x14)), Color32::WHITE),
        (WinBtn::Close, false, true) => (Some(Color32::from_rgb(0xC4, 0x2B, 0x1C)), Color32::WHITE),
        // 底色取标题栏专用的一档（见 `theme::chrome_hover`）：普通按钮的悬停色在
        // 浅色主题下和标题栏底色只差一级灰，指上去看不出任何反馈
        (_, true, _) => (
            Some(crate::ui::theme::chrome_hover(ui.visuals(), true)),
            text,
        ),
        (_, false, true) => (
            Some(crate::ui::theme::chrome_hover(ui.visuals(), false)),
            text,
        ),
        _ => (None, text),
    };
    let p = ui.painter();
    if let Some(bg) = bg {
        p.rect_filled(rect, 0.0, bg);
    }

    // 图标 10 点见方、1 点细线，与系统标题栏同一套比例
    // Fluent 16px 档的窗口按钮图标，与 Windows 11 系统标题栏同一套字形
    let glyph = Rect::from_center_size(rect.center(), vec2(16.0, 16.0));
    let draw: fn(&egui::Painter, Rect, Color32) = match kind {
        WinBtn::Minimize => crate::ui::icons::minimize,
        WinBtn::Maximize if maximized(ui.ctx()) => crate::ui::icons::restore,
        WinBtn::Maximize => crate::ui::icons::maximize,
        WinBtn::Close => crate::ui::icons::close,
    };
    draw(p, glyph, fg);
    resp.on_hover_text(match kind {
        WinBtn::Minimize => t("最小化", "Minimize"),
        WinBtn::Maximize => {
            if maximized(ui.ctx()) {
                t("向下还原", "Restore")
            } else {
                t("最大化", "Maximize")
            }
        }
        WinBtn::Close => t("关闭", "Close"),
    })
    .clicked()
}

/// 应用图标的纹理（`px` 像素见方）。每个尺寸只建一次，存在 egui 的临时数据里。
pub fn app_icon_texture(ctx: &Context, px: u32) -> Option<egui::TextureHandle> {
    let id = egui::Id::new(("app_icon", px));
    if let Some(t) = ctx.data_mut(|d| d.get_temp::<egui::TextureHandle>(id)) {
        return Some(t);
    }
    let img = small_icon(px)?;
    let t = ctx.load_texture(format!("app_icon_{px}"), img, egui::TextureOptions::LINEAR);
    ctx.data_mut(|d| d.insert_temp(id, t.clone()));
    Some(t)
}

/// Windows：给无边框窗口要回 Win11 的圆角和投影，并装上拖动时不重绘的钩子
/// （[`move_hook`]）。窗口创建时调用一次。
///
/// 去掉系统边框后，DWM 不再把它当成普通窗口：四角是直的、四周没有投影，
/// 放在桌面上像一张贴上去的截图，和别的窗口也分不清层次。两个 DWM 调用补回来：
///
/// * `DWMWA_WINDOW_CORNER_PREFERENCE = ROUND`：Win11 的圆角。Win10 没有这个
///   属性，调用返回错误、什么也不发生——正好就是 Win10 本来的直角样子。
/// * `DwmExtendFrameIntoClientArea(1,1,1,1)`：让 DWM 认为窗口有一圈 1 像素的
///   框，于是照常画投影。那 1 像素的框画在客户区底下，被我们自己不透明的画面
///   整个盖住，看不到。（winit 自带的办法是把客户区下移 1 像素，顶上会露出
///   一道黑线，所以不用它。）
#[cfg(windows)]
pub fn native_frame(cc: &eframe::CreationContext<'_>) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::ffi::c_void;

    #[repr(C)]
    struct Margins {
        left: i32,
        right: i32,
        top: i32,
        bottom: i32,
    }
    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(hwnd: isize, attr: u32, value: *const c_void, size: u32) -> i32;
        fn DwmExtendFrameIntoClientArea(hwnd: isize, margins: *const Margins) -> i32;
    }
    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    const DWMWCP_ROUND: u32 = 2;

    let Ok(handle) = cc.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(w) = handle.as_raw() else {
        return;
    };
    let hwnd = w.hwnd.get();
    unsafe {
        let pref = DWMWCP_ROUND;
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&pref as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        let m = Margins {
            left: 1,
            right: 1,
            top: 1,
            bottom: 1,
        };
        DwmExtendFrameIntoClientArea(hwnd, &m);
    }
    // 这里**不**隐藏、不 cloak 窗口：eframe 会在第一帧画完后第一次显示它，DWM 只在
    // 窗口**第一次显示**时播放系统的打开动画（淡入 + 轻微放大）。早先为防闪烁先
    // cloak 再现身，那一次"第一次显示"发生在隐身期间被浪费掉，之后再怎么显示都
    // 不会有动画——实测逐帧截屏确认过。防闪烁改由第一帧就排好版来保证（见
    // `App::update`），动画从全透明淡入，第一帧里即便有不完美也被盖住。
    WINDOW_HWND.store(hwnd, std::sync::atomic::Ordering::Relaxed);
    move_hook::install(hwnd);
}

/// 主窗口句柄，退出时立即藏窗用（见 [`hide_now`]）。
#[cfg(windows)]
static WINDOW_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// 立即把窗口从屏幕上拿掉。
///
/// 关窗时 eframe 要先把这一帧画完、再销毁整个 DX12 设备，前后要半秒到一秒多，
/// 这期间窗口一直挂在屏幕上——看起来就是"点了关闭反应慢"。先藏窗，用户这边
/// 立刻就关掉了，后面的收尾在看不见的地方做。
#[cfg(windows)]
pub fn hide_now() {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
    }
    let hwnd = WINDOW_HWND.load(std::sync::atomic::Ordering::Relaxed);
    if hwnd != 0 {
        unsafe {
            ShowWindow(hwnd, 0); // SW_HIDE
        }
    }
}

#[cfg(not(windows))]
pub fn hide_now() {}

/// 立即、彻底地退出：藏窗，然后结束进程。
///
/// 不走 eframe 的正常收尾（画完这一帧、销毁整个 DX12 设备，半秒到一秒多），也不
/// 需要：设置都在改动的当下写了盘；后台线程随进程一起结束；CLI 子进程由
/// [`kill_on_exit`] 装好的作业对象连带结束。
pub fn quit() -> ! {
    hide_now();
    std::process::exit(0)
}

/// 让本进程启动的所有子进程（bdnify、supes 以及它们再启动的进程）在本进程
/// 退出时**一定**一起结束。`main` 一开始调用一次。
///
/// Windows 不会替父进程收拾子进程：父进程退出（正常关闭、崩溃、被任务管理器结束），
/// 正在跑的 CLI 会在后台一声不响地跑完——继续占满 CPU、继续往输出目录写文件。
/// 这里把本进程放进一个设了 `KILL_ON_JOB_CLOSE` 的作业对象：之后启动的子进程
/// 自动进同一个作业；作业句柄随本进程一起关闭时，系统把作业里的进程全部结束。
/// 不管本进程是怎么退出的，这一条都成立。
#[cfg(windows)]
pub fn kill_on_exit() {
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Default)]
    struct BasicLimit {
        per_process_user_time: i64,
        per_job_user_time: i64,
        limit_flags: u32,
        min_working_set: usize,
        max_working_set: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }
    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        counters: [u64; 6],
    }
    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimit {
        basic: BasicLimit,
        io: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory: usize,
        peak_job_memory: usize,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(attrs: *const c_void, name: *const u16) -> isize;
        fn SetInformationJobObject(job: isize, class: i32, info: *const c_void, len: u32) -> i32;
        fn AssignProcessToJobObject(job: isize, process: isize) -> i32;
        fn GetCurrentProcess() -> isize;
    }
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: i32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;
    const JOB_OBJECT_LIMIT_BREAKAWAY_OK: u32 = 0x0800;

    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job == 0 {
            return;
        }
        let mut info = ExtendedLimit::default();
        // BREAKAWAY_OK 不等于允许所有子进程逃跑：只有显式带 CREATE_BREAKAWAY_FROM_JOB
        // 创建的进程能脱离。自动更新器需要这一点；普通渲染/编码 worker 不会带这个标志。
        info.basic.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        let ok = SetInformationJobObject(
            job,
            JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
            (&info as *const ExtendedLimit).cast(),
            std::mem::size_of::<ExtendedLimit>() as u32,
        );
        if ok != 0 {
            // 失败也不影响程序运行：只是少了这层兜底（比如被一个禁止嵌套的作业包着）
            AssignProcessToJobObject(job, GetCurrentProcess());
        }
        // 作业句柄故意不关：它要活到进程结束，由系统随进程一起关闭——那一刻正是
        // 「结束作业里所有进程」生效的时候
    }
}

#[cfg(not(windows))]
pub fn kill_on_exit() {}

/// 主窗口句柄（窗口建好之前是 0）。云母背景要用它查窗口在屏幕上的位置。
#[cfg(windows)]
pub fn hwnd() -> isize {
    WINDOW_HWND.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(not(windows))]
pub fn native_frame(_cc: &eframe::CreationContext<'_>) {}

/// 只开 DX12，不带 OpenGL 兜底。
///
/// 兜底原本是给没有 DX12 驱动的老显卡、虚拟机准备的，但 Windows 10/11 上总有
/// 「Microsoft Basic Render Driver」这块软件 DX12 适配器，DX12 不会不可用。而多开一个
/// GL 后端，启动时要多建一次 WGL 上下文、多枚举一遍适配器——实测多花约 110 ms。
/// 环境变量 `WGPU_BACKEND` 仍可覆盖（比如 `WGPU_BACKEND=gl` 排查驱动问题）。
#[cfg(windows)]
fn backends() -> eframe::wgpu::Backends {
    eframe::wgpu::Backends::from_env().unwrap_or(eframe::wgpu::Backends::DX12)
}

/// 预热显卡驱动：在后台线程里先把 DX12 适配器枚举一遍。`main` 一开始就调用。
///
/// 启动最慢的一步是枚举适配器：每块适配器都要建一次 D3D12 设备，第一次建设备时
/// 显卡驱动才真正加载、初始化——实测约 450 ms，而且是在窗口创建**之后**、串行做的。
/// 驱动一旦加载就留在进程里，之后再枚举只要几毫秒。所以这里让它和"建事件循环、
/// 建窗口"这些事同时进行；等 eframe 自己去枚举时，驱动已经热了。
///
/// 预热拿到的实例与适配器不留：枚举完就丢，驱动留在进程里就够了。
#[cfg(windows)]
pub fn warm_up_gpu() {
    std::thread::spawn(|| {
        let backends = backends();
        let instance = eframe::wgpu::Instance::new(&eframe::wgpu::InstanceDescriptor {
            backends,
            ..Default::default()
        });
        let adapters = instance.enumerate_adapters(backends);
        drop(adapters);
    });
}

#[cfg(not(windows))]
pub fn warm_up_gpu() {}

/// 渲染后端。Windows 用 wgpu + DX12，其他平台保持 eframe 默认的 OpenGL（glow）。
///
/// eframe 默认走 OpenGL（WGL）。Windows 上窗口化的 OpenGL 是经 DWM 的重定向表面
/// 交付的：垂直同步对的是**主显示器**的刷新，不是窗口所在那块屏——60Hz 主屏配
/// 144Hz 副屏时，窗口挪到副屏上仍是 60 帧；帧间隔也不稳。DX12 走 DXGI 的 flip
/// 模型交付，与 Chromium、WinUI 这些原生程序同一条路：跟随窗口所在显示器的刷新率
/// （60/120/144/240Hz 都是满帧），交给 DWM 合成也少一次拷贝。
///
/// * 后端只开 DX12（理由见 [`backends`]）。不开 Vulkan——Windows 上 Vulkan 的窗口
///   交付取决于显卡驱动设置，不一定走 flip 模型。环境变量 `WGPU_BACKEND` 仍可覆盖。
/// * 显卡不指定偏好：取系统排在第一的那块，也就是驱动主显示器、并受「设置 → 图形」
///   里按程序指定的那块。egui 默认要「高性能」，双显卡笔记本上会唤醒独显，画面再
///   跨显卡拷回核显去显示，反而多一道延迟。
/// * 纹理边长上限放宽到显卡实际支持的值（最多 16384）：egui 默认按 8192 申请，
///   OpenGL 下原本没有这道限制，换后端不该让大画布变得打不开。
pub fn renderer(options: &mut eframe::NativeOptions) {
    #[cfg(windows)]
    {
        use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetup, WgpuSetupCreateNew};
        use eframe::wgpu;

        let mut setup = WgpuSetupCreateNew::default();
        setup.instance_descriptor.backends = backends();
        setup.power_preference =
            wgpu::PowerPreference::from_env().unwrap_or(wgpu::PowerPreference::None);
        let base = setup.device_descriptor.clone();
        setup.device_descriptor = std::sync::Arc::new(move |adapter| {
            let mut desc = base(adapter);
            let side = &mut desc.required_limits.max_texture_dimension_2d;
            *side = (*side).max(adapter.limits().max_texture_dimension_2d.min(16384));
            desc
        });
        options.renderer = eframe::Renderer::Wgpu;
        options.wgpu_options = WgpuConfiguration {
            // 垂直同步：帧率 = 窗口所在显示器的刷新率
            present_mode: wgpu::PresentMode::AutoVsync,
            wgpu_setup: WgpuSetup::CreateNew(setup),
            ..Default::default()
        };
    }
    #[cfg(not(windows))]
    let _ = options;
}

/// Windows：拖动窗口的过程中不重绘。
///
/// 拖标题栏时 Windows 进入系统自己的「移动」循环，鼠标每挪一步就发一次
/// `WM_WINDOWPOSCHANGED`。winit 把它转成 `Moved` 事件，egui 见到 `Moved` 就要重绘——
/// 于是**每一步都在界面线程上完整画一帧、再等一次垂直同步**，而移动循环跑的正是
/// 这条线程：画面没交出去之前窗口挪不动，拖起来就一顿一顿地跟不上鼠标。原生程序
/// 拖动时根本不重绘（窗口内容没变，平移由 DWM 合成器完成），所以跟手。
///
/// 这里在窗口过程前面垫一层：移动循环里**只挪位置、不改大小**的那几条消息自己交给
/// 系统默认处理，不转给 winit；循环结束时把最后一条补发过去，egui 拿到的窗口位置
/// 仍然准确。凡是带尺寸变化的（拖边缩放、拖到屏幕边缘分屏、把最大化的窗口拖下来
/// 还原、跨显示器换缩放比例）照常转发，该重绘的一帧不少。
#[cfg(windows)]
mod move_hook {
    use std::cell::Cell;
    use std::sync::atomic::{AtomicIsize, Ordering};

    /// Win32 `WINDOWPOS`
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct WindowPos {
        hwnd: isize,
        insert_after: isize,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        flags: u32,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetWindowLongPtrW(hwnd: isize, index: i32, value: isize) -> isize;
        fn CallWindowProcW(prev: isize, hwnd: isize, msg: u32, wp: usize, lp: isize) -> isize;
        fn DefWindowProcW(hwnd: isize, msg: u32, wp: usize, lp: isize) -> isize;
    }
    const GWLP_WNDPROC: i32 = -4;
    const WM_WINDOWPOSCHANGED: u32 = 0x0047;
    const WM_ENTERSIZEMOVE: u32 = 0x0231;
    const WM_EXITSIZEMOVE: u32 = 0x0232;
    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOMOVE: u32 = 0x0002;

    type WndProc = unsafe extern "system" fn(isize, u32, usize, isize) -> isize;

    /// winit 原来的窗口过程
    static PREV: AtomicIsize = AtomicIsize::new(0);
    thread_local! {
        /// 是否在系统的移动 / 缩放循环里（窗口消息都在界面线程上处理）
        static IN_LOOP: Cell<bool> = const { Cell::new(false) };
        /// 循环里压下的最后一条位置变化，循环结束时补发
        static PENDING: Cell<Option<WindowPos>> = const { Cell::new(None) };
    }

    pub fn install(hwnd: isize) {
        if PREV.load(Ordering::Relaxed) != 0 {
            return;
        }
        let proc: WndProc = wnd_proc;
        let prev = unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, proc as usize as isize) };
        PREV.store(prev, Ordering::Relaxed);
    }

    unsafe extern "system" fn wnd_proc(hwnd: isize, msg: u32, wp: usize, lp: isize) -> isize {
        let prev = PREV.load(Ordering::Relaxed);
        match msg {
            WM_ENTERSIZEMOVE => IN_LOOP.set(true),
            WM_EXITSIZEMOVE => {
                IN_LOOP.set(false);
                let r = unsafe { CallWindowProcW(prev, hwnd, msg, wp, lp) };
                if let Some(mut pos) = PENDING.take() {
                    let lp = &mut pos as *mut WindowPos as isize;
                    unsafe { CallWindowProcW(prev, hwnd, WM_WINDOWPOSCHANGED, 0, lp) };
                }
                return r;
            }
            WM_WINDOWPOSCHANGED if IN_LOOP.get() && lp != 0 => {
                let pos = unsafe { *(lp as *const WindowPos) };
                if pos.flags & SWP_NOSIZE != 0 && pos.flags & SWP_NOMOVE == 0 {
                    PENDING.set(Some(pos));
                    // 默认处理照做（它负责发出 WM_MOVE），只是不经过 winit
                    return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
                }
                // 带尺寸变化的这一条会连同位置一起转给 winit，之前压下的就不用补了
                PENDING.set(None);
            }
            _ => {}
        }
        unsafe { CallWindowProcW(prev, hwnd, msg, wp, lp) }
    }
}

/// 应用图标原图：与窗口 / 任务栏图标同一份，编译进程序。
const ICON: &[u8] = include_bytes!("../../assets/icon/icon.png");

/// 缩到 `px` 见方的图标（给自绘标题栏用）。
///
/// 先在 CPU 上用 Lanczos 缩好再上传：原图动辄 256 像素，直接交给显卡按 16 点线性
/// 采样，一次跳过十几个像素，边缘全是锯齿。
fn small_icon(px: u32) -> Option<egui::ColorImage> {
    let img = image::load_from_memory_with_format(ICON, image::ImageFormat::Png)
        .ok()?
        .into_rgba8();
    let small = image::imageops::resize(&img, px, px, image::imageops::FilterType::Lanczos3);
    Some(egui::ColorImage::from_rgba_unmultiplied(
        [px as usize, px as usize],
        small.as_raw(),
    ))
}
