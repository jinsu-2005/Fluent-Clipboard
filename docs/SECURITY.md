# ClipVault Privacy & Security Architecture

**Last Updated:** 2026-12-29  

---

## 1. Guiding Principles

A clipboard manager observes highly sensitive user workflows. ClipVault enforces five non-negotiable security invariants:
1. **Explicit Informed Consent:** Clipboard monitoring is **disabled until the user explicitly enables it** on first launch after reading a clear plain-language disclosure explaining what is stored locally and where.
2. **100% Local-First, Zero Network:** ClipVault links **no HTTP/TLS/telemetry crates**, opens **zero network sockets**, requires **no account**, and never transmits clipboard content or usage analytics off the device.
3. **Conservative OS Privacy Signal Compliance:** Windows privacy clipboard formats are checked *before* reading any content handle.
4. **Untrusted Input Discipline:** Every byte obtained from `GetClipboardData` or OLE `IDataObject` is treated as untrusted external input parsed with strict bounds and safe Rust slices.
5. **Honest Cryptographic Claims:** Optional encryption via Windows DPAPI has a clearly documented threat model and explicitly explains how searchable FTS5 indexes behave.

---

## 2. Clipboard Privacy Controls & Exclusion Signals

### 2.1 Automatic OS Signal Enforcement
Before requesting any payload format (`CF_UNICODETEXT`, `CF_DIB`, `CF_HDROP`, etc.), ClipVault inspects enumerated format IDs while holding `OpenClipboard`:
- **`ExcludeClipboardContentFromMonitorProcessing`**: If present on the clipboard -> **immediately close clipboard and discard event** (zero bytes read, zero DB rows written).
- **`CanIncludeInClipboardHistory`**: If present and its 4-byte `DWORD` value is `0` -> **immediately close clipboard and discard event**.
- **`Clipboard Viewer Ignore`**: Legacy self-ignore marker emitted by password managers (e.g., KeePass) -> **immediately discard event**.
- **`CanUploadToCloudClipboard`**:
  - Windows uses this `DWORD` (`0` = do not upload to Microsoft Cloud Clipboard) separately from `CanIncludeInClipboardHistory`.
  - Because ClipVault has **no cloud sync**, it distinguishes OS cloud preferences from local retention: by default, items with `CanUploadToCloudClipboard == 0` (and `CanIncludeInClipboardHistory != 0`) are tagged `cloud_restricted = true` locally, and users can enable **Strict Cloud-Signal Exclusion** in Settings to skip storing them locally as well.

### 2.2 User-Controlled Exclusions & Pause Mode
- **One-Click Pause Monitoring:** Available from both the System Tray menu and the UI Sidebar header. While paused, `WM_CLIPBOARDUPDATE` returns immediately without even calling `OpenClipboard`.
- **Excluded Applications List:** Configurable executable blacklist (pre-populated defaults: `KeePass.exe`, `KeePassXC.exe`, `1Password.exe`, `Bitwarden.exe`, `ProtonPass.exe`, `WindowsSecurity.exe`). Matched case-insensitively against the best-effort `GetClipboardOwner()` process image name.
- **Advisory Sensitive-Content Detection:** Optional heuristic detector flags likely secrets (high-entropy API tokens `sk-...`, `ghp_...`, AWS keys `AKIA...`, PEM private keys `-----BEGIN...PRIVATE KEY-----`, JWTs).
  - **Explicit Limitation:** Heuristic regex/entropy checks *cannot* identify every password or secret. Users can configure flagged items to either **Skip Capture** or **Store Encrypted Without Search Indexing** (auto-expiring after e.g. 15 minutes).

---

## 3. Optional DPAPI Encryption & Threat Model

### 3.1 Threat Model
When **Encrypt Stored Payloads (Windows DPAPI)** is enabled:
- **What DPAPI Protects Against:**
  - Offline inspection of raw blob files (`blobs/<aa>/<hash>.bin`) or exported backups by another Windows local user account on the same machine, or reading raw `.bin` files copied off an unencrypted drive without the user's Windows login credentials / DPAPI master key (`CryptProtectData` with `CRYPTPROTECT_UI_FORBIDDEN`, user-scoped).
- **What DPAPI Does NOT Protect Against:**
  - Any malware or process running **under the same logged-in Windows user account (`Shadow`/`jinsu`)**, because any process running as the same user can invoke `CryptUnprotectData` seamlessly.
  - Physical memory dumps while an item is actively displayed in the UI.

### 3.2 Protecting the Searchable Index (No False Claims)
Encrypting external blob files alone **does NOT protect plaintext stored inside SQLite's `items` table or `items_fts` FTS5 inverted index!**
- Therefore, ClipVault enforces an explicit architectural rule:
  1. For any item marked **Sensitive** (or all items when **Strict Encrypted Vault Mode** is enabled), `text_preview` and `search_body` are redacted (`"[Encrypted Content]"`) in SQLite and **omitted from `items_fts`**, while the full payload is encrypted with Windows DPAPI (`CryptProtectData` + random 16-byte per-item entropy stored alongside the record) on disk.
  2. When standard **Blob Encryption + Full-Text Search** mode is used, the UI and documentation explicitly state that while full multi-kilobyte payloads and images on disk are DPAPI-encrypted, **FTS5 search tokens in `clipvault.db` remain plaintext on local disk** so instant full-text search can function.

---

## 4. Untrusted Input & Memory Safety Hardening

1. **Minimized & Audited `unsafe` Boundaries:**
   - `unsafe` blocks exist strictly inside thin FFI wrappers around Win32 (`OpenClipboard`, `GlobalLock`/`GlobalSize`, `DragQueryFileW`, `Shell_NotifyIconW`, `CryptProtectData`) and COM (`OleGetClipboard`, `IDataObject::GetData`, `IStream::Read`). Every `unsafe` block carries a `// SAFETY:` invariant comment.
2. **Bounded Allocations:**
   - Text / HTML / RTF capture capped at configurable max (default `4 MiB`).
   - Raw DIB / PNG clipboard image capture capped at `64 MiB` (max dimensions `16384 x 16384` checked before pixel buffer allocation to prevent integer-overflow OOM attacks from malformed `BITMAPINFOHEADER` structs).
   - `CF_HDROP` path count capped at `4,096` entries per selection; path lengths validated.
   - OLE `FILEGROUPDESCRIPTORW` `cItems` capped at `256` items and `64 MiB` cumulative stream size; `cFileName` stripped of directory components, `..`, drive prefixes, and NUL bytes to prevent Arbitrary File Write / Path Traversal when materializing virtual files.
3. **Safe Diagnostic Logging:**
   - Logs record sequence numbers, format IDs, byte sizes, durations, and error codes—**never raw clipboard text, file paths, or URLs**.
4. **Local IPC Hardening (Architecture B):**
   - Named Pipe `\\.\pipe\ClipVault_<UserSID>` created with `PIPE_REJECT_REMOTE_CLIENTS` so remote SMB pipe connections are rejected by the Windows kernel.

---

## 5. Dependency & `unsafe` Audit Reference

For the full Cargo dependency graph, zero-network verification, and file-by-file `unsafe` Win32/COM boundary inventory, see [`docs/DEPENDENCY_AUDIT.md`](DEPENDENCY_AUDIT.md).
