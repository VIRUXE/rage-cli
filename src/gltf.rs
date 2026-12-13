//! DFF to binary glTF (.glb): every atomic's geometry in the clump's frame space, as a Y-up glTF scene.
//!
//! GTA's world is Z-up in metres; glTF is Y-up, so (x, y, z) becomes (x, z, -y) (a rotation, so triangle
//! winding is kept). Frame transforms are applied to each atomic. A skinned geometry is posed by its bones' frames
//! (rest pose; skeletal animation is not exported). Materials keep their DFF texture name: the
//! image URI is `<texture name>.<ext>` and the image `name` is the texture name, for the caller to rewrite or serve.
//! Winding is checked against the vertex normals, because RenderWare and glTF disagree on the front side.

use anyhow::{bail, Context, Result};
use rage_formats::renderware::dff::Dff;
use std::collections::HashMap;

use crate::ue4::Xf;

pub struct Options {
    /// Extension of the image URIs written for textured materials
    pub texture_ext: String,
}

impl Default for Options {
    fn default() -> Self {
        Options { texture_ext: "png".into() }
    }
}

/// What a conversion produced, for reports.
#[derive(Debug, Default, Clone)]
pub struct Stats {
    pub vertices: usize,
    pub triangles: usize,
    pub textures: Vec<String>,
    pub min: [f64; 3],
    pub max: [f64; 3],
}

struct Builder {
    bin: Vec<u8>,
    views: Vec<String>,
    accessors: Vec<String>,
}

