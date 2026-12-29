//! Stage 2 prototype telemetry, IPC helpers, and 10,000-entry SQLite + FTS5 dataset utilities.

use image::{ImageBuffer, Rgba};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::mem::size_of;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{CloseHandle, FILETIME};
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{
    GetProcessIoCounters, GetProcessTimes, OpenProcess, IO_COUNTERS,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
};

/// Exact layout of Windows SDK `PROCESS_MEMORY_COUNTERS_EX2` (Windows 10 22H2 / Windows 11+).
#[repr(C)]
#[derive(Default, Copy, Clone)]
struct ProcessMemoryCountersEx2 {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
    private_usage: usize,
    private_working_set_size: usize,
    shared_commit_usage: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProcessTelemetry {
    pub pid: u32,
    pub private_working_set_bytes: u64,
    pub total_working_set_bytes: u64,
    pub private_commit_bytes: u64,
    pub peak_working_set_bytes: u64,
    pub cpu_kernel_100ns: u64,
    pub cpu_user_100ns: u64,
    pub io_read_bytes: u64,
    pub io_write_bytes: u64,
}

impl ProcessTelemetry {
    pub fn total_cpu_ms(&self) -> f64 {
        (self.cpu_kernel_100ns + self.cpu_user_100ns) as f64 / 10_000.0
    }

    pub fn private_ws_mib(&self) -> f64 {
        self.private_working_set_bytes as f64 / (1024.0 * 1024.0)
    }

    pub fn total_ws_mib(&self) -> f64 {
        self.total_working_set_bytes as f64 / (1024.0 * 1024.0)
    }

    pub fn commit_mib(&self) -> f64 {
        self.private_commit_bytes as f64 / (1024.0 * 1024.0)
    }
}

pub fn aggregate_telemetry(items: &[ProcessTelemetry]) -> ProcessTelemetry {
    let mut out = ProcessTelemetry::default();
    for item in items {
        if out.pid == 0 {
            out.pid = item.pid;
        }
        out.private_working_set_bytes += item.private_working_set_bytes;
        out.total_working_set_bytes += item.total_working_set_bytes;
        out.private_commit_bytes += item.private_commit_bytes;
        out.peak_working_set_bytes += item.peak_working_set_bytes;
        out.cpu_kernel_100ns += item.cpu_kernel_100ns;
        out.cpu_user_100ns += item.cpu_user_100ns;
        out.io_read_bytes += item.io_read_bytes;
        out.io_write_bytes += item.io_write_bytes;
    }
    out
}

fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

/// Samples exact process memory, CPU ticks, and I/O counters without artificially modifying working sets.
pub fn sample_process_telemetry(pid: u32) -> Result<ProcessTelemetry, String> {
    // SAFETY: OpenProcess returns an owned kernel handle or an error; closed unconditionally via CloseHandle.
    unsafe {
        let handle = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ,
            false,
            pid,
        )
        .or_else(|_| OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid))
        .map_err(|e| format!("OpenProcess({pid}) failed: {e}"))?;

        let mut counters = ProcessMemoryCountersEx2 {
            cb: size_of::<ProcessMemoryCountersEx2>() as u32,
            ..Default::default()
        };

        let ok = K32GetProcessMemoryInfo(
            handle,
            (&mut counters as *mut ProcessMemoryCountersEx2).cast::<PROCESS_MEMORY_COUNTERS>(),
            counters.cb,
        )
        .as_bool();

        if !ok {
            let _ = CloseHandle(handle);
            return Err(format!("K32GetProcessMemoryInfo({pid}) failed"));
        }

        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user).map_err(|e| {
            let _ = CloseHandle(handle);
            format!("GetProcessTimes({pid}) failed: {e}")
        })?;

        let mut io = IO_COUNTERS::default();
        let _ = GetProcessIoCounters(handle, &mut io);

        let _ = CloseHandle(handle);

        Ok(ProcessTelemetry {
            pid,
            private_working_set_bytes: counters.private_working_set_size as u64,
            total_working_set_bytes: counters.working_set_size as u64,
            private_commit_bytes: counters.private_usage as u64,
            peak_working_set_bytes: counters.peak_working_set_size as u64,
            cpu_kernel_100ns: filetime_to_u64(kernel),
            cpu_user_100ns: filetime_to_u64(user),
            io_read_bytes: io.ReadTransferCount,
            io_write_bytes: io.WriteTransferCount,
        })
    }
}

