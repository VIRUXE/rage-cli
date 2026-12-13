mod common;
use std::{fs, path::Path, process::Command};

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn run(args: &[&str]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_rage")).args(args).env_remove("GTAV_PATH").env("RAGE_NO_UPDATE_CHECK", "1").output().unwrap();
    (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

/// GLB -> (JSON, binary chunk)
fn split(glb: &[u8]) -> (json::JsonValue, Vec<u8>) {
    assert_eq!(&glb[0..4], b"glTF");
    assert_eq!(u32::from_le_bytes(glb[8..12].try_into().unwrap()) as usize, glb.len());
    let jl = u32::from_le_bytes(glb[12..16].try_into().unwrap()) as usize;
    let doc = json::parse(std::str::from_utf8(&glb[20..20 + jl]).unwrap()).unwrap();
    let bl = u32::from_le_bytes(glb[20 + jl..24 + jl].try_into().unwrap()) as usize;
    (doc, glb[28 + jl..28 + jl + bl].to_vec())
}

#[test]
fn loose_dff_becomes_y_up_glb_with_texture_uri() {
    let t = tempfile::tempdir().unwrap();
    let dff = t.path().join("tri.dff");
    fs::write(&dff, common::triangle_dff()).unwrap();
    let out = t.path().join("out");
    let report = t.path().join("report.jsonl");
    let (ok, text) = run(&["resource", "gltf", s(&dff), "-o", s(&out), "--texture-ext", "webp", "--report", s(&report)]);
    assert!(ok, "{text}");
    let glb = fs::read(out.join("tri.glb")).unwrap();
    let (doc, bin) = split(&glb);
    assert_eq!(doc["asset"]["version"], "2.0");
    assert_eq!(doc["images"][0]["uri"], "diffuse.webp");
    assert_eq!(doc["images"][0]["name"], "diffuse");
    let accessor = &doc["accessors"][doc["meshes"][0]["primitives"][0]["attributes"]["POSITION"].as_usize().unwrap()];
    assert_eq!(accessor["count"], 3);
    // the triangle (0,0,0) (1,0,0) (0,1,0) in Z-up becomes (x, z, -y): (0,0,0) (1,0,0) (0,0,-1)
    let view = &doc["bufferViews"][accessor["bufferView"].as_usize().unwrap()];
    let at = view["byteOffset"].as_usize().unwrap();
    let f = |i: usize| f32::from_le_bytes(bin[at + 4 * i..at + 4 * i + 4].try_into().unwrap());
    assert_eq!([f(3), f(4), f(5)], [1., 0., 0.]);
    assert_eq!([f(6), f(7), f(8)], [0., 0., -1.]);
    let line = json::parse(fs::read_to_string(&report).unwrap().lines().next().unwrap()).unwrap();
    assert_eq!(line["triangles"], 1);
    assert_eq!(line["textures"][0], "diffuse");
}

#[test]
fn archive_entries_are_selected_by_list_and_pattern() {
    let t = tempfile::tempdir().unwrap();
    let input = t.path().join("input");
    fs::create_dir(&input).unwrap();
    fs::write(input.join("tri.dff"), common::triangle_dff()).unwrap();
    let img = t.path().join("models.img");
    let (ok, text) = run(&["create", s(&input), "-o", s(&img), "--format", "img2"]);
    assert!(ok, "{text}");
    let out = t.path().join("out");
    let (ok, text) = run(&["resource", "gltf", s(&img), "-o", s(&out)]);
    assert!(ok, "{text}");
    assert!(out.join("tri.glb").exists());
    let list = t.path().join("names.txt");
    fs::write(&list, "other\n").unwrap();
    let out2 = t.path().join("out2");
    let (ok, _) = run(&["resource", "gltf", s(&img), "-o", s(&out2), "--list", s(&list)]);
    assert!(!ok, "nothing selected must fail");
    fs::write(&list, "TRI.dff\n").unwrap();
    let (ok, text) = run(&["resource", "gltf", s(&img), "-o", s(&out2), "--list", s(&list)]);
    assert!(ok, "{text}");
    assert!(out2.join("tri.glb").exists());
}

#[test]
fn a_file_that_is_not_a_dff_is_reported() {
    let t = tempfile::tempdir().unwrap();
    let bad = t.path().join("bad.dff");
    fs::write(&bad, b"not a model").unwrap();
    let (ok, text) = run(&["resource", "gltf", s(&bad), "-o", s(&t.path().join("out"))]);
    assert!(!ok, "{text}");
    assert!(text.contains("failed: bad"), "{text}");
}
