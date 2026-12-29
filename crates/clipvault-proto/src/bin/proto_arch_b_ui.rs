#![windows_subsystem = "windows"]
//! Architecture B Prototype On-Demand UI Process: fetches pages via Named Pipe IPC, renders Slint UI, exits cleanly on dismiss.

use clipvault_proto::proto_ui::{populate_window, ProtoAppWindow};
use clipvault_proto::{ipc, ProtoHistoryRow};
use slint::{ComponentHandle, Timer, TimerMode};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

fn parse_pipe_arg() -> String {
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--pipe" {
            if let Some(v) = args.next() {
                return v;
            }
        }
    }
    r"\\.\pipe\ClipVault_Stage2_ArchB".to_string()
}

fn fetch_page(pipe: &str, offset: usize, limit: usize) -> Vec<ProtoHistoryRow> {
    let cmd = format!("GET_PAGE {offset} {limit}");
    ipc::send_command(pipe, &cmd, Duration::from_secs(2))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn main() {
    let pipe = parse_pipe_arg();
    let win = ProtoAppWindow::new().expect("ProtoAppWindow::new failed");
    let page0 = fetch_page(&pipe, 0, 12);
    populate_window(&win, &page0, 0);
    win.show().expect("win.show failed");
    let _ = ipc::send_command(&pipe, "UI_FIRST_SHOW", Duration::from_secs(2));

    let step = Rc::new(RefCell::new(1usize));
    let weak = win.as_weak();
    let pipe_scroll = pipe.clone();
    let scroll_timer = Timer::default();
    scroll_timer.start(TimerMode::Repeated, Duration::from_millis(35), move || {
        let cur = *step.borrow();
        if cur <= 4 {
            let offset = cur * 25;
            if let Some(w) = weak.upgrade() {
                let rows = fetch_page(&pipe_scroll, offset, 12);
                populate_window(&w, &rows, offset);
            }
            *step.borrow_mut() = cur + 1;
        } else if cur == 5 {
            let _ = ipc::send_command(&pipe_scroll, "UI_SCROLL_DONE", Duration::from_secs(2));
            *step.borrow_mut() = 6;
        }
    });

    // Poll daemon close signal gently (100 ms only while UI popup is open)
    let pipe_close = pipe.clone();
    let close_timer = Timer::default();
    close_timer.start(TimerMode::Repeated, Duration::from_millis(100), move || {
        if let Ok(resp) =
            ipc::send_command(&pipe_close, "UI_SHOULD_CLOSE", Duration::from_millis(500))
        {
            if resp == "YES" {
                let _ = slint::quit_event_loop();
            }
        }
    });

    let _ = win.run();
}