pub fn open_tuned_connection(db_path: &Path) -> Result<Connection, String> {
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let conn = Connection::open(db_path).map_err(|e| e.to_string())?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA cache_size = -256;
         PRAGMA temp_store = FILE;
         PRAGMA mmap_size = 0;",
    )
    .map_err(|e| e.to_string())?;
    Ok(conn)
}

pub fn verify_sqlite_fts5(db_path: &Path) -> Result<bool, String> {
    let conn = open_tuned_connection(db_path)?;
    let used: i32 = conn
        .query_row(
            "SELECT sqlite_compileoption_used('ENABLE_FTS5')",
            [],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    conn.execute_batch(
        "CREATE VIRTUAL TABLE IF NOT EXISTS fts_probe USING fts5(body);
         DROP TABLE fts_probe;",
    )
    .map_err(|e| e.to_string())?;
    Ok(used == 1)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProtoHistoryRow {
    pub id: i64,
    pub category: String,
    pub title: String,
    pub preview: String,
    pub source_app: String,
    pub thumb_path: Option<String>,
    pub byte_size: i64,
    pub copied_at: i64,
}

pub fn seed_stage2_dataset(
    db_path: &Path,
    thumb_dir: &Path,
    entry_count: usize,
    thumb_count: usize,
) -> Result<(), String> {
    std::fs::create_dir_all(thumb_dir).map_err(|e| e.to_string())?;
    let mut thumb_paths: Vec<PathBuf> = Vec::with_capacity(thumb_count);
    for idx in 0..thumb_count {
        let p = thumb_dir.join(format!("thumb_{idx:03}.png"));
        if !p.exists() {
            let img = ImageBuffer::from_fn(200, 140, |x, y| {
                let r = ((x + idx as u32 * 17) % 255) as u8;
                let g = ((y + idx as u32 * 31) % 255) as u8;
                let b = (((x ^ y) + idx as u32 * 13) % 255) as u8;
                Rgba([r, g, b, 255])
            });
            img.save(&p).map_err(|e| e.to_string())?;
        }
        thumb_paths.push(p);
    }

    let mut conn = open_tuned_connection(db_path)?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS items (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            category TEXT NOT NULL,
            title TEXT NOT NULL,
            preview TEXT NOT NULL,
            source_app TEXT NOT NULL,
            thumb_path TEXT,
            byte_size INTEGER NOT NULL,
            copied_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_items_copied_at ON items(copied_at DESC);
        CREATE VIRTUAL TABLE IF NOT EXISTS items_fts USING fts5(
            title, preview, source_app, content='items', content_rowid='id'
        );",
    )
    .map_err(|e| e.to_string())?;

    let existing: i64 = conn
        .query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if existing as usize >= entry_count {
        return Ok(());
    }

    conn.execute_batch("DELETE FROM items; DELETE FROM items_fts;")
        .map_err(|e| e.to_string())?;

    let tx = conn.transaction().map_err(|e| e.to_string())?;
    {
        let mut stmt = tx
            .prepare(
                "INSERT INTO items (category, title, preview, source_app, thumb_path, byte_size, copied_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )
            .map_err(|e| e.to_string())?;
        let mut fts_stmt = tx
            .prepare(
                "INSERT INTO items_fts(rowid, title, preview, source_app) VALUES (?1, ?2, ?3, ?4)",
            )
            .map_err(|e| e.to_string())?;

        let base_ts: i64 = 1_798_500_000_000;
        for i in 0..entry_count {
            let is_image = i % 5 == 0 && !thumb_paths.is_empty();
            let category = match i % 5 {
                0 => "image",
                1 => "files",
                2 => "links",
                _ => "text",
            };
            let source_app = match i % 4 {
                0 => "Code.exe",
                1 => "msedge.exe",
                2 => "explorer.exe",
                _ => "WindowsTerminal.exe",
            };
            let title = if is_image {
                format!("Screenshot #{i} — 1920x1080 PNG capture")
            } else if category == "files" {
                format!("D:\\Projects\\artifact_{i}.zip (+2 files)")
            } else if category == "links" {
                format!("https://learn.microsoft.com/en-us/windows/win32/clipboard/item-{i}")
            } else {
                format!("fn process_clipboard_seq_{i}(seq: u32) -> Result<ClipItem, Error>")
            };
            let preview = format!(
                "{title}\nCaptured entry #{i} with searchable keywords rust win32 clipboard தமிழ் हिन्दी performance benchmark payload."
            );
            let thumb = if is_image {
                Some(
                    thumb_paths[(i / 5) % thumb_paths.len()]
                        .to_string_lossy()
                        .into_owned(),
                )
            } else {
                None
            };
            let byte_size = if is_image {
                284_120i64
            } else {
                preview.len() as i64
            };
            let copied_at = base_ts + (i as i64) * 1000;

            stmt.execute(params![
                category, title, preview, source_app, thumb, byte_size, copied_at
            ])
            .map_err(|e| e.to_string())?;
            let rowid = tx.last_insert_rowid();
            fts_stmt
                .execute(params![rowid, title, preview, source_app])
                .map_err(|e| e.to_string())?;
        }
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(())
}

pub fn query_stage2_page(
    db_path: &Path,
    offset: usize,
    limit: usize,
) -> Result<Vec<ProtoHistoryRow>, String> {
    let conn = open_tuned_connection(db_path)?;
    let mut stmt = conn
        .prepare(
            "SELECT id, category, title, preview, source_app, thumb_path, byte_size, copied_at
             FROM items
             ORDER BY copied_at DESC
             LIMIT ?1 OFFSET ?2",
        )
        .map_err(|e| e.to_string())?;

    let rows = stmt
        .query_map(params![limit as i64, offset as i64], |r| {
            Ok(ProtoHistoryRow {
                id: r.get(0)?,
                category: r.get(1)?,
                title: r.get(2)?,
                preview: r.get(3)?,
                source_app: r.get(4)?,
                thumb_path: r.get(5)?,
                byte_size: r.get(6)?,
                copied_at: r.get(7)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

#[cfg(feature = "ui")]
pub mod proto_ui;

pub mod ipc {
    use std::fs::{File, OpenOptions};
    use std::io::{BufRead, BufReader, Write};
    use std::os::windows::io::FromRawHandle;
    use std::time::{Duration, Instant};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE,
    };
    use windows::Win32::Storage::FileSystem::{FILE_FLAGS_AND_ATTRIBUTES, PIPE_ACCESS_DUPLEX};
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
        PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };

    pub fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Creates one Named Pipe server instance, waits for a single client request line, invokes `handler`, and sends the response line.
    pub fn accept_one_command<F>(pipe_name: &str, mut handler: F) -> Result<bool, String>
    where
        F: FnMut(&str) -> (String, bool),
    {
        let wide = to_wide(pipe_name);
        // SAFETY: CreateNamedPipeW creates a local-only duplex pipe handle owned by this scope.
        unsafe {
            let handle = CreateNamedPipeW(
                PCWSTR(wide.as_ptr()),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                64 * 1024,
                64 * 1024,
                0,
                None,
            );
            if handle == INVALID_HANDLE_VALUE || handle.is_invalid() {
                return Err(format!(
                    "CreateNamedPipeW failed for {pipe_name}: {:?}",
                    GetLastError()
                ));
            }

            let connected = ConnectNamedPipe(handle, None);
            if let Err(err) = connected {
                if GetLastError() != ERROR_PIPE_CONNECTED {
                    let _ = CloseHandle(handle);
                    return Err(format!("ConnectNamedPipe failed: {err}"));
                }
            }

            // Transfer handle ownership to std::fs::File so it closes automatically on drop.
            let mut file = File::from_raw_handle(handle.0);
            let mut reader = BufReader::new(file.try_clone().map_err(|e| e.to_string())?);
            let mut line = String::new();
            reader.read_line(&mut line).map_err(|e| e.to_string())?;
            let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
            let (reply, should_quit) = handler(trimmed);
            file.write_all(reply.as_bytes())
                .map_err(|e| e.to_string())?;
            file.write_all(b"\n").map_err(|e| e.to_string())?;
            let _ = file.flush();
            Ok(should_quit)
        }
    }

    pub fn send_command(pipe_name: &str, cmd: &str, timeout: Duration) -> Result<String, String> {
        let start = Instant::now();
        loop {
            match OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(FILE_FLAGS_AND_ATTRIBUTES(0).0)
                .open(pipe_name)
            {
                Ok(mut file) => {
                    file.write_all(cmd.as_bytes()).map_err(|e| e.to_string())?;
                    file.write_all(b"\n").map_err(|e| e.to_string())?;
                    file.flush().map_err(|e| e.to_string())?;
                    let mut reader = BufReader::new(file);
                    let mut resp = String::new();
                    reader.read_line(&mut resp).map_err(|e| e.to_string())?;
                    return Ok(resp.trim_end_matches(&['\r', '\n'][..]).to_string());
                }
                Err(e) => {
                    if start.elapsed() >= timeout {
                        return Err(format!("Timed out connecting to {pipe_name}: {e}"));
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }

    use std::os::windows::fs::OpenOptionsExt;
}

pub mod listener {
    use crate::ipc::to_wide;
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::DataExchange::{
        AddClipboardFormatListener, GetClipboardSequenceNumber, RemoveClipboardFormatListener,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
        PostMessageW, PostQuitMessage, RegisterClassW, TranslateMessage, HWND_MESSAGE, MSG,
        WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLIPBOARDUPDATE, WM_CLOSE, WM_DESTROY, WNDCLASSW,
    };

    static LAST_SEQ: AtomicU32 = AtomicU32::new(0);
    static UPDATE_COUNT: AtomicU64 = AtomicU64::new(0);

    pub fn update_count() -> u64 {
        UPDATE_COUNT.load(Ordering::Relaxed)
    }

    pub fn last_sequence() -> u32 {
        LAST_SEQ.load(Ordering::Relaxed)
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_CLIPBOARDUPDATE => {
                // SAFETY: GetClipboardSequenceNumber is thread-safe and lock-free.
                let seq = unsafe { GetClipboardSequenceNumber() };
                LAST_SEQ.store(seq, Ordering::Relaxed);
                UPDATE_COUNT.fetch_add(1, Ordering::Relaxed);
                LRESULT(0)
            }
            WM_CLOSE => {
                let _ = unsafe { DestroyWindow(hwnd) };
                LRESULT(0)
            }
            WM_DESTROY => {
                let _ = unsafe { RemoveClipboardFormatListener(hwnd) };
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    /// Creates a message-only Win32 clipboard listener window and pumps messages until `WM_CLOSE`.
    /// Calls `on_ready(hwnd_usize)` once the listener is registered.
    pub fn run_message_only_listener<F>(class_name: &str, on_ready: F) -> Result<(), String>
    where
        F: FnOnce(usize),
    {
        let wide_class = to_wide(class_name);
        // SAFETY: Standard Win32 HWND_MESSAGE registration and message loop on owning thread.
        unsafe {
            let hinstance = GetModuleHandleW(None).map_err(|e| e.to_string())?;
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wnd_proc),
                hInstance: hinstance.into(),
                lpszClassName: PCWSTR(wide_class.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);

            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                PCWSTR(wide_class.as_ptr()),
                PCWSTR(wide_class.as_ptr()),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(hinstance.into()),
                None,
            )
            .map_err(|e| format!("CreateWindowExW(HWND_MESSAGE) failed: {e}"))?;

            AddClipboardFormatListener(hwnd)
                .map_err(|e| format!("AddClipboardFormatListener failed: {e}"))?;

            LAST_SEQ.store(GetClipboardSequenceNumber(), Ordering::Relaxed);
            on_ready(hwnd.0 as usize);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            Ok(())
        }
    }

    pub fn close_listener_hwnd(hwnd_raw: usize) {
        if hwnd_raw != 0 {
            let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
            // SAFETY: PostMessageW is safe to invoke cross-thread on a valid HWND.
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_real_win32_memory_and_cpu_for_current_process() {
        let pid = std::process::id();
        let snap = sample_process_telemetry(pid).expect("should read current process telemetry");
        assert_eq!(snap.pid, pid);
        assert!(
            snap.private_working_set_bytes > 100_000,
            "expected >100 KiB private working set, got {}",
            snap.private_working_set_bytes
        );
        assert!(
            snap.total_working_set_bytes >= snap.private_working_set_bytes,
            "total working set ({}) must be >= private working set ({})",
            snap.total_working_set_bytes,
            snap.private_working_set_bytes
        );
        assert!(snap.private_commit_bytes > 100_000);
        assert!(snap.peak_working_set_bytes >= snap.total_working_set_bytes);
    }

    #[test]
    fn bundled_sqlite_has_fts5_enabled() {
        let tmp_db = Path::new(r"d:\ClipVault\.tools\tmp\test_fts5_check.db");
        let _ = std::fs::remove_file(tmp_db);
        let enabled = verify_sqlite_fts5(tmp_db).expect("sqlite check should succeed");
        assert!(enabled, "SQLite build must have ENABLE_FTS5 compiled in");
        let _ = std::fs::remove_file(tmp_db);
    }

    #[test]
    fn seeds_and_paginates_dataset_with_thumbnails() {
        let tmp_dir = Path::new(r"d:\ClipVault\.tools\tmp\test_seed_proto");
        let _ = std::fs::remove_dir_all(tmp_dir);
        let db = tmp_dir.join("proto.db");
        let thumbs = tmp_dir.join("thumbs");
        seed_stage2_dataset(&db, &thumbs, 120, 5).expect("seeding should succeed");
        let page = query_stage2_page(&db, 0, 20).expect("page query should succeed");
        assert_eq!(page.len(), 20);
        assert!(page.iter().any(|r| r.thumb_path.is_some()));
        let _ = std::fs::remove_dir_all(tmp_dir);
    }

    #[test]
    fn named_pipe_roundtrip_and_hwnd_message_listener_shutdown() {
        let pipe = format!(r"\\.\pipe\ClipVault_TestPipe_{}", std::process::id());
        let pipe_srv = pipe.clone();
        let srv = std::thread::spawn(move || {
            ipc::accept_one_command(&pipe_srv, |cmd| (format!("ACK:{cmd}"), true))
                .expect("pipe server should accept")
        });

        let reply = ipc::send_command(&pipe, "PING", std::time::Duration::from_secs(2))
            .expect("client should receive reply");
        assert_eq!(reply, "ACK:PING");
        assert!(srv.join().unwrap());

        let (tx, rx) = std::sync::mpsc::channel();
        let listener_thread = std::thread::spawn(move || {
            listener::run_message_only_listener("ClipVaultTestListenerClass", move |hwnd| {
                let _ = tx.send(hwnd);
            })
            .expect("HWND_MESSAGE listener should run");
        });
        let hwnd = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        assert_ne!(hwnd, 0);
        listener::close_listener_hwnd(hwnd);
        listener_thread.join().unwrap();
    }
}
