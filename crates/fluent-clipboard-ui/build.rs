//! Compiles `ui/app.slint` with bundled gettext translations (`translations/`)
//! and embeds `assets/fluent-clipboard.ico` + Win32 `VS_VERSIONINFO` (`FileDescription = "Fluent Clipboard"`)
//! into `fluent-clipboard-ui.exe` so Windows Task Manager displays `Fluent Clipboard`.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn push_u16(buf: &mut Vec<u8>, v: u16) {
    buf.extend_from_slice(&v.to_le_bytes());
}

fn push_u32(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_le_bytes());
}

fn pad4(buf: &mut Vec<u8>) {
    while !buf.len().is_multiple_of(4) {
        buf.push(0);
    }
}

fn push_utf16z(buf: &mut Vec<u8>, s: &str) {
    for u in s.encode_utf16() {
        push_u16(buf, u);
    }
    push_u16(buf, 0);
}

fn build_ver_block(
    key: &str,
    w_type: u16,
    value: &[u8],
    value_len_field: u16,
    children: &[Vec<u8>],
) -> Vec<u8> {
    let mut b = Vec::with_capacity(64 + value.len());
    push_u16(&mut b, 0);
    push_u16(&mut b, value_len_field);
    push_u16(&mut b, w_type);
    push_utf16z(&mut b, key);
    if !value.is_empty() {
        pad4(&mut b);
        b.extend_from_slice(value);
    }
    for child in children {
        pad4(&mut b);
        b.extend_from_slice(child);
    }
    let len = b.len() as u16;
    b[0..2].copy_from_slice(&len.to_le_bytes());
    b
}

fn build_string_entry(key: &str, val: &str) -> Vec<u8> {
    let mut vbytes = Vec::with_capacity((val.len() + 1) * 2);
    push_utf16z(&mut vbytes, val);
    let words = (vbytes.len() / 2) as u16;
    build_ver_block(key, 1, &vbytes, words, &[])
}

fn parse_version_quad(ver: &str) -> (u16, u16, u16, u16) {
    let mut it = ver.split('.');
    let major = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let minor = it.next().and_then(|s| s.parse().ok()).unwrap_or(1);
    let patch = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let build = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    (major, minor, patch, build)
}

fn build_version_info_bytes(
    ver: &str,
    file_desc: &str,
    internal_name: &str,
    original_filename: &str,
) -> Vec<u8> {
    let (maj, min, pat, bld) = parse_version_quad(ver);
    let ver_str = format!("{maj}.{min}.{pat}.{bld}");

    let mut fixed = Vec::with_capacity(52);
    push_u32(&mut fixed, 0xFEEF_04BD);
    push_u32(&mut fixed, 0x0001_0000);
    push_u32(&mut fixed, ((maj as u32) << 16) | (min as u32));
    push_u32(&mut fixed, ((pat as u32) << 16) | (bld as u32));
    push_u32(&mut fixed, ((maj as u32) << 16) | (min as u32));
    push_u32(&mut fixed, ((pat as u32) << 16) | (bld as u32));
    push_u32(&mut fixed, 0x0000_003F);
    push_u32(&mut fixed, 0);
    push_u32(&mut fixed, 0x0004_0004);
    push_u32(&mut fixed, 0x0000_0001);
    push_u32(&mut fixed, 0);
    push_u32(&mut fixed, 0);
    push_u32(&mut fixed, 0);

    let strings = vec![
        build_string_entry("CompanyName", "Jinsu J"),
        build_string_entry("FileDescription", file_desc),
        build_string_entry("FileVersion", &ver_str),
        build_string_entry("InternalName", internal_name),
        build_string_entry("LegalCopyright", "Copyright (c) 2026 Jinsu J"),
        build_string_entry("OriginalFilename", original_filename),
        build_string_entry("ProductName", "Fluent Clipboard"),
        build_string_entry("ProductVersion", &ver_str),
    ];
    let string_table = build_ver_block("040904B0", 1, &[], 0, &strings);
    let string_file_info = build_ver_block("StringFileInfo", 1, &[], 0, &[string_table]);

    let translation_val = [0x09u8, 0x04, 0xB0, 0x04];
    let var_entry = build_ver_block("Translation", 0, &translation_val, 4, &[]);
    let var_file_info = build_ver_block("VarFileInfo", 1, &[], 0, &[var_entry]);

    build_ver_block(
        "VS_VERSION_INFO",
        0,
        &fixed,
        fixed.len() as u16,
        &[string_file_info, var_file_info],
    )
}

