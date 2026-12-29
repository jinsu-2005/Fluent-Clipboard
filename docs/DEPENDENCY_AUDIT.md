# Dependency & `unsafe` Boundary Audit

**Audit Date:** 2026-12-29  
**Source:** `cargo tree --workspace --edges normal` (654 tree lines)

---

## 1. Direct Runtime Dependencies by Crate

| Crate | Direct Dependencies | GUI Linked? | Network / Telemetry Crates? |
|---|---|:---:|:---:|
| **`clipvault-core`** | `blake3 1.8.9` (`pure`), `image 0.25.10` (`png,jpeg,bmp,ico`), `rusqlite 0.43.0` (`bundled,backup`), `serde 1.0`, `serde_json 1.0`, `windows 0.62.2` | No | **None** |
| **`clipvault-ipc`** | `clipvault-core`, `serde 1.0`, `serde_json 1.0`, `windows 0.62.2` | No | **None** |
| **`clipvault-host`** (`clipvault.exe`) | `clipvault-core`, `clipvault-ipc`, `serde 1.0`, `serde_json 1.0`, `windows 0.62.2` | **No** | **None** |
| **`clipvault-ui`** (`clipvault-ui.exe`) | `clipvault-core`, `clipvault-ipc`, `image 0.25.10`, `slint 1.19.1` (`backend-winit`, `renderer-software`, `accessibility`) | Yes (on-demand process only) | **None** |

### Network, TLS & Telemetry Verification
Scanning the full transitive dependency graph (`cargo tree --workspace --edges normal`) for `http`, `reqwest`, `hyper`, `ureq`, `curl`, `tls`, `rustls`, `openssl`, `telemetry`, `analytics`, `sentry`, `tonic`, `async-net`, and `tokio` yielded **zero networking, TLS, HTTP, or telemetry crates**.  
*(The single substring match is `scoped-tls-hkt v0.1.5`, Slint's in-process thread-local storage utility — unrelated to TLS networking.)*

### Notable Dependency Choices
- **`blake3` (`features = ["pure"]`)**: Avoids external assembly toolchain issues on `clang-cl` / MSVC cross-builds and provides fast deterministic content hashing.
- **`rusqlite` (`features = ["bundled", "backup"]`)**: Bundles SQLite statically with verified runtime `ENABLE_FTS5` check and online SQLite backup API.
- **`image` (`default-features = false, features = ["png","jpeg","bmp","ico"]`)**: Strips ~20 unused image decoders (TIFF, HDR, OpenEXR, AVIF, etc.) to keep binary size and attack surface minimal.
- **`slint` (`clipvault-ui` only)**: Omits `renderer-skia`, `wgpu`, WebView, and Electron. Uses `renderer-software` (`parley` + `harfrust` + `swash`) for 8.85 MiB aggregate RAM and verified Tamil/Hindi complex script shaping.

---

## 2. `unsafe` Win32 / COM Boundary Inventory

All `unsafe` code is isolated strictly to Win32 / COM FFI boundaries:

| File | Occurrences | Purpose & Safety Invariants |
|---|---:|---|
| `crates/clipvault-core/src/clipboard_win32.rs` | 18 | `OpenClipboard`/`CloseClipboard` (RAII `ClipboardGuard`), `EnumClipboardFormats`, `GetClipboardData`/`GlobalLock`/`GlobalUnlock` (copies within `GlobalSize` & `max_*` caps, never frees OS-owned handle), `GetClipboardOwner`, `GetDIBits` (`CF_BITMAP` fallback, never deletes OS `HBITMAP`). |
| `crates/clipvault-core/src/ole.rs` | 16 | Dedicated STA thread `OleInitialize`/`OleUninitialize` (RAII guard), `OleGetClipboard`, `IDataObject::GetData`, `ReleaseStgMedium` (RAII guard), bounded 64 KiB `IStream::Read` / `HGLOBAL` extraction with `read_unaligned` descriptor parsing & filename sanitization. |
| `crates/clipvault-core/src/restore.rs` | 9 | `EmptyClipboard`, `GlobalAlloc`/`GlobalLock`/`SetClipboardData` (frees on failure, transfers ownership on success), `RegisterClipboardFormatW`, `SetForegroundWindow` + `SendInput` (`Ctrl+V` only on explicit Quick Paste). |
| `crates/clipvault-core/src/shell_thumb.rs` | 3 | `CoInitializeEx`/`CoUninitialize` (RAII guard), `SHCreateItemFromParsingName` -> `IShellItemImageFactory::GetImage`, `GetDIBits`, `DeleteObject` / `DeleteDC` cleanup. |
| `crates/clipvault-core/src/privacy.rs` | 2 | `CryptProtectData` / `CryptUnprotectData` (`CRYPTPROTECT_UI_FORBIDDEN`), output copied and freed with `LocalFree`. |
| `crates/clipvault-ipc/src/lib.rs` | 1 | `CreateNamedPipeW` (`PIPE_REJECT_REMOTE_CLIENTS`) + `ConnectNamedPipe`, handle transferred immediately to `std::fs::File::from_raw_handle`. |
| `crates/clipvault-host/src/main.rs` | 20 | Single-instance `CreateMutexW`, hidden `CreateWindowExW` window loop, `AddClipboardFormatListener`/`RemoveClipboardFormatListener`, `RegisterHotKey`/`UnregisterHotKey`, `Shell_NotifyIconW`, Win32 tray popup menu, `GetForegroundWindow`. |

*(Remaining occurrences are in test/prototype/benchmark harnesses: `clipvault-proto` = 12, `clipvault-bench` = 2, `daemon_integration.rs` = 1.)*

---

## 3. Permissive License Compatibility
All production runtime dependencies use permissive open-source licenses (`MIT`, `Apache-2.0`, `BSD-3-Clause`, `Zlib`, `ISC`, `Unicode-3.0`, or SQLite public domain), plus Slint's GPLv3 / Royalty-Free / Commercial multi-license options (see [`README.md`](../README.md#license-recommendation) for licensing guidance).
