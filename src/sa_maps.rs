//! Classic GTA San Andreas map data as JSON: item placements (`.ipl`, text or the binary "bnry" stream
//! files), item definitions (`.ide`) and collision archives (`.col`, entry headers and bounds).

use anyhow::{ensure, Context, Result};
use json::JsonValue;

fn fields(line: &str) -> Vec<&str> {
    line.split('#').next().unwrap_or("").split(',').map(str::trim).filter(|f| !f.is_empty()).collect()
}

/// Instances of a text or binary IPL.
pub fn ipl_json(data: &[u8]) -> Result<JsonValue> {
    let mut instances = Vec::new();
    if data.starts_with(b"bnry") {
        let u32_at = |at: usize| -> Result<u32> { Ok(u32::from_le_bytes(data.get(at..at + 4).context("binary IPL header truncated")?.try_into()?)) };
        let (count, offset) = (u32_at(4)? as usize, u32_at(0x1C)? as usize);
        for i in 0..count {
            let at = offset + 40 * i;
            let rec = data.get(at..at + 40).context("binary IPL instance runs past the file")?;
            let f = |k: usize| f32::from_le_bytes(rec[4 * k..4 * k + 4].try_into().unwrap()) as f64;
            let n = |k: usize| i32::from_le_bytes(rec[4 * k..4 * k + 4].try_into().unwrap());
            instances.push(json::object! {
                id: n(7), interior: n(8), lod: n(9),
                position: [f(0), f(1), f(2)], rotation: [f(3), f(4), f(5), f(6)]
            });
        }
    } else {
        let text = String::from_utf8_lossy(data);
        let mut section = String::new();
        for line in text.lines() {
            let f = fields(line);
            match f.as_slice() {
                [] => {}
                [one] => section = one.to_lowercase(),
                _ if section == "inst" && f.len() >= 10 => {
                    let n = |k: usize| f[k].parse::<f64>().unwrap_or(0.);
                    instances.push(json::object! {
                        id: f[0].parse::<i32>().unwrap_or(-1), name: f[1], interior: f[2].parse::<i32>().unwrap_or(0),
                        lod: f.get(10).and_then(|v| v.parse::<i32>().ok()).unwrap_or(-1),
                        position: [n(3), n(4), n(5)], rotation: [n(6), n(7), n(8), n(9)]
                    });
                }
                _ => {}
            }
        }
    }
    Ok(json::object! { schema: "rage-sa-ipl/1", instances: instances })
}

/// Model definitions (objs, tobj, anim, weap, cars, peds, hier) and texture dictionary parents of an IDE.
pub fn ide_json(data: &[u8]) -> Result<JsonValue> {
    let text = String::from_utf8_lossy(data);
    let (mut models, mut parents) = (Vec::new(), Vec::new());
    let mut section = String::new();
    for line in text.lines() {
        let f = fields(line);
        match f.as_slice() {
            [] => {}
            [one] => section = one.to_lowercase(),
            [txd, parent] if section == "txdp" => parents.push(json::object! { txd: *txd, parent: *parent }),
            _ if matches!(section.as_str(), "objs" | "tobj" | "anim" | "weap" | "cars" | "peds" | "hier") && f.len() >= 3 => {
                let Ok(id) = f[0].parse::<i32>() else { continue };
                models.push(json::object! { section: section.as_str(), id: id, model: f[1], txd: f[2], fields: f[3..].to_vec() });
            }
            _ => {}
        }
    }
    Ok(json::object! { schema: "rage-sa-ide/1", models: models, txd_parents: parents })
}

/// Entry headers of a COL archive: name, version, model ID and bounds.
pub fn col_entries(data: &[u8]) -> Result<Vec<JsonValue>> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 32 <= data.len() && &data[at..at + 3] == b"COL" {
        let size = u32::from_le_bytes(data[at + 4..at + 8].try_into()?) as usize;
        let version = match data[at + 3] { b'L' => 1, b'2' => 2, b'3' => 3, b'4' => 4, v => anyhow::bail!("unknown COL version byte {v}") };
        ensure!(at + 8 + size <= data.len() && size >= 64, "COL entry at {at} runs past the file");
        let name = String::from_utf8_lossy(&data[at + 8..at + 30]).split('\0').next().unwrap_or("").to_string();
        let id = u16::from_le_bytes(data[at + 30..at + 32].try_into()?);
        let f: Vec<f32> = (0..10).map(|k| f32::from_le_bytes(data[at + 32 + 4 * k..at + 36 + 4 * k].try_into().unwrap())).collect();
        // COL1: radius, centre, min, max; later versions: min, max, centre, radius.
        let (min, max, center, radius) = if version == 1 { (&f[4..7], &f[7..10], &f[1..4], f[0]) } else { (&f[0..3], &f[3..6], &f[6..9], f[9]) };
        out.push(json::object! { name: name, version: version, model_id: id, min: min.to_vec(), max: max.to_vec(), center: center.to_vec(), radius: radius });
        at += 8 + size;
    }
    ensure!(!out.is_empty(), "no COL entries");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_and_binary_ipls_give_the_same_instance() {
        let text = b"# comment\ninst\n3991, GSFreeway7_LAn, 0, 1608.5, -1721.25, 26, 0, 0, 0.5, 0.5, 24\nend\n";
        let a = ipl_json(text).unwrap();
        let mut bin = b"bnry".to_vec();
        bin.extend(1u32.to_le_bytes());
        bin.resize(0x1C, 0);
        bin.extend(0x4Cu32.to_le_bytes());
        bin.resize(0x4C, 0);
        for v in [1608.5f32, -1721.25, 26., 0., 0., 0.5, 0.5] {
            bin.extend(v.to_le_bytes());
        }
        for v in [3991i32, 0, 24] {
            bin.extend(v.to_le_bytes());
        }
        let b = ipl_json(&bin).unwrap();
        for k in ["id", "lod", "position", "rotation"] {
            assert_eq!(a["instances"][0][k], b["instances"][0][k], "{k}");
        }
        assert_eq!(a["instances"][0]["name"], "GSFreeway7_LAn");
    }

    #[test]
    fn ide_models_and_parents() {
        let j = ide_json(b"objs\n1209, vendmach, vendmach, 100, 0\nend\ncars\n411, infernus, infernus, car, INFERNUS\nend\ntxdp\nchild, parent\nend\n").unwrap();
        assert_eq!(j["models"].len(), 2);
        assert_eq!(j["models"][1]["section"], "cars");
        assert_eq!(j["models"][1]["fields"][0], "car");
        assert_eq!(j["txd_parents"][0]["parent"], "parent");
    }

    #[test]
    fn col_headers() {
        let mut d = b"COL3".to_vec();
        d.extend(120u32.to_le_bytes());
        let mut name = b"box".to_vec();
        name.resize(22, 0);
        d.extend(name);
        d.extend(7u16.to_le_bytes());
        for v in [-1f32, -2., -3., 1., 2., 3., 0., 0., 0., 3.7] {
            d.extend(v.to_le_bytes());
        }
        d.resize(8 + 120, 0);
        let e = col_entries(&d).unwrap();
        assert_eq!((e[0]["name"].as_str(), e[0]["model_id"].as_u16()), (Some("box"), Some(7)));
        assert_eq!(e[0]["max"][2], 3.0);
    }
}
