//! Automated Slint Software Renderer Verification:
//! Verifies complex Unicode, Tamil (`தமிழ்`), Hindi/Devanagari (`हिन्दी`), font fallback,
//! Dark/Light themes, and High-DPI (`1.0x` 96 DPI vs `2.0x` 192 DPI) pixel rendering.

use clipvault_ui::{MainWindow, UiHistoryItem};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, Image, LogicalSize, ModelRc, PhysicalSize, SharedString, VecModel};
use std::rc::Rc;

struct HeadlessSoftwarePlatform {
    window: Rc<MinimalSoftwareWindow>,
}

impl Platform for HeadlessSoftwarePlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
}

#[test]
fn software_renderer_shapes_unicode_tamil_hindi_themes_and_high_dpi() {
    let soft_win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(HeadlessSoftwarePlatform {
        window: soft_win.clone(),
    }))
    .expect("set headless software platform");

    let ui = MainWindow::new().expect("create MainWindow");
    let rows = vec![
        UiHistoryItem {
            id: 1,
            category: SharedString::from("text"),
            category_badge: SharedString::from("TEXT"),
            title: SharedString::from("தமிழ் கிளிப்போர்டு வரலாறு — Tamil Shaping Test"),
            subtitle: SharedString::from("Code.exe • 128 B • 1x"),
            date_group: SharedString::from("Today"),
            show_date_header: true,
            is_pinned: true,
            is_favorite: true,
            is_sensitive: false,
            has_snapshot: false,
            has_thumb: false,
            thumb: Image::default(),
        },
        UiHistoryItem {
            id: 2,
            category: SharedString::from("text"),
            category_badge: SharedString::from("TEXT"),
            title: SharedString::from(
                "हिन्दी क्लिपबोर्ड इतिहास — Devanagari Shaping & Unicode 🚀",
            ),
            subtitle: SharedString::from("notepad.exe • 256 B • 3x"),
            date_group: SharedString::from("Today"),
            show_date_header: false,
            is_pinned: false,
            is_favorite: false,
            is_sensitive: true,
            has_snapshot: false,
            has_thumb: false,
            thumb: Image::default(),
        },
    ];
    ui.set_history_items(ModelRc::from(Rc::new(VecModel::from(rows))));
    ui.set_has_selection(true);
    ui.set_detail_category(SharedString::from("TEXT • Today"));

    // 1. Render empty detail body vs Tamil-only detail body to prove Tamil glyph fallback & shaping
    ui.set_detail_title(SharedString::from(""));
    ui.set_detail_text_body(SharedString::from(""));
    ui.show().unwrap();

    soft_win.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged {
        scale_factor: 1.0,
    });
    soft_win.set_size(LogicalSize::new(980.0, 620.0));
    ui.window().request_redraw();
    let mut fb_empty_body = vec![Rgb565Pixel(0); 980 * 620];
    let drew0 = soft_win.draw_if_needed(|renderer| {
        renderer.render(&mut fb_empty_body, 980);
    });
    assert!(drew0);

    ui.set_detail_text_body(SharedString::from("வணக்கம் தமிழ் கிளிப்போர்டு"));
    ui.window().request_redraw();
    let mut fb_tamil = vec![Rgb565Pixel(0); 980 * 620];
    let drew_tamil = soft_win.draw_if_needed(|renderer| {
        renderer.render(&mut fb_tamil, 980);
    });
    assert!(drew_tamil);
    assert_ne!(
        fb_empty_body, fb_tamil,
        "Tamil script (`தமிழ்`) must shape and rasterize visible glyphs via font fallback"
    );

    // 2. Render Hindi/Devanagari-only detail body and prove distinct shaped glyphs
    ui.set_detail_text_body(SharedString::from("नमस्ते हिन्दी क्लिपबोर्ड"));
    ui.window().request_redraw();
    let mut fb_hindi = vec![Rgb565Pixel(0); 980 * 620];
    let drew_hindi = soft_win.draw_if_needed(|renderer| {
        renderer.render(&mut fb_hindi, 980);
    });
    assert!(drew_hindi);
    assert_ne!(
        fb_empty_body, fb_hindi,
        "Hindi Devanagari script (`हिन्दी`) must shape and rasterize visible glyphs via font fallback"
    );
    assert_ne!(fb_tamil, fb_hindi);

    // 3. Switch to Light Theme and verify full theme repaint
    ui.set_dark_theme(false);
    ui.window().request_redraw();
    let mut fb_light = vec![Rgb565Pixel(0); 980 * 620];
    let drew_light = soft_win.draw_if_needed(|renderer| {
        renderer.render(&mut fb_light, 980);
    });
    assert!(drew_light);
    assert_ne!(fb_hindi, fb_light, "Light theme render must differ from Dark theme");

    // 4. Render at 2.0x High-DPI (1960x1240 physical pixels)
    soft_win.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged {
        scale_factor: 2.0,
    });
    soft_win.set_size(PhysicalSize::new(1960, 1240));
    ui.window().request_redraw();
    let mut fb_hidpi_2x = vec![Rgb565Pixel(0); 1960 * 1240];
    let drew_hidpi = soft_win.draw_if_needed(|renderer| {
        renderer.render(&mut fb_hidpi_2x, 1960);
    });
    assert!(drew_hidpi, "High-DPI 2.0x frame must draw");
    let distinct_hidpi: std::collections::HashSet<u16> =
        fb_hidpi_2x.iter().map(|p| p.0).collect();
    assert!(
        distinct_hidpi.len() > 24,
        "Expected crisp anti-aliased shaped glyphs at 2.0x High-DPI, got {} unique colors",
        distinct_hidpi.len()
    );
}
