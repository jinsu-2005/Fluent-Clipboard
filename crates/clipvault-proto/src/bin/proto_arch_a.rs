#![windows_subsystem = "windows"]
//! Architecture A Prototype: Single-process native clipboard host + lazy on-demand Slint UI.

use clipvault_proto::proto_ui::{clear_window, populate_window, ProtoAppWindow};
use clipvault_proto::{ipc, listener, query_stage2_page};
use slint::{ComponentHandle, Timer, TimerMode};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

struct SharedState {
    db_path: PathBuf,
    listener_hwnd: AtomicUsize,
    slint_started: AtomicBool,
    ui_ready: AtomicBool,
    last_startup_us: AtomicU64,
    wake_mutex: Mutex<u8>, // 0 = idle, 1 = start_ui, 2 = quit_before_ui
    wake_cv: Condvar,
}

fn parse_db_arg() -> PathBuf {
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--db" {
            if let Some(v) = args.next() {
                return PathBuf::from(v);
            }
        }
    }
    PathBuf::from(r"d:\ClipVault\.tools\tmp\stage2_bench\arch_a.db")
}

fn open_and_scroll_on_ui_thread(
    holder: Rc<RefCell<Option<ProtoAppWindow>>>,
    timer_holder: Rc<RefCell<Option<Timer>>>,
    state: Arc<SharedState>,
    t0: Instant,
) {
    state.ui_ready.store(false, Ordering::SeqCst);
    let win = ProtoAppWindow::new().expect("ProtoAppWindow::new failed");
    let page0 = query_stage2_page(&state.db_path, 0, 12).unwrap_or_default();
    populate_window(&win, &page0, 0);
    win.show().expect("win.show failed");
    let startup_us = t0.elapsed().as_micros() as u64;
    state.last_startup_us.store(startup_us, Ordering::SeqCst);

    *holder.borrow_mut() = Some(win);

    // Step through 4 additional scroll offsets (25, 50, 75, 100) across rendered frames.
    let step = Rc::new(RefCell::new(1usize));
    let holder_cl = Rc::clone(&holder);
    let timer_cl = Rc::clone(&timer_holder);
    let state_cl = Arc::clone(&state);
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_millis(35), move || {
        let cur = *step.borrow();
        if cur <= 4 {
            let offset = cur * 25;
            if let Some(ref w) = *holder_cl.borrow() {
                let rows = query_stage2_page(&state_cl.db_path, offset, 12).unwrap_or_default();
                populate_window(w, &rows, offset);
            }
            *step.borrow_mut() = cur + 1;
        } else {
            state_cl.ui_ready.store(true, Ordering::SeqCst);
            *timer_cl.borrow_mut() = None;
        }
    });
    *timer_holder.borrow_mut() = Some(timer);
}

