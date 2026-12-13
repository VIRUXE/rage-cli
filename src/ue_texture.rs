//! Cooked Unreal Engine 4 `Texture2D` assets (`.uasset` + `.uexp`, with the
//! large mips in a `.ubulk` beside them), as `rage pak extract` writes them out
//! of the Definitive Edition trilogy's pak. The first platform data is read and
//! handed to the DDS reader, so the result is an ordinary texture.
use anyhow::{bail, ensure, Context, Result};
use rage_formats::{parse_dds, YtdTexture};
use std::path::Path;

fn i32_at(b: &[u8], at: usize) -> Result<i32> {
    Ok(i32::from_le_bytes(b.get(at..at + 4).context("truncated Texture2D")?.try_into()?))
}

/// Reads the texture at `path` (its `.uasset` or `.uexp`), every mip included.
pub fn read(path: &Path) -> Result<YtdTexture> {
    let uasset = path.with_extension("uasset");
    if uasset.is_file() {
        let header = std::fs::read(&uasset).with_context(|| format!("failed to read {}", uasset.display()))?;
        ensure!(header.windows(9).any(|w| w == b"Texture2D"), "{} is not a Texture2D asset", uasset.display());
    }
    let uexp_path = path.with_extension("uexp");
    let uexp = std::fs::read(&uexp_path).with_context(|| format!("failed to read {}", uexp_path.display()))?;
    let bulk_path = path.with_extension("ubulk");
    let bulk = if bulk_path.is_file() { Some(std::fs::read(&bulk_path)?) } else { None };
    to_dds(&uexp, bulk.as_deref()).and_then(|dds| parse_dds(&dds)).with_context(|| format!("{}", uexp_path.display()))
}

/// The first platform data of a Texture2D export as a DDS file. Its pixel
/// format is an FString `PF_*` right after SizeX, SizeY and the packed slice
/// count; the mip table follows: per mip a cooked flag, bulk data (flags, element
/// count, size on disk, offset, the payload itself when inline) and its size.
pub fn to_dds(uexp: &[u8], bulk: Option<&[u8]>) -> Result<Vec<u8>> {
    let at = uexp.windows(3).position(|w| w == b"PF_").context("no pixel format: not a cooked Texture2D")?;
    ensure!(at >= 16, "truncated Texture2D");
    let len = i32_at(uexp, at - 4)? as usize;
    let name = uexp.get(at..at + len).context("truncated pixel format")?;
    ensure!(name.last() == Some(&0), "malformed pixel format name");
    let format = std::str::from_utf8(&name[..len - 1])?;
    let mut p = at + len + 4; // FirstMipToSerialize
    let count = i32_at(uexp, p)?;
    ensure!((1..=16).contains(&count), "unexpected mip count {count}");
    p += 4;
    let mut chain = Vec::new();
    let mut top = (0, 0);
    for level in 0..count {
        let flags = i32_at(uexp, p + 4)? as u32;
        p += 8;
        let (size, wide) = if flags & 0x2000 != 0 {
            (u64::from_le_bytes(uexp.get(p + 8..p + 16).context("truncated mip")?.try_into()?) as usize, 16)
        } else {
            (i32_at(uexp, p + 4)? as usize, 8)
        };
        p += wide;
        let offset = u64::from_le_bytes(uexp.get(p..p + 8).context("truncated mip")?.try_into()?) as usize;
        p += 8;
        let data = if flags & 0x40 != 0 {
            let inline = uexp.get(p..p + size).context("inline mip outside the export")?;
            p += size;
            inline
        } else if flags & 0x100 != 0 {
            bulk.context("mip data is in a .ubulk that was not found")?
                .get(offset..offset + size)
                .context("mip outside the .ubulk")?
        } else {
            bail!("mip {level} has an unsupported bulk data layout (flags 0x{flags:X})");
        };
        if level == 0 {
            top = (i32_at(uexp, p)? as u32, i32_at(uexp, p + 4)? as u32);
        }
        p += 12;
        chain.extend_from_slice(data);
    }
    // DDS_PIXELFORMAT: flags, FourCC, bit count, R/G/B/A masks.
    let pf: [u32; 7] = match format {
        "PF_DXT1" => [0x4, u32::from_le_bytes(*b"DXT1"), 0, 0, 0, 0, 0],
        "PF_DXT3" => [0x4, u32::from_le_bytes(*b"DXT3"), 0, 0, 0, 0, 0],
        "PF_DXT5" => [0x4, u32::from_le_bytes(*b"DXT5"), 0, 0, 0, 0, 0],
        "PF_B8G8R8A8" => [0x41, 0, 32, 0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000],
        other => bail!("pixel format {other} is not supported"),
    };
    let mut dds = Vec::with_capacity(128 + chain.len());
    dds.extend_from_slice(b"DDS ");
    for v in [124u32, 0x1 | 0x2 | 0x4 | 0x1000 | 0x20000, top.1, top.0, 0, 0, count as u32] {
        dds.extend_from_slice(&v.to_le_bytes());
    }
    dds.resize(dds.len() + 44, 0); // reserved
    dds.extend_from_slice(&32u32.to_le_bytes());
    for v in pf {
        dds.extend_from_slice(&v.to_le_bytes());
    }
    for v in [0x1000u32 | 0x8 | 0x400000, 0, 0, 0, 0] {
        dds.extend_from_slice(&v.to_le_bytes());
    }
    dds.extend_from_slice(&chain);
    Ok(dds)
}
