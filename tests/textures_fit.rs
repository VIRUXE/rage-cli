//! `rage textures build --max-scale / --max-size / --match-alpha`; synthetic data only.

use rage_formats::image::{Rgba, RgbaImage};
use rage_formats::renderware::{txd::Txd, Game};
use rage_formats::{encode_texture, EncodeFormat, TextureFormat, YtdTexture};
use std::{fs, path::Path, process::Command};

fn ok(args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_rage")).args(args).env("RAGE_NO_UPDATE_CHECK", "1").output().unwrap();
    assert!(out.status.success(), "{args:?}: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

/// A gradient; `cut` makes the left half see-through.
fn image(w: u32, h: u32, cut: bool) -> RgbaImage {
    RgbaImage::from_fn(w, h, |x, y| {
        let a = if cut && x < w / 2 { 0 } else { 255 };
        Rgba([(x * 255 / w) as u8, (y * 255 / h) as u8, 90, a])
    })
}

fn texture(name: &str, img: &RgbaImage, format: EncodeFormat) -> YtdTexture {
    encode_texture(name, img.as_raw(), img.width(), img.height(), format, None).unwrap()
}

fn dictionary(dir: &Path, textures: Vec<YtdTexture>) -> std::path::PathBuf {
    let path = dir.join("source.txd");
    fs::write(&path, Txd::from_textures(textures, Game::SanAndreas).unwrap().build().unwrap()).unwrap();
    path
}

fn entry(txd: &Txd, name: &str) -> usize {
    txd.native_textures.iter().position(|t| t.name == name).unwrap()
}

#[test]
fn replacements_keep_to_a_multiple_of_the_entry_and_inputs_to_a_size() {
    let t = tempfile::tempdir().unwrap();
    let source = dictionary(t.path(), vec![texture("wall", &image(8, 8, false), EncodeFormat::Bc1)]);
    image(64, 64, false).save(t.path().join("wall.png")).unwrap();
    image(32, 16, false).save(t.path().join("extra.png")).unwrap();
    let out = t.path().join("out.txd");
    ok(&["textures", "build", s(&t.path().join("wall.png")), s(&t.path().join("extra.png")), "--from", s(&source),
         "--max-scale", "2", "--max-size", "8", "-o", s(&out)]);
    let txd = Txd::parse(&fs::read(&out).unwrap()).unwrap();
    let wall = &txd.native_textures[entry(&txd, "wall")];
    // --max-size 8 is the tighter of the two for the wall as well
    assert_eq!((wall.width, wall.height), (8, 8));
    let extra = &txd.native_textures[entry(&txd, "extra")];
    assert_eq!((extra.width, extra.height, extra.mips.len()), (8, 4, 1));

    let out = t.path().join("scaled.txd");
    ok(&["textures", "build", s(&t.path().join("wall.png")), "--from", s(&source), "--max-scale", "2", "-o", s(&out)]);
    let txd = Txd::parse(&fs::read(&out).unwrap()).unwrap();
    let wall = &txd.native_textures[entry(&txd, "wall")];
    // 64 -> 16 by dropping the two top levels of 64, 32, 16, 8, 4
    assert_eq!((wall.width, wall.height, wall.mips.len()), (16, 16, 3));
}

#[test]
fn an_opaque_entry_stays_opaque_with_the_same_colours() {
    let t = tempfile::tempdir().unwrap();
    let source = dictionary(t.path(), vec![texture("glass", &image(8, 8, false), EncodeFormat::Bc1)]);
    let input = image(16, 16, true);
    input.save(t.path().join("glass.png")).unwrap();
    let out = t.path().join("out.txd");
    ok(&["textures", "build", s(&t.path().join("glass.png")), "--from", s(&source), "--match-alpha", "-o", s(&out)]);
    let txd = Txd::parse(&fs::read(&out).unwrap()).unwrap();
    let i = entry(&txd, "glass");
    let glass = &txd.native_textures[i];
    assert_eq!(glass.block_format(), Some(TextureFormat::DXT1));
    assert!(!glass.has_alpha());
    // the colours BC3 gave the input, every texel
    let bc3 = Txd::from_textures(vec![texture("glass", &input, EncodeFormat::Bc3)], Game::SanAndreas).unwrap();
    let want: Vec<u8> = bc3.decode_mip(0, 0).unwrap().chunks(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
    let got: Vec<u8> = txd.decode_mip(i, 0).unwrap().chunks(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
    assert_eq!(got, want);
}

#[test]
fn a_see_through_entry_lends_its_alpha_to_an_opaque_input() {
    let t = tempfile::tempdir().unwrap();
    let source = dictionary(t.path(), vec![texture("leaf", &image(8, 8, true), EncodeFormat::Bc3)]);
    image(16, 16, false).save(t.path().join("leaf.png")).unwrap();
    let out = t.path().join("out.txd");
    ok(&["textures", "build", s(&t.path().join("leaf.png")), "--from", s(&source), "--match-alpha", "-o", s(&out)]);
    let txd = Txd::parse(&fs::read(&out).unwrap()).unwrap();
    let i = entry(&txd, "leaf");
    assert!(txd.native_textures[i].has_alpha());
    assert_eq!(txd.native_textures[i].width, 16);
    let px = txd.decode_mip(i, 0).unwrap();
    let alpha = |x: usize, y: usize| px[(y * 16 + x) * 4 + 3];
    assert_eq!((alpha(1, 8), alpha(14, 8)), (0, 255));
}

#[test]
fn a_resized_texture_keeps_only_mips_made_of_whole_blocks() {
    // 64x56 at one level resized to 32x28: halving 28 leaves 14, which is no whole number of 4x4 blocks
    let t = tempfile::tempdir().unwrap();
    image(64, 56, false).save(t.path().join("odd.png")).unwrap();
    let out = t.path().join("out.txd");
    ok(&["textures", "build", s(&t.path().join("odd.png")), "--game", "sa", "--mips", "1", "--format", "bc1", "--max-size", "32", "-o", s(&out)]);
    let txd = Txd::parse(&fs::read(&out).unwrap()).unwrap();
    let odd = &txd.native_textures[entry(&txd, "odd")];
    assert_eq!((odd.width, odd.height, odd.mips.len()), (32, 28, 1));
}
