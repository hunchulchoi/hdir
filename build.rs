//! Build script: on Windows MSVC builds with the `gui` feature enabled, compile
//! `assets/hdir.ico` into a Win32 `.res` resource and link it into `hdir-gui.exe`
//! so Explorer, taskbar pinning, and shortcuts show the `hdir` app icon.
//!
//! Generating the `.res` binary directly in Rust avoids extra build dependencies
//! and does not depend on `rc.exe` being on `PATH`.

use std::env;
use std::fs;
use std::path::PathBuf;

const ICON_PATH: &str = "assets/hdir.ico";
const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RES_MEMORY_FLAGS: u16 = 0x0030; // MOVEABLE | PURE
const RES_LANG_EN_US: u16 = 0x0409;

fn main() {
    println!("cargo:rerun-if-changed={ICON_PATH}");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let gui_enabled = env::var_os("CARGO_FEATURE_GUI").is_some();

    if target_os != "windows" || target_env != "msvc" || !gui_enabled {
        return;
    }

    let ico = fs::read(ICON_PATH).expect("assets/hdir.ico must exist for Windows GUI build");
    let res = build_ico_res(&ico).expect("assets/hdir.ico must be a valid .ico file");

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR is set by Cargo"));
    let res_path = out_dir.join("hdir-gui.res");
    fs::write(&res_path, res).expect("failed to write hdir-gui.res");

    // Link the icon resource only into the GUI binary (`hdir-gui.exe`).
    println!("cargo:rustc-link-arg-bin=hdir-gui={}", res_path.display());
}

/// Convert a standard `.ico` file into a 32-bit Win32 `.res` binary containing
/// one `RT_ICON` resource per image and one `RT_GROUP_ICON` (ID 1) directory.
fn build_ico_res(ico: &[u8]) -> Result<Vec<u8>, String> {
    if ico.len() < 6 {
        return Err("ICO header too short".into());
    }
    let reserved = u16::from_le_bytes([ico[0], ico[1]]);
    let ico_type = u16::from_le_bytes([ico[2], ico[3]]);
    let count = usize::from(u16::from_le_bytes([ico[4], ico[5]]));
    if reserved != 0 || ico_type != 1 || count == 0 {
        return Err("invalid ICO header".into());
    }
    let dir_end = 6usize
        .checked_add(count.checked_mul(16).ok_or("ICO count overflow")?)
        .ok_or("ICO directory overflow")?;
    if ico.len() < dir_end {
        return Err("truncated ICO directory".into());
    }

    let mut res = Vec::new();
    // Standard 32-byte empty header identifying a 32-bit .res file.
    write_res_record(&mut res, 0, 0, 0, 0, &[]);

    let mut group = Vec::with_capacity(6 + count * 14);
    group.extend_from_slice(&0u16.to_le_bytes()); // idReserved
    group.extend_from_slice(&1u16.to_le_bytes()); // idType = ICO
    group.extend_from_slice(&(count as u16).to_le_bytes());

    for i in 0..count {
        let entry = &ico[6 + i * 16..6 + (i + 1) * 16];
        let size = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]) as usize;
        let offset = u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]) as usize;
        let end = offset
            .checked_add(size)
            .ok_or("ICO entry offset overflow")?;
        let data = ico.get(offset..end).ok_or("ICO entry out of bounds")?;

        let icon_id = (i + 1) as u16;
        write_res_record(
            &mut res,
            RT_ICON,
            icon_id,
            RES_MEMORY_FLAGS,
            RES_LANG_EN_US,
            data,
        );

        // GRPICONDIRENTRY: first 12 bytes match ICONDIRENTRY, followed by 2-byte nId.
        group.extend_from_slice(&entry[0..12]);
        group.extend_from_slice(&icon_id.to_le_bytes());
    }

    write_res_record(
        &mut res,
        RT_GROUP_ICON,
        1,
        RES_MEMORY_FLAGS,
        RES_LANG_EN_US,
        &group,
    );

    Ok(res)
}

fn write_res_record(
    out: &mut Vec<u8>,
    res_type: u16,
    res_id: u16,
    memory_flags: u16,
    lang_id: u16,
    data: &[u8],
) {
    out.extend_from_slice(&(data.len() as u32).to_le_bytes()); // DataSize
    out.extend_from_slice(&32u32.to_le_bytes()); // HeaderSize (ordinal type + ordinal name)
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&res_type.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&res_id.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    out.extend_from_slice(&memory_flags.to_le_bytes());
    out.extend_from_slice(&lang_id.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // Version
    out.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    out.extend_from_slice(data);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}
