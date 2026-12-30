# ClipVault

An ultra-lightweight, local-first clipboard library for Windows 11 built in **Rust**, native **Win32/OLE**, **SQLite + FTS5**, and an on-demand **Slint** Fluent UI.

---

## Screenshots

| Compact Quick-Paste Widget (`Alt + V`) |
|:---:|
| ![ClipVault Compact Quick-Paste Widget](assets/screenshots/widget.png) |

| Full Library (Visual Grid & Live Preview Inspector) |
|:---:|
| ![ClipVault Full Library](assets/screenshots/library.png) |

| Clean Single-Line Settings |
|:---:|
| ![ClipVault Settings](assets/screenshots/settings.png) |

---

## Highlights

- **Sub-1 MiB Background Footprint:** `clipvault.exe` links zero GUI frameworks, sleeps on native Win32 events (`GetMessageW`), and uses `0.84 MiB` Private Working Set at idle with 10,000 stored clips.
- **Zero Memory Retention on Dismiss:** `clipvault-ui.exe` renders via Slint's CPU software renderer (`winit-software` — zero GPU/Direct3D bloat) and exits completely when dismissed, immediately returning 100% of UI RAM to Windows.
- **Two Fluent Modes:**
  - **Compact Quick-Paste Widget** (`Alt + V`): Always-on-top rounded popup near your cursor with filter chips (`All`, `Images`, `Files`, `Videos`, `Pinned`), thumbnails, click-to-paste, and instant auto-dismiss on `Esc` or clicking outside.
  - **Full Library & Settings**: Collapsible navigation rail (`200px` expanded / `56px` condensed, auto-condensing below `920px`), 3-column visual grid & list views, collapsible live preview inspector (images, screenshots, video Shell thumbnails, multi-file availability & snapshots), instant Dark/Light theme toggle, and clean single-line Settings.
- **Instant Multilingual Search:** Sub-2 ms full-text search across 10,000+ entries with verified Unicode, Tamil (`தமிழ்`), Hindi (`हिन्दी`), and High-DPI text shaping.
- **100% Local-First Privacy:** Zero network dependencies, explicit first-run opt-in, automatic exclusion of password managers and Windows privacy clipboard formats (`ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory=0`, `Clipboard Viewer Ignore`), dark-mode Win32 tray menu, and optional Windows DPAPI blob encryption.

---

## Verified Performance (Windows 11 x86_64, Clean Release Build)

| State | Target | Measured Private Working Set | Exact Bytes / Latency |
|---|---:|---:|---:|
| **Background Daemon** *(10,000 entries, UI closed, 600s idle)* | `<= 3.00 MiB` | **`0.84 MiB`** *(range `0.80–1.31 MiB`)* | `884,736 B` *(Commit `1.72 MiB`)* |
| **Quick-Paste Widget** *(Daemon + `--mode widget`, 10,000 entries)* | `<= 25.00 MiB` | **`10.47 MiB`** *(`2.28` + `8.19 MiB`)* | `10,981,376 B` |
| **Full Library** *(Daemon + `--mode library`, 10,000 entries + thumbnails)* | `<= 25.00 MiB` | **`15.40 MiB`** *(`2.30` + `13.10 MiB`)* | `16,150,528 B` |
| **10,000-Entry FTS5 Search** *(UI bounded read cache)* | `< 2.00 ms` | **`0.80 ms` p50 · `1.19 ms` p95** | `796 µs` p50 / `1,192 µs` p95 |

See [`docs/PERFORMANCE_REPORT.md`](docs/PERFORMANCE_REPORT.md) for the complete 16-scenario verification report and raw telemetry methodology.

---

## Supported Clipboard Content

| Content Type | Capture & Storage | Restoration |
|---|---|---|
| Plain Text, Code & Links (`CF_UNICODETEXT`, `CF_TEXT`) | Bounded direct decode, URL classification, full-text indexed | `CF_UNICODETEXT` |
| Rich Text (`HTML Format`, `Rich Text Format`) | Companion representation + `SourceURL` extraction | Full rich paste or `Plain text` |
| Images & Screenshots (`PNG`, `CF_DIBV5`, `CF_DIB`, `CF_BITMAP`) | Lossless external PNG blob + scaled thumbnail | `PNG` + `CF_DIB` |
| Files & Folders (`CF_HDROP`) | Multi-path list, live availability indicators, optional managed snapshots | `CF_HDROP` (live paths or materialized snapshots) |
| Copied Videos (`CF_HDROP`) | Metadata reference (zero full-file RAM load) + on-demand Shell thumbnail | `CF_HDROP` + `Open file` / `Open folder` |
| OLE Virtual Files (`FileGroupDescriptor` + `FileContents`) | Isolated STA COM streaming with path-traversal sanitization | Materialized `CF_HDROP` snapshot |

---

## Keyboard Shortcuts

| Shortcut | Action |
|---|---|
| `Alt + V` | Open / toggle ClipVault *(default; configurable to `Ctrl + Alt + V`, `Ctrl + Shift + V`, or custom)* |
| `Ctrl + /` | Focus search bar inside Full Library |
| `↑` / `↓` | Navigate clipboard entries |
| `Enter` | Paste selected item into previous window |
| `Ctrl + P` | Pin / unpin selected item |
| `Esc` | Close ClipVault and release 100% of UI memory |

---

## Building From Source (Windows 11)

Prerequisites: Windows 11 (x86_64) and a Rust toolchain (`rustup` + `cargo`, MSVC target).

```powershell
# Format check, lint, and test
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace -- --test-threads=1

# Build optimized release binaries
cargo build --release -p clipvault-host -p clipvault-ui -p clipvault-bench
```

Release executables are written to `target\release\clipvault.exe` and `target\release\clipvault-ui.exe`.

### Packaging the Windows Installer (Inno Setup 6)

```powershell
iscc installer\ClipVault.iss
```

Produces a non-admin per-user installer at `dist\ClipVault-Setup-0.1.0.exe`.

---

## Documentation

- [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) — Split-process architecture, IPC design, and SQLite schema
- [`docs/PERFORMANCE_REPORT.md`](docs/PERFORMANCE_REPORT.md) — Measured RAM, CPU, and search latency results
- [`SECURITY.md`](SECURITY.md) — Privacy exclusions, zero-network guarantee, and DPAPI/FTS5 threat model
- [`CHANGELOG.md`](CHANGELOG.md) — Release history

---

## License

ClipVault is licensed under the **GNU General Public License v3.0 (`GPL-3.0-only`)**. See [`LICENSE`](LICENSE) for the full text.
