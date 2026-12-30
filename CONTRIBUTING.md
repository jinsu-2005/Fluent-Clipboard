# Contributing to Fluent Clipboard

Thank you for your interest in contributing to **Fluent Clipboard**! Whether you are fixing a bug, improving the Windows 11 interface, adding a language translation, or suggesting a thoughtful feature, your help is genuinely welcome.

---

## Ways to Contribute

- **Report bugs or edge cases** via [GitHub Issues](https://github.com/jinsu-2005/Fluent-Clipboard/issues/new/choose).
- **Share ideas, feedback, or questions** in [GitHub Discussions](https://github.com/jinsu-2005/Fluent-Clipboard/discussions).
- **Improve code, UI polish, or performance** by opening a Pull Request.
- **Add or refine translations** under `crates/fluent-clipboard-ui/translations/`.

---

## Core Design Principles

Before making large changes, keep Fluent Clipboard's non-negotiable rules in mind:

1. **Ultra-lightweight by design:** The background service (`fluent-clipboard.exe`) links zero GUI frameworks and uses `0%` CPU at idle. Do not introduce polling timers, WebView/Electron wrappers, or heavy background runtimes.
2. **100% local-first privacy:** Never add telemetry, analytics, cloud sync, or background network calls.
3. **Zero UI memory retention:** The UI process (`fluent-clipboard-ui.exe`) launches on demand and exits cleanly on dismiss so Windows reclaims 100% of UI RAM immediately.
4. **Windows 11 native feel:** Keep layouts clean, responsive, high-DPI crisp, and accessible in both Obsidian Dark and Crisp Light themes.

---

## Local Development Setup (Windows 11)

### Prerequisites
- Windows 11 (`x86_64`)
- [Rust toolchain](https://rustup.rs/) (`rustup` + `cargo`, MSVC target)
- Optional for packaging: [Inno Setup 6](https://jrsoftware.org/isinfo.php) (`ISCC.exe`) and Windows 11 SDK (`MakeAppx.exe`)

### Build & Verify

```powershell
# 1. Clone your fork
git clone https://github.com/jinsu-2005/Fluent-Clipboard.git
cd Fluent-Clipboard

# 2. Check formatting and lints
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings

# 3. Run unit and integration tests
cargo test --workspace -- --test-threads=1

# 4. Build optimized release executables
cargo build --release -p fluent-clipboard-host -p fluent-clipboard-ui
```

Release executables are created at:
- `target\release\fluent-clipboard.exe` — Background listener, hotkey & system tray service
- `target\release\fluent-clipboard-ui.exe` — On-demand Quick-Paste Widget & Full Library UI

---

## Workspace Overview

| Crate | Purpose |
|---|---|
| `crates/fluent-clipboard-core` | Clipboard capture (Win32/OLE), SQLite + FTS5 storage, BLAKE3 blob vault, privacy exclusions, DPAPI encryption, restoration |
| `crates/fluent-clipboard-ipc` | Hardened local Named Pipe IPC protocol and shortcut validation |
| `crates/fluent-clipboard-host` | Pure-Win32 background daemon (`fluent-clipboard.exe`), dark-mode tray menu, global hotkey |
| `crates/fluent-clipboard-ui` | On-demand Slint `winit-software` Fluent UI (`fluent-clipboard-ui.exe`) |
| `crates/fluent-clipboard-bench` | Win32 memory, CPU, I/O, and FTS5 latency benchmark harness |

---

## Pull Request Process

1. Fork the repository and create a descriptive branch (`git checkout -b fix/your-change`).
2. Keep commits focused and clear.
3. Run `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace -- --test-threads=1`.
4. Open a Pull Request referencing any related issue or discussion, and attach screenshots for UI changes.

All contributions are licensed under the project's **GNU General Public License v3.0 (`GPL-3.0-only`)**.
