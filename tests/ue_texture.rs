use rage_formats::{
    TextureFormat, YtdTexture,
    renderware::{Game, txd::Txd},
};
use std::{fs, path::Path, process::Command};

fn run(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_rage"))
        .args(args)
        .env_remove("GTAV_PATH")
        .env("RAGE_NO_UPDATE_CHECK", "1")
        .output()
        .unwrap()
}
fn ok(args: &[&str]) {
    let out = run(args);
    assert!(out.status.success(), "{args:?}: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
}
fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

/// A cooked Texture2D export as Unreal 4.2x writes it: tagged properties, then
/// the platform data with each mip either in the .ubulk or inline.
fn texture2d(format: &str, mips: &[(u32, u32, Vec<u8>, bool)]) -> (Vec<u8>, Vec<u8>) {
    let (mut uexp, mut ubulk) = (vec![0xAB; 37], Vec::new());
    let (w, h) = (mips[0].0, mips[0].1);
    for v in [w, h, 1] {
        uexp.extend_from_slice(&v.to_le_bytes());
    }
    let name = format!("{format}\0");
    uexp.extend_from_slice(&(name.len() as i32).to_le_bytes());
    uexp.extend_from_slice(name.as_bytes());
    uexp.extend_from_slice(&0i32.to_le_bytes());
    uexp.extend_from_slice(&(mips.len() as i32).to_le_bytes());
    for (mw, mh, data, in_bulk) in mips {
        uexp.extend_from_slice(&1i32.to_le_bytes());
        uexp.extend_from_slice(&(if *in_bulk { 0x10501u32 } else { 0x48 }).to_le_bytes());
        uexp.extend_from_slice(&(data.len() as i32).to_le_bytes());
        uexp.extend_from_slice(&(data.len() as i32).to_le_bytes());
        uexp.extend_from_slice(&(if *in_bulk { ubulk.len() as i64 } else { 0 }).to_le_bytes());
        if *in_bulk {
            ubulk.extend_from_slice(data);
        } else {
            uexp.extend_from_slice(data);
        }
        for v in [*mw, *mh, 1] {
            uexp.extend_from_slice(&v.to_le_bytes());
        }
    }
    uexp.extend_from_slice(&[0; 12]);
    (uexp, ubulk)
}

fn write_asset(dir: &Path, stem: &str, uexp: &[u8], ubulk: &[u8]) -> std::path::PathBuf {
    let asset = dir.join(format!("{stem}.uasset"));
    fs::write(&asset, b"\xC1\x83\x2A\x9E....Texture2D....").unwrap();
    fs::write(dir.join(format!("{stem}.uexp")), uexp).unwrap();
    if !ubulk.is_empty() {
        fs::write(dir.join(format!("{stem}.ubulk")), ubulk).unwrap();
    }
    asset
}

#[test]
fn dxt1_texture2d_becomes_an_opaque_txd_entry_with_every_mip() {
    let t = tempfile::tempdir().unwrap();
    let top: Vec<u8> = (0..32).map(|i| i as u8).collect();
    let (uexp, ubulk) = texture2d(
        "PF_DXT1",
        &[(8, 8, top.clone(), true), (4, 4, vec![1; 8], false), (2, 2, vec![2; 8], false), (1, 1, vec![3; 8], false)],
    );
    let asset = write_asset(t.path(), "wall", &uexp, &ubulk);
    let out = t.path().join("out.txd");
    ok(&["textures", "build", s(&asset), "--game", "sa", "-o", s(&out)]);
    let txd = Txd::parse(&fs::read(&out).unwrap()).unwrap();
    let tex = &txd.native_textures[0];
    assert_eq!((tex.name.as_str(), tex.width, tex.height, tex.mips.len()), ("wall", 8, 8, 4));
    assert_eq!(tex.block_format(), Some(TextureFormat::DXT1));
    assert!(!tex.has_alpha(), "Unreal DXT1 has no alpha");
    assert_eq!(tex.mips[0], top);
    assert_eq!(tex.mips[1], vec![1; 8]);
}

#[test]
fn bgra_texture2d_replaces_a_dictionary_entry() {
    let t = tempfile::tempdir().unwrap();
    let keep = YtdTexture {
        name: "keep".into(),
        name_hash: 0,
        width: 2,
        height: 2,
        depth: 1,
        format: TextureFormat::A8B8G8R8,
        levels: 1,
        stride: 8,
        pixel_data: [9, 9, 9, 255].repeat(4),
    };
    let mut sign = keep.clone();
    sign.name = "sign".into();
    let source = t.path().join("source.txd");
    fs::write(&source, Txd::from_textures(vec![keep, sign], Game::SanAndreas).unwrap().build().unwrap()).unwrap();
    // B, G, R, A per pixel: pure red at half alpha.
    let (uexp, _) = texture2d("PF_B8G8R8A8", &[(2, 2, [0, 0, 255, 128].repeat(4), false), (1, 1, vec![0, 0, 255, 128], false)]);
    let asset = write_asset(t.path(), "sign", &uexp, &[]);
    let out = t.path().join("out.txd");
    ok(&["textures", "build", s(&asset), "--from", s(&source), "-o", s(&out)]);
    let txd = Txd::parse(&fs::read(&out).unwrap()).unwrap();
    let i = txd.native_textures.iter().position(|t| t.name == "sign").unwrap();
    assert_eq!(txd.decode_mip(i, 0).unwrap(), [255, 0, 0, 128].repeat(4));
    assert_eq!(txd.native_textures[i].mips.len(), 2);
    let k = txd.native_textures.iter().position(|t| t.name == "keep").unwrap();
    assert_eq!(txd.decode_mip(k, 0).unwrap(), [9, 9, 9, 255].repeat(4));
}

#[test]
fn unsupported_pixel_format_is_refused() {
    let t = tempfile::tempdir().unwrap();
    let (uexp, _) = texture2d("PF_BC5", &[(4, 4, vec![0; 16], false)]);
    let asset = write_asset(t.path(), "normal", &uexp, &[]);
    let out = t.path().join("out.txd");
    let result = run(&["textures", "build", s(&asset), "--game", "sa", "-o", s(&out)]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("PF_BC5"), "{}", String::from_utf8_lossy(&result.stderr));
}
