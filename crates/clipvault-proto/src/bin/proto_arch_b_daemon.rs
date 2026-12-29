#![windows_subsystem = "windows"]
//! Architecture B Prototype Daemon: pure Win32 clipboard host + Named Pipe IPC + on-demand SQLite.

use clipvault_proto::{ipc, listener, query_stage2_page};
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

struct DaemonState {
    db_path: PathBuf,
    ui_exe: PathBuf,
    listener_hwnd: AtomicUsize,
    ui_child: Mutex<Option<Child>>,
    open_started_at: Mutex<Option<Instant>>,
    ui_ready: AtomicBool,
    ui_pid: AtomicUsize,
    last_startup_us: AtomicU64,
    close_requested: AtomicBool,
}

fn parse_args() -> (PathBuf, PathBuf) {
    let mut db = PathBuf::from(r"d:\ClipVault\.tools\tmp\stage2_bench\arch_b.db");
    let mut ui = std::env::current_exe()
        .unwrap_or_default()
        .with_file_name("proto_arch_b_ui.exe");
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--db" {
            if let Some(v) = args.next() {
                db = PathBuf::from(v);
            }
        } else if a == "--ui-exe" {
            if let Some(v) = args.next() {
                ui = PathBuf::from(v);
            }
        }
    }
    (db, ui)
}

fn main() {
    let (db_path, ui_exe) = parse_args();
    let state = Arc::new(DaemonState {
        db_path,
        ui_exe,
        listener_hwnd: AtomicUsize::new(0),
        ui_child: Mutex::new(None),
        open_started_at: Mutex::new(None),
        ui_ready: AtomicBool::new(false),
        ui_pid: AtomicUsize::new(0),
        last_startup_us: AtomicU64::new(0),
        close_requested: AtomicBool::new(false),
    });

    // Warm check DB once then immediately drop connection so zero SQLite heap sits idle
    let _ = query_stage2_page(&state.db_path, 0, 1);

    let st_listener = Arc::clone(&state);
    std::thread::Builder::new()
        .name("arch-b-clip".into())
        .stack_size(128 * 1024)
        .spawn(move || {
            let _ = listener::run_message_only_listener("ClipVaultArchBListener", |hwnd| {
                st_listener.listener_hwnd.store(hwnd, Ordering::SeqCst);
            });
        })
        .expect("spawn listener");

    let pipe_name = r"\\.\pipe\ClipVault_Stage2_ArchB";
    loop {
        let st = Arc::clone(&state);
        let should_quit = ipc::accept_one_command(pipe_name, move |cmd| {
            if cmd == "PING" {
                return (
                    format!(
                        "PONG updates={} seq={}",
                        listener::update_count(),
                        listener::last_sequence()
                    ),
                    false,
                );
            }
            if cmd == "OPEN" {
                st.ui_ready.store(false, Ordering::SeqCst);
                st.close_requested.store(false, Ordering::SeqCst);
                *st.open_started_at.lock().unwrap() = Some(Instant::now());
                match Command::new(&st.ui_exe)
                    .arg("--pipe")
                    .arg(pipe_name)
                    .spawn()
                {
                    Ok(child) => {
                        let pid = child.id() as usize;
                        st.ui_pid.store(pid, Ordering::SeqCst);
                        *st.ui_child.lock().unwrap() = Some(child);
                        return (format!("SPAWNED {pid}"), false);
                    }
                    Err(e) => return (format!("ERR spawn:{e}"), false),
                }
            }
            if let Some(rest) = cmd.strip_prefix("GET_PAGE ") {
                let mut parts = rest.split_whitespace();
                let offset: usize = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
                let limit: usize = parts.next().and_then(|s| s.parse().ok()).unwrap_or(12);
                let rows = query_stage2_page(&st.db_path, offset, limit).unwrap_or_default();
                let json = serde_json::to_string(&rows).unwrap_or_else(|_| "[]".to_string());
                return (json, false);
            }
            if cmd == "UI_FIRST_SHOW" {
                if let Some(t0) = *st.open_started_at.lock().unwrap() {
                    st.last_startup_us
                        .store(t0.elapsed().as_micros() as u64, Ordering::SeqCst);
                }
                return ("ACK".to_string(), false);
            }
            if cmd == "UI_SCROLL_DONE" {
                st.ui_ready.store(true, Ordering::SeqCst);
                return ("ACK".to_string(), false);
            }
            if cmd == "UI_SHOULD_CLOSE" {
                if st.close_requested.load(Ordering::SeqCst) {
                    return ("YES".to_string(), false);
                }
                return ("NO".to_string(), false);
            }
            if cmd == "STATUS" {
                if st.ui_ready.load(Ordering::SeqCst) {
                    let ms = st.last_startup_us.load(Ordering::SeqCst) as f64 / 1000.0;
                    let pid = st.ui_pid.load(Ordering::SeqCst);
                    return (format!("READY {pid} {ms:.3}"), false);
                }
                return ("BUSY".to_string(), false);
            }
            if cmd == "CLOSE" {
                st.close_requested.store(true, Ordering::SeqCst);
                st.ui_ready.store(false, Ordering::SeqCst);
                if let Some(mut child) = st.ui_child.lock().unwrap().take() {
                    let start = Instant::now();
                    loop {
                        if let Ok(Some(_)) = child.try_wait() {
                            break;
                        }
                        if start.elapsed().as_secs() >= 3 {
                            let _ = child.kill();
                            let _ = child.wait();
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(15));
                    }
                }
                st.ui_pid.store(0, Ordering::SeqCst);
                return ("CLOSED".to_string(), false);
            }
            if cmd == "QUIT" {
                st.close_requested.store(true, Ordering::SeqCst);
                if let Some(mut child) = st.ui_child.lock().unwrap().take() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                listener::close_listener_hwnd(st.listener_hwnd.load(Ordering::SeqCst));
                return ("BYE".to_string(), true);
            }
            (format!("ERR unknown:{cmd}"), false)
        });
        if matches!(should_quit, Ok(true)) {
            break;
        }
    }
}
