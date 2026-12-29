# Windows 11 Clipboard Architecture & Systems Research

**Research Date:** 2026-12-29  
**Target Platform:** Windows 11 (x86_64, Build 22000+ / Verified on Build 26300)  
**Primary Official References:**
- Microsoft Learn — *Clipboard Overviews & Reference*: https://learn.microsoft.com/en-us/windows/win32/dataxchg/clipboard
- Microsoft Learn — *Using the Clipboard*: https://learn.microsoft.com/en-us/windows/win32/dataxchg/using-the-clipboard
- Microsoft Learn — *AddClipboardFormatListener*: https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-addclipboardformatlistener
- Microsoft Learn — *WM_CLIPBOARDUPDATE*: https://learn.microsoft.com/en-us/windows/win32/dataxchg/wm-clipboardupdate
- Microsoft Learn — *GetClipboardSequenceNumber*: https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getclipboardsequencenumber
- Microsoft Learn — *Standard & Cloud/History Clipboard Formats*: https://learn.microsoft.com/en-us/windows/win32/dataxchg/standard-clipboard-formats
- Microsoft Learn — *HTML Clipboard Format*: https://learn.microsoft.com/en-us/windows/win32/dataxchg/html-clipboard-format
- Microsoft Learn — *Handling Shell Data Transfer Scenarios (`IDataObject`, `CFSTR_FILEDESCRIPTOR`, `CFSTR_FILECONTENTS`)*: https://learn.microsoft.com/en-us/windows/win32/shell/clipboard
- Microsoft Learn — *OleGetClipboard*: https://learn.microsoft.com/en-us/windows/win32/api/ole2/nf-ole2-olegetclipboard

---

## 1. Event-Driven Clipboard Notification Model

### 1.1 `AddClipboardFormatListener` vs Legacy Viewer Chains
Historically (Windows 95–XP), clipboard managers called `SetClipboardViewer` to insert themselves into a cooperative linked list of windows forwarding `WM_DRAWCLIPBOARD` and `WM_CHANGECBCHAIN`. A single hung or crashed window in that chain blocked notifications system-wide.

Since Windows Vista and across Windows 11, **`AddClipboardFormatListener(HWND)`** registers a window directly with the kernel window-station listener list:
- Requires a valid `HWND`. A **message-only window** created with `CreateWindowExW(..., HWND_MESSAGE, ...)` is ideal: it allocates zero desktop compositing surfaces, cannot receive keyboard focus or broadcast messages (`HWND_BROADCAST`), and carries minimal kernel/GDI footprint.
- Whenever any process closes the clipboard after modifying its contents (`SetClipboardData` / `EmptyClipboard`), the OS posts **`WM_CLIPBOARDUPDATE` (`0x031D`)** to every registered listener.
- Because `WM_CLIPBOARDUPDATE` is *posted* asynchronously (not synchronously *sent*), slow listeners do not deadlock the copying application—unless they subsequently hold `OpenClipboard` open too long.
- Cleanup requires calling `RemoveClipboardFormatListener(hwnd)` during `WM_DESTROY` prior to `DestroyWindow`.

### 1.2 Sequence Numbers & Overwrite Races (`GetClipboardSequenceNumber`)
- `GetClipboardSequenceNumber()` returns a monotonically increasing `u32` (`DWORD`) maintained per interactive window station (`WinSta0`). Returns `0` if the caller lacks `WINSTA_ACCESSCLIPBOARD`.
- **Fundamental Platform Limitation:** The Windows clipboard is a **single-slot state register**, *not* an event queue or journal. If an application performs 50 rapid `EmptyClipboard` + `SetClipboardData` cycles within 20 ms, `WM_CLIPBOARDUPDATE` messages may coalesce, and `GetClipboardData` will only ever observe the *latest* state currently resident in the slot.
- **Engineering Consequences for ClipVault:**
  1. Record `seq_before = GetClipboardSequenceNumber()` immediately upon entering capture, and `seq_after = GetClipboardSequenceNumber()` immediately before `CloseClipboard()`.
  2. Skip capture immediately if `seq_before == last_captured_seq` or `seq_before == last_self_restored_seq` (preventing feedback loops when ClipVault restores an item).
  3. If `seq_after - last_seen_seq > 1`, log a sequence-gap counter in diagnostics so rapid overwrite races are observable without falsely promising recovery of already-overwritten intermediate clipboard payloads.

