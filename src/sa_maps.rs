//! Classic GTA collision archives (`.col`): entry headers and bounds as JSON, and COL3 entries made
//! from a triangle mesh.

use anyhow::{ensure, Result};
use json::JsonValue;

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

/// A San Andreas COL3 entry holding one triangle mesh (no spheres, boxes, face groups or shadow mesh).
/// Vertices are stored as the game stores them, 1/128 m fixed point, so they must lie within
/// +-256 m of the model origin; each face carries a surface (material) ID.
pub fn col3_mesh(name: &str, model_id: u16, positions: &[[f32; 3]], faces: &[([u32; 3], u8)]) -> Result<Vec<u8>> {
    ensure!(!faces.is_empty(), "{name}: no faces");
    ensure!(positions.len() <= 65536, "{name}: {} vertices, a COL face indexes at most 65,536", positions.len());
    ensure!(name.len() < 22, "{name}: COL names hold at most 21 characters");
    for (f, _) in faces {
        ensure!(f.iter().all(|&i| (i as usize) < positions.len()), "{name}: face index out of range");
    }
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for p in positions {
        for k in 0..3 {
            ensure!(p[k].abs() < 255.99, "{name}: vertex {p:?} beyond the 256 m COL range");
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    let center = [0, 1, 2].map(|k| (lo[k] + hi[k]) / 2.);
    let radius = positions.iter().map(|p| (0..3).map(|k| (p[k] - center[k]).powi(2)).sum::<f32>().sqrt()).fold(0., f32::max);
    let mut verts = Vec::with_capacity(positions.len() * 6);
    for p in positions {
        for v in p {
            verts.extend(((v * 128.).round() as i16).to_le_bytes());
        }
    }
    while verts.len() % 4 != 0 {
        verts.push(0);
    }
    let mut face_bytes = Vec::with_capacity(faces.len() * 8);
    for (f, material) in faces {
        for i in f {
            face_bytes.extend((*i as u16).to_le_bytes());
        }
        face_bytes.extend([*material, 0]);
    }
    // Offsets count from the entry start + 4; the data follows the 72-byte header and bounds and the
    // 52-byte COL3 counts block.
    let verts_at = 72 + 52 - 4;
    let faces_at = verts_at + verts.len();
    let mut d = b"COL3".to_vec();
    d.extend(((72 + 52 + verts.len() + face_bytes.len() - 8) as u32).to_le_bytes());
    let mut n = name.as_bytes().to_vec();
    n.resize(22, 0);
    d.extend(n);
    d.extend(model_id.to_le_bytes());
    for v in lo.iter().chain(&hi).chain(&center).chain([radius].iter()) {
        d.extend(v.to_le_bytes());
    }
    d.extend(0u16.to_le_bytes()); // spheres
    d.extend(0u16.to_le_bytes()); // boxes
    d.extend((faces.len() as u32).to_le_bytes());
    d.extend([0u8; 4]); // lines, padding
    d.extend(2u32.to_le_bytes()); // flags: not empty
    for offset in [0, 0, 0, verts_at, faces_at, 0, 0, 0, 0] {
        // spheres, boxes, lines, vertices, faces, triangle planes, shadow faces (count), shadow vertices, shadow faces
        d.extend((offset as u32).to_le_bytes());
    }
    d.extend(verts);
    d.extend(face_bytes);
    Ok(d)
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn col3_mesh_entries() {
        let pos = [[0., 0., 0.], [1., 0., 0.], [0., 2., 0.5]];
        let d = col3_mesh("tri", 9, &pos, &[([0, 1, 2], 4)]).unwrap();
        let e = col_entries(&d).unwrap();
        assert_eq!((e[0]["version"].as_u8(), e[0]["model_id"].as_u16(), e[0]["name"].as_str()), (Some(3), Some(9), Some("tri")));
        assert_eq!(e[0]["max"][1], 2.0);
        assert_eq!(u32::from_le_bytes(d[4..8].try_into().unwrap()) as usize, d.len() - 8);
        let u16_at = |o: usize| u16::from_le_bytes(d[o..o + 2].try_into().unwrap());
        let u32_at = |o: usize| u32::from_le_bytes(d[o..o + 4].try_into().unwrap()) as usize;
        assert_eq!(u32_at(76), 1); // faces
        let (verts, faces) = (u32_at(100) + 4, u32_at(104) + 4);
        // y = 2 m is 256 in 1/128 m; three vertices padded to 20 bytes.
        assert_eq!(u16_at(verts + 6 * 2 + 2), 256);
        assert_eq!(faces - verts, 20);
        assert_eq!((u16_at(faces), u16_at(faces + 2), u16_at(faces + 4), d[faces + 6]), (0, 1, 2, 4));
        assert!(col3_mesh("far", 0, &[[300., 0., 0.], [0., 0., 0.], [0., 1., 0.]], &[([0, 1, 2], 0)]).is_err());
    }
}
