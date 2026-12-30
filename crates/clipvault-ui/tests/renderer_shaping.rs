//! Automated Slint Software Renderer Verification & Screenshot Capture:
//! Verifies complex Unicode, Tamil (`தமிழ்`), Hindi/Devanagari (`हिन्दी`), font fallback,
//! Dark/Light themes, High-DPI (`1.0x` vs `2.0x`), Quick-Paste Widget, Full Library (condensed + expanded),
//! Image Inspector preview, and Zero-Caption Settings page.

use clipvault_ui::{MainWindow, UiExcludedApp, UiGridRow, UiHistoryItem, UiMetaRow, WidgetWindow};
use image::{ImageBuffer, Rgba};
use slint::platform::software_renderer::{
    MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType, Rgb565Pixel,
};
use slint::platform::{Platform, WindowAdapter};
use slint::{
    ComponentHandle, Image, LogicalSize, ModelRc, PhysicalSize, SharedPixelBuffer, SharedString,
    VecModel,
};
use std::path::PathBuf;
use std::rc::Rc;

struct HeadlessSoftwarePlatform {
    window: Rc<MinimalSoftwareWindow>,
}

impl Platform for HeadlessSoftwarePlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
}

fn make_gradient_sample_image(w: u32, h: u32, accent_r: u8, accent_g: u8, accent_b: u8) -> Image {
    let mut raw = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            let fx = x as f32 / w as f32;
            let fy = y as f32 / h as f32;
            // Clean simulated Windows 11 Bloom-style abstract wave card
            let wave = ((fx * std::f32::consts::TAU + fy * 2.5).sin() * 0.5 + 0.5) * 0.55;
            let r = (24.0 + (accent_r as f32) * (0.45 + wave)).min(255.0) as u8;
            let g = (42.0 + (accent_g as f32) * (0.45 + wave * 0.85)).min(255.0) as u8;
            let b = (78.0 + (accent_b as f32) * (0.55 + wave * 0.7)).min(255.0) as u8;
            raw[i] = r;
            raw[i + 1] = g;
            raw[i + 2] = b;
            raw[i + 3] = 255;
        }
    }
    let buf = SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&raw, w, h);
    Image::from_rgba8(buf)
}

fn save_premultiplied_rgba_png(
    fb: &[PremultipliedRgbaColor],
    w: u32,
    h: u32,
    path: &std::path::Path,
) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut img = ImageBuffer::<Rgba<u8>, Vec<u8>>::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let px = fb[(y * w + x) as usize];
            img.put_pixel(x, y, Rgba([px.red, px.green, px.blue, 255]));
        }
    }
    img.save(path).expect("save rendered screenshot PNG");
}