impl Builder {
    fn view(&mut self, bytes: &[u8], target: u32) -> usize {
        let offset = self.bin.len();
        self.bin.extend_from_slice(bytes);
        while self.bin.len() % 4 != 0 {
            self.bin.push(0);
        }
        self.views.push(format!(r#"{{"buffer":0,"byteOffset":{offset},"byteLength":{},"target":{target}}}"#, bytes.len()));
        self.views.len() - 1
    }

    fn accessor(&mut self, view: usize, component: u32, count: usize, kind: &str, bounds: Option<([f32; 3], [f32; 3])>) -> usize {
        let range = bounds.map(|(lo, hi)| format!(r#","min":[{},{},{}],"max":[{},{},{}]"#, lo[0], lo[1], lo[2], hi[0], hi[1], hi[2])).unwrap_or_default();
        self.accessors.push(format!(r#"{{"bufferView":{view},"componentType":{component},"count":{count},"type":"{kind}"{range}}}"#));
        self.accessors.len() - 1
    }
}

fn esc(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn f32s(v: impl Iterator<Item = f32>) -> Vec<u8> {
    v.flat_map(|x| x.to_le_bytes()).collect()
}

/// Per-bone transforms (bone index -> model-space matrix applied to a bind-space vertex): the bone frame's world
/// transform after the inverse bind matrix. `None` when the clump has no usable hierarchy.
fn skin_matrices(dff: &Dff, geometry: &rage_formats::renderware::geometry::Geometry) -> Option<Vec<Xf>> {
    let skin = geometry.skin.as_ref()?;
    let nodes: Vec<i32> = dff.frames.iter().filter_map(|f| f.hanim.as_ref()).find(|h| !h.nodes.is_empty())?.nodes.iter().map(|n| n.id).collect();
    if nodes.len() < skin.inverse_bind_matrices.len() {
        return None;
    }
    let mut out = Vec::new();
    for (i, ibm) in skin.inverse_bind_matrices.iter().enumerate() {
        let frame = dff.frames.iter().position(|f| f.hanim.as_ref().is_some_and(|h| h.id == nodes[i]))?;
        let world = Xf::from_mat4(&dff.frame_world(frame).ok()?);
        out.push(world.mul(&Xf::from_mat4(ibm)));
    }
    Some(out)
}

/// Convert a DFF to a GLB. Errors when the clump has no drawable geometry.
pub fn dff_to_glb(data: &[u8], options: &Options) -> Result<(Vec<u8>, Stats)> {
    let dff = Dff::parse(data).context("not a readable DFF")?;
    let mut b = Builder { bin: Vec::new(), views: Vec::new(), accessors: Vec::new() };
    let mut meshes = Vec::new();
    let mut nodes = Vec::new();
    let mut materials: Vec<String> = Vec::new();
    let mut material_ids: HashMap<(Option<String>, [u8; 4]), usize> = HashMap::new();
    let mut images: Vec<String> = Vec::new();
    let mut image_ids: HashMap<String, usize> = HashMap::new();
    let mut stats = Stats { min: [f64::MAX; 3], max: [f64::MIN; 3], ..Default::default() };

    for atomic in &dff.atomics {
        let Some(geometry) = dff.geometries.get(atomic.geometry) else { continue };
        let Some(morph) = geometry.morph_targets.first() else { continue };
        let n = morph.positions.len();
        let triangles = geometry.effective_triangles();
        if n == 0 || triangles.is_empty() {
            continue;
        }
        let world = Xf::from_mat4(&dff.frame_world(atomic.frame)?);
        let mut flip = world.det() < 0.;
        let raw: Vec<[f64; 3]> = morph.positions.iter().map(|p| [p.x as f64, p.y as f64, p.z as f64]).collect();
        let raw_n: Option<Vec<[f64; 3]>> = (morph.normals.len() == n).then(|| morph.normals.iter().map(|v| [v.x as f64, v.y as f64, v.z as f64]).collect());
        // A skinned geometry is drawn the way the game poses it: each vertex follows its bones' frames.
        let bones = skin_matrices(&dff, geometry);
        let (mut pos, nrm): (Vec<[f64; 3]>, Option<Vec<[f64; 3]>>) = match (&bones, &geometry.skin) {
            (Some(bones), Some(skin)) if skin.indices.len() == n && skin.weights.len() == n => {
                let blend = |i: usize, p: [f64; 3], point: bool| -> [f64; 3] {
                    let mut out = [0.; 3];
                    let mut total = 0.;
                    for k in 0..4 {
                        let w = skin.weights[i][k] as f64;
                        if w <= 0. {
                            continue;
                        }
                        let Some(m) = bones.get(skin.indices[i][k] as usize) else { continue };
                        let q = if point { m.point(p) } else { m.dir(p) };
                        for c in 0..3 {
                            out[c] += w * q[c];
                        }
                        total += w;
                    }
                    if total > 1e-9 { [out[0] / total, out[1] / total, out[2] / total] } else if point { p } else { p }
                };
                flip = false;
                (raw.iter().enumerate().map(|(i, p)| blend(i, *p, true)).collect(), raw_n.as_ref().map(|r| r.iter().enumerate().map(|(i, p)| blend(i, *p, false)).collect()))
            }
            _ => (raw.iter().map(|p| world.point(*p)).collect(), raw_n.as_ref().map(|r| r.iter().map(|p| world.dir(*p)).collect())),
        };
        let nrm = nrm.map(|v| v.into_iter().map(|d| {
            let l = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
            if l > 1e-12 { [d[0] / l, d[1] / l, d[2] / l] } else { d }
        }).collect::<Vec<_>>());
        // winding: flip when the geometric normals mostly disagree with the vertex normals
        if let Some(nrm) = &nrm {
            let mut dot = 0.;
            for t in &triangles {
                let [a, c, d] = t.indices.map(|i| i as usize);
                if a >= n || c >= n || d >= n {
                    continue;
                }
                let (u, v) = ([pos[c][0] - pos[a][0], pos[c][1] - pos[a][1], pos[c][2] - pos[a][2]], [pos[d][0] - pos[a][0], pos[d][1] - pos[a][1], pos[d][2] - pos[a][2]]);
                let f = [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]];
                for i in [a, c, d] {
                    dot += f[0] * nrm[i][0] + f[1] * nrm[i][1] + f[2] * nrm[i][2];
                }
            }
            flip = dot < 0.;
        }
        for p in pos.iter_mut() {
            *p = [p[0], p[2], -p[1]];
        }
        for k in 0..3 {
            for p in &pos {
                stats.min[k] = stats.min[k].min(p[k]);
                stats.max[k] = stats.max[k].max(p[k]);
            }
        }
        let lo = [0, 1, 2].map(|k| pos.iter().map(|p| p[k] as f32).fold(f32::MAX, f32::min));
        let hi = [0, 1, 2].map(|k| pos.iter().map(|p| p[k] as f32).fold(f32::MIN, f32::max));
        let pv = b.view(&f32s(pos.iter().flat_map(|p| p.map(|c| c as f32))), 34962);
        let mut attributes = format!(r#""POSITION":{}"#, b.accessor(pv, 5126, n, "VEC3", Some((lo, hi))));
        if let Some(nrm) = &nrm {
            let nv = b.view(&f32s(nrm.iter().flat_map(|v| [v[0] as f32, v[2] as f32, -v[1] as f32])), 34962);
            attributes += &format!(r#","NORMAL":{}"#, b.accessor(nv, 5126, n, "VEC3", None));
        }
        if let Some(uv) = geometry.uv_sets.first().filter(|u| u.len() == n) {
            let uv = b.view(&f32s(uv.iter().flat_map(|t| *t)), 34962);
            attributes += &format!(r#","TEXCOORD_0":{}"#, b.accessor(uv, 5126, n, "VEC2", None));
        }
        let mut by_material: Vec<(u32, Vec<u32>)> = Vec::new();
        for t in &triangles {
            if t.indices.iter().any(|&i| i as usize >= n) {
                continue;
            }
            let [x, y, z] = t.indices;
            let idx = if flip { [x, z, y] } else { [x, y, z] };
            match by_material.iter_mut().find(|(m, _)| *m == t.material) {
                Some((_, v)) => v.extend(idx),
                None => by_material.push((t.material, idx.to_vec())),
            }
        }
        let mut primitives = Vec::new();
        for (m, indices) in &by_material {
            let material = geometry.materials.get(*m as usize);
            let texture = material.and_then(|m| m.texture.as_ref()).map(|t| t.name.clone()).filter(|t| !t.is_empty());
            let color = material.map_or([255; 4], |m| m.color);
            let id = *material_ids.entry((texture.clone(), color)).or_insert_with(|| {
                let mut pbr = format!(r#""baseColorFactor":[{},{},{},{}],"metallicFactor":0,"roughnessFactor":0.85"#, color[0] as f32 / 255., color[1] as f32 / 255., color[2] as f32 / 255., color[3] as f32 / 255.);
                if let Some(t) = &texture {
                    let image = *image_ids.entry(t.clone()).or_insert_with(|| {
                        images.push(format!(r#"{{"name":"{}","uri":"{}.{}"}}"#, esc(t), esc(t), esc(&options.texture_ext)));
                        images.len() - 1
                    });
                    pbr += &format!(r#","baseColorTexture":{{"index":{image}}}"#);
                    stats.textures.push(t.clone());
                }
                let name = texture.as_deref().unwrap_or("untextured");
                materials.push(format!(r#"{{"name":"{}","doubleSided":true,"pbrMetallicRoughness":{{{pbr}}}}}"#, esc(name)));
                materials.len() - 1
            });
            let iv = b.view(&indices.iter().flat_map(|i| i.to_le_bytes()).collect::<Vec<u8>>(), 34963);
            let ia = b.accessor(iv, 5125, indices.len(), "SCALAR", None);
            primitives.push(format!(r#"{{"attributes":{{{attributes}}},"indices":{ia},"material":{id}}}"#));
            stats.triangles += indices.len() / 3;
        }
        stats.vertices += n;
        meshes.push(format!(r#"{{"primitives":[{}]}}"#, primitives.join(",")));
        let name = dff.frames.get(atomic.frame).map(|f| f.name.as_str()).filter(|s| !s.is_empty()).unwrap_or("mesh");
        nodes.push(format!(r#"{{"mesh":{},"name":"{}"}}"#, meshes.len() - 1, esc(name)));
    }
    if nodes.is_empty() {
        bail!("no drawable geometry");
    }
    stats.textures.sort();
    stats.textures.dedup();
    let mut json = String::from(r#"{"asset":{"version":"2.0","generator":"rage resource gltf"},"scene":0"#);
    json += &format!(r#","scenes":[{{"nodes":[{}]}}]"#, (0..nodes.len()).map(|i| i.to_string()).collect::<Vec<_>>().join(","));
    json += &format!(r#","nodes":[{}],"meshes":[{}],"materials":[{}]"#, nodes.join(","), meshes.join(","), materials.join(","));
    if !images.is_empty() {
        let textures: Vec<String> = (0..images.len()).map(|i| format!(r#"{{"source":{i},"sampler":0}}"#)).collect();
        json += &format!(r#","images":[{}],"textures":[{}],"samplers":[{{"magFilter":9729,"minFilter":9987,"wrapS":10497,"wrapT":10497}}]"#, images.join(","), textures.join(","));
    }
    json += &format!(r#","accessors":[{}],"bufferViews":[{}],"buffers":[{{"byteLength":{}}}]}}"#, b.accessors.join(","), b.views.join(","), b.bin.len());
    let mut json = json.into_bytes();
    while json.len() % 4 != 0 {
        json.push(b' ');
    }
    let total = 12 + 8 + json.len() + 8 + b.bin.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&(json.len() as u32).to_le_bytes());
    out.extend_from_slice(b"JSON");
    out.extend_from_slice(&json);
    out.extend_from_slice(&(b.bin.len() as u32).to_le_bytes());
    out.extend_from_slice(b"BIN\0");
    out.extend_from_slice(&b.bin);
    Ok((out, stats))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_dff() {
        assert!(dff_to_glb(b"not a dff", &Options::default()).is_err());
    }

    #[test]
    fn escapes_names() {
        assert_eq!(esc(r#"a"b\c"#), r#"a\"b\\c"#);
    }
}
