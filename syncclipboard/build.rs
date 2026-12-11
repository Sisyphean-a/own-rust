#[cfg(feature = "gui")]
#[path = "src/client/desktop/icon.rs"]
mod icon;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(feature = "gui")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=src/client/desktop/icon.rs");
        println!("cargo:rerun-if-changed=windows-gui.manifest");
        embed_gui_resources()?;
    }
    Ok(())
}

#[cfg(feature = "gui")]
fn embed_gui_resources() -> Result<(), Box<dyn std::error::Error>> {
    use std::{env, fs, path::PathBuf};

    const SIZES: [usize; 9] = [16, 20, 24, 32, 40, 48, 64, 128, 256];
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo 未提供 OUT_DIR"));
    let mut frames = Vec::new();
    for size in SIZES {
        let mut png = Vec::new();
        let mut encoder = png::Encoder::new(&mut png, size as u32, size as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()?
            .write_image_data(&icon::rgba(size))?;
        frames.push(png);
    }

    // ICO 目录中每帧占 16 字节，尺寸字段的 0 代表 256 像素。
    let mut ico = vec![0, 0, 1, 0];
    ico.extend_from_slice(&(SIZES.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * SIZES.len() as u32;
    for (size, frame) in SIZES.into_iter().zip(&frames) {
        let size = size as u8;
        let length = frame.len() as u32;
        ico.extend_from_slice(&[size, size, 0, 0, 1, 0, 32, 0]);
        ico.extend_from_slice(&length.to_le_bytes());
        ico.extend_from_slice(&offset.to_le_bytes());
        offset += length;
    }
    for frame in &frames {
        ico.extend_from_slice(frame);
    }
    fs::write(out_dir.join("syncclipboard.ico"), ico)?;

    let rc = out_dir.join("syncclipboard.rc");
    fs::write(
        out_dir.join("syncclipboard.manifest"),
        include_str!("windows-gui.manifest"),
    )?;
    fs::write(
        &rc,
        "1 ICON \"syncclipboard.ico\"\n1 24 \"syncclipboard.manifest\"\n",
    )?;
    embed_resource::compile_for(
        &rc,
        ["syncclipboard-gui"],
        embed_resource::ParamsIncludeDirs([out_dir]),
    )
    .manifest_required()?;
    Ok(())
}
