//! On-demand Windows Shell thumbnail extractor (`IShellItemImageFactory`) for video and media file references.
//! Never decodes or loads full video files into Fluent Clipboard's memory.

use crate::parsers::decode_dib_bytes;
use std::mem::size_of;
use std::path::Path;
use windows::core::PCWSTR;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_RESIZETOFIT,
};

struct ComInitGuard {
    should_uninit: bool,
}

impl ComInitGuard {
    fn enter() -> Self {
        // SAFETY: CoInitializeEx returns S_OK / S_FALSE when balancing CoUninitialize is needed; RPC_E_CHANGED_MODE requires no uninit.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self {
            should_uninit: hr.is_ok(),
        }
    }
}

impl Drop for ComInitGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: Paired with successful CoInitializeEx on this thread.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// Requests a scaled thumbnail (`<= max_width x max_height`) from the Windows 11 Shell thumbnail provider.
pub fn extract_shell_thumbnail_png(
    file_path: &Path,
    max_width: i32,
    max_height: i32,
) -> Result<Vec<u8>, String> {
    if !file_path.exists() {
        return Err(format!("File does not exist: {}", file_path.display()));
    }
    let _com = ComInitGuard::enter();
    let canonical = file_path
        .canonicalize()
        .unwrap_or_else(|_| file_path.to_path_buf());
    // Strip `\\?\` extended prefix properly (preserving `\\server\share` for `\\?\UNC\...` paths)
    // because SHCreateItemFromParsingName expects standard Win32 DOS/UNC paths.
    let raw_str = canonical.to_string_lossy();
    let display_str = if let Some(unc_rest) = raw_str.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc_rest}")
    } else if let Some(local_rest) = raw_str.strip_prefix(r"\\?\") {
        local_rest.to_string()
    } else {
        raw_str.into_owned()
    };
    let wide: Vec<u16> = display_str
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: Standard Win32 Shell item creation + IShellItemImageFactory::GetImage; returned HBITMAP is owned by caller and deleted below.
    unsafe {
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None)
                .map_err(|e| format!("SHCreateItemFromParsingName failed: {e}"))?;

        let hbmp = factory
            .GetImage(
                SIZE {
                    cx: max_width.max(32),
                    cy: max_height.max(32),
                },
                SIIGBF_RESIZETOFIT,
            )
            .map_err(|e| format!("IShellItemImageFactory::GetImage failed: {e}"))?;

        let mut bm = BITMAP::default();
        let got = GetObjectW(
            hbmp.into(),
            size_of::<BITMAP>() as i32,
            Some((&mut bm as *mut BITMAP).cast()),
        );
        if got == 0
            || bm.bmWidth <= 0
            || bm.bmHeight <= 0
            || bm.bmWidth > 4096
            || bm.bmHeight > 4096
        {
            let _ = DeleteObject(hbmp.into());
            return Err("GetObjectW failed or returned oversized Shell thumbnail HBITMAP".into());
        }

        let Some(pixel_bytes) = (bm.bmWidth as usize)
            .checked_mul(bm.bmHeight as usize)
            .and_then(|px| px.checked_mul(4))
        else {
            let _ = DeleteObject(hbmp.into());
            return Err("Shell thumbnail pixel buffer overflow".into());
        };
        let hdc = CreateCompatibleDC(None);
        if hdc.is_invalid() {
            let _ = DeleteObject(hbmp.into());
            return Err("CreateCompatibleDC failed".into());
        }

        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: bm.bmWidth,
                biHeight: bm.bmHeight,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                biSizeImage: pixel_bytes as u32,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut dib_buf = vec![0u8; 40 + pixel_bytes];
        let hdr_slice = std::slice::from_raw_parts(
            (&bmi.bmiHeader as *const BITMAPINFOHEADER).cast::<u8>(),
            40,
        );
        dib_buf[..40].copy_from_slice(hdr_slice);

        let lines = GetDIBits(
            hdc,
            hbmp,
            0,
            bm.bmHeight as u32,
            Some(dib_buf[40..].as_mut_ptr().cast()),
            &mut bmi,
            DIB_RGB_COLORS,
        );
        let _ = DeleteDC(hdc);
        let _ = DeleteObject(hbmp.into());

        if lines == 0 {
            return Err("GetDIBits failed on Shell thumbnail".into());
        }

        let decoded = decode_dib_bytes(&dib_buf, 16 * 1024 * 1024)?;
        Ok(decoded.thumb_png)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba};

    #[test]
    fn extracts_on_demand_shell_thumbnail_via_ishellitemimagefactory() {
        let dir = std::env::temp_dir().join("fluent_clipboard_test_shell_thumb");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sample = dir.join("sample_media_frame.png");
        let img = ImageBuffer::from_fn(320, 180, |x, y| {
            Rgba([(x % 255) as u8, (y % 255) as u8, 180, 255])
        });
        img.save(&sample).unwrap();

        let png = extract_shell_thumbnail_png(&sample, 240, 160)
            .expect("Windows Shell IShellItemImageFactory should generate thumbnail PNG");
        assert!(png.starts_with(b"\x89PNG"));
        let decoded = image::load_from_memory(&png).unwrap();
        assert!(decoded.width() <= 240 && decoded.height() <= 160);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
