//! Isolated STA COM/OLE virtual-file capture (`CFSTR_FILEDESCRIPTORW`, `CFSTR_FILECONTENTS`, `IDataObject`, `IStream`).
//! Streams virtual files directly to disk in 64 KiB chunks so large archives or Outlook attachments never bloat RAM
//! and slow/hung remote COM servers cannot block the main clipboard listener loop.

use crate::clipboard_win32::registered_formats;
use crate::model::{
    CapturedClip, CapturedFileEntry, CapturedRepresentation, ContentCategory, FormatKind,
};
use crate::parsers::{
    extract_image_file_preview, is_image_file, is_video_extension, sanitize_virtual_filename,
};
use std::fs::{self, File};
use std::io::Write;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::SIZE;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
use windows::Win32::System::Com::{
    IDataObject, DVASPECT_CONTENT, FORMATETC, STGMEDIUM, TYMED_HGLOBAL, TYMED_ISTREAM,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{
    OleGetClipboard, OleInitialize, OleUninitialize, ReleaseStgMedium,
};
use windows::Win32::UI::Shell::{FD_ATTRIBUTES, FD_FILESIZE, FILEDESCRIPTORA, FILEDESCRIPTORW};

const MAX_VIRTUAL_ITEMS: usize = 256;
const OLE_STREAM_CHUNK: usize = 64 * 1024;
const _UNUSED_SIZE_CHECK: usize = size_of::<SIZE>();

struct OleApartmentGuard;

impl OleApartmentGuard {
    fn init() -> Result<Self, String> {
        // SAFETY: Initializes STA OLE on dedicated worker thread; paired with OleUninitialize on drop.
        unsafe {
            OleInitialize(None).map_err(|e| format!("OleInitialize failed: {e}"))?;
        }
        Ok(Self)
    }
}

impl Drop for OleApartmentGuard {
    fn drop(&mut self) {
        // SAFETY: Balanced with successful OleInitialize.
        unsafe {
            OleUninitialize();
        }
    }
}

struct StgMediumGuard(STGMEDIUM);

impl Drop for StgMediumGuard {
    fn drop(&mut self) {
        // SAFETY: Releases HGLOBAL / IStream / pUnkForRelease according to COM STGMEDIUM rules.
        unsafe {
            ReleaseStgMedium(&mut self.0);
        }
    }
}

#[derive(Debug)]
struct ParsedDescriptor {
    safe_name: String,
    is_dir: bool,
    declared_size: Option<u64>,
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn parse_descriptors_from_data_object(
    data_obj: &IDataObject,
) -> Result<Vec<ParsedDescriptor>, String> {
    let rf = registered_formats();

    // Try wide Unicode FileGroupDescriptorW first, then ANSI FileGroupDescriptor fallback
    for (cf, is_wide) in [(rf.file_group_desc_w, true), (rf.file_group_desc_a, false)] {
        let fmt = FORMATETC {
            cfFormat: cf as u16,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        // SAFETY: Synchronous COM GetData call on caller's apartment IDataObject.
        let Ok(stg) = (unsafe { data_obj.GetData(&fmt) }) else {
            continue;
        };
        let guard = StgMediumGuard(stg);
        if guard.0.tymed != TYMED_HGLOBAL.0 as u32 {
            continue;
        }

        // SAFETY: Locking HGLOBAL returned inside STGMEDIUM for descriptor array parsing.
        let raw_bytes: Vec<u8> = unsafe {
            let h = guard.0.u.hGlobal;
            let sz = GlobalSize(h);
            if !(4..=8 * 1024 * 1024).contains(&sz) {
                continue;
            }
            let ptr = GlobalLock(h);
            if ptr.is_null() {
                continue;
            }
            let copied = std::slice::from_raw_parts(ptr.cast::<u8>(), sz).to_vec();
            let _ = GlobalUnlock(h);
            copied
        };

        let c_items =
            u32::from_le_bytes([raw_bytes[0], raw_bytes[1], raw_bytes[2], raw_bytes[3]]) as usize;
        if c_items == 0 {
            return Err("FILEGROUPDESCRIPTOR contains 0 items".into());
        }
        let count = c_items.min(MAX_VIRTUAL_ITEMS);
        let mut out = Vec::with_capacity(count);

        if is_wide {
            let item_sz = size_of::<FILEDESCRIPTORW>();
            for idx in 0..count {
                let off = 4 + idx * item_sz;
                if off + item_sz > raw_bytes.len() {
                    break;
                }
                // SAFETY: Bounds checked above; read_unaligned handles arbitrary byte alignment safely.
                let fd: FILEDESCRIPTORW = unsafe {
                    std::ptr::read_unaligned(raw_bytes[off..].as_ptr().cast::<FILEDESCRIPTORW>())
                };
                let fname = fd.cFileName;
                let end = fname.iter().position(|&u| u == 0).unwrap_or(fname.len());
                let raw_name = String::from_utf16_lossy(&fname[..end]);
                let safe_name = sanitize_virtual_filename(&raw_name, idx);
                let is_dir = (fd.dwFlags & FD_ATTRIBUTES.0 as u32) != 0
                    && (fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
                let declared_size = if (fd.dwFlags & FD_FILESIZE.0 as u32) != 0 {
                    Some(((fd.nFileSizeHigh as u64) << 32) | (fd.nFileSizeLow as u64))
                } else {
                    None
                };
                out.push(ParsedDescriptor {
                    safe_name,
                    is_dir,
                    declared_size,
                });
            }
        } else {
            let item_sz = size_of::<FILEDESCRIPTORA>();
            for idx in 0..count {
                let off = 4 + idx * item_sz;
                if off + item_sz > raw_bytes.len() {
                    break;
                }
                // SAFETY: Bounds checked above; read_unaligned handles arbitrary alignment safely.
                let fd: FILEDESCRIPTORA = unsafe {
                    std::ptr::read_unaligned(raw_bytes[off..].as_ptr().cast::<FILEDESCRIPTORA>())
                };
                let end = fd
                    .cFileName
                    .iter()
                    .position(|&b| b == 0)
                    .unwrap_or(fd.cFileName.len());
                let ansi_bytes: Vec<u8> = fd.cFileName[..end].iter().map(|&c| c as u8).collect();
                let raw_name = String::from_utf8_lossy(&ansi_bytes);
                let safe_name = sanitize_virtual_filename(&raw_name, idx);
                let is_dir = (fd.dwFlags & FD_ATTRIBUTES.0 as u32) != 0
                    && (fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
                let declared_size = if (fd.dwFlags & FD_FILESIZE.0 as u32) != 0 {
                    Some(((fd.nFileSizeHigh as u64) << 32) | (fd.nFileSizeLow as u64))
                } else {
                    None
                };
                out.push(ParsedDescriptor {
                    safe_name,
                    is_dir,
                    declared_size,
                });
            }
        }

        if !out.is_empty() {
            return Ok(out);
        }
    }

    Err("No valid CFSTR_FILEDESCRIPTORW/A found on IDataObject".into())
}

/// Extracts virtual files from an `IDataObject` using 64 KiB `IStream` / `HGLOBAL` streaming directly to `staging_dir`.
pub fn extract_virtual_files_from_data_object(
    data_obj: &IDataObject,
    seq: u32,
    source_app: &str,
    cloud_restricted: bool,
    staging_dir: &Path,
    max_total_bytes: u64,
) -> Result<CapturedClip, String> {
    fs::create_dir_all(staging_dir).map_err(|e| e.to_string())?;
    let descriptors = parse_descriptors_from_data_object(data_obj)?;
    let rf = registered_formats();
    let now_ms = now_epoch_ms();

    let mut cumulative_bytes = 0u64;
    let mut files = Vec::with_capacity(descriptors.len());
    let mut group_hasher = blake3::Hasher::new();
    group_hasher.update(b"virtual_files:");
    let mut all_videos = !descriptors.is_empty();
    let mut all_images = !descriptors.is_empty();

    struct StagedFilesGuard {
        paths: Vec<PathBuf>,
        disarmed: bool,
    }
    impl Drop for StagedFilesGuard {
        fn drop(&mut self) {
            if !self.disarmed {
                for p in &self.paths {
                    let _ = fs::remove_file(p);
                }
            }
        }
    }
    let mut staged_guard = StagedFilesGuard {
        paths: Vec::new(),
        disarmed: false,
    };
    static OLE_STAGE_NONCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let batch_nonce = OLE_STAGE_NONCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

    for (idx, desc) in descriptors.into_iter().enumerate() {
        let ext = Path::new(&desc.safe_name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let is_video = !desc.is_dir && is_video_extension(&ext);
        if !is_video {
            all_videos = false;
        }

        if desc.is_dir {
            all_images = false;
            group_hasher.update(desc.safe_name.as_bytes());
            files.push(CapturedFileEntry {
                original_path: format!("virtual://{}", desc.safe_name),
                file_name: desc.safe_name,
                extension: ext,
                is_dir: true,
                is_video: false,
                file_size: 0,
                modified_at_ms: now_ms,
                exists: false,
                staged_snapshot_path: None,
            });
            continue;
        }

        if let Some(decl) = desc.declared_size {
            if cumulative_bytes.saturating_add(decl) > max_total_bytes {
                return Err(format!(
                    "Virtual file '{}' declared size ({decl} B) exceeds max_total_bytes ({max_total_bytes} B)",
                    desc.safe_name
                ));
            }
        }

        let fmt = FORMATETC {
            cfFormat: rf.file_contents as u16,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: idx as i32,
            tymed: (TYMED_ISTREAM.0 | TYMED_HGLOBAL.0) as u32,
        };

        // SAFETY: Requests individual file stream/block at zero-based `lindex`.
        let stg = unsafe { data_obj.GetData(&fmt) }.map_err(|e| {
            format!("IDataObject::GetData(CFSTR_FILECONTENTS, lindex={idx}) failed: {e}")
        })?;
        let guard = StgMediumGuard(stg);

        let staged_path = staging_dir.join(format!(
            "ole_{}_{}_{}_{}_{}",
            std::process::id(),
            seq,
            batch_nonce,
            idx,
            desc.safe_name
        ));
        staged_guard.paths.push(staged_path.clone());
        let mut out_file = File::create(&staged_path).map_err(|e| e.to_string())?;
        let mut file_written = 0u64;

        if guard.0.tymed == TYMED_ISTREAM.0 as u32 {
            // SAFETY: STGMEDIUM union holds valid `pstm` when tymed == TYMED_ISTREAM.
            let stream_opt = unsafe { (*guard.0.u.pstm).clone() };
            let stream = stream_opt.ok_or("TYMED_ISTREAM returned null IStream")?;
            let mut chunk = vec![0u8; OLE_STREAM_CHUNK];
            loop {
                let mut bytes_read = 0u32;
                // SAFETY: Valid mutable buffer passed to COM ISequentialStream::Read.
                let hr = unsafe {
                    stream.Read(
                        chunk.as_mut_ptr().cast(),
                        chunk.len() as u32,
                        Some(&mut bytes_read),
                    )
                };
                if hr.is_err() {
                    drop(out_file);
                    let _ = fs::remove_file(&staged_path);
                    return Err(format!("IStream::Read failed with HRESULT {:?}", hr));
                }
                if bytes_read == 0 {
                    break;
                }
                let n = bytes_read as usize;
                cumulative_bytes += n as u64;
                file_written += n as u64;
                if cumulative_bytes > max_total_bytes {
                    drop(out_file);
                    let _ = fs::remove_file(&staged_path);
                    return Err("Virtual file stream exceeded max_total_bytes".into());
                }
                group_hasher.update(&chunk[..n]);
                out_file.write_all(&chunk[..n]).map_err(|e| e.to_string())?;
            }
        } else if guard.0.tymed == TYMED_HGLOBAL.0 as u32 {
            // SAFETY: STGMEDIUM union holds valid `hGlobal` when tymed == TYMED_HGLOBAL.
            unsafe {
                let h = guard.0.u.hGlobal;
                let raw_sz = GlobalSize(h) as u64;
                let actual_sz = desc.declared_size.map(|d| d.min(raw_sz)).unwrap_or(raw_sz);
                cumulative_bytes += actual_sz;
                if cumulative_bytes > max_total_bytes {
                    drop(out_file);
                    let _ = fs::remove_file(&staged_path);
                    return Err("Virtual file HGLOBAL exceeded max_total_bytes".into());
                }
                if actual_sz > 0 {
                    let ptr = GlobalLock(h);
                    if ptr.is_null() {
                        drop(out_file);
                        let _ = fs::remove_file(&staged_path);
                        return Err("GlobalLock failed on virtual file HGLOBAL".into());
                    }
                    let slice = std::slice::from_raw_parts(ptr.cast::<u8>(), actual_sz as usize);
                    group_hasher.update(slice);
                    let write_res = out_file.write_all(slice);
                    let _ = GlobalUnlock(h);
                    write_res.map_err(|e| e.to_string())?;
                    file_written = actual_sz;
                }
            }
        } else {
            drop(out_file);
            let _ = fs::remove_file(&staged_path);
            return Err(format!("Unsupported STGMEDIUM tymed: {}", guard.0.tymed));
        }

        out_file.flush().map_err(|e| e.to_string())?;
        drop(out_file);

        if is_video || !is_image_file(&staged_path, &ext, false, true) {
            all_images = false;
        }

        files.push(CapturedFileEntry {
            original_path: format!("virtual://{}", desc.safe_name),
            file_name: desc.safe_name,
            extension: ext,
            is_dir: false,
            is_video,
            file_size: file_written,
            modified_at_ms: now_ms,
            exists: false,
            staged_snapshot_path: Some(staged_path),
        });
    }

    staged_guard.disarmed = true;
    let content_hash = group_hasher.finalize().to_hex().to_string();
    let category = if all_videos {
        ContentCategory::Videos
    } else if all_images {
        ContentCategory::Image
    } else {
        ContentCategory::Files
    };
    let (image_width, image_height, thumb_png) = if category == ContentCategory::Image {
        files
            .iter()
            .find_map(|f| f.staged_snapshot_path.as_deref())
            .and_then(|p| {
                extract_image_file_preview(p, max_total_bytes.min(usize::MAX as u64) as usize)
            })
            .map(|(w, h, t)| (w, h, Some(t)))
            .unwrap_or((0, 0, None))
    } else {
        (0, 0, None)
    };
    let title = if files.len() == 1 {
        format!("{} (virtual file)", files[0].file_name)
    } else {
        format!(
            "{} (+{} virtual files)",
            files[0].file_name,
            files.len() - 1
        )
    };
    let preview = files
        .iter()
        .map(|f| format!("{} ({} B)", f.file_name, f.file_size))
        .collect::<Vec<_>>()
        .join("\n");
    let search_body = files
        .iter()
        .map(|f| f.file_name.as_str())
        .collect::<Vec<_>>()
        .join(" ");

    Ok(CapturedClip {
        content_hash,
        category,
        title,
        text_preview: preview,
        search_body,
        source_app: source_app.to_string(),
        source_url: String::new(),
        clipboard_seq: seq,
        total_byte_size: cumulative_bytes,
        image_width,
        image_height,
        is_sensitive: false,
        cloud_restricted,
        captured_at_ms: now_ms,
        representations: vec![CapturedRepresentation {
            kind: FormatKind::VirtualFiles,
            format_name: "CFSTR_FILEDESCRIPTORW".into(),
            data: Vec::new(),
            thumb_png,
        }],
        files,
    })
}

/// Runs `OleInitialize` + `OleGetClipboard` on a dedicated STA thread with strict `timeout` isolation.
pub fn capture_ole_virtual_files_isolated(
    seq: u32,
    source_app: String,
    cloud_restricted: bool,
    staging_dir: &Path,
    max_total_bytes: u64,
    timeout: Duration,
) -> Result<CapturedClip, String> {
    let staging_owned: PathBuf = staging_dir.to_path_buf();
    let (tx, rx) = mpsc::channel();

    std::thread::Builder::new()
        .name("fluent-clipboard-ole-sta".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let res = (|| -> Result<CapturedClip, String> {
                let _ole = OleApartmentGuard::init()?;
                // SAFETY: OleApartmentGuard ensures STA is active on this worker thread.
                let data_obj = unsafe { OleGetClipboard() }
                    .map_err(|e| format!("OleGetClipboard failed: {e}"))?;
                extract_virtual_files_from_data_object(
                    &data_obj,
                    seq,
                    &source_app,
                    cloud_restricted,
                    &staging_owned,
                    max_total_bytes,
                )
            })();
            let _ = tx.send(res);
        })
        .map_err(|e| format!("Failed spawning STA OLE thread: {e}"))?;

    rx.recv_timeout(timeout)
        .map_err(|_| format!("OLE virtual-file capture timed out after {timeout:?}"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard_win32::GLOBAL_CLIPBOARD_TEST_LOCK;
    use crate::model::PrivacyConfig;
    use crate::storage::{ConnectionMode, VaultStorage};
    use windows::core::{implement, Error, Result as WinResult, BOOL, HRESULT};
    use windows::Win32::Foundation::{DV_E_FORMATETC, E_NOTIMPL, HGLOBAL};
    use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
    use windows::Win32::System::Com::{
        IAdviseSink, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, STGMEDIUM_0,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GMEM_MOVEABLE};

    #[implement(IDataObject)]
    struct MockVirtualFilesDataObject {
        file0_stream_bytes: Vec<u8>,
        file1_hglobal_bytes: Vec<u8>,
    }

    unsafe fn alloc_hglobal_from_slice(bytes: &[u8]) -> HGLOBAL {
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)).unwrap();
        let ptr = GlobalLock(h);
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
        let _ = GlobalUnlock(h);
        h
    }

    impl IDataObject_Impl for MockVirtualFilesDataObject_Impl {
        fn GetData(&self, pformatetcin: *const FORMATETC) -> WinResult<STGMEDIUM> {
            let fmt = unsafe { &*pformatetcin };
            let rf = registered_formats();

            if fmt.cfFormat as u32 == rf.file_group_desc_w {
                let mut buf = Vec::new();
                buf.extend_from_slice(&2u32.to_le_bytes());

                let make_desc = |name: &str, len: usize| -> FILEDESCRIPTORW {
                    let mut fd = FILEDESCRIPTORW {
                        dwFlags: FD_FILESIZE.0 as u32,
                        nFileSizeLow: len as u32,
                        ..Default::default()
                    };
                    for (i, u) in name.encode_utf16().take(259).enumerate() {
                        fd.cFileName[i] = u;
                    }
                    fd
                };

                let fd0 = make_desc(
                    r"..\..\evil_dir\quarterly_report.csv",
                    self.file0_stream_bytes.len(),
                );
                let fd1 = make_desc("summary_note.txt", self.file1_hglobal_bytes.len());

                unsafe {
                    let b0 = std::slice::from_raw_parts(
                        (&fd0 as *const FILEDESCRIPTORW).cast::<u8>(),
                        size_of::<FILEDESCRIPTORW>(),
                    );
                    let b1 = std::slice::from_raw_parts(
                        (&fd1 as *const FILEDESCRIPTORW).cast::<u8>(),
                        size_of::<FILEDESCRIPTORW>(),
                    );
                    buf.extend_from_slice(b0);
                    buf.extend_from_slice(b1);
                    let h = alloc_hglobal_from_slice(&buf);
                    return Ok(STGMEDIUM {
                        tymed: TYMED_HGLOBAL.0 as u32,
                        u: STGMEDIUM_0 { hGlobal: h },
                        pUnkForRelease: std::mem::ManuallyDrop::new(None),
                    });
                }
            }

            if fmt.cfFormat as u32 == rf.file_contents {
                unsafe {
                    if fmt.lindex == 0 {
                        let h = alloc_hglobal_from_slice(&self.file0_stream_bytes);
                        let stream = CreateStreamOnHGlobal(h, true)?;
                        return Ok(STGMEDIUM {
                            tymed: TYMED_ISTREAM.0 as u32,
                            u: STGMEDIUM_0 {
                                pstm: std::mem::ManuallyDrop::new(Some(stream)),
                            },
                            pUnkForRelease: std::mem::ManuallyDrop::new(None),
                        });
                    } else if fmt.lindex == 1 {
                        let h = alloc_hglobal_from_slice(&self.file1_hglobal_bytes);
                        return Ok(STGMEDIUM {
                            tymed: TYMED_HGLOBAL.0 as u32,
                            u: STGMEDIUM_0 { hGlobal: h },
                            pUnkForRelease: std::mem::ManuallyDrop::new(None),
                        });
                    }
                }
            }

            Err(Error::from(HRESULT(DV_E_FORMATETC.0)))
        }

        fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> WinResult<()> {
            Err(Error::from(E_NOTIMPL))
        }
        fn QueryGetData(&self, _: *const FORMATETC) -> HRESULT {
            E_NOTIMPL
        }
        fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, _: *mut FORMATETC) -> HRESULT {
            E_NOTIMPL
        }
        fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> WinResult<()> {
            Err(Error::from(E_NOTIMPL))
        }
        fn EnumFormatEtc(&self, _: u32) -> WinResult<IEnumFORMATETC> {
            Err(Error::from(E_NOTIMPL))
        }
        fn DAdvise(
            &self,
            _: *const FORMATETC,
            _: u32,
            _: windows_core::Ref<'_, IAdviseSink>,
        ) -> WinResult<u32> {
            Err(Error::from(E_NOTIMPL))
        }
        fn DUnadvise(&self, _: u32) -> WinResult<()> {
            Err(Error::from(E_NOTIMPL))
        }
        fn EnumDAdvise(&self) -> WinResult<IEnumSTATDATA> {
            Err(Error::from(E_NOTIMPL))
        }
    }

    #[test]
    fn streams_virtual_files_via_com_idataobject_istream_and_sanitizes_paths() {
        let _guard = GLOBAL_CLIPBOARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join("fluent_clipboard_test_ole_virtual");
        let _ = std::fs::remove_dir_all(&dir);
        let staging = dir.join("staging");
        std::fs::create_dir_all(&staging).unwrap();

        let big_csv: Vec<u8> = (0..150_000).map(|i| b'A' + (i % 26) as u8).collect();
        let note = b"Attached virtual summary from ZIP/Outlook".to_vec();

        let data_obj: IDataObject = MockVirtualFilesDataObject {
            file0_stream_bytes: big_csv.clone(),
            file1_hglobal_bytes: note.clone(),
        }
        .into();

        let clip = extract_virtual_files_from_data_object(
            &data_obj,
            901,
            "OUTLOOK.EXE",
            false,
            &staging,
            10 * 1024 * 1024,
        )
        .expect("should extract virtual files via COM IDataObject");

        assert_eq!(clip.files.len(), 2);
        assert_eq!(clip.files[0].file_name, "quarterly_report.csv");
        assert_eq!(clip.files[1].file_name, "summary_note.txt");
        let p0 = clip.files[0]
            .staged_snapshot_path
            .as_ref()
            .expect("staged path 0");
        let p1 = clip.files[1]
            .staged_snapshot_path
            .as_ref()
            .expect("staged path 1");
        assert_eq!(std::fs::read(p0).unwrap(), big_csv);
        assert_eq!(std::fs::read(p1).unwrap(), note);

        // End-to-end persist into VaultStorage and restore materialized CF_HDROP onto Windows clipboard
        // while preserving the user's live clipboard and tagging OS exclusion markers.
        let _preserve = crate::clipboard_win32::LiveClipboardPreserveGuard::snapshot();
        let vault = VaultStorage::open(&dir.join("vault"), ConnectionMode::OpenOnDemand).unwrap();
        let policy = PrivacyConfig {
            monitoring_enabled: true,
            ..Default::default()
        };
        let item_id = vault
            .ingest_clip(&clip, &policy, true)
            .expect("ingest virtual files");
        let rep = crate::restore::restore_item_to_clipboard_for_test(&vault, item_id, false, None)
            .expect("restore virtual files to CF_HDROP");
        assert!(rep.used_managed_snapshot);
        assert!(rep.restored_formats.contains(&"CF_HDROP".to_string()));

        // Regression test: if file #1 fails budget check, file #0's staged temp file MUST be cleaned up (zero disk leak)
        let fail_staging = dir.join("fail_staging");
        std::fs::create_dir_all(&fail_staging).unwrap();
        let err = extract_virtual_files_from_data_object(
            &data_obj,
            902,
            "OUTLOOK.EXE",
            false,
            &fail_staging,
            150_010, // Allows file0 (150_000 B) but rejects file1 (41 B)
        );
        assert!(
            err.is_err(),
            "Should reject when cumulative size exceeds cap"
        );
        let leaked: Vec<_> = std::fs::read_dir(&fail_staging)
            .unwrap()
            .flatten()
            .collect();
        assert!(
            leaked.is_empty(),
            "Earlier staged files must be cleaned up on mid-batch failure, found: {leaked:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
