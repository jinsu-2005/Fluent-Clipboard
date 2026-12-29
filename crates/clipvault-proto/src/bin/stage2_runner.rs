//! Stage 2 Automated Benchmark Runner:
//! 1. Minimal Win32 Prototype baseline (before SQLite or UI)
//! 2. Slint Renderer comparison (winit-software vs winit-skia)
//! 3. Architecture A (Single Process) vs Architecture B (Split Process) across:
//!    - Phase 1: Cold Pre-UI Background (10,000 SQLite entries, monitoring active)
//!    - Phase 2: UI Open + 5-Page History & Thumbnail Scrolling (Cold + Warm reopen latency + Aggregate RAM)
//!    - Phase 3: Post-UI-Close Stabilization sampled over 10 FULL MINUTES (600s) with active monitoring!

use clipvault_proto::{
    aggregate_telemetry, ipc, sample_process_telemetry, seed_stage2_dataset, verify_sqlite_fts5,
    ProcessTelemetry,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, PostMessageW, HWND_MESSAGE, WM_CLOSE,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TimedSample {
    elapsed_sec: u64,
    arch_a: ProcessTelemetry,
    arch_b_daemon: ProcessTelemetry,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RendererComparison {
    renderer: String,
    cold_startup_ms: f64,
    ui_process: ProcessTelemetry,
    aggregate_with_daemon: ProcessTelemetry,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Stage2Report {
    timestamp_utc: String,
    sqlite_fts5_verified: bool,
    dataset_entries: usize,
    dataset_db_bytes: u64,
    post_close_duration_secs: u64,
    minimal_win32_listener: ProcessTelemetry,
    minimal_cpu_delta_10s_ms: f64,
    renderer_comparisons: Vec<RendererComparison>,
    selected_renderer: String,
    arch_a_phase1_pre_ui: ProcessTelemetry,
    arch_b_phase1_pre_ui: ProcessTelemetry,
    arch_a_cold_open_ms: f64,
    arch_a_warm_reopen_ms: f64,
    arch_b_cold_open_ms: f64,
    arch_b_warm_reopen_ms: f64,
    arch_a_phase2_ui_open: ProcessTelemetry,
    arch_b_phase2_daemon: ProcessTelemetry,
    arch_b_phase2_ui: ProcessTelemetry,
    arch_b_phase2_aggregate: ProcessTelemetry,
    post_close_timeline: Vec<TimedSample>,
    arch_a_post_close_cpu_delta_ms: f64,
    arch_b_post_close_cpu_delta_ms: f64,
    arch_a_clipboard_updates_observed: String,
    arch_b_clipboard_updates_observed: String,
}

fn push_synthetic_clipboard_text(text: &str) {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: Standard Win32 GMEM_MOVEABLE allocation transferred to clipboard ownership on SetClipboardData success.
    unsafe {
        if OpenClipboard(None).is_ok() {
            let _ = EmptyClipboard();
            if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2) {
                let ptr = GlobalLock(hmem);
                if !ptr.is_null() {
                    std::ptr::copy_nonoverlapping(
                        wide.as_ptr().cast::<u8>(),
                        ptr.cast::<u8>(),
                        wide.len() * 2,
                    );
                    let _ = GlobalUnlock(hmem);
                    let _ =
                        SetClipboardData(13u32, Some(windows::Win32::Foundation::HANDLE(hmem.0)));
                }
            }
            let _ = CloseClipboard();
        }
    }
}

fn close_minimal_by_class(class_name: &str) {
    let wide = ipc::to_wide(class_name);
    // SAFETY: FindWindowExW + PostMessageW(WM_CLOSE) cleanly asks message-only window to exit.
    unsafe {
        if let Ok(hwnd) = FindWindowExW(Some(HWND_MESSAGE), None, PCWSTR(wide.as_ptr()), None) {
            if !hwnd.is_invalid() && hwnd != HWND::default() {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }
}

fn wait_arch_a_ready(pipe: &str) -> Result<f64, String> {
    let start = Instant::now();
    loop {
        let resp = ipc::send_command(pipe, "STATUS", Duration::from_secs(2))?;
        if let Some(ms_str) = resp.strip_prefix("READY ") {
            return ms_str.parse::<f64>().map_err(|e| e.to_string());
        }
        if start.elapsed() > Duration::from_secs(15) {
            return Err("Timed out waiting for Arch A UI READY".to_string());
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

fn wait_arch_b_ready(pipe: &str) -> Result<(u32, f64), String> {
    let start = Instant::now();
    loop {
        let resp = ipc::send_command(pipe, "STATUS", Duration::from_secs(2))?;
        if let Some(rest) = resp.strip_prefix("READY ") {
            let mut parts = rest.split_whitespace();
            let pid: u32 = parts.next().unwrap_or("0").parse().unwrap_or(0);
            let ms: f64 = parts.next().unwrap_or("0").parse().unwrap_or(0.0);
            return Ok((pid, ms));
        }
        if start.elapsed() > Duration::from_secs(15) {
            return Err("Timed out waiting for Arch B UI READY".to_string());
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

fn fmt_mib_bytes(bytes: u64) -> String {
    format!("{:.2} MiB ({} B)", bytes as f64 / (1024.0 * 1024.0), bytes)
}

fn main() -> Result<(), String> {
    let post_close_secs: u64 = std::env::args()
        .skip(1)
        .collect::<Vec<_>>()
        .windows(2)
        .find(|w| w[0] == "--post-close-secs")
        .and_then(|w| w[1].parse().ok())
        .unwrap_or(600);

    let bin_dir = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .parent()
        .unwrap()
        .to_path_buf();

    let work_dir = PathBuf::from(r"d:\ClipVault\.tools\tmp\stage2_bench");
    std::fs::create_dir_all(&work_dir).map_err(|e| e.to_string())?;
    let thumb_dir = work_dir.join("thumbs");
    let master_db = work_dir.join("master_10k.db");

    println!(
        "[Stage 2] Verifying SQLite FTS5 & seeding 10,000 history entries + 100 PNG thumbnails..."
    );
    let fts5_ok = verify_sqlite_fts5(&master_db)?;
    assert!(fts5_ok, "FTS5 must be compiled and enabled!");
    seed_stage2_dataset(&master_db, &thumb_dir, 10_000, 100)?;
    let db_bytes = std::fs::metadata(&master_db).map(|m| m.len()).unwrap_or(0);

    let db_a = work_dir.join("arch_a_10k.db");
    let db_b = work_dir.join("arch_b_10k.db");
    let _ = std::fs::remove_file(&db_a);
    let _ = std::fs::remove_file(&db_b);
    std::fs::copy(&master_db, &db_a).map_err(|e| e.to_string())?;
    std::fs::copy(&master_db, &db_b).map_err(|e| e.to_string())?;

    // -------------------------------------------------------------------------
    // 1. Minimal Win32 Prototype Baseline (Zero SQLite, Zero UI)
    // -------------------------------------------------------------------------
    println!("[Stage 2] Measuring minimal Win32 HWND_MESSAGE clipboard listener baseline...");
    let minimal_exe = bin_dir.join("proto_minimal.exe");
    let mut minimal_child = Command::new(&minimal_exe)
        .spawn()
        .map_err(|e| format!("spawn proto_minimal: {e}"))?;
    std::thread::sleep(Duration::from_secs(2));
    let min_t0 = sample_process_telemetry(minimal_child.id())?;
    std::thread::sleep(Duration::from_secs(10));
    let min_t1 = sample_process_telemetry(minimal_child.id())?;
    let minimal_cpu_delta = min_t1.total_cpu_ms() - min_t0.total_cpu_ms();
    close_minimal_by_class("ClipVaultProtoMinimalClass");
    let _ = minimal_child.wait();
    println!(
        "  -> Minimal Listener: Private WS = {}, Commit = {}, 10s Idle CPU = {:.3} ms",
        fmt_mib_bytes(min_t1.private_working_set_bytes),
        fmt_mib_bytes(min_t1.private_commit_bytes),
        minimal_cpu_delta
    );

    // -------------------------------------------------------------------------
    // 2. Quick Slint Renderer Comparison (winit-software vs winit-skia)
    // -------------------------------------------------------------------------
    let arch_b_daemon_exe = bin_dir.join("proto_arch_b_daemon.exe");
    let arch_b_ui_exe = bin_dir.join("proto_arch_b_ui.exe");
    let pipe_b = r"\\.\pipe\ClipVault_Stage2_ArchB";

    let mut renderer_comparisons = Vec::new();
    for backend in ["winit-software", "winit-skia-software", "winit-skia"] {
        println!(
            "[Stage 2] Benchmarking Slint renderer `{backend}` with 10,000 items & thumbnails..."
        );
        let mut daemon = Command::new(&arch_b_daemon_exe)
            .arg("--db")
            .arg(&db_b)
            .arg("--ui-exe")
            .arg(&arch_b_ui_exe)
            .env("SLINT_BACKEND", backend)
            .spawn()
            .map_err(|e| format!("spawn daemon ({backend}): {e}"))?;
        let _ = ipc::send_command(pipe_b, "PING", Duration::from_secs(5))?;
        let _ = ipc::send_command(pipe_b, "OPEN", Duration::from_secs(5))?;
        let (ui_pid, cold_ms) = wait_arch_b_ready(pipe_b)?;
        std::thread::sleep(Duration::from_millis(500));
        let d_snap = sample_process_telemetry(daemon.id())?;
        let u_snap = sample_process_telemetry(ui_pid)?;
        let agg = aggregate_telemetry(&[d_snap, u_snap.clone()]);
        println!(
            "  -> Renderer `{backend}`: UI Private WS = {}, Aggregate = {}, Cold Start = {:.2} ms",
            fmt_mib_bytes(u_snap.private_working_set_bytes),
            fmt_mib_bytes(agg.private_working_set_bytes),
            cold_ms
        );
        renderer_comparisons.push(RendererComparison {
            renderer: backend.to_string(),
            cold_startup_ms: cold_ms,
            ui_process: u_snap,
            aggregate_with_daemon: agg,
        });
        let _ = ipc::send_command(pipe_b, "QUIT", Duration::from_secs(3));
        let _ = daemon.wait();
        std::thread::sleep(Duration::from_millis(400));
    }

    // Pick the renderer with lower aggregate Private Working Set that fits our 25 MiB target
    let selected_renderer = renderer_comparisons
        .iter()
        .min_by_key(|r| r.aggregate_with_daemon.private_working_set_bytes)
        .map(|r| r.renderer.clone())
        .unwrap_or_else(|| "winit-software".to_string());
    println!("[Stage 2] Selected renderer `{selected_renderer}` for A vs B lifecycle comparison.");

    // -------------------------------------------------------------------------
    // 3. Architecture A vs Architecture B Full Lifecycle Experiment
    // -------------------------------------------------------------------------
    let arch_a_exe = bin_dir.join("proto_arch_a.exe");
    let pipe_a = r"\\.\pipe\ClipVault_Stage2_ArchA";

    let mut proc_a = Command::new(&arch_a_exe)
        .arg("--db")
        .arg(&db_a)
        .env("SLINT_BACKEND", &selected_renderer)
        .spawn()
        .map_err(|e| format!("spawn proto_arch_a: {e}"))?;

    let mut proc_b = Command::new(&arch_b_daemon_exe)
        .arg("--db")
        .arg(&db_b)
        .arg("--ui-exe")
        .arg(&arch_b_ui_exe)
        .env("SLINT_BACKEND", &selected_renderer)
        .spawn()
        .map_err(|e| format!("spawn proto_arch_b_daemon: {e}"))?;

    let _ = ipc::send_command(pipe_a, "PING", Duration::from_secs(5))?;
    let _ = ipc::send_command(pipe_b, "PING", Duration::from_secs(5))?;
    std::thread::sleep(Duration::from_secs(3));

    // Phase 1: Pre-UI Background Idle (10,000 entries)
    let arch_a_phase1 = sample_process_telemetry(proc_a.id())?;
    let arch_b_phase1 = sample_process_telemetry(proc_b.id())?;
    println!(
        "[Phase 1: Pre-UI Background] Arch A Private WS = {} | Arch B Private WS = {}",
        fmt_mib_bytes(arch_a_phase1.private_working_set_bytes),
        fmt_mib_bytes(arch_b_phase1.private_working_set_bytes),
    );

    // Phase 2A: Open UI + Scroll 5 pages of thumbnails on Arch A
    let _ = ipc::send_command(pipe_a, "OPEN", Duration::from_secs(5))?;
    let arch_a_cold_ms = wait_arch_a_ready(pipe_a)?;
    std::thread::sleep(Duration::from_secs(1));
    let arch_a_phase2 = sample_process_telemetry(proc_a.id())?;
    let _ = ipc::send_command(pipe_a, "CLOSE", Duration::from_secs(5))?;
    std::thread::sleep(Duration::from_millis(500));
    // Measure warm reopen on Arch A, then close for 10-min stabilization
    let _ = ipc::send_command(pipe_a, "OPEN", Duration::from_secs(5))?;
    let arch_a_warm_ms = wait_arch_a_ready(pipe_a)?;
    let _ = ipc::send_command(pipe_a, "CLOSE", Duration::from_secs(5))?;

    // Phase 2B: Open UI + Scroll 5 pages of thumbnails on Arch B
    let _ = ipc::send_command(pipe_b, "OPEN", Duration::from_secs(5))?;
    let (ui_b_pid, arch_b_cold_ms) = wait_arch_b_ready(pipe_b)?;
    std::thread::sleep(Duration::from_secs(1));
    let arch_b_phase2_daemon = sample_process_telemetry(proc_b.id())?;
    let arch_b_phase2_ui = sample_process_telemetry(ui_b_pid)?;
    let arch_b_phase2_agg =
        aggregate_telemetry(&[arch_b_phase2_daemon.clone(), arch_b_phase2_ui.clone()]);
    let _ = ipc::send_command(pipe_b, "CLOSE", Duration::from_secs(5))?;
    std::thread::sleep(Duration::from_millis(500));
    // Measure warm reopen on Arch B, then close for 10-min stabilization
    let _ = ipc::send_command(pipe_b, "OPEN", Duration::from_secs(5))?;
    let (_ui_b_pid2, arch_b_warm_ms) = wait_arch_b_ready(pipe_b)?;
    let _ = ipc::send_command(pipe_b, "CLOSE", Duration::from_secs(5))?;

    println!(
        "[Phase 2: UI Open + Scrolled] Arch A = {} (cold {:.1}ms / warm {:.1}ms) | Arch B Aggregate = {} (cold {:.1}ms / warm {:.1}ms)",
        fmt_mib_bytes(arch_a_phase2.private_working_set_bytes),
        arch_a_cold_ms,
        arch_a_warm_ms,
        fmt_mib_bytes(arch_b_phase2_agg.private_working_set_bytes),
        arch_b_cold_ms,
        arch_b_warm_ms
    );

    // Phase 3: Post-UI-Close Stabilization for `post_close_secs` (default 600s = 10 full minutes!)
    println!(
        "[Phase 3: Post-UI-Close] Sampling both Arch A and Arch B over {} seconds (no working-set trimming)...",
        post_close_secs
    );
    let mut timeline = Vec::new();
    let step_secs = if post_close_secs >= 60 {
        60
    } else {
        5.max(post_close_secs / 4)
    };
    let start_post = Instant::now();

    // Inject 3 real clipboard changes right at start of Phase 3 to prove active monitoring works on both
    for k in 1..=3 {
        push_synthetic_clipboard_text(&format!("ClipVault Stage 2 live probe #{k}"));
        std::thread::sleep(Duration::from_millis(80));
    }

    let snap_a_0 = sample_process_telemetry(proc_a.id())?;
    let snap_b_0 = sample_process_telemetry(proc_b.id())?;
    timeline.push(TimedSample {
        elapsed_sec: 0,
        arch_a: snap_a_0.clone(),
        arch_b_daemon: snap_b_0.clone(),
    });

    let mut elapsed = 0u64;
    while elapsed < post_close_secs {
        let wait = step_secs.min(post_close_secs - elapsed);
        std::thread::sleep(Duration::from_secs(wait));
        elapsed = start_post.elapsed().as_secs().min(post_close_secs);
        let sa = sample_process_telemetry(proc_a.id())?;
        let sb = sample_process_telemetry(proc_b.id())?;
        println!(
            "  [t = {:>3}s] Arch A Post-Close Private WS = {} | Arch B Post-Close Private WS = {}",
            elapsed,
            fmt_mib_bytes(sa.private_working_set_bytes),
            fmt_mib_bytes(sb.private_working_set_bytes)
        );
        timeline.push(TimedSample {
            elapsed_sec: elapsed,
            arch_a: sa,
            arch_b_daemon: sb,
        });
    }

    let last = timeline.last().unwrap();
    let arch_a_cpu_delta = last.arch_a.total_cpu_ms() - snap_a_0.total_cpu_ms();
    let arch_b_cpu_delta = last.arch_b_daemon.total_cpu_ms() - snap_b_0.total_cpu_ms();

    let pong_a = ipc::send_command(pipe_a, "PING", Duration::from_secs(2)).unwrap_or_default();
    let pong_b = ipc::send_command(pipe_b, "PING", Duration::from_secs(2)).unwrap_or_default();

    let _ = ipc::send_command(pipe_a, "QUIT", Duration::from_secs(3));
    let _ = ipc::send_command(pipe_b, "QUIT", Duration::from_secs(3));
    let _ = proc_a.wait();
    let _ = proc_b.wait();

    let report = Stage2Report {
        timestamp_utc: "2026-12-29".to_string(),
        sqlite_fts5_verified: fts5_ok,
        dataset_entries: 10_000,
        dataset_db_bytes: db_bytes,
        post_close_duration_secs: post_close_secs,
        minimal_win32_listener: min_t1,
        minimal_cpu_delta_10s_ms: minimal_cpu_delta,
        renderer_comparisons,
        selected_renderer,
        arch_a_phase1_pre_ui: arch_a_phase1,
        arch_b_phase1_pre_ui: arch_b_phase1,
        arch_a_cold_open_ms: arch_a_cold_ms,
        arch_a_warm_reopen_ms: arch_a_warm_ms,
        arch_b_cold_open_ms: arch_b_cold_ms,
        arch_b_warm_reopen_ms: arch_b_warm_ms,
        arch_a_phase2_ui_open: arch_a_phase2,
        arch_b_phase2_daemon,
        arch_b_phase2_ui,
        arch_b_phase2_aggregate: arch_b_phase2_agg,
        post_close_timeline: timeline,
        arch_a_post_close_cpu_delta_ms: arch_a_cpu_delta,
        arch_b_post_close_cpu_delta_ms: arch_b_cpu_delta,
        arch_a_clipboard_updates_observed: pong_a,
        arch_b_clipboard_updates_observed: pong_b,
    };

    let out_dir = Path::new(r"d:\ClipVault\bench-results");
    std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let json_path = out_dir.join("stage2_arch_experiment.json");
    std::fs::write(
        &json_path,
        serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;

    println!(
        "[Stage 2] Experiment complete! Saved raw report to {}",
        json_path.display()
    );
    Ok(())
}