fn build_sample_items(shot_img: &Image, vid_img: &Image, photo_img: &Image) -> Vec<UiHistoryItem> {
    vec![
        UiHistoryItem {
            id: 1,
            kind: SharedString::from("screenshot"),
            title: SharedString::from("Screenshot"),
            line2: SharedString::from("1920×1080 · 420 KB"),
            time_label: SharedString::from("45s ago"),
            card_footer_title: SharedString::from("Screenshot · 10:32 AM · Snipping Tool"),
            card_footer_sub: SharedString::default(),
            preview_body: SharedString::default(),
            file_badge_1: SharedString::default(),
            file_badge_2: SharedString::default(),
            file_badge_3: SharedString::default(),
            file_badge_4: SharedString::default(),
            file_count_label: SharedString::default(),
            is_pinned: true,
            is_sensitive: false,
            has_rich_text: false,
            has_thumb: true,
            thumb: shot_img.clone(),
        },
        UiHistoryItem {
            id: 2,
            kind: SharedString::from("video"),
            title: SharedString::from("Screen_Recording_01.mp4"),
            line2: SharedString::from("12.4 MB · Video file"),
            time_label: SharedString::from("1m ago"),
            card_footer_title: SharedString::from("Screen_Recording_01.mp4"),
            card_footer_sub: SharedString::from("12.4 MB · 10:28 AM"),
            preview_body: SharedString::default(),
            file_badge_1: SharedString::default(),
            file_badge_2: SharedString::default(),
            file_badge_3: SharedString::default(),
            file_badge_4: SharedString::default(),
            file_count_label: SharedString::default(),
            is_pinned: false,
            is_sensitive: false,
            has_rich_text: false,
            has_thumb: true,
            thumb: vid_img.clone(),
        },
        UiHistoryItem {
            id: 3,
            kind: SharedString::from("files"),
            title: SharedString::from("4 files selected"),
            line2: SharedString::from("archive.zip, report.pdf, spec.docx · 18.4 MB"),
            time_label: SharedString::from("2m ago"),
            card_footer_title: SharedString::from("Assets_Design_v2"),
            card_footer_sub: SharedString::from("18.4 MB · 10:15 AM"),
            preview_body: SharedString::default(),
            file_badge_1: SharedString::from("ZIP"),
            file_badge_2: SharedString::from("PDF"),
            file_badge_3: SharedString::from("DOCX"),
            file_badge_4: SharedString::from("JPG"),
            file_count_label: SharedString::from("4 files selected"),
            is_pinned: false,
            is_sensitive: false,
            has_rich_text: false,
            has_thumb: false,
            thumb: Image::default(),
        },
        UiHistoryItem {
            id: 4,
            kind: SharedString::from("text"),
            title: SharedString::from("fn main() { let vault = ClipVault::open()?; }"),
            line2: SharedString::from("தமிழ் கிளிப்போர்டு · हिन्दी क्लिपबोर्ड"),
            time_label: SharedString::from("4m ago"),
            card_footer_title: SharedString::from("VS Code · 09:44 AM"),
            card_footer_sub: SharedString::default(),
            preview_body: SharedString::from(
                "fn main() {\n    let vault = ClipVault::open()?;\n    println!(\"Captured: {}\", clip.title);\n}",
            ),
            file_badge_1: SharedString::default(),
            file_badge_2: SharedString::default(),
            file_badge_3: SharedString::default(),
            file_badge_4: SharedString::default(),
            file_count_label: SharedString::default(),
            is_pinned: false,
            is_sensitive: false,
            has_rich_text: false,
            has_thumb: false,
            thumb: Image::default(),
        },
        UiHistoryItem {
            id: 5,
            kind: SharedString::from("image"),
            title: SharedString::from("Image"),
            line2: SharedString::from("1280×720 · 310 KB"),
            time_label: SharedString::from("9m ago"),
            card_footer_title: SharedString::from("Image · 09:30 AM"),
            card_footer_sub: SharedString::default(),
            preview_body: SharedString::default(),
            file_badge_1: SharedString::default(),
            file_badge_2: SharedString::default(),
            file_badge_3: SharedString::default(),
            file_badge_4: SharedString::default(),
            file_count_label: SharedString::default(),
            is_pinned: false,
            is_sensitive: false,
            has_rich_text: false,
            has_thumb: true,
            thumb: photo_img.clone(),
        },
        UiHistoryItem {
            id: 6,
            kind: SharedString::from("link"),
            title: SharedString::from("https://fluent2.microsoft.design"),
            line2: SharedString::from("fluent2.microsoft.design"),
            time_label: SharedString::from("12m ago"),
            card_footer_title: SharedString::from("Microsoft Fluent Design System"),
            card_footer_sub: SharedString::from("fluent2.microsoft.design · 09:12 AM"),
            preview_body: SharedString::from(
                "https://fluent2.microsoft.design/components/windows",
            ),
            file_badge_1: SharedString::default(),
            file_badge_2: SharedString::default(),
            file_badge_3: SharedString::default(),
            file_badge_4: SharedString::default(),
            file_count_label: SharedString::default(),
            is_pinned: false,
            is_sensitive: false,
            has_rich_text: false,
            has_thumb: false,
            thumb: Image::default(),
        },
    ]
}

