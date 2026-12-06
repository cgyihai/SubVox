<div align="center">

<img src="assets/icon/top.png" alt="SubVox" height="72">

# SubVox

**블루레이 자막 렌더링 & 인코딩 올인원 도구 —— GUI와 CLI 모두 제공.**

[![Build](https://github.com/cgyihai/SubVox/actions/workflows/build.yml/badge.svg)](https://github.com/cgyihai/SubVox/actions/workflows/build.yml)
[![License: GPL v3](https://img.shields.io/badge/License-GPLv3-blue.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/platform-Windows%20%7C%20Linux%20%7C%20macOS-lightgrey)](#다운로드)

[English](README.md) · [简体中文](README.zh-CN.md) · [日本語](README.ja.md) · **한국어**

</div>

---

## SubVox란?

SubVox는 자막 제작부터 블루레이용 에셋 출력까지 한 번에 처리하는 도구입니다.

- **렌더링**: 진짜 **VSFilterMod** 렌더러로 ASS/SSA/SRT 자막을 BDN+XML + PNG 비트맵으로 변환 — 프레임 정확도, 모든 플랫폼에서 동일한 출력 — 블루레이 PGS 스트림(SUP / PES + MUI) 인코딩까지 지원.
- **인코딩 & 변환**: BDN+XML, SUP, PES+MUI 간 상호 변환, 스트림 정보 확인, BDMV 분할 및 재패키징.
- **원하는 방식으로**: 대화형 작업은 GUI(`subvox`), 배치 작업과 파이프라인은 통합 CLI(`supes`).

렌더러 플러그인은 **보이는 CSRI 모듈로 번들**됩니다 — CI가 [cgyihai/VSFilterMod](https://github.com/cgyihai/VSFilterMod)를 빌드해 각 앱의 `csri` 폴더에 넣습니다. 추가 설치는 필요 없습니다.

## 스크린샷

| 렌더링 | 인코딩 | 설정 |
| --- | --- | --- |
| <picture><source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/EN04.jpg"><img src="assets/screenshots/EN01.jpg" alt="Render"></picture> | <picture><source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/EN05.jpg"><img src="assets/screenshots/EN02.jpg" alt="Encode"></picture> | <picture><source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/EN06.jpg"><img src="assets/screenshots/EN03.jpg" alt="Settings"></picture> |

## 주요 기능

- **프레임 정확 렌더링** — VSFilterMod 엔진을 격리된 워커 프로세스에서 실행. 병렬 작업도 빠르고 안정적.
- **타입 인식 작업 공간** — `.ass`/`.ssa`/`.srt`를 드롭하면 렌더링, `.xml`/`.sup`/`.pes` 또는 블루레이 폴더는 인코딩으로. 적용되지 않는 옵션은 자동으로 잠깁니다.
- **실전형 기본값** — 덮어쓰기 정책, 스케줄링, 진행 출력이 미리 최적화. 생성된 명령줄은 항상 표시·복사 가능.
- **ISO 639-2 언어 선택기** — 입력 또는 드롭다운 선택(T/B 체계 모두 수록). UI 언어에 맞춘 표시.
- **적응형 UI** — 중국어/영어 UI, 라이트/다크/시스템 테마, 강조색, Windows 11 Mica 효과, UI 스케일링. 파라미터 패널은 창 너비에 맞춰 자동 재배치되어 넘치지 않습니다.
- **진정한 크로스플랫폼** — CI가 Windows x86_64/aarch64, Linux x86_64/aarch64, macOS arm64/x86_64 6개 타겟을 빌드. macOS는 네이티브 신호등 버튼 사용.
- **하나의 CLI로 모두** — `supes`가 인코딩·변환·렌더링·비교를 커버. GUI와 CLI는 같은 코어를 공유하므로 결과가 비트 단위로 일치.
- **내장 자동 업데이트** — 새 릴리스를 앱 안에서 진행률과 무결성 검증과 함께 다운로드합니다. 수동 다운로드 링크도 유지되며, 완료 후 앱이 자동으로 종료·교체·재시작됩니다.

## 다운로드

[**Releases**](https://github.com/cgyihai/SubVox/releases)에서는 플랫폼별 GUI와 CLI zip을 분리해 제공합니다.

- `SubVox-GUI-<platform>.zip` — GUI입니다. Windows / Linux에서는 `subvox`와 `csri` 폴더를 함께 유지하고, macOS에서는 더블클릭 가능한 `SubVox.app`을 사용합니다. 터미널 창은 열리지 않습니다.
- `SUPes-CLI-<platform>.zip` — 통합 명령줄 도구 `supes`입니다.

두 아카이브 모두 `csri/` 안에 맞는 VSFilterMod를 포함합니다. Windows / Linux에서는 실행 파일 옆 구조를 유지하고, macOS에서는 `SubVox.app` 내부 구조를 유지하세요.

## GUI 사용법

1. **자막 추가** — 파일 목록을 더블클릭하거나 `.ass`/`.ssa`/`.srt` 파일(또는 폴더 통째로)을 드래그 앤 드롭하면 렌더링으로. `.xml`/`.sup`/`.pes` 또는 블루레이 폴더는 인코딩으로. 파일은 자동으로 올바른 페이지로 분배됩니다.
2. **파라미터 조정** — 해상도, 프레임레이트, 언어 코드, 비트맵 모드, PNG 형식, PGS 출력, 색 공간을 원클릭으로. 나머지는 검증된 기본값 사용.
3. **시작** — 진행 상황과 로그를 실시간 확인. 작업 중에도 다음 파일을 큐에 추가 가능. 재현용 명령줄 복사도 가능합니다.

## CLI 사용법

```bash
# ASS/SSA/SRT를 BDN+XML로 렌더링(PGS 인코딩도 가능)
supes render-ass movie.ass

# BDN+XML / SUP / PES+MUI 인코딩·변환(기존 SUPes 문법)
supes -i movie.xml -o movie
supes encode -i movie.xml -o movie   # 명시적 별칭, 동일 동작

# 두 BDN+XML 프로젝트 비교
supes bdn-diff left.xml right.xml
```

각 서브커맨드는 `--help`로 자체 문서화됩니다(`supes render-ass --help` 등). GUI의 "설정 → 파라미터 정보"에도 전체 레퍼런스가 있습니다.

## 소스에서 빌드

안정판 Rust 툴체인과, 렌더러 플러그인 빌드용 Python + Meson + Ninja가 필요합니다.

```bash
git clone https://github.com/cgyihai/SubVox.git
cd SubVox
cargo build --release          # GUI: target/release/subvox · CLI: target/release/supes
cargo test --workspace
```

VSFilterMod 플러그인은 자매 프로젝트입니다. 완전한 번들에서는 [cgyihai/VSFilterMod](https://github.com/cgyihai/VSFilterMod)를 빌드하고 산출물을 실행 파일 옆의 `csri` 폴더(macOS `.app`에서는 `Contents/Resources/csri`)에 둡니다. [CI 워크플로](.github/workflows/build.yml)가 6개 플랫폼에서 같은 작업을 수행합니다.

의존성은 빌드 시 Cargo가 모두 가져옵니다([libimagequant](https://github.com/ImageOptim/libimagequant)는 커밋 고정). 저장소에는 서드파티 라이브러리의 vendored 복사본이 없습니다.

## 라이선스

SubVox는 자유 소프트웨어로 [GNU General Public License v3.0](LICENSE)(또는 원하는 경우 이후 버전)에 따라 배포됩니다.

쉽게 말하면:

- **사용, 학습, 수정, 공유는 자유**입니다.
- **카피레프트** — SubVox 또는 파생 저작물을 배포하는 경우 동일한 라이선스로 소스 코드를 공개해야 합니다. 오픈 소스는 오픈 소스로 남습니다.
- **상업적 사용** — GPL을 준수하는 한 상업적 사용도 가능합니다. SubVox를 **독점 제품**에 포함하는 등 GPL 조건 밖에서 사용하려면 저자에게 상업적 라이선스를 문의해 주세요. [GitHub 저장소](https://github.com/cgyihai/SubVox)에서 이슈를 열어 주시면 됩니다. 부담 없이 문의하세요.

SubVox에 번들된 [VSFilterMod](https://github.com/cgyihai/VSFilterMod)와 빌드에 사용되는 [libimagequant](https://github.com/ImageOptim/libimagequant)는 각각의 라이선스를 따릅니다. Fluent UI System Icons는 MIT 라이선스입니다.

## 프로젝트 후원

SubVox는 저자가 여가 시간에 개발하는 오픈 소스 프로젝트입니다. 자막 작업 시간을 절약해 주었다면 저자에게 커피 한 잔을 사주시면 감사하겠습니다. 한 잔 한 잔이 큰 격려가 되고 개발을 이어가는 원동력이 됩니다. 감사합니다! ❤

| Alipay | WeChat |
| --- | --- |
| <img src="assets/Donate/alipay.jpg" alt="Alipay" width="240"> | <img src="assets/Donate/weixin.jpg" alt="WeChat" width="240"> |

## 감사의 말

- [VSFilterMod](https://github.com/cgyihai/VSFilterMod) — SubVox의 심장인 크로스플랫폼 자막 렌더러.
- xy-VSFilter, libass, libimagequant, egui, Rust 생태계의 개발자 여러분 — 거인의 어깨 위에 서 있습니다.
