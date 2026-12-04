// SPDX-License-Identifier: GPL-3.0-or-later
//! 端到端：用**真实的 supes 可执行文件**跑一个文件，验证整条链路。
//!
//! 覆盖单测覆盖不到的部分：子进程真的起得来、`--progress json` 真的按预期
//! 吐事件、产出文件真的落到了我们算出来的路径上。
//!
//! 素材由 [`fixture`] 现场生成，不依赖项目外的任何路径——早先这里指向一个固定
//! 的绝对路径，那个目录一消失测试就静默跳过，看着是绿的其实什么都没验证。
//!
//! 找不到 CLI 时才跳过：别人 clone 下来没有编译过 CLI，不该因此看到一片红。

mod fixture;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// 与 GUI 的 `runner::locate` 同一套查找逻辑（测试里不便复用 bin crate 的私有模块）。
fn find_cli() -> Option<PathBuf> {
    let name = if cfg!(windows) { "supes.exe" } else { "supes" };
    let here = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for rel in [
        "dist",
        "target/release",
        "../SUPes/target/release",
        "../SUPes/SUPes/target/release",
    ] {
        let p = here.join(rel).join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// 与 `model::options::Options::to_args` 默认值一致的参数表。
///
/// 路径和那边一样走 `OsString`、不过 `String`——这里要是图省事写成
/// `display().to_string()`，国际化那条测试测的就是测试自己的转换，而不是 GUI 的。
fn args(input: &Path, out_base: &Path) -> Vec<OsString> {
    vec![
        "-i".into(),
        input.as_os_str().to_os_string(),
        "-o".into(),
        out_base.as_os_str().to_os_string(),
        "--progress".into(),
        "json".into(),
    ]
}

#[test]
fn test_json_protocol_and_outputs() {
    let Some(exe) = find_cli() else {
        eprintln!("跳过：未找到 supes 可执行文件（先构建 CLI）");
        return;
    };
    let dir = std::env::temp_dir().join("supes_gui_e2e");
    let _ = std::fs::remove_dir_all(&dir);
    let xml = fixture::make_bdn(&dir);
    let out_base = dir.join("out");

    let mut child = Command::new(&exe)
        .args(args(&xml, &out_base))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("启动 supes 失败");

    use std::io::{BufRead, BufReader};
    let mut phases = 0;
    let mut progress = 0;
    let mut logs = 0;
    let mut done_ok = None;
    let mut bad_lines = Vec::new();
    for line in BufReader::new(child.stderr.take().unwrap())
        .lines()
        .map_while(Result::ok)
    {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if !t.starts_with('{') {
            bad_lines.push(t.to_string());
            continue;
        }
        if t.contains(r#""type":"phase""#) && t.contains(r#""state":"begin""#) {
            phases += 1;
        } else if t.contains(r#""type":"progress""#) {
            progress += 1;
        } else if t.contains(r#""type":"log""#) {
            logs += 1;
        } else if t.contains(r#""type":"done""#) {
            done_ok = Some(t.contains(r#""ok":true"#));
        }
    }
    let status = child.wait().unwrap();

    assert!(status.success(), "CLI 退出码非 0");
    assert_eq!(done_ok, Some(true), "缺少 done 事件或 ok=false");
    assert!(phases > 0, "没有收到任何 phase 事件，进度条会一直是 0");
    assert!(progress > 0, "没有收到任何 progress 事件");
    assert!(logs > 0, "没有收到任何 log 事件，日志面板会是空的");
    assert!(
        bad_lines.is_empty(),
        "json 模式下混入了非 JSON 行：{bad_lines:?}"
    );

    // 产出文件必须落在 GUI 算出的基路径上（Job::output_base 的约定）
    for ext in ["sup", "pes", "pes.mui"] {
        let p = out_base.with_extension(ext);
        let m = std::fs::metadata(&p).unwrap_or_else(|e| panic!("{} 不存在：{e}", p.display()));
        assert!(m.len() > 0, "{} 是空文件", p.display());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 目录名、XML 名、PNG 名、输出名全用中文 / 日文 / 俄文 / 韩文，整条链路照样通。
///
/// 盯的是"路径被转成 `String` 又转回来"这一类错误：ASCII 路径转一圈毫发无伤，
/// 普通素材上它永远不会露面。输出名沿用输入主干名（`Job::output_base` 的约定），
/// 所以产物的名字也得原样对得上。
#[test]
fn test_international_paths_and_filenames() {
    let Some(exe) = find_cli() else {
        eprintln!("跳过：未找到 supes 可执行文件（先构建 CLI）");
        return;
    };
    let dir = std::env::temp_dir().join("supes_gui_e2e 国际化 テスト Тест");
    let _ = std::fs::remove_dir_all(&dir);
    let xml = fixture::make_bdn_intl(&dir.join("素材 中文 한글"));
    let out_dir = dir.join("输出 出力 вывод");
    std::fs::create_dir_all(&out_dir).unwrap();
    // 与 Job::output_base 同一规则：输出目录 + 输入主干名
    let out_base = out_dir.join(xml.file_stem().unwrap());

    let out = Command::new(&exe)
        .args(args(&xml, &out_base))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .expect("启动 supes 失败");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "CLI 失败：\n{stderr}");
    assert!(
        stderr.contains(r#""type":"done""#),
        "缺少 done 事件：\n{stderr}"
    );

    for ext in ["sup", "pes", "pes.mui"] {
        // `with_extension` 会吃掉主干名里最后一个点之后的部分，这里名字没有点，
        // 但用拼接更直白：CLI 就是在基名后面追加扩展名
        let mut name = out_base.file_name().unwrap().to_os_string();
        name.push(".");
        name.push(ext);
        let p = out_dir.join(name);
        let m = std::fs::metadata(&p).unwrap_or_else(|e| panic!("{} 不存在：{e}", p.display()));
        assert!(m.len() > 0, "{} 是空文件", p.display());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 失败也要走协议：一条 ERROR 日志 + `done ok:false` + 非 0 退出码。
///
/// GUI 的失败原因就取自那条 ERROR（`process::run_one` 的 `last_err`）。CLI 早先
/// 出错时只往 stderr 打一行纯文本、从不发 `done`，GUI 只能显示"编码失败（详见
/// 日志）"，真正的原因埋在一行 RAW 日志里。
#[test]
fn test_failure_is_reported_through_the_protocol() {
    let Some(exe) = find_cli() else {
        eprintln!("跳过：未找到 supes 可执行文件（先构建 CLI）");
        return;
    };
    let missing = std::env::temp_dir().join("supes_gui_e2e_不存在的素材.xml");
    let _ = std::fs::remove_file(&missing);
    let out = Command::new(&exe)
        .args(args(
            &missing,
            &std::env::temp_dir().join("supes_gui_e2e_fail"),
        ))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .expect("启动 supes 失败");
    let stderr = String::from_utf8_lossy(&out.stderr);

    assert!(!out.status.success(), "输入不存在时退出码必须非 0");
    assert!(
        stderr.contains(r#""level":"ERROR""#) && stderr.contains("不存在的素材"),
        "失败原因要作为 ERROR 日志发出，且点名是哪个文件：\n{stderr}"
    );
    assert!(
        stderr.contains(r#""type":"done","ok":false"#),
        "失败时也要有 done 事件：\n{stderr}"
    );
    let raw: Vec<&str> = stderr
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('{'))
        .collect();
    assert!(raw.is_empty(), "json 模式下不许混入纯文本行：{raw:?}");
}

/// SUP 输入的三种转换，参数与 `Options::to_args` 对 `.sup` 输入给出的一致：
/// 原样封装 → `.pes` + `.pes.mui`；重新编码 → 同上且合规；BDN+XML → 子目录里
/// 的 `<主干名>.xml` + 逐帧 PNG（`Job::output_files` 的约定）。
#[test]
fn test_sup_conversions() {
    let Some(exe) = find_cli() else {
        eprintln!("跳过：未找到 supes 可执行文件（先构建 CLI）");
        return;
    };
    let dir = std::env::temp_dir().join("supes_gui_e2e_sup转换 テスト");
    let _ = std::fs::remove_dir_all(&dir);
    let xml = fixture::make_bdn(&dir.join("素材"));
    let run = |a: Vec<OsString>| {
        let out = Command::new(&exe)
            .args(a)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .expect("启动 supes 失败");
        let log = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "CLI 失败：\n{log}");
        assert!(
            log.contains(r#""type":"done","ok":true"#),
            "缺少 done：\n{log}"
        );
        log
    };

    // 先编出一个 SUP 当输入
    let mut a = args(&xml, &dir.join("片名"));
    a.extend(["--to".into(), "sup".into()]);
    run(a);
    let sup = dir.join("片名.sup");
    assert!(sup.is_file());

    let with = |out: &Path, extra: &[&str]| {
        let mut a = args(&sup, out);
        a.extend(extra.iter().map(OsString::from));
        a
    };
    // 原样封装
    let remux = dir.join("原样");
    let log = run(with(&remux, &["--to", "pes"]));
    assert!(
        log.contains("合规性校验通过"),
        "本程序的严格 SUP 原样封装应当合规：\n{log}"
    );
    for ext in ["pes", "pes.mui"] {
        let p = PathBuf::from(format!("{}.{ext}", remux.display()));
        assert!(
            std::fs::metadata(&p).is_ok_and(|m| m.len() > 0),
            "{} 缺失",
            p.display()
        );
    }
    // 重新编码
    let reenc = dir.join("重编");
    let log = run(with(&reenc, &["--to", "pes", "--reencode"]));
    assert!(log.contains("合规性校验通过"), "{log}");
    assert!(PathBuf::from(format!("{}.pes.mui", reenc.display())).is_file());
    // BDN+XML：输出基名是目录，XML 以输入主干名命名
    let bdn = dir.join("还原");
    run(with(&bdn, &["--to", "bdn"]));
    let xml_back = bdn.join("片名.xml");
    let text = std::fs::read_to_string(&xml_back).expect("缺少 XML");
    let events = text.matches("<Event ").count();
    let pngs = std::fs::read_dir(&bdn)
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "png"))
        .count();
    assert!(
        events > 0 && events == pngs,
        "事件 {events} 个、PNG {pngs} 张，应一一对应"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// PES+MUI 输入与 SDR↔HDR，参数与 `Options::to_args` 给出的一致：
///
/// * SUP → PES 同时 SDR→HDR（只换调色板）；
/// * PES → SUP 同时 HDR→SDR，白点自动测；
/// * BDN+XML 做 SDR→HDR 另存 BDN+XML：`<输出基名目录>/<输入文件名>`，PNG 张数不变；
/// * 产物落在输入文件上（PES → PES 同名同目录）要拒绝，而且走协议报出来。
#[test]
fn test_pes_input_and_tone() {
    let Some(exe) = find_cli() else {
        eprintln!("跳过：未找到 supes 可执行文件（先构建 CLI）");
        return;
    };
    let dir = std::env::temp_dir().join("supes_gui_e2e_tone 色调 テスト");
    let _ = std::fs::remove_dir_all(&dir);
    let xml = fixture::make_bdn(&dir.join("素材"));
    let run = |a: Vec<OsString>| {
        let out = Command::new(&exe)
            .args(a)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .expect("启动 supes 失败");
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let with = |input: &Path, out: &Path, extra: &[&str]| {
        let mut a = args(input, out);
        a.extend(extra.iter().map(OsString::from));
        a
    };

    let (ok, log) = run(with(&xml, &dir.join("片名"), &["--to", "sup"]));
    assert!(ok, "{log}");
    let sup = dir.join("片名.sup");

    // SUP → PES + SDR→HDR
    let hdr = dir.join("片名HDR");
    let (ok, log) = run(with(&sup, &hdr, &["--to", "pes", "--tone", "sdr2hdr"]));
    assert!(ok && log.contains("SDR→HDR"), "{log}");
    let pes = PathBuf::from(format!("{}.pes", hdr.display()));
    assert!(pes.is_file() && PathBuf::from(format!("{}.mui", pes.display())).is_file());

    // PES → SUP + HDR→SDR。素材是橙字、没有中性色正文：自动测不出白点，
    // 要明确报错让用户指定，而不是猜一个；指定之后照常转换
    let back = dir.join("回来");
    let (ok, log) = run(with(&pes, &back, &["--to", "sup", "--tone", "hdr2sdr"]));
    assert!(!ok && log.contains("测不出白点"), "{log}");
    let (ok, log) = run(with(
        &pes,
        &back,
        &["--to", "sup", "--tone", "hdr2sdr", "--hdr-white", "100"],
    ));
    assert!(ok && log.contains("HDR→SDR"), "{log}");
    assert!(PathBuf::from(format!("{}.sup", back.display())).is_file());

    // BDN+XML → BDN+XML + SDR→HDR 203 尼特
    let bdn = dir.join("素材HDR");
    let (ok, log) = run(with(
        &xml,
        &bdn,
        &["--to", "bdn", "--tone", "sdr2hdr", "--hdr-white", "203"],
    ));
    assert!(ok, "{log}");
    let count_png = |d: &Path| {
        std::fs::read_dir(d)
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "png"))
            .count()
    };
    assert!(bdn.join(xml.file_name().unwrap()).is_file(), "缺少 XML");
    assert_eq!(count_png(&bdn), count_png(xml.parent().unwrap()));

    // PES → PES，输出基名就是输入本身：拒绝，源不动
    let before = std::fs::read(&pes).unwrap();
    let (ok, log) = run(with(&pes, &hdr, &["--to", "pes", "--tone", "hdr2sdr"]));
    assert!(!ok, "覆盖输入应当失败：\n{log}");
    assert!(
        log.contains(r#""level":"ERROR""#) && log.contains("输入文件本身"),
        "{log}"
    );
    assert_eq!(std::fs::read(&pes).unwrap(), before, "源 PES 被改了");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `--to sup`（界面上的「仅 SUP」）只产出 SUP，不该多写 PES/MUI。
#[test]
fn test_sup_only_produces_only_sup() {
    let Some(exe) = find_cli() else {
        eprintln!("跳过：未找到 supes 可执行文件（先构建 CLI）");
        return;
    };
    let dir = std::env::temp_dir().join("supes_gui_e2e_sup");
    let _ = std::fs::remove_dir_all(&dir);
    let xml = fixture::make_bdn(&dir);
    let out_base = dir.join("only");

    let mut a = args(&xml, &out_base);
    a.extend(["--to".into(), "sup".into()]);
    let st = Command::new(&exe)
        .args(a)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("启动失败");
    assert!(st.success());
    assert!(out_base.with_extension("sup").is_file());
    assert!(
        !out_base.with_extension("pes").exists(),
        "仅 SUP 不该产出 PES"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 肉酱盘分割，参数与 `Options::to_args` 给出的一致（`--split <MPLS>`，`-o` 是目录）：
///
/// * 帧率与原盘对不上（素材 24、原盘 23.976）要拒绝，而且走协议报出来；
/// * 对上了：每个片段一组 `<片段>.sup` / `.pes` / `.pes.mui`，有字幕的片段比空字幕流大。
#[test]
fn test_split_by_playlist() {
    let Some(exe) = find_cli() else {
        eprintln!("跳过：未找到 supes 可执行文件（先构建 CLI）");
        return;
    };
    let mpls = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("crates/supes-core/testdata/bdmv/BDMV/PLAYLIST/00001.mpls");
    let dir = std::env::temp_dir().join("subvox_e2e_分割");
    let _ = std::fs::remove_dir_all(&dir);
    let xml = fixture::make_bdn(&dir.join("素材"));
    let run = |input: &Path, out: &Path| {
        let mut a = args(input, out);
        a.extend(["--split".into(), mpls.clone().into_os_string()]);
        Command::new(&exe)
            .args(a)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .expect("启动 supes 失败")
    };

    let out = run(&xml, &dir.join("帧率不符"));
    let log = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "帧率不符应当失败：
{log}"
    );
    assert!(
        log.contains(r#""type":"done","ok":false"#) && log.contains("帧率"),
        "{log}"
    );

    let text = std::fs::read_to_string(&xml).unwrap();
    std::fs::write(
        &xml,
        text.replace("FrameRate=\"24\"", "FrameRate=\"23.976\""),
    )
    .unwrap();
    let out_dir = dir.join("fixture");
    let out = run(&xml, &out_dir);
    let log = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "CLI 失败（dist 里的 supes.exe 要 v0.9.0 以上）：
{log}"
    );
    let size = |name: &str| {
        std::fs::metadata(out_dir.join(name))
            .map(|m| m.len())
            .unwrap_or(0)
    };
    let files = std::fs::read_dir(&out_dir).unwrap().count();
    assert_eq!(files, 79 * 3, "79 个片段各一组 sup / pes / pes.mui");
    for clip in ["01088", "01089", "01205"] {
        for ext in ["sup", "pes", "pes.mui"] {
            assert!(size(&format!("{clip}.{ext}")) > 0, "{clip}.{ext} 缺失");
        }
    }
    // 素材在第 1–5 秒，全落在第一段 01088（1351 帧）；其余是空字幕流
    assert!(size("01088.pes") > 10 * size("01089.pes"), "{log}");
    assert_eq!(size("01089.sup"), size("01205.sup"));
    let _ = std::fs::remove_dir_all(&dir);
}
