# ClipVault Privacy & Security Policy

**Last Updated:** 2026-12-30

---

## 1. Guiding Security Invariants

A clipboard manager observes sensitive workflows. ClipVault enforces five core invariants:

1. **Explicit Informed Consent:** Clipboard monitoring stays **Off** until the user explicitly enables it on first launch.
2. **100% Local-First, Zero Network:** ClipVault links zero HTTP, TLS, cloud-sync, or telemetry crates, opens zero network sockets, requires no account, and never transmits clipboard content off-device.
3. **Conservative OS Privacy Signal Compliance:** Windows clipboard privacy formats are checked *before* reading any content handle.
4. **Untrusted Input Discipline:** Every byte read from `GetClipboardData` or OLE `IDataObject` is parsed as untrusted external data with strict size and dimension bounds.
5. **Honest Cryptographic Claims:** Optional Windows DPAPI encryption has a clearly documented threat model, including how local full-text search indexes behave.

---

## 2. Clipboard Privacy Controls & Exclusion Signals

### 2.1 Automatic OS Signal & Password-Manager Enforcement
When **Ignore password managers** is enabled (default **On**), ClipVault checks both the source process and enumerated clipboard formats *before* reading any payload:

- **`ExcludeClipboardContentFromMonitorProcessing`**: Immediately closes the clipboard and discards the event (zero bytes read, zero rows written).
- **`CanIncludeInClipboardHistory = 0`**: Immediately closes the clipboard and discards the event.
- **`Clipboard Viewer Ignore`**: Legacy ignore marker emitted by password managers — immediately discarded.
- **Excluded Applications:** Case-insensitive process matching (defaulting to Bitwarden, 1Password, KeePass, KeePassXC, Proton Pass, and Windows Security, plus user-added apps in Settings).
- **`CanUploadToCloudClipboard = 0`**: Tracked separately from local history eligibility because ClipVault has no cloud sync; optionally skipped via privacy configuration.

### 2.2 User Controls & Sensitive-Pattern Detection
- **One-Click Pause Monitoring:** Available from both the dark-mode tray menu and the UI top bar. While paused, `WM_CLIPBOARDUPDATE` returns immediately without calling `OpenClipboard`.
- **Advisory Secret Heuristics:** Flags common token prefixes (OpenAI/Stripe keys, GitHub PATs, Slack tokens, AWS access keys, PEM private keys) so flagged items are redacted in SQLite and omitted from plaintext search indexes. Heuristics are advisory only and complement OS exclusion signals rather than replacing them.

---

## 3. Optional Windows DPAPI Encryption & Threat Model

When **Encrypt saved history** is enabled:

- **What DPAPI Protects Against:**
  - Offline inspection of raw external blob files (`blobs/<aa>/<hash>.bin`) or exported backups by another Windows local user account on the same machine, or reading raw blob files copied off an unencrypted drive without the user's Windows DPAPI credentials (`CryptProtectData` with `CRYPTPROTECT_UI_FORBIDDEN` and per-item entropy).
- **What DPAPI Does NOT Protect Against:**
  - Malware or any process running **under the same logged-in Windows user account**, because same-user processes can call `CryptUnprotectData` directly.
  - Physical memory inspection while an item is actively displayed in the UI.

### Searchable FTS5 Index Trade-Off (Honest Disclosure)
Encrypting external blob files does **not** encrypt plaintext search tokens stored inside SQLite's `items_fts` virtual table:

1. For items flagged as **sensitive**, `text_preview` is redacted in SQLite and **omitted from `items_fts`**, while the full payload is DPAPI-encrypted on disk.
2. For standard unflagged items when **Encrypt saved history** is enabled, multi-kilobyte payloads, images, and file snapshots on disk are DPAPI-encrypted, while **FTS5 search tokens in `clipvault.db` remain plaintext on local disk** so instant sub-2 ms local search remains functional.

---

## 4. Zero-Network Dependencies & Audited Win32/COM `unsafe` Boundaries

- **Zero Network Surface:** Auditing the full workspace dependency graph confirms zero networking, HTTP, TLS, cloud SDK, or telemetry crates across `clipvault-core`, `clipvault-ipc`, `clipvault-host`, and `clipvault-ui`.
- **Isolated `unsafe` Boundaries:** All `unsafe` blocks are confined to thin, documented Win32/COM FFI wrappers with RAII cleanup invariants:
  - `clipvault-core`: `OpenClipboard`/`CloseClipboard` (`ClipboardGuard`), bounded `GlobalLock` copies within `GlobalSize` & payload caps (`4 MiB` text, `64 MiB` / `16384×16384` images, `4096` paths), isolated STA COM `OleGetClipboard`/`IStream` streaming with path-traversal filename sanitization, `IShellItemImageFactory` thumbnails, and `CryptProtectData`/`CryptUnprotectData` (`LocalFree` cleanup).
  - `clipvault-ipc`: Local-only Named Pipe (`CreateNamedPipeW` with `PIPE_REJECT_REMOTE_CLIENTS`) rejecting all remote SMB connections at the Windows kernel boundary.
  - `clipvault-host` & `clipvault-ui`: Win32 message loop, `AddClipboardFormatListener`, `RegisterHotKey`, dark-mode `uxtheme.dll` tray menu, per-user `HKCU` Run registry key, and DWM window attributes.
- **Safe Diagnostics:** Diagnostics record sequence numbers, format names, byte sizes, and timings — never raw clipboard text, file paths, or URLs.
