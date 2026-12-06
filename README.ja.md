<div align="center">

<img src="assets/icon/top.png" alt="SubVox" height="72">

# SubVox

**Blu-ray 字幕レンダリング＆エンコードの一体型ツール —— GUI と CLI の両刀遣い。**

[![Build](https://github.com/cgyihai/SubVox/actions/workflows/build.yml/badge.svg)](https://github.com/cgyihai/SubVox/actions/workflows/build.yml)
[![License: GPL v3](https://img.shields.io/badge/License-GPLv3-blue.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/platform-Windows%20%7C%20Linux%20%7C%20macOS-lightgrey)](#ダウンロード)

[English](README.md) · [简体中文](README.zh-CN.md) · **日本語** · [한국어](README.ko.md)

</div>

---

## SubVox とは？

SubVox は字幕制作から Blu-ray 用アセット出力までを一気通貫で行うツールです。

- **レンダリング**：本物の **VSFilterMod** レンダラーで ASS/SSA/SRT 字幕を BDN+XML + PNG ビットマップに変換——フレーム精度かつ全プラットフォームで同一出力——さらに Blu-ray PGS ストリーム（SUP / PES + MUI）へのエンコードも可能。
- **エンコード＆変換**：BDN+XML、SUP、PES+MUI の相互変換、ストリーム情報の確認、BDMV の分割・再パッケージ。
- **使い方は自由自在**：対話的な作業には GUI（`subvox`）、バッチ処理やパイプラインには統合 CLI（`supes`）。

レンダラープラグインは**見える CSRI モジュールとして同梱**——CI が [cgyihai/VSFilterMod](https://github.com/cgyihai/VSFilterMod) をビルドし、各アプリの `csri` フォルダへ配置します。追加インストールは不要です。

## スクリーンショット

| レンダリング | エンコード | 設定 |
| --- | --- | --- |
| <picture><source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/EN04.jpg"><img src="assets/screenshots/EN01.jpg" alt="Render"></picture> | <picture><source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/EN05.jpg"><img src="assets/screenshots/EN02.jpg" alt="Encode"></picture> | <picture><source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/EN06.jpg"><img src="assets/screenshots/EN03.jpg" alt="Settings"></picture> |

## 主な機能

- **フレーム精度のレンダリング**——VSFilterMod エンジンを分離されたワーカープロセスで実行。並列ジョブでも高速かつ安定。
- **タイプ認識ワークスペース**——`.ass`/`.ssa`/`.srt` をドロップすればレンダリング、`.xml`/`.sup`/`.pes` や Blu-ray フォルダならエンコードへ。適用できないオプションは自動でロックされます。
- **実戦的なデフォルト**——上書きポリシー・スケジューリング・進捗出力は最適化済み。生成されるコマンドラインは常に表示・コピー可能。
- **ISO 639-2 言語ピッカー**——入力もプルダウン選択も可能（T/B 両系統収録）。UI 言語に合わせた表示。
- **アダプティブ UI**——中国語・英語 UI、ライト/ダーク/システムテーマ、アクセントカラー、Windows 11 の Mica 効果、UI スケーリング。パラメータパネルはウィンドウ幅に合わせて自動で再配置され、はみ出しません。
- **真のクロスプラットフォーム**——Windows x86_64/aarch64、Linux x86_64/aarch64、macOS arm64/x86_64 の 6 ターゲットを CI がビルド。macOS ではネイティブの信号機ボタンを使用。
- **1 つの CLI ですべてを**——`supes` がエンコード・変換・レンダリング・差分比較をカバー。GUI と CLI は同一コアを共有し、結果はビット単位で一致します。
- **内蔵自動アップデート**——新しいリリースをアプリ内で進捗表示付きでダウンロードし、整合性を検証。手動ダウンロード入口も残し、完了後は自動で終了・置換・再起動します。

## ダウンロード

[**Releases**](https://github.com/cgyihai/SubVox/releases) では、プラットフォームごとに GUI と CLI を別々の zip で公開しています。

- `SubVox-GUI-<platform>.zip` — GUI。Windows / Linux では `subvox` と `csri` フォルダを一緒に保ち、macOS ではダブルクリックできる `SubVox.app` を使います。Terminal は開きません。
- `SUPes-CLI-<platform>.zip` — 統合コマンドラインツール `supes`。

両方のアーカイブに `csri/` の VSFilterMod が含まれます。Windows / Linux では実行ファイルの横に置いたまま、macOS では `SubVox.app` 内の構成のまま使ってください。

## GUI の使い方

1. **字幕を追加**——ファイルリストをダブルクリック、または `.ass`/`.ssa`/`.srt`（またはフォルダごと）をドラッグ＆ドロップでレンダリングへ。`.xml`/`.sup`/`.pes` や Blu-ray フォルダはエンコードへ。ファイルは自動的に正しいページへ振り分けられます。
2. **パラメータ調整**——解像度・フレームレート・言語コード・ビットマップモード・PNG 形式・PGS 出力・色空間はワンクリック。それ以外は検証済みデフォルト。
3. **開始**——進捗とログをリアルタイム表示。ジョブ実行中に次のファイルをキューイング可能。再現用のコマンドラインもコピーできます。

## CLI の使い方

```bash
# ASS/SSA/SRT を BDN+XML にレンダリング（PGS エンコードも可）
supes render-ass movie.ass

# BDN+XML / SUP / PES+MUI のエンコード・変換（従来の SUPes 構文）
supes -i movie.xml -o movie
supes encode -i movie.xml -o movie   # 明示的なエイリアス（同一動作）

# 2 つの BDN+XML プロジェクトを比較
supes bdn-diff left.xml right.xml
```

各サブコマンドは `--help` で自己文書化されています（`supes render-ass --help` など）。GUI の「設定 → パラメータ情報」にも完全なリファレンスがあります。

## ソースからビルド

安定版 Rust ツールチェーンに加え、レンダラープラグインのビルドには Python + Meson + Ninja が必要です。

```bash
git clone https://github.com/cgyihai/SubVox.git
cd SubVox
cargo build --release          # GUI: target/release/subvox · CLI: target/release/supes
cargo test --workspace
```

VSFilterMod プラグインは姉妹プロジェクトです。完全なバンドルでは、[cgyihai/VSFilterMod](https://github.com/cgyihai/VSFilterMod) をビルドし、生成物を実行ファイル横の `csri` フォルダ（macOS `.app` では `Contents/Resources/csri`）に置きます。[CI ワークフロー](.github/workflows/build.yml) が 6 プラットフォームで同じ処理を行います。

依存関係はビルド時に Cargo がすべて取得します（[libimagequant](https://github.com/ImageOptim/libimagequant) はコミット固定）。リポジトリにサードパーティライブラリの vendored コピーは含まれません。

## ライセンス

SubVox はフリーソフトウェアです。[GNU General Public License v3.0](LICENSE)（または任意の新しいバージョン）の下で配布されています。

平たく言うと：

- **使用・学習・改変・共有は自由**です。
- **コピーレフト**——SubVox またはその派生物を配布する場合、同じライセンスでソースコードを公開する必要があります。オープンソースはオープンソースのままに。
- **商用利用**——GPL を遵守する限り商用利用は可能です。SubVox を**プロプライエタリな製品**に組み込むなど GPL の条件外で利用したい場合は、商用ライセンスについて作者までご連絡ください。[GitHub リポジトリ](https://github.com/cgyihai/SubVox) で issue を立てていただければ幸いです。お気軽にどうぞ。

SubVox が同梱する [VSFilterMod](https://github.com/cgyihai/VSFilterMod) およびビルドに利用する [libimagequant](https://github.com/ImageOptim/libimagequant) は、それぞれ独自のライセンスに従います。Fluent UI System Icons は MIT ライセンスです。

## プロジェクトを支援する

SubVox は作者の余暇で開発されているオープンソースプロジェクトです。字幕作業の時間を節約できたなら、作者にコーヒーを一杯ご馳走していただければ幸いです。一杯一杯が大きな励みになり、開発の糧になります。ありがとうございます！ ❤

| Alipay | WeChat |
| --- | --- |
| <img src="assets/Donate/alipay.jpg" alt="Alipay" width="240"> | <img src="assets/Donate/weixin.jpg" alt="WeChat" width="240"> |

## 謝辞

- [VSFilterMod](https://github.com/cgyihai/VSFilterMod) —— SubVox の心臓部であるクロスプラットフォーム字幕レンダラー。
- xy-VSFilter、libass、libimagequant、egui、そして Rust エコシステムの作者の皆様——巨人の肩に乗っています。
