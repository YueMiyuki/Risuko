# Agent guide for Risuko

Risuko is a cross-platform download manager built on a unified Rust architecture: a shared Rust core (`risuko-core`) and download engine (`risuko-engine`), a native GPU-rendered GPUI desktop app (`risuko-desktop` on `gpui-kit`), and a Material 3 Jetpack Compose Android app (`android/` calling `risuko-mobile` via JNI).

## Layout

- `src/shared/` — JSON assets shared across desktop, Android, and maintenance scripts: `configKeys.json`, `syncCategories.json`, and 26 locales under `src/shared/locales/<tag>/*.json`.
- `src-tauri/` — Cargo workspace.
  - `risuko-engine` — download engine, task manager, JSON-RPC server.
  - `risuko-bt` — BitTorrent. `risuko-ed2k` — eD2K and Kad. `risuko-http` — HTTP client. `risuko-util` — rate limiter and filename helpers.
  - `risuko-core` — shared non-UI application core (engine lifecycle, config/i18n/vault/logs/health/cloud sync/P2P share/parsers/runtime policies).
  - `risuko-desktop` — native GPUI (`gpui-kit`) desktop application and OS shell (tray, speedometer, clipboard watcher, protocol handlers, single instance, updater).
  - `risuko-mobile` — Android JNI `cdylib` exposing `risuko-core` to Kotlin.
  - `risuko-cli` — standalone CLI. `risuko-napi` — Node.js bindings. `risuko-cookies` — browser cookie import. `risuko-share` — peer-to-peer file sharing.
  - `src-tauri/src` — the `risuko` binary entry point (CLI dispatch or desktop GUI).
- `android/` — standalone Gradle + Kotlin + Jetpack Compose Material 3 Android application.
- `packages/` — npm wrapper packages. `scripts/` — release, bundling, and maintenance scripts.
- `.github/workflows/` — CI and release automation.

## Commands

From the repository root:

| Purpose | Command |
|---|---|
| Install tooling | `pnpm install` |
| Run desktop app | `pnpm dev` |
| Build & bundle desktop | `pnpm build` |
| Script tests | `pnpm test` |
| Lint and format | `pnpm fmt` (writes) or `pnpm exec biome check` (reports) |
| Everything CI checks | `pnpm verify` |
| Android unit tests | `pnpm android:test` |
| Android debug APK | `pnpm android:build:debug` (or `pnpm android:build:debug:unsigned`) |

From `src-tauri/`:

| Purpose | Command |
|---|---|
| Rust tests | `cargo test --workspace --exclude risuko-napi --lib --bins --tests --locked` |
| One crate | `cargo test -p risuko-engine --locked` |
| Lint | `cargo clippy --workspace --locked --all-targets -- -D warnings` |
| Format check | `cargo fmt --all --check` |

## Conventions

- Comments: write almost none. No doc comments on items, no explanatory headers, none in workflow YAML. Keep functional ones (`// SAFETY:`, tool directives, clap help text, `#[napi]` docs). A one-line note is fine where removing it would likely let a bug come back. Comments do not end with a full stop.
- Rust: `cargo fmt` formatting. Unit tests sit at the bottom of the file they test in `#[cfg(test)] mod tests`; integration tests are in each crate's `tests/`.
- Scripts and JSON: Biome formatting (tabs, double quotes). Tests use `node:test` and sit next to the script as `*.test.mjs`.
- User-visible strings come from the JSON locale files under `src/shared/locales/<tag>/`; `en-US` is the reference. A new string goes into `en-US`, `zh-CN` and `zh-TW` together, and `pnpm check:locales` verifies it.
- A new setting name goes into `src/shared/configKeys.json` (under `user` or `system`) and, when it has a default, into `src-tauri/risuko-engine/src/config/defaults.rs`; `pnpm check:config-keys` verifies the lists agree.
- The release profile keeps fat LTO and one codegen unit.
- Operations that would let a JSON-RPC client read or run local files (creating torrents, registering shares, completion-script options), or sign in with a saved login (the `saved-login` task option), are deliberately not reachable over RPC. Keep it that way when adding RPC methods.
- The one opt-in is "Let RPC clients use any local path" (`rpc-allow-any-dir`, off by default and not settable over RPC): it lets RPC clients save outside the download folders and name local cookie, netrc, and SSH key files. A new RPC option that takes a local path must be refused without it, through the checks in `src-tauri/risuko-engine/src/engine/rpc_paths.rs`.
