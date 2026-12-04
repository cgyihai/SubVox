// SPDX-License-Identifier: GPL-3.0-or-later
//! GUI 与 CLI 之间的契约。
//!
//! 单测只能证明"参数被拼成了我想要的样子"，证明不了"CLI 认这些参数"。这里把
//! 真正的统一 CLI `supes` 拉起来跑一遍：GUI 给出的每一个开关它都得认，产出得真的
//! 落到盘上，进度得真的从 stdout 出来。
//!
//! 找不到 CLI（或其旁边的渲染器插件）时整组测试跳过而不是失败——源码拷到一台没有构建产物的机器上，
//! `cargo test` 不该因此变红。

// 测的是库里那一份真正的参数映射，不是副本。
use std::path::{Path, PathBuf};
use std::process::Command;
use subvox::avs::model::options as opt;

/// 找 CLI：优先环境变量，其次隔壁 CLI 工程的构建产物。
fn cli() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("SUPES") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let name = if cfg!(windows) { "supes.exe" } else { "supes" };
    // 开发中的 workspace 产物优先；dist 可能是上一次发布的旧包，不能拿它验证当前契约。
    for rel in ["target/release", "target/debug"] {
        let p = here.join(rel).join(name);
        if p.is_file() && renderer_beside(&p) {
            return Some(p);
        }
    }
    // 最后才看发布目录：那里 CLI 旁边就放着渲染器，是用户实际运行的形态。
    let shipped = here.join("dist").join(name);
    if shipped.is_file() && renderer_beside(&shipped) {
        return Some(shipped);
    }
    None
}

/// 统一 CLI 需要从自己旁边加载 VSFilterMod；没有插件时渲染契约无从验证，整组跳过。
fn renderer_beside(exe: &Path) -> bool {
    let Some(dir) = exe.parent() else {
        return false;
    };
    let names: &[&str] = if cfg!(windows) {
        &["VSFilterMod.dll"]
    } else if cfg!(target_os = "macos") {
        &["vsfiltermod.dylib", "libvsfiltermod.dylib"]
    } else {
        &["vsfiltermod.so", "libvsfiltermod.so"]
    };
    names.iter().any(|n| dir.join(n).is_file())
}

/// 一个能渲染的字幕：优先用 CLI 工程的 fixture，没有就现写一个。
fn fixture(dir: &Path) -> PathBuf {
    let shipped = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(|r| r.join("avs2bdnxml/bdnify/fixtures/ass/basic.ass"));
    if let Some(p) = shipped.filter(|p| p.is_file()) {
        return p;
    }
    let path = dir.join("probe.ass");
    std::fs::write(
        &path,
        "[Script Info]\nScriptType: v4.00+\nPlayResX: 1920\nPlayResY: 1080\n\n\
         [V4+ Styles]\n\
         Format: Name,Fontname,Fontsize,PrimaryColour,SecondaryColour,OutlineColour,BackColour,\
Bold,Italic,Underline,StrikeOut,ScaleX,ScaleY,Spacing,Angle,BorderStyle,Outline,Shadow,\
Alignment,MarginL,MarginR,MarginV,Encoding\n\
         Style: Default,Arial,60,&H00FFFFFF,&H000000FF,&H80000000,&H00000000,0,0,0,0,100,100,\
0,0,1,3,2,2,60,60,40,1\n\n\
         [Events]\n\
         Format: Layer,Start,End,Style,Name,MarginL,MarginR,MarginV,Effect,Text\n\
         Dialogue: 0,0:00:00.20,0:00:01.50,Default,,0,0,0,,contract probe\n",
    )
    .expect("写入探针字幕");
    path
}

fn work_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bdnify-gui-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("建立临时目录");
    dir
}