---

## 2. Clipboard Locking, Contention, and Ownership

### 2.1 `OpenClipboard` Contention & Bounded Backoff
Only **one HWND in the entire window station** can hold `OpenClipboard` open at any instant. When `WM_CLIPBOARDUPDATE` arrives, another listener (e.g., `TextInputHost.exe` for `Win+V`, `rdpclip.exe`, or the source app itself performing post-copy verification) frequently holds the lock for 1–40 ms, causing `OpenClipboard` to return `FALSE` (`ERROR_ACCESS_DENIED`).

- **Mitigation:** ClipVault uses a bounded exponential backoff schedule outside the raw `WndProc` (or via short timer / worker handoff): `[4 ms, 12 ms, 28 ms, 60 ms, 120 ms]` (5 attempts, 224 ms max cumulative wait).
- **Critical Ownership Gotcha (`OpenClipboard(NULL)` vs `OpenClipboard(hwnd)`):**
  - When *reading* the clipboard, `OpenClipboard(Some(listener_hwnd))` or `OpenClipboard(None)` works.
  - When *writing/restoring* to the clipboard, calling `OpenClipboard(None)` followed by `EmptyClipboard()` sets the clipboard owner to `NULL`, which causes subsequent `SetClipboardData` calls or delayed rendering to behave unpredictably. **Always pass ClipVault's valid listener `HWND` to `OpenClipboard(Some(hwnd))` before calling `EmptyClipboard()`.**
  - Every successful `OpenClipboard` **must** be paired with `CloseClipboard()` via an RAII drop guard before doing SQLite writes, hashing, image decoding, or filesystem I/O.

### 2.2 Clipboard Ownership & Source Application Attribution
- `GetClipboardOwner()` returns the `HWND` that last called `EmptyClipboard()`.
- Passing that `HWND` to `GetWindowThreadProcessId(owner_hwnd, &mut pid)` and opening the PID with `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid)` + `QueryFullProcessImageNameW` yields the executable path (e.g., `notepad.exe`, `Code.exe`, `chrome.exe`).
- **Why Attribution is Best-Effort:**
  - Some apps call `OpenClipboard(NULL)` before `EmptyClipboard()`, leaving `GetClipboardOwner()` as `NULL`.
  - OLE `OleSetClipboard` creates an internal OLE hidden window owned by the source process (which *does* resolve cleanly to the source PID via `GetWindowThreadProcessId`!).
  - Elevated processes can still usually be queried with `PROCESS_QUERY_LIMITED_INFORMATION` (introduced in Vista specifically to work across UIPI boundaries for image path lookup), though protected system processes may refuse access.

---

## 3. Memory Ownership & Delayed Rendering

### 3.1 Handle Lifetimes (`GetClipboardData`)
Handles returned by `GetClipboardData(format)` are **owned by the OS clipboard subsystem**, never the reader:
- For `HGLOBAL`-backed formats (`CF_UNICODETEXT`, `CF_TEXT`, `CF_DIB`, `CF_DIBV5`, `CF_HDROP`, `"HTML Format"`, `"Rich Text Format"`, `"PNG"`):
  1. Call `GlobalLock(hglobal)`. If `NULL`, treat as failed/empty.
  2. Call `GlobalSize(hglobal)` to determine the allocation upper bound (note: `GlobalSize` may be slightly padded up by heap granularity; string/struct parsers must look for format terminators *within* `GlobalSize` and never read past `GlobalSize`).
  3. Copy bytes into a Rust-owned buffer (`Vec<u8>`) if within configured safety limits (e.g., 32 MiB max inline capture).
  4. Call `GlobalUnlock(hglobal)` in an RAII guard, then `CloseClipboard()`. **Never call `GlobalFree` on a handle returned by `GetClipboardData`!**