#[test]
fn software_renderer_shapes_unicode_tamil_hindi_themes_and_high_dpi() {
    let soft_win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(HeadlessSoftwarePlatform {
        window: soft_win.clone(),
    }))
    .expect("set headless software platform");

    let shot_img = make_gradient_sample_image(320, 200, 38, 152, 240);
    let vid_img = make_gradient_sample_image(320, 200, 62, 118, 180);
    let photo_img = make_gradient_sample_image(320, 200, 224, 116, 72);
    let sample_items = build_sample_items(&shot_img, &vid_img, &photo_img);

    let write_shots = std::env::var("CLIPVAULT_WRITE_SCREENSHOTS").as_deref() == Ok("1");
    let shots_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/screenshots");

    // -------------------------------------------------------------------------
    // 1. Render Compact Quick-Paste Widget (`WidgetWindow`, 380x520)
    // -------------------------------------------------------------------------
    {
        let widget = WidgetWindow::new().expect("create WidgetWindow");
        widget.set_shortcut_label(SharedString::from("Alt + V"));
        widget.set_selected_item_id(1);
        widget.set_items(ModelRc::from(Rc::new(VecModel::from(sample_items.clone()))));
        widget.show().unwrap();

        soft_win
            .dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
        soft_win.set_size(LogicalSize::new(380.0, 520.0));
        widget.window().request_redraw();
        let mut fb_widget = vec![PremultipliedRgbaColor::default(); 380 * 520];
        let drew_w = soft_win.draw_if_needed(|renderer| {
            renderer.render(&mut fb_widget, 380);
        });
        assert!(drew_w, "WidgetWindow must render cleanly");

        if write_shots {
            save_premultiplied_rgba_png(&fb_widget, 380, 520, &shots_dir.join("widget.png"));
        }
        widget.hide().unwrap();
    }

    // -------------------------------------------------------------------------
    // 2. Render Full Library & Zero-Caption Settings (`MainWindow`, 1120x700)
    // -------------------------------------------------------------------------
    let ui = MainWindow::new().expect("create MainWindow");
    let grid_rows = vec![
        UiGridRow {
            c0: sample_items[0].clone(),
            has_c1: true,
            c1: sample_items[1].clone(),
            has_c2: true,
            c2: sample_items[2].clone(),
        },
        UiGridRow {
            c0: sample_items[3].clone(),
            has_c1: true,
            c1: sample_items[4].clone(),
            has_c2: true,
            c2: sample_items[5].clone(),
        },
    ];
    ui.set_section_heading(SharedString::from("Today"));
    ui.set_item_count_label(SharedString::from("6 items"));
    ui.set_selected_item_id(1);
    ui.set_history_items(ModelRc::from(Rc::new(VecModel::from(sample_items))));
    ui.set_grid_rows(ModelRc::from(Rc::new(VecModel::from(grid_rows))));
    ui.set_has_selection(true);
    ui.set_detail_kind(SharedString::from("screenshot"));
    ui.set_detail_title(SharedString::from("Screenshot - 1920 × 1080"));
    ui.set_detail_subtitle(SharedString::from("Today, 10:32 AM · Snipping Tool"));
    ui.set_detail_summary_line(SharedString::from(
        "Size: 420 KB · PNG Format · Source: SnippingTool.exe",
    ));
    ui.set_detail_has_image(true);
    ui.set_detail_image(shot_img);
    ui.set_detail_meta_rows(ModelRc::from(Rc::new(VecModel::from(vec![
        UiMetaRow {
            label: SharedString::from("Dimensions:"),
            value: SharedString::from("1920 × 1080 px"),
        },
        UiMetaRow {
            label: SharedString::from("Format:"),
            value: SharedString::from("Portable Network Graphics"),
        },
        UiMetaRow {
            label: SharedString::from("Size:"),
            value: SharedString::from("420 KB"),
        },
        UiMetaRow {
            label: SharedString::from("Source:"),
            value: SharedString::from("SnippingTool.exe"),
        },
        UiMetaRow {
            label: SharedString::from("Times copied:"),
            value: SharedString::from("1"),
        },
    ]))));
    ui.set_excluded_apps(ModelRc::from(Rc::new(VecModel::from(vec![
        UiExcludedApp {
            raw_name: SharedString::from("Bitwarden"),
            display_name: SharedString::from("Bitwarden"),
        },
        UiExcludedApp {
            raw_name: SharedString::from("1Password"),
            display_name: SharedString::from("1Password"),
        },
        UiExcludedApp {
            raw_name: SharedString::from("KeePass"),
            display_name: SharedString::from("KeePass"),
        },
    ]))));

    ui.show().unwrap();
    soft_win.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
    soft_win.set_size(LogicalSize::new(1120.0, 700.0));
    ui.window().request_redraw();

    let mut fb_lib = vec![PremultipliedRgbaColor::default(); 1120 * 700];
    assert!(soft_win.draw_if_needed(|r| {
        r.render(&mut fb_lib, 1120);
    }));
    if write_shots {
        save_premultiplied_rgba_png(&fb_lib, 1120, 700, &shots_dir.join("library.png"));
    }

    // Settings view screenshot & verification
    ui.set_active_view(SharedString::from("settings"));
    ui.window().request_redraw();
    let mut fb_settings = vec![PremultipliedRgbaColor::default(); 1120 * 700];
    assert!(soft_win.draw_if_needed(|r| {
        r.render(&mut fb_settings, 1120);
    }));
    assert!(
        fb_lib
            .iter()
            .zip(fb_settings.iter())
            .any(|(a, b)| a.red != b.red || a.green != b.green || a.blue != b.blue),
        "Settings view pixels must differ from Library view"
    );
    if write_shots {
        save_premultiplied_rgba_png(&fb_settings, 1120, 700, &shots_dir.join("settings.png"));
    }

    // Back to Library text inspector to verify Tamil (`தமிழ்`) and Hindi (`हिन्दी`) complex shaping
    ui.set_active_view(SharedString::from("library"));
    ui.set_detail_kind(SharedString::from("text"));
    ui.set_detail_has_image(false);
    ui.set_detail_title(SharedString::from(""));
    ui.set_detail_text_body(SharedString::from(""));
    ui.window().request_redraw();
    let mut fb_empty_body = vec![Rgb565Pixel(0); 1120 * 700];
    assert!(soft_win.draw_if_needed(|r| {
        r.render(&mut fb_empty_body, 1120);
    }));

    ui.set_detail_text_body(SharedString::from("வணக்கம் தமிழ் கிளிப்போர்டு"));
    ui.window().request_redraw();
    let mut fb_tamil = vec![Rgb565Pixel(0); 1120 * 700];
    assert!(soft_win.draw_if_needed(|r| {
        r.render(&mut fb_tamil, 1120);
    }));
    assert_ne!(
        fb_empty_body, fb_tamil,
        "Tamil script (`தமிழ்`) must shape and rasterize visible glyphs via font fallback"
    );

    ui.set_detail_text_body(SharedString::from("नमस्ते हिन्दी क्लिपबोर्ड"));
    ui.window().request_redraw();
    let mut fb_hindi = vec![Rgb565Pixel(0); 1120 * 700];
    assert!(soft_win.draw_if_needed(|r| {
        r.render(&mut fb_hindi, 1120);
    }));
    assert_ne!(
        fb_empty_body, fb_hindi,
        "Hindi Devanagari script (`हिन्दी`) must shape and rasterize visible glyphs via font fallback"
    );
    assert_ne!(fb_tamil, fb_hindi);

    // Light theme toggle verification
    ui.set_dark_theme(false);
    ui.window().request_redraw();
    let mut fb_light = vec![Rgb565Pixel(0); 1120 * 700];
    assert!(soft_win.draw_if_needed(|r| {
        r.render(&mut fb_light, 1120);
    }));
    assert_ne!(
        fb_hindi, fb_light,
        "Light theme render must differ from Dark theme"
    );

    // 2.0x High-DPI verification (2240x1400 physical pixels)
    soft_win.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged { scale_factor: 2.0 });
    soft_win.set_size(PhysicalSize::new(2240, 1400));
    ui.window().request_redraw();
    let mut fb_hidpi_2x = vec![Rgb565Pixel(0); 2240 * 1400];
    assert!(soft_win.draw_if_needed(|r| {
        r.render(&mut fb_hidpi_2x, 2240);
    }));
    let distinct_hidpi: std::collections::HashSet<u16> = fb_hidpi_2x.iter().map(|p| p.0).collect();
    assert!(
        distinct_hidpi.len() > 24,
        "Expected crisp anti-aliased shaped glyphs at 2.0x High-DPI, got {} unique colors",
        distinct_hidpi.len()
    );
}