fn run(exe: &Path, args: &[String]) -> (bool, String, String) {
    let out = Command::new(exe).args(args).output().expect("启动 CLI");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// 默认参数必须能跑通，并且真的写出 BDN XML 与进度 JSON。
#[test]
fn default_options_are_accepted_and_produce_output() {
    let Some(exe) = cli() else {
        eprintln!("跳过：没有找到带渲染器插件的 supes");
        return;
    };
    let dir = work_dir("default");
    let input = fixture(&dir);
    let opts = opt::Options {
        output_root: dir.join("out").display().to_string(),
        ..Default::default()
    };
    let output = opts
        .output_dir_for(&input)
        .expect("设了根目录就该有产物目录")
        .join(format!(
            "{}.xml",
            input.file_stem().unwrap().to_string_lossy()
        ));
    let args = opts.to_args(&input);
    let (ok, stdout, stderr) = run(&exe, &args);
    assert!(ok, "CLI 拒绝了默认参数：\n{stderr}");
    assert!(output.is_file(), "没有写出 {}", output.display());
    assert!(
        stdout.lines().any(|l| l.contains("\"type\":\"progress\"")),
        "stdout 里没有进度 JSON，GUI 的进度条会一直不动：\n{stdout}"
    );
    assert!(
        stdout.lines().any(|l| l.contains("\"type\":\"summary\"")),
        "stdout 里没有汇总 JSON"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// SRT 也得真的能跑通，而不只是"列表肯收这个后缀"。
///
/// 这条是 SRT 支持的底线：GUI 认它、CLI 认它、产物真的落到盘上。少了任何一环，
/// 界面上看起来一切正常，点下去才发现渲染不了。
#[test]
fn srt_input_is_accepted_and_produces_output() {
    let Some(exe) = cli() else {
        eprintln!("跳过：没有找到带渲染器插件的 supes");
        return;
    };
    let dir = work_dir("srt");
    let input = dir.join("probe.srt");
    // 故意写成无 BOM 的 UTF-8 并带中日韩文字：这是 SRT 最常见的样子，也是
    // VSFilterMod 会按 ANSI 读成乱码的那一种，CLI 必须自己处理掉。
    std::fs::write(
        &input,
        "1\r\n00:00:00,200 --> 00:00:01,500\r\nhello\r\n\r\n2\r\n00:00:02,000 --> 00:00:03,000\r\n第二行\r\n",
    )
    .expect("写入探针字幕");

    let opts = opt::Options {
        output_root: dir.join("out").display().to_string(),
        ..Default::default()
    };
    let output = opts
        .output_dir_for(&input)
        .expect("设了根目录就该有产物目录")
        .join("probe.xml");
    let (ok, stdout, stderr) = run(&exe, &opts.to_args(&input));
    assert!(ok, "CLI 拒绝了 SRT：\n{stderr}");
    assert!(output.is_file(), "没有写出 {}", output.display());

    let xml = std::fs::read_to_string(&output).expect("读回 BDN XML");
    // 两条 cue 必须都在，一条都不能少
    assert_eq!(xml.matches("<Event ").count(), 2, "事件数不对：\n{xml}");
    assert!(
        stdout.lines().any(|l| l.contains("\"type\":\"summary\"")),
        "stdout 里没有汇总 JSON"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// 任何语言的路径与文件名都要能跑通。
///
/// 界面这一侧从来不是问题：Windows 的参数、对话框、文件 API 全走 UTF-16，Rust 的
/// `PathBuf` 原样带过去。CLI 自己读字幕、把字节经 CSRI 交给 VSFilterMod，渲染器
/// 从不经手字幕路径；早先经 AviSynth 转手时，路径得是当前代码页编得出来的才行。
/// 这条测试盯的就是这条路上再没有 ANSI 环节。
///
/// 三个目录名是照着"一定超出某个常见代码页"挑的：CP936 编得出中文、日文、西里尔，
/// 编不出泰文、越南文和 emoji；CP1252 连中文都编不出。
#[test]
fn any_language_path_renders() {
    let Some(exe) = cli() else {
        eprintln!("跳过：没有找到带渲染器插件的 supes");
        return;
    };
    let dir = work_dir("i18n");
    for name in ["中文 字幕", "ไทย", "Tiếng Việt 🎬"] {
        let folder = dir.join(name);
        std::fs::create_dir_all(&folder).expect("建立非 ASCII 目录");
        let input = folder.join(format!("{name}.ass"));
        std::fs::copy(fixture(&dir), &input).expect("拷贝字幕到非 ASCII 路径");

        let opts = opt::Options {
            output_root: folder.join("out").display().to_string(),
            ..Default::default()
        };
        let output = opts
            .output_dir_for(&input)
            .expect("设了根目录就该有产物目录")
            .join(format!("{name}.xml"));
        let (ok, _stdout, stderr) = run(&exe, &opts.to_args(&input));
        assert!(
            ok,
            "CLI 渲染不了 {name} 路径：
{stderr}"
        );
        assert!(output.is_file(), "没有写出 {}", output.display());

        // 产物目录名也带着同样的字符，说明输出侧一路都没被转码
        let xml = std::fs::read_to_string(&output).expect("读回 BDN XML");
        assert!(xml.contains("<Event "), "{name}：XML 里一条事件都没有");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// 把每一个参数都调离默认值，CLI 仍然要全部接受。
///
/// 这是"完整呈现调用参数"这句话的兑现方式：界面上能调的，命令行都得认。任何
/// 一个拼错的开关名或取值都会让 clap 报错，这条测试就会红。
#[test]
fn every_non_default_option_is_accepted() {
    let Some(exe) = cli() else {
        eprintln!("跳过：没有找到带渲染器插件的 supes");
        return;
    };
    let dir = work_dir("full");
    let input = fixture(&dir);
    let opts = opt::Options {
        output_root: dir.join("out").display().to_string(),
        overwrite: true,
        video_format: "1080i".into(),
        fps: "25".into(),
        language: "chi".into(),
        image_mode: opt::ImageMode::FullFrame,
        palette: false,
        pgs: opt::PgsTarget::All,
        pgs_matrix: opt::PgsMatrix::Bt709,
        render_workers: 1,
        static_reuse: false,
        progress: opt::ProgressMode::Off,
        ..Default::default()
    };
    let output = opts
        .output_dir_for(&input)
        .expect("设了根目录就该有产物目录")
        .join(format!(
            "{}.xml",
            input.file_stem().unwrap().to_string_lossy()
        ));
    let args = opts.to_args(&input);
    // 真的把每一项都带上了，不是悄悄漏了一半
    assert!(args.len() > 18, "参数太少，说明有字段没进命令：{args:?}");

    let (ok, _stdout, stderr) = run(&exe, &args);
    assert!(
        ok,
        "CLI 拒绝了参数组合。命令：\n{}\n\n错误：\n{stderr}",
        args.join(" ")
    );
    assert!(output.is_file(), "没有写出 {}", output.display());
    let _ = std::fs::remove_dir_all(dir);
}
