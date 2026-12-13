//! `rage ide` / `rage ipl` on synthetic files; needs no game install.

use std::{fs, path::Path, process::Command};

fn ok(args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_rage")).args(args).env("RAGE_NO_UPDATE_CHECK", "1").output().unwrap();
    assert!(out.status.success(), "{args:?}: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

/// A game folder whose gta.dat loads one IDE and one IPL, its paths in another case than the files'.
fn game(dir: &Path) {
    fs::create_dir_all(dir.join("data/maps/town")).unwrap();
    fs::write(dir.join("data/default.dat"), "# nothing here\n").unwrap();
    fs::write(dir.join("data/gta.dat"), "IDE DATA\\MAPS\\TOWN\\Town.ide\nIPL DATA\\MAPS\\TOWN\\Town.ipl # placed\n").unwrap();
    fs::write(
        dir.join("data/maps/town/town.ide"),
        "# objects\nobjs\n100, shed, sheds, 80, 0\n101\tbarn\tfarm, 120, 4 # no comma between name and dictionary\nend\n\
         cars\n400, landstal, landstal, car, LANDSTAL, LANDSTK, null, normal, 10, 0, 0, -1, 0.768, 0.768, 0\nend\n\
         txdp\nfarm, sheds\nend\n",
    )
    .unwrap();
    fs::write(dir.join("data/maps/town/town.ipl"), "inst\n100, shed, 0, 1.5, -2, 3, 0, 0, 0, 1, -1\nend\ncull\nend\n").unwrap();
}

#[test]
fn a_game_folder_gives_the_definitions_it_loads() {
    let t = tempfile::tempdir().unwrap();
    game(t.path());
    let doc = json::parse(&ok(&["ide", s(t.path()), "--json"])).unwrap();
    let models = &doc["models"];
    assert_eq!(models.len(), 3);
    assert_eq!((models[1]["id"].as_i64(), models[1]["model"].as_str(), models[1]["txd"].as_str()), (Some(101), Some("barn"), Some("farm")));
    assert_eq!(models[2]["section"].as_str(), Some("cars"));
    assert_eq!((doc["txdp"][0]["txd"].as_str(), doc["txdp"][0]["parent"].as_str()), (Some("farm"), Some("sheds")));
}

#[test]
fn text_and_binary_placements() {
    let t = tempfile::tempdir().unwrap();
    game(t.path());
    let doc = json::parse(&ok(&["ipl", s(&t.path().join("data/maps/town/town.ipl")), "--json"])).unwrap();
    let inst = &doc["inst"][0];
    assert_eq!((inst["id"].as_i32(), inst["model"].as_str(), inst["pos"][1].as_f32(), inst["lod"].as_i32()), (Some(100), Some("shed"), Some(-2.0), Some(-1)));

    let mut bin = b"bnry".to_vec();
    for v in [1i32, 0, 0, 0, 0, 0, 76] {
        bin.extend_from_slice(&v.to_le_bytes());
    }
    bin.resize(76, 0);
    for v in [10.0f32, 20.0, 30.0, 0.0, 0.0, 0.0, 1.0] {
        bin.extend_from_slice(&v.to_le_bytes());
    }
    for v in [3593i32, 13, 7] {
        bin.extend_from_slice(&v.to_le_bytes());
    }
    let path = t.path().join("town_stream0.ipl");
    fs::write(&path, bin).unwrap();
    let doc = json::parse(&ok(&["ipl", s(&path), "--json"])).unwrap();
    let inst = &doc["inst"][0];
    assert_eq!((inst["id"].as_i32(), inst["interior"].as_i32(), inst["pos"][2].as_f32(), inst["lod"].as_i32()), (Some(3593), Some(13), Some(30.0), Some(7)));
}
