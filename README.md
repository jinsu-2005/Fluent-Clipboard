# ClipVault *(Working Project Name)*

An ultra-lightweight, local-first Windows 11 clipboard library built in **Rust**, native **Win32/OLE**, **SQLite + FTS5**, and on-demand **Slint** UI.

---

## Measured Resource Footprint (Clean Release Build, Windows 11 Build 26300)

| State | Target | Measured Private Working Set | Exact Bytes | Idle CPU (`GetProcessTimes`) |
|---|---:|---:|---:|---:|
| **Background Monitoring** *(10,000 entries, UI closed, 600s idle)* | `<= 3.00 MiB` | **`1.08 MiB`** *(range `1.05–1.62 MiB`)* | `1,134,592 B` *(Commit `2.05 MiB`)* | **`0.000 ms`** during quiet intervals (`156.25 ms` total over 600s incl. live OS copies) |
| **Application UI Open** *(Daemon + UI, 10,000 entries + thumbnails)* | `<= 25.00 MiB` | **`12.84 MiB`** *(`1.84` + `11.00 MiB`)* | `13,463,552 B` *(Commit `14.36 MiB`)* | Near zero when stationary |
| **Post-UI-Close (Arch B, 10 min)** | `<= 3.00 MiB` | **`0.26 MiB`** *(10 min)* / `0.93 MiB` *(immediate)* | `270,336 B` / `974,848 B` | **`0.000 ms`** over 600s |

See [`docs/PERFORMANCE_REPORT.md`](docs/PERFORMANCE_REPORT.md) for exact raw telemetry, all 16 benchmark scenarios, and the apples-to-apples comparison against **Ditto 3.25.113.0** and **CopyQ 17.0.0**.

---

## Architecture (Empirically Selected Split-Process Design)

```mermaid
flowchart LR
    Host["clipvault.exe (2.21 MiB)\nPure Win32 Listener + Tray + Hotkey\nSQLite OpenOnDemand + BLAKE3 Blob Store"]
    UI["clipvault-ui.exe (7.48 MiB)\nOn-Demand Slint winit-software UI\nExits cleanly on dismiss"]
    Host <-->|"Local Named Pipe\nPIPE_REJECT_REMOTE_CLIENTS"| UI
```

- **`clipvault.exe`** links **zero GUI framework dependencies** and sleeps on `GetMessageW` (zero polling timers).
- **`clipvault-ui.exe`** launches in ~62 ms warm (`177 ms` cold), renders a crisp 3-pane Windows 11 dark/light library with Tamil (`தமிழ்`) / Hindi (`हिन्दी`) / Unicode shaping and bounded LRU thumbnail caching, and exits completely on `Esc`/close so 100% of UI memory returns to Windows.

---

## Clipboard Format Support Matrix

| Format / Content Type | Status | Capture & Storage | Restoration |
|---|---|---|---|
| `CF_UNICODETEXT` (UTF-16LE) | **Supported** | Direct lock-decode (no intermediate copy), up to 4 MiB, FTS5 indexed, URL detection | `CF_UNICODETEXT` |
| `CF_TEXT` / `CF_OEMTEXT` | **Supported (Fallback)** | Used when `CF_UNICODETEXT` absent | Auto-synthesized by Windows |
| `HTML Format` | **Supported** | Companion blob + `SourceURL` extraction | Restored with text (or stripped via `Plain`) |
| `Rich Text Format` (RTF) | **Supported** | Companion blob up to 4 MiB | Restored with text (or stripped via `Plain`) |
| Registered `PNG` / `image/png` | **Supported** | Lossless external blob + scaled thumbnail (`240×160`) | Registered `PNG` + `CF_DIB` |
| `CF_DIBV5` / `CF_DIB` | **Supported** | Safe bounds-checked decode (32-bit zero-alpha GDI fix) → PNG blob + thumbnail | `PNG` + `CF_DIB` |
| `CF_BITMAP` | **Supported (Fallback)** | Extracted via `GetDIBits` without deleting OS `HBITMAP` | Synthesized from `CF_DIB` |
| `CF_HDROP` (Files & Folders) | **Supported** | Multi-path list, sizes, live availability badges, optional managed snapshots | `CF_HDROP` + `Preferred DropEffect` (original or materialized snapshots) |
| Copied Video Files (`CF_HDROP`) | **Supported (Reference)** | Indexed under **Videos** + **Files**; zero full-file RAM load; on-demand Shell preview (`IShellItemImageFactory`) | `CF_HDROP` selection |
| OLE Virtual Files (`CFSTR_FILEDESCRIPTORW`/`A` + `CFSTR_FILECONTENTS`) | **Partially Supported** | Isolated STA worker with 64 KiB `IStream`/`HGLOBAL` streaming (≤256 items, ≤50 MiB cap) & path-traversal sanitization | Restored as materialized `CF_HDROP` snapshots |
| Raw in-memory video/audio streams (`CF_WAVE`, NLE timelines) | **Unsupported** | Logged as unsupported without large buffer allocation | Not claimed or restored |
| Arbitrary app-private binary formats | **Unsupported** | Ignored to avoid delayed-rendering freezes & stale pointers | Not claimed or restored |

---

## Privacy, Security & DPAPI Threat Model