fn main() {
    let state = Arc::new(SharedState {
        db_path: parse_db_arg(),
        listener_hwnd: AtomicUsize::new(0),
        slint_started: AtomicBool::new(false),
        ui_ready: AtomicBool::new(false),
        last_startup_us: AtomicU64::new(0),
        wake_mutex: Mutex::new(0),
        wake_cv: Condvar::new(),
    });

    // 1. Background native Win32 HWND_MESSAGE clipboard listener (128 KiB stack)
    let st_listener = Arc::clone(&state);
    std::thread::Builder::new()
        .name("arch-a-clip".into())
        .stack_size(128 * 1024)
        .spawn(move || {
            let _ = listener::run_message_only_listener("ClipVaultArchAListener", |hwnd| {
                st_listener.listener_hwnd.store(hwnd, Ordering::SeqCst);
            });
        })
        .expect("spawn listener");

    // Verify DB exists and FTS5 works once on startup without holding persistent heap if idle
    let _ = query_stage2_page(&state.db_path, 0, 1);

    // 2. Control Named Pipe server thread (192 KiB stack)
    let st_pipe = Arc::clone(&state);
    std::thread::Builder::new()
        .name("arch-a-pipe".into())
        .stack_size(192 * 1024)
        .spawn(move || {
            let pipe_name = r"\\.\pipe\ClipVault_Stage2_ArchA";
            loop {
                let st_cmd = Arc::clone(&st_pipe);
                let should_quit = ipc::accept_one_command(pipe_name, move |cmd| match cmd {
                    "PING" => (
                        format!(
                            "PONG updates={} seq={}",
                            listener::update_count(),
                            listener::last_sequence()
                        ),
                        false,
                    ),
                    "OPEN" => {
                        st_cmd.ui_ready.store(false, Ordering::SeqCst);
                        if !st_cmd.slint_started.swap(true, Ordering::SeqCst) {
                            let mut guard = st_cmd.wake_mutex.lock().unwrap();
                            *guard = 1;
                            st_cmd.wake_cv.notify_all();
                        } else {
                            let st_reopen = Arc::clone(&st_cmd);
                            let t0 = Instant::now();
                            let _ = slint::invoke_from_event_loop(move || {
                                UI_WIN.with(|holder| {
                                    UI_TIMER.with(|th| {
                                        open_and_scroll_on_ui_thread(
                                            Rc::clone(holder),
                                            Rc::clone(th),
                                            st_reopen,
                                            t0,
                                        );
                                    });
                                });
                            });
                        }
                        ("OPENING".to_string(), false)
                    }
                    "STATUS" => {
                        if st_cmd.ui_ready.load(Ordering::SeqCst) {
                            let ms = st_cmd.last_startup_us.load(Ordering::SeqCst) as f64 / 1000.0;
                            (format!("READY {ms:.3}"), false)
                        } else {
                            ("BUSY".to_string(), false)
                        }
                    }
                    "CLOSE" => {
                        st_cmd.ui_ready.store(false, Ordering::SeqCst);
                        let (tx, rx) = std::sync::mpsc::channel();
                        let _ = slint::invoke_from_event_loop(move || {
                            UI_TIMER.with(|th| *th.borrow_mut() = None);
                            UI_WIN.with(|holder| {
                                if let Some(win) = holder.borrow_mut().take() {
                                    clear_window(&win);
                                    let _ = win.hide();
                                    drop(win);
                                }
                            });
                            let _ = tx.send(());
                        });
                        let _ = rx.recv_timeout(Duration::from_secs(3));
                        ("CLOSED".to_string(), false)
                    }
                    "QUIT" => {
                        listener::close_listener_hwnd(
                            st_cmd.listener_hwnd.load(Ordering::SeqCst),
                        );
                        if st_cmd.slint_started.load(Ordering::SeqCst) {
                            let _ = slint::quit_event_loop();
                        } else {
                            let mut guard = st_cmd.wake_mutex.lock().unwrap();
                            *guard = 2;
                            st_cmd.wake_cv.notify_all();
                        }
                        ("BYE".to_string(), true)
                    }
                    other => (format!("ERR unknown:{other}"), false),
                });
                if matches!(should_quit, Ok(true)) {
                    break;
                }
            }
        })
        .expect("spawn pipe");

    // Wait before touching Slint so Phase 1 reflects true lazy initialization
    let action = {
        let mut guard = state.wake_mutex.lock().unwrap();
        while *guard == 0 {
            guard = state.wake_cv.wait(guard).unwrap();
        }
        *guard
    };

    if action == 2 {
        return;
    }

    // First UI open requested! Initialize Slint on demand.
    let t0 = Instant::now();
    let st_init = Arc::clone(&state);
    UI_WIN.with(|holder| {
        UI_TIMER.with(|th| {
            open_and_scroll_on_ui_thread(Rc::clone(holder), Rc::clone(th), st_init, t0);
        });
    });

    let _ = slint::run_event_loop_until_quit();
}

thread_local! {
    static UI_WIN: Rc<RefCell<Option<ProtoAppWindow>>> = Rc::new(RefCell::new(None));
    static UI_TIMER: Rc<RefCell<Option<Timer>>> = Rc::new(RefCell::new(None));
}
