<div align="center">

<img src="assets/icon/top.png" alt="SubVox" height="72">

# SubVox

**Blu-ray subtitle rendering & encoding in one toolbox — with a friendly GUI and a scriptable CLI.**

[![Build](https://github.com/cgyihai/SubVox/actions/workflows/build.yml/badge.svg)](https://github.com/cgyihai/SubVox/actions/workflows/build.yml)
[![License: GPL v3](https://img.shields.io/badge/License-GPLv3-blue.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/platform-Windows%20%7C%20Linux%20%7C%20macOS-lightgrey)](#download)

**English** · [简体中文](README.zh-CN.md) · [日本語](README.ja.md) · [한국어](README.ko.md)

</div>

---

## What is SubVox?

SubVox turns authoring subtitles into Blu-ray-ready assets, end to end:

- **Render** ASS/SSA/SRT subtitles with the real **VSFilterMod** renderer into BDN+XML + PNG bitmaps — frame-accurate, identical output on every platform — and optionally encode them further into Blu-ray PGS streams (SUP / PES + MUI).
- **Encode & convert** between BDN+XML, SUP and PES+MUI, inspect streams, split and remux BDMV assets.
- Use it your way: a **graphical app** (`subvox`) for interactive work, or the unified **command line** (`supes`) for batch jobs and CI pipelines.

The renderer plugin is **bundled as a visible CSRI module** — CI builds the cross-platform [cgyihai/VSFilterMod](https://github.com/cgyihai/VSFilterMod) and ships it in a `csri` folder with each application. There is nothing else to install.

## Screenshots

| Render | Encode | Settings |
| --- | --- | --- |
| <picture><source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/EN04.jpg"><img src="assets/screenshots/EN01.jpg" alt="Render"></picture> | <picture><source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/EN05.jpg"><img src="assets/screenshots/EN02.jpg" alt="Encode"></picture> | <picture><source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/EN06.jpg"><img src="assets/screenshots/EN03.jpg" alt="Settings"></picture> |

## Features

- **Frame-accurate rendering** — VSFilterMod rendering engine running in isolated worker processes, so parallel jobs stay fast and crash-free.
- **Type-aware workspace** — drop in `.ass`/`.ssa`/`.srt` for rendering, or `.xml`/`.sup`/`.pes`/BDMV folders for encoding; options that don't apply stay locked, valid ones light up.
- **Sensible defaults** — overwrite policy, scheduling and progress output are tuned out of the box; the generated command line is always visible and copyable for power users.
- **ISO 639-2 language picker** — type or pick from the full language table (both T/B variants), localized for the UI language.
- **Adaptive interface** — Chinese & English UI, light/dark/system themes, accent colors, Mica transparency on Windows 11, UI scaling, and a parameter panel that re-flows itself as you resize the window.
- **Truly cross-platform** — Windows x86_64/aarch64, Linux x86_64/aarch64 and macOS arm64/x86_64 builds produced by CI for every release; native macOS traffic-light window controls included.
- **One CLI for everything** — `supes` covers encoding, conversion, rendering and diffing; GUI and CLI share the exact same core, so results match bit for bit.
- **Built-in auto-update** — new releases download in-app with progress and integrity verification; a manual download link stays available, and the app then closes, replaces itself and restarts automatically.

## Download

Releases publish separate GUI and CLI archives for every platform:

- `SubVox-GUI-<platform>.zip` — the graphical application. On Windows and Linux keep `subvox` together with its `csri` folder; macOS contains a double-clickable `SubVox.app` that does not open Terminal.
- `SUPes-CLI-<platform>.zip` — the unified `supes` command-line tool.

Both archives include the matching VSFilterMod module in `csri/`. On Windows and Linux keep that folder beside the executable; on macOS it is inside `SubVox.app`. Unpack and run — no installation.

## Using the GUI

1. **Add subtitles** — double-click the file list, or drag `.ass`/`.ssa`/`.srt` files (or whole folders) onto the window for rendering; drop `.xml`/`.sup`/`.pes` or a Blu-ray folder for encoding. Files are routed to the right page automatically.
2. **Tune parameters** — resolution, frame rate, language code, bitmap mode, PNG format, PGS targets and color space are one click each; everything else uses battle-tested defaults.
3. **Start** — watch progress and logs live, queue more files while jobs run, and copy the exact command line if you want to reproduce a job in a terminal.

## Using the CLI

```bash
# Render ASS/SSA/SRT subtitles to BDN+XML (+ optional PGS streams)
supes render-ass movie.ass

# Encode / convert BDN+XML, SUP, PES+MUI (classic SUPes syntax)
supes -i movie.xml -o movie
supes encode -i movie.xml -o movie   # explicit alias, same thing

# Compare two BDN+XML projects
supes bdn-diff left.xml right.xml
```

Every subcommand documents itself — `supes render-ass --help`, `supes encode --help` — and the GUI shows the full reference under *Settings → Parameters*.

## Building from source

You need a stable Rust toolchain, plus Python + Meson + Ninja for the renderer plugin.

```bash
git clone https://github.com/cgyihai/SubVox.git
cd SubVox
cargo build --release          # GUI: target/release/subvox · CLI: target/release/supes
cargo test --workspace
```

The VSFilterMod plugin is a sibling project. For a complete bundle, build [cgyihai/VSFilterMod](https://github.com/cgyihai/VSFilterMod) and place the resulting `VSFilterMod.dll` / `vsfiltermod.so` / `vsfiltermod.dylib` in a `csri` folder beside the executable (or in `Contents/Resources/csri` inside a macOS app). The [CI workflow](.github/workflows/build.yml) does this for all six platforms — read it as the reference recipe.

Dependencies are pulled in by Cargo at build time (including [libimagequant](https://github.com/ImageOptim/libimagequant), pinned by commit); the repository itself carries no vendored copies of third-party libraries.

## License

SubVox is free software, licensed under the [GNU General Public License v3.0](LICENSE) (or, at your option, any later version).

In plain terms:

- **Use it, study it, share it, modify it** — freely.
- **Share alike** — if you distribute SubVox or a derivative work, you must publish your source code under the same license. Open source stays open source.
- **Commercial use** — commercial use under the GPL is fine as long as you comply with it. If you want to use SubVox in a **proprietary** product or otherwise outside the GPL's terms, please contact the author for a commercial license — open an issue or reach out via the [GitHub repository](https://github.com/cgyihai/SubVox). We're friendly, ask away.

SubVox bundles [VSFilterMod](https://github.com/cgyihai/VSFilterMod) and builds upon [libimagequant](https://github.com/ImageOptim/libimagequant); each remains under its own license. Fluent UI System Icons are used under the MIT license.

## Support the project

SubVox is developed in the open, in the author's spare time. If it saves you hours of subtitle work, consider buying the author a coffee — every cup is genuinely appreciated and keeps the commits coming. Thank you! ❤

| Alipay | WeChat |
| --- | --- |
| <img src="assets/Donate/alipay.jpg" alt="Alipay" width="240"> | <img src="assets/Donate/weixin.jpg" alt="WeChat" width="240"> |

## Acknowledgments

- [VSFilterMod](https://github.com/cgyihai/VSFilterMod) — the cross-platform subtitle renderer at the heart of SubVox.
- The authors of xy-VSFilter, libass, libimagequant, egui and the Rust ecosystem — standing on the shoulders of giants.