- For GDI-backed formats (`CF_BITMAP` -> `HBITMAP`):
  - **Never call `DeleteObject`** on the clipboard's `HBITMAP`. Only delete temporary compatible DCs created to extract pixels via `GetDIBits`.

### 3.2 Delayed Rendering Hazards
Applications such as Microsoft Excel, LibreOffice, Adobe Photoshop, and Chromium register multiple rich formats using `SetClipboardData(format, NULL)` (delayed rendering).
- `EnumClipboardFormats` lists **every** format the owner *advertises*, even unrendered `NULL`-handle formats.
- Calling `GetClipboardData(format)` on a delayed format forces Windows to synchronously send `WM_RENDERFORMAT` to the owner window, blocking `GetClipboardData` until the other application renders the data.
- **ClipVault Delayed-Rendering Policy:**
  1. Inspect format IDs via `EnumClipboardFormats(0)` *first* (which does **not** trigger `WM_RENDERFORMAT`).
  2. Check privacy exclusion formats immediately. If excluded, `CloseClipboard()` without touching any payload format!
  3. Request **only** our bounded, prioritized canonical formats—never indiscriminately dump every custom/vendor format (`0xC000..=0xFFFF`).
  4. Prefer already-compact canonical formats: e.g., if registered `"PNG"` is present alongside `CF_DIBV5` and `CF_BITMAP`, fetch `"PNG"` (lossless compressed) + dimensions rather than forcing synthesis of multiple redundant uncompressed bitmaps; if `CF_DIBV5` or `CF_DIB` is needed, only synthesize `CF_BITMAP` fallback when neither `"PNG"`, `CF_DIBV5`, nor `CF_DIB` succeeded.

---

## 4. Format Specifications & Edge Cases

### 4.1 Text & Rich Text Formats
| Format | ID / Name | Encoding & Parsing Rules |
|---|---|---|
| `CF_UNICODETEXT` | `13` | UTF-16LE NUL-terminated (`u16` slice bounded by `GlobalSize / 2`). Primary text source on Windows 11. Convert cleanly via `String::from_utf16_lossy` (or preserve valid UTF-8). |
| `CF_TEXT` / `CF_OEMTEXT` | `1` / `7` | ANSI / OEM NUL-terminated byte string. Windows automatically synthesizes `CF_UNICODETEXT` from `CF_TEXT` using `CF_LOCALE`; keep explicit `CF_TEXT` fallback for defensive compatibility. |
| `HTML Format` | Registered `"HTML Format"` | Always UTF-8 (`Version:0.9` / `1.0` ASCII header specifying `StartHTML:`, `EndHTML:`, `StartFragment:`, `EndFragment:`, `SourceURL:` byte offsets). Useful both for rich restoration and extracting `SourceURL` metadata! |
| `Rich Text Format` | Registered `"Rich Text Format"` | 7-bit ASCII control words (`{\rtf1...}`). Stored as companion representation when <= max rich-text limit (e.g., 4 MiB). |

### 4.2 Image Formats (`PNG`, `CF_DIBV5`, `CF_DIB`, `CF_BITMAP`)
- **Registered PNG (`"PNG"` or `"image/png"`):** Not a predefined `CF_*` constant; registered via `RegisterClipboardFormatW(w!("PNG"))`. Modern apps (Snipping Tool, Chromium, Edge, Firefox, Office, Paint in Win11) offer `"PNG"` to preserve full 8-bit/16-bit alpha transparency without BMP header ambiguities.
- **`CF_DIBV5` (`17`) & `CF_DIB` (`8`):** Memory block starts with `BITMAPV5HEADER` (124 bytes) or `BITMAPINFOHEADER` (40 bytes), followed by optional color masks (`BI_BITFIELDS` = 3 `DWORD`s for `CF_DIB` when not already inside V4/V5 header) / color table, followed by pixel rows padded to 4-byte (`DWORD`) stride. Positive `biHeight` = bottom-up rows; negative `biHeight` = top-down rows.
- **`CF_BITMAP` (`2`):** GDI `HBITMAP`. Windows auto-synthesizes `CF_DIB` from `CF_BITMAP` in almost all cases, so reading `CF_DIBV5` / `CF_DIB` handles standard GDI screenshots without manual DC locking, with `GetObjectW` + `GetDIBits` kept as last-resort fallback.