fn append_res_entry(out: &mut Vec<u8>, res_type: u16, res_id: u16, data: &[u8]) {
    let header_size: u32 = 32;
    push_u32(out, data.len() as u32);
    push_u32(out, header_size);
    push_u16(out, 0xFFFF);
    push_u16(out, res_type);
    push_u16(out, 0xFFFF);
    push_u16(out, res_id);
    push_u32(out, 0);
    push_u16(out, 0x1030);
    push_u16(out, 0x0409);
    push_u32(out, 0);
    push_u32(out, 0);
    out.extend_from_slice(data);
    pad4(out);
}

fn write_win32_res(ico_path: &Path, res_path: &Path, ver: &str) -> Result<(), String> {
    let ico = fs::read(ico_path).map_err(|e| format!("read {}: {e}", ico_path.display()))?;
    if ico.len() < 6 {
        return Err("ICO too short".into());
    }
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    if count == 0 || ico.len() < 6 + count * 16 {
        return Err("Invalid ICO directory".into());
    }

    let mut res = Vec::with_capacity(ico.len() + 2048);
    append_res_entry(&mut res, 0, 0, &[]);

    let mut grp = Vec::with_capacity(6 + count * 14);
    push_u16(&mut grp, 0);
    push_u16(&mut grp, 1);
    push_u16(&mut grp, count as u16);

    for idx in 0..count {
        let base = 6 + idx * 16;
        let bytes_in_res =
            u32::from_le_bytes([ico[base + 8], ico[base + 9], ico[base + 10], ico[base + 11]])
                as usize;
        let img_offset = u32::from_le_bytes([
            ico[base + 12],
            ico[base + 13],
            ico[base + 14],
            ico[base + 15],
        ]) as usize;
        if img_offset + bytes_in_res > ico.len() {
            return Err(format!("ICO frame {idx} out of bounds"));
        }
        let icon_id = (idx + 1) as u16;
        append_res_entry(
            &mut res,
            3,
            icon_id,
            &ico[img_offset..img_offset + bytes_in_res],
        );
        grp.extend_from_slice(&ico[base..base + 12]);
        push_u16(&mut grp, icon_id);
    }

    append_res_entry(&mut res, 14, 1, &grp);

    // RT_VERSION = 16, Resource ID = 1
    let ver_bytes = build_version_info_bytes(
        ver,
        "Fluent Clipboard",
        "fluent-clipboard-ui",
        "fluent-clipboard-ui.exe",
    );
    append_res_entry(&mut res, 16, 1, &ver_bytes);

    fs::write(res_path, res).map_err(|e| format!("write {}: {e}", res_path.display()))
}

fn main() {
    println!("cargo:rerun-if-changed=translations");
    let config =
        slint_build::CompilerConfiguration::new().with_bundled_translations("translations");
    slint_build::compile_with_config("ui/app.slint", config)
        .expect("Failed to compile Fluent Clipboard Slint UI");

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let ico_path = manifest_dir.join("../../assets/fluent-clipboard.ico");
    println!("cargo:rerun-if-changed={}", ico_path.display());

    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") && ico_path.exists() {
        let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
        let res_path = out_dir.join("fluent_clipboard_ui.res");
        let ver = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "1.0.0".into());
        if write_win32_res(&ico_path, &res_path, &ver).is_ok() {
            println!(
                "cargo:rustc-link-arg-bin=fluent-clipboard-ui={}",
                res_path.display()
            );
        }
    }
}
