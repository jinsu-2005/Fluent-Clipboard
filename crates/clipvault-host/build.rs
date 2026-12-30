//! Embeds `assets/clipvault.ico` as Win32 icon resource ID 1 directly into `clipvault.exe`
//! using a pure-Rust Win32 `.res` writer (zero external RC/windres dependency).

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

fn append_res_entry(out: &mut Vec<u8>, res_type: u16, res_id: u16, data: &[u8]) {
    let header_size: u32 = 32; // Fixed size for numeric type + numeric name resource header
    push_u32(out, data.len() as u32); // DataSize
    push_u32(out, header_size); // HeaderSize
    push_u16(out, 0xFFFF); // Numeric TYPE marker
    push_u16(out, res_type);
    push_u16(out, 0xFFFF); // Numeric NAME marker
    push_u16(out, res_id);
    push_u32(out, 0); // DataVersion
    push_u16(out, 0x1030); // MemoryFlags (MOVEABLE | PURE | DISCARDABLE)
    push_u16(out, 0x0409); // LanguageId (en-US)
    push_u32(out, 0); // Version
    push_u32(out, 0); // Characteristics
    out.extend_from_slice(data);
    pad4(out);
}

fn write_icon_res(ico_path: &Path, res_path: &Path) -> Result<(), String> {
    let ico = fs::read(ico_path).map_err(|e| format!("read {}: {e}", ico_path.display()))?;
    if ico.len() < 6 {
        return Err("ICO too short".into());
    }
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    if count == 0 || ico.len() < 6 + count * 16 {
        return Err("Invalid ICO directory".into());
    }

    let mut res = Vec::with_capacity(ico.len() + 512);
    // Standard 32-byte Win32 .res empty header
    append_res_entry(&mut res, 0, 0, &[]);

    let mut grp = Vec::with_capacity(6 + count * 14);
    push_u16(&mut grp, 0); // Reserved
    push_u16(&mut grp, 1); // Type = Icon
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
        ); // RT_ICON = 3

        // GRPICONDIRENTRY (14 bytes)
        grp.extend_from_slice(&ico[base..base + 12]);
        push_u16(&mut grp, icon_id);
    }

    // RT_GROUP_ICON = 14, Resource ID = 1
    append_res_entry(&mut res, 14, 1, &grp);

    fs::write(res_path, res).map_err(|e| format!("write {}: {e}", res_path.display()))
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let ico_path = manifest_dir.join("../../assets/clipvault.ico");
    println!("cargo:rerun-if-changed={}", ico_path.display());

    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") && ico_path.exists() {
        let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
        let res_path = out_dir.join("clipvault_icon.res");
        if write_icon_res(&ico_path, &res_path).is_ok() {
            println!("cargo:rustc-link-arg-bin=clipvault={}", res_path.display());
        }
    }
}