### 4.3 Files, Folders & Copied Video Files (`CF_HDROP` = `15`)
- `CF_HDROP` points to a `DROPFILES` struct (`pFiles` offset, `pt`, `fNC`, `fWide`). When `fWide != 0`, `pFiles` points to a sequence of NUL-terminated UTF-16LE paths terminated by an extra NUL (`path1\0path2\0\0`). Can be queried safely with `DragQueryFileW(hdrop, 0xFFFF_FFFF, None)` for count and `DragQueryFileW(hdrop, idx, Some(&mut buf))` for each path.
- **Crucial Semantic Distinction:** Copying a `.mp4` or folder in Explorer places **only path references** (`CF_HDROP` + `"Preferred DropEffect"`), *not* file contents.
  - ClipVault records every path in the selection, queries `std::fs::metadata` (non-blocking worker thread) for `is_dir`, byte size, modified timestamp, and extension classification (`.mp4`, `.mkv`, `.mov`, `.webm`, `.avi`, `.wmv` -> categorized under **Videos** as well as **Files**).
  - Never loads video files into RAM.
  - Checks path availability (`Exists` / `Missing`) dynamically on preview and prior to restoration.
  - Supports optional **Managed Snapshots** (streaming copy into ClipVault's content-addressed vault directory up to a configurable size cap, e.g., 50 MiB default) for important/pinned files so they remain restorable even after the original temp/Downloads file is deleted.

### 4.4 OLE Virtual Files (`IDataObject`, `CFSTR_FILEDESCRIPTORW`, `CFSTR_FILECONTENTS`)
Used when copying files from inside `.zip` archives in Explorer, Outlook attachments, MTP phones, or cloud virtual drives where no normal filesystem path exists yet:
1. **COM Apartment Requirement:** `OleGetClipboard` **requires an STA (Single-Threaded Apartment)** initialized via `OleInitialize(None)` (or `CoInitializeEx(None, COINIT_APARTMENTTHREADED)` — `OleInitialize` is required by MS docs for OLE clipboard APIs).
2. **Process-Hang Risk:** Calling `IDataObject::GetData` invokes cross-process COM marshaling (RPC) into the source application. If the source app is hung or downloading a 2 GB cloud attachment, `IDataObject::GetData` blocks the calling thread!
3. **ClipVault Isolation Design:**
   - The main `WM_CLIPBOARDUPDATE` listener thread checks *only* whether `CFSTR_FILEDESCRIPTORW` (or `CFSTR_FILEDESCRIPTORA`) is advertised (and `CF_HDROP` is absent).
   - If detected, it dispatches an async request to a **dedicated disposable/bounded STA OLE worker thread** so the main listener and UI can never freeze.
   - The OLE worker calls `OleGetClipboard()`, queries `CFSTR_FILEDESCRIPTORW` (`TYMED_HGLOBAL`) to read `FILEGROUPDESCRIPTORW` (`cItems` capped at e.g. 256 items) and each `FILEDESCRIPTORW` (`cFileName`, `dwFlags`, `nFileSizeHigh`/`nFileSizeLow`).
   - Sanitizes `cFileName` strictly against path-traversal attacks (`..`, leading `\`, drive colons `:`, ADS streams) before staging!
   - For items within the virtual-file snapshot size budget (e.g., 25 MiB per file / 64 MiB per group), requests `CFSTR_FILECONTENTS` with `FORMATETC { cfFormat: cf_contents, ptd: null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: i as i32, tymed: (TYMED_ISTREAM.0 | TYMED_HGLOBAL.0) as u32 }`.
   - Streams `IStream::Read` in 64 KiB fixed stack/heap buffers directly to disk (zero full-file RAM allocation!) and releases `STGMEDIUM` via `ReleaseStgMedium`.

---

## 5. Windows Privacy & Exclusion Signals

ClipVault treats user privacy as a hard invariant and checks registered privacy formats **before reading any content format**:

1. **`ExcludeClipboardContentFromMonitorProcessing`**
   - Official Microsoft signal emitted by password managers (1Password, Bitwarden, KeePassXC, Proton Pass, Windows Security).
   - If `IsClipboardFormatAvailable(cf_exclude)` is true (any payload, even 0 bytes or `DWORD`), **abort capture immediately**.
2. **`CanIncludeInClipboardHistory`**
   - Carries a 4-byte `DWORD` (`u32`). If present and value == `0`, **abort capture immediately**.
3. **`CanUploadToCloudClipboard`**
   - Carries a 4-byte `DWORD` (`u32`). On Windows 11, `0` instructs OS `Win+V` not to sync the clip to Microsoft's cloud while still potentially allowing local history unless `CanIncludeInClipboardHistory == 0`.
   - ClipVault is **100% local-only (zero cloud)**. By default, ClipVault distinguishes OS cloud-sync suppression from local retention (recording a `cloud_restricted` metadata badge), while offering a strict user toggle (*"Also skip items marked `CanUploadToCloudClipboard = 0`"*).
4. **`Clipboard Viewer Ignore`**
   - Legacy de-facto standard registered format emitted by KeePass, Ditto, and other clipboard utilities during internal self-paste operations. Honored unconditionally.

---

## 6. Explicit Clipboard Format Support Matrix

| Category / Format | Status | Capture Behavior | Restoration Behavior |
|---|---|---|---|
| `CF_UNICODETEXT` (UTF-16) | **Supported** | Full capture up to configurable max text size (default 4 MiB), FTS5 indexed, URL/code classification | Restored natively as `CF_UNICODETEXT` |
| `CF_TEXT` / `CF_OEMTEXT` | **Supported (Fallback)** | Captured when `CF_UNICODETEXT` absent | Windows auto-synthesizes from `CF_UNICODETEXT` |
| `HTML Format` | **Supported** | Stored alongside plain text; `SourceURL` parsed | Restored alongside `CF_UNICODETEXT` (or plain-text-only paste action) |
| `Rich Text Format` (RTF) | **Supported** | Stored as companion blob up to 4 MiB | Restored alongside `CF_UNICODETEXT` |
| Registered `PNG` / `image/png` | **Supported** | Lossless original preserved on disk; lazy thumbnail generated; dimensions recorded | Restored as both registered `PNG` and `CF_DIB` for universal app paste compatibility |
| `CF_DIBV5` / `CF_DIB` | **Supported** | Normalized to lossless PNG blob on disk + dimensions & alpha preserved | Restored as `CF_DIB` + `PNG` |
| `CF_BITMAP` | **Supported (Fallback)** | Extracted via `GetDIBits` when DIB/PNG unavailable | Synthesized by Windows from `CF_DIB` |
| `CF_HDROP` (Files & Folders) | **Supported** | Multi-path list, sizes, timestamps, folder flags, availability checks; optional managed snapshots | Reconstructed `DROPFILES` UTF-16 `CF_HDROP` (original paths or materialized snapshot paths) |
| Video Files (via `CF_HDROP`) | **Supported (Reference)** | Indexed under Videos + Files; file size/extension metadata without decoding whole video; on-demand thumbnail via Windows Shell `IShellItemImageFactory` | Restored as `CF_HDROP` file selection |
| OLE Virtual Files (`CFSTR_FILEDESCRIPTORW` + `CFSTR_FILECONTENTS`) | **Partially Supported** | Captured via isolated STA worker using `IStream`/`HGLOBAL` streaming into managed snapshots within size & count caps (<= 64 MiB group, <= 256 files) | Restored as materialized `CF_HDROP` snapshot files |
| Raw in-memory video/audio streams (`CF_WAVE`, custom NLE timeline blobs) | **Unsupported** | Recorded in diagnostics as unsupported media stream without allocating huge buffers | Not restored |
| Arbitrary app-private binary formats (CAD/Photoshop/DAW internal pointers) | **Unsupported** | Intentionally ignored to prevent delayed-rendering stalls and stale-pointer crashes on paste | Not claimed or restored |
