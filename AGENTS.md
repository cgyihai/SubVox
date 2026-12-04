# SubVox development notes

## Verification

- Format: `cargo fmt --all -- --check`
- Fast compile: `cargo check --workspace`
- Tests: `cargo test --workspace`
- Release artifacts: `cargo build --release --locked -p supes-cli --bin subvox`

## Architecture invariants

- `crates/supes-core` is the only encoder/conversion implementation. Do not recreate
  `pgs-writer` or copy `src/bdmv` back into the GUI crate; the GUI re-exports
  `supes_core::bdmv`.
- The public unified CLI is `supes` (`crates/supes-cli`). It contains the original
  conversion interface plus `render-ass`/`render` and `bdn-diff` subcommands.
- The GUI must not depend on an external user-facing CLI installation. Encoding is
  executed in-process through `supes_core::cli_runner::run_direct`; progress uses the
  same JSON event protocol but is delivered through an in-process channel.
- VSFilterMod is not thread-safe across independent renderers in one address space.
  ASS/SSA/SRT rendering therefore still uses isolated worker processes. Those workers
  are hidden modes of the current executable (`--engine-render-worker` etc.), not an
  external CLI dependency.
- Rendering worker lifetime is intentionally bounded by a memory budget because
  VSFilterMod/image-tag bitmap memory can grow across jobs.

## Fixtures and rendering smoke tests

- `tests/fixture/mod.rs` generates tiny BDN inputs at runtime; keep integration tests
  independent of machine-specific absolute paths.
- `tests/avs_cli_contract.rs` runs only when a `supes` binary has a VSFilterMod plugin
  beside it. Locally copy `vsfiltermod.dll`/`VSFilterMod.dll` plus its runtime DLLs
  next to `target/debug/supes.exe` when doing a full renderer smoke test.

## Release packaging

- `vendor/imagequant` is intentionally vendored; keep it in git.
- `dist/` is local release output and is ignored. GitHub Actions assembles packages in
  `.github/workflows/build.yml` and bundles the platform VSFilterMod plugin next to
  both executables.
- `Donate/alipay.jpg` and `Donate/weixin.jpg` are runtime resources embedded by the GUI;
  keep their filenames stable or update `src/ui/settings.rs`.
