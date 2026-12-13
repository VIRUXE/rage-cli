//! Classic GTA collision archives (`.col`): entry headers and bounds as JSON.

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
}