- **Explicit First-Run Opt-In:** Background monitoring stays **Off** until the user enables it in the disclosure modal.
- **100% Local-Only, Zero Network:** Verified zero HTTP, TLS, cloud, or telemetry crates in the dependency tree ([`docs/DEPENDENCY_AUDIT.md`](docs/DEPENDENCY_AUDIT.md)).
- **OS Privacy Signal Compliance:** Checks `ExcludeClipboardContentFromMonitorProcessing`, `Clipboard Viewer Ignore`, and `CanIncludeInClipboardHistory = 0` *before* reading any payload. Separately tracks `CanUploadToCloudClipboard = 0` with an optional strict-skip toggle.
- **Excluded Apps & Pause:** Pre-populated password-manager blacklist (`KeePass.exe`, `KeePassXC.exe`, `1Password.exe`, `Bitwarden.exe`, `ProtonPass.exe`, `WindowsSecurity.exe`) plus one-click Pause from tray or UI.
- **Optional Windows DPAPI Encryption:** Protects external blobs (`blobs/<aa>/<hash>.bin`) under the current Windows user account (`CryptProtectData`). **Honest limitation:** DPAPI does not defend against malware running as the same logged-in Windows user. Sensitive-flagged items are **redacted and omitted from the plaintext FTS5 search index**, whereas standard unflagged items keep FTS5 tokens searchable locally.
- See [`docs/SECURITY.md`](docs/SECURITY.md) for full details.

---

## Keyboard Shortcuts & Workflow

| Shortcut | Action |
|---|---|
| `Ctrl + Shift + V` | Open / toggle ClipVault popup *(configurable; refuses overriding `Ctrl+C/V/X/Z/A`, `Alt+F4`, `Win+V`; reports conflicts)* |
| `↑` / `↓` | Navigate history entries (auto-pages across 10,000+ entries) |
| `Enter` | Quick Paste selected item into the previously active window *(separated from `Copy Only`)* |
| `Ctrl + P` | Pin / unpin item *(pinning files offers managed snapshot creation)* |
| `Ctrl + D` | Toggle Favorite |
| `Esc` | Dismiss Settings modal or close ClipVault UI |

---

## Building, Testing & Benchmarking

```powershell
# Environment isolation (keeps C:\ untouched)
$env:RUSTUP_HOME = "C:\Users\jinsu\.rustup"
$env:CARGO_HOME = "D:\ClipVault\.tools\cargo"
$env:TEMP = "D:\ClipVault\.tools\tmp"
$env:TMP = "D:\ClipVault\.tools\tmp"
$env:PATH = "C:\Users\jinsu\.cargo\bin;C:\GCC\mingw64\bin;$env:PATH"

cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace -- --test-threads=1
cargo build --release -p clipvault-host -p clipvault-ui -p clipvault-bench

# Reproducible benchmark & soak scripts
.\scripts\run_benchmarks.ps1 -IdleSeconds 600
.\scripts\soak_1h.ps1   # 1-hour idle soak test
.\scripts\soak_8h.ps1   # 8-hour continuous operation soak test
```

### Installer Build (Inno Setup 6)
```powershell
& "C:\Users\jinsu\AppData\Local\Programs\Inno Setup 6\ISCC.exe" "D:\ClipVault\installer\ClipVault.iss"
```
Produces a non-admin per-user installer at `dist\ClipVault-Setup-0.1.0.exe`.

---

## Documentation Index
- [`docs/WINDOWS_CLIPBOARD_RESEARCH.md`](docs/WINDOWS_CLIPBOARD_RESEARCH.md) — Win32/OLE API research & format support matrix
- [`docs/COMPETITIVE_ANALYSIS.md`](docs/COMPETITIVE_ANALYSIS.md) — Ditto, CopyQ, PowerToys Advanced Paste, ClipClip, ClipboardFusion, Win11 `Win+V`
- [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) — System design, DB schema & Stage 2 A/B decision record
- [`docs/PERFORMANCE_PLAN.md`](docs/PERFORMANCE_PLAN.md) — Budgets, measurement contract & 16 scenarios
- [`docs/PERFORMANCE_REPORT.md`](docs/PERFORMANCE_REPORT.md) — Exact raw measured results & competitor comparison
- [`docs/SECURITY.md`](docs/SECURITY.md) — Privacy signals, threat model & DPAPI/FTS5 rules
- [`docs/DEPENDENCY_AUDIT.md`](docs/DEPENDENCY_AUDIT.md) — Full crate audit & `unsafe` inventory

---

## License Recommendation
This repository ships under the **MIT License** ([`LICENSE`](LICENSE)). For public distribution of the pure-Rust core/daemon, **`MIT OR Apache-2.0`** dual licensing is recommended (matching the Rust ecosystem norm and offering explicit patent protection with zero GPL contamination). Note that **`slint`** offers GPLv3, Royalty-Free (desktop/mobile attribution), and Commercial licensing options — review Slint's current license terms before commercial closed-source distribution.

## Working Name Availability Note
As documented in [`docs/COMPETITIVE_ANALYSIS.md`](docs/COMPETITIVE_ANALYSIS.md#4-working-project-name-availability-audit), the name **`clipvault`** is already registered on crates.io (for a Linux Wayland utility) and used by several GitHub/Store apps. **`ClipVault`** is retained as an internal working title; select a distinct brand/package ID (e.g., **`ClipLedger`**, **`VaultClip`**, or `<Publisher>.ClipVault`) before publishing to crates.io or WinGet.
