//! Puts the geometry of one DFF (a "mesh", e.g. a converted Definitive Edition model) onto the frames of
//! another (the "base", e.g. the classic model), keeping everything else of the base: frames, dummies,
//! HAnim, skin matrices, atomic and clump extensions, 2dfx and breakable plugins.
//!
//! - static mesh: onto the base's main atomic (not `*_dam`, `*_vlo`, `gunflash`/`muzzle*`), in model space;
//!   a mesh stored in world space is moved back by the base placement (IPL row) that fits it;
//! - rigid parts (one atomic per frame, or a skinned mesh split by dominant bone): each onto the base atomic
//!   whose frame has its name, else its nearest named ancestor's, else a fallback frame (never `*_dam`);
//! - skinned mesh onto a skinned base: re-bound to the base skeleton (bones by name, ignoring case, spaces
//!   and underscores; vertices moved from the mesh's bind pose to the base's), base skin matrices kept;
//! - `attach`: extra meshes placed on a frame of the mesh (e.g. a socket), rigidly on that frame's bone;
//! - `parts`: extra meshes onto a named base frame (e.g. a separate wheel), optionally mirrored to the side
//!   the base geometry is on.
//!
//! Materials: the mesh's (texture = name, colour); a texture missing from the given TXDs is renamed by the
//! `rename` map when that name is present, else reported. Definitive Edition vehicle material instances
//! (`VehicleColor1-4`, `VehicleGrunge1-4`, `VehicleLight_FL/FR/RL/RR`, plates) become the colours San
//! Andreas recolours (CVehicleModelInfo::SetEditableMaterialsCB). Material effects (env map, reflection,
//! specular) are copied from the base material with the same texture; prelight (day and night) from the
//! nearest base vertex when the base geometry has it. Identical vertices are welded; a geometry over 65,535
//! vertices is decimated by vertex clustering.

use anyhow::{bail, ensure, Context, Result};
use rage_formats::renderware::dff::Dff;
use rage_formats::renderware::geometry::{Geometry, Material, MorphTarget, TextureRef, Triangle};
use rage_formats::renderware::plugins::{BinMesh, NightColors, Skin};
use rage_formats::renderware::{parse_chunks, write_chunks, Chunk};
use rage_formats::Vec3;
use std::collections::{HashMap, HashSet};

use crate::ue4::Xf;

pub const VERTEX_LIMIT: usize = 65535;
const PAINT: [[u8; 3]; 4] = [[60, 255, 0], [255, 0, 175], [0, 255, 255], [255, 0, 255]];
const LIGHTS: [(&str, [u8; 3]); 4] = [("fl", [255, 175, 0]), ("fr", [0, 255, 200]), ("rl", [185, 255, 0]), ("rr", [255, 60, 0])];
/// Geometry plugins that do not index the vertices and survive a geometry swap (2dfx, breakable).
const KEPT_PLUGINS: [u32; 2] = [0x253F2F8, 0x253F2FD];
const RW_VERSION: u32 = 0x1803FFFF;

/// One merge.
#[derive(Default)]
pub struct Job {
    pub base: Vec<u8>,
    pub mesh: Vec<u8>,
    /// Extra meshes onto a frame of `mesh` (by name), rigidly on that frame's bone.
    /// The third item, when given, is another skinned DFF that holds the frame when `mesh` does not: the frame
    /// is then placed the same way on the mesh's bone of the same name as its parent there.
    pub attach: Vec<(Vec<u8>, String, Option<Vec<u8>>)>,
    /// Extra meshes onto a base frame (by name); `true` mirrors it to the side the base geometry is on.
    pub parts: Vec<(Vec<u8>, String, bool)>,
    /// Texture names available to the model (its TXDs); empty = any name.
    pub textures: HashSet<String>,
    /// Lowercase material texture -> replacement name, used when the original is not available.
    pub rename: HashMap<String, String>,
    /// Map Definitive Edition vehicle material instances to San Andreas recolour materials.
    pub vehicle: bool,
    /// Base frame for rigid parts without a named counterpart.
    pub fallback_frame: Option<String>,
    /// IPL placements of the model (x y z qx qy qz qw), for meshes stored in world space.
    pub placements: Vec<[f64; 7]>,
}

/// What a merge did.
#[derive(Default, Debug)]
pub struct Report {
    pub missing_textures: Vec<String>,
    pub notes: Vec<String>,
    pub decimated: Vec<(String, usize, usize)>,
    pub world_space: bool,
    pub kept: Vec<String>,
    pub unmatched: Vec<String>,
    pub restore_entries: usize,
    pub triangles: usize,
    /// Model-space bounds (min, max) of the base before and of the result.
    pub base_bounds: [f64; 6],
    pub bounds: [f64; 6],
}

#[derive(Clone, Debug, PartialEq)]
struct Mat {
    texture: Option<String>,
    color: [u8; 4],
}

/// A triangle mesh in one coordinate space, with optional skin (bone indices into a node list).
#[derive(Clone, Default)]
struct Mesh {
    pos: Vec<[f64; 3]>,
    nrm: Vec<[f64; 3]>,
    uv: Vec<[f32; 2]>,
    tris: Vec<[u32; 3]>,
    tri_mat: Vec<usize>,
    mats: Vec<Mat>,
    skin: Vec<([u8; 4], [f32; 4])>,
}

impl Mesh {
    fn from_geometry(g: &Geometry) -> Mesh {
        let Some(m) = g.morph_targets.first() else { return Mesh::default() };
        let n = m.positions.len();
        let pos = m.positions.iter().map(|p| [p.x as f64, p.y as f64, p.z as f64]).collect();
        let nrm = if m.normals.len() == n { m.normals.iter().map(|p| [p.x as f64, p.y as f64, p.z as f64]).collect() } else { vec![[0.; 3]; n] };
        let uv = g.uv_sets.first().filter(|u| u.len() == n).cloned().unwrap_or_else(|| vec![[0.; 2]; n]);
        let tris_all = g.effective_triangles();
        let tris = tris_all.iter().map(|t| t.indices).collect();
        let tri_mat = tris_all.iter().map(|t| t.material as usize).collect();
        let mats = g.materials.iter().map(|m| Mat { texture: m.texture.as_ref().map(|t| t.name.clone()), color: m.color }).collect();
        let skin = g.skin.as_ref().filter(|s| s.indices.len() == n).map(|s| s.indices.iter().copied().zip(s.weights.iter().copied()).collect()).unwrap_or_default();
        Mesh { pos, nrm, uv, tris, tri_mat, mats, skin }
    }

    fn transform(&self, x: &Xf) -> Mesh {
        let mut out = self.clone();
        out.pos = self.pos.iter().map(|p| x.point(*p)).collect();
        out.nrm = self.nrm.iter().map(|n| normalize(x.dir(*n))).collect();
        if x.det() < 0. {
            for t in &mut out.tris {
                t.swap(0, 1);
            }
        }
        out
    }

    fn append(&mut self, o: &Mesh) {
        let base = self.pos.len() as u32;
        let remap: Vec<usize> = o.mats.iter().map(|m| match self.mats.iter().position(|x| same_material(x, m)) {
            Some(i) => i,
            None => {
                self.mats.push(m.clone());
                self.mats.len() - 1
            }
        }).collect();
        self.pos.extend(&o.pos);
        self.nrm.extend(&o.nrm);
        self.uv.extend(&o.uv);
        let skinned = !self.skin.is_empty() || !o.skin.is_empty();
        if skinned {
            self.skin.resize(base as usize, ([0; 4], [1., 0., 0., 0.]));
            if o.skin.len() == o.pos.len() {
                self.skin.extend(&o.skin);
            } else {
                self.skin.resize(self.pos.len(), ([0; 4], [1., 0., 0., 0.]));
            }
        }
        self.tris.extend(o.tris.iter().map(|t| t.map(|i| i + base)));
        self.tri_mat.extend(o.tri_mat.iter().map(|&m| remap.get(m).copied().unwrap_or(0)));
    }

    fn bounds(&self) -> Option<([f64; 3], [f64; 3])> {
        bounds(self.pos.iter())
    }

    /// Drops triangles of materials not kept, then unused materials and vertices.
    fn prune(&mut self, keep: &[bool]) {
        let mut tris = Vec::new();
        let mut tri_mat = Vec::new();
        for (t, &m) in self.tris.iter().zip(&self.tri_mat) {
            if keep.get(m).copied().unwrap_or(true) && t[0] != t[1] && t[1] != t[2] && t[0] != t[2] {
                tris.push(*t);
                tri_mat.push(m);
            }
        }
        let mut mat_map = vec![usize::MAX; self.mats.len()];
        let mut mats = Vec::new();
        for m in tri_mat.iter_mut() {
            if mat_map[*m] == usize::MAX {
                mat_map[*m] = mats.len();
                mats.push(self.mats[*m].clone());
            }
            *m = mat_map[*m];
        }
        let mut vmap = vec![u32::MAX; self.pos.len()];
        let mut order = Vec::new();
        for t in tris.iter_mut() {
            for i in t.iter_mut() {
                if vmap[*i as usize] == u32::MAX {
                    vmap[*i as usize] = order.len() as u32;
                    order.push(*i as usize);
                }
                *i = vmap[*i as usize];
            }
        }
        self.pos = order.iter().map(|&i| self.pos[i]).collect();
        self.nrm = order.iter().map(|&i| self.nrm[i]).collect();
        self.uv = order.iter().map(|&i| self.uv[i]).collect();
        if !self.skin.is_empty() {
            self.skin = order.iter().map(|&i| self.skin[i]).collect();
        }
        self.tris = tris;
        self.tri_mat = tri_mat;
        self.mats = mats;
    }

    /// Merges vertices that are identical in every attribute kept here.
    fn weld(&mut self) {
        let mut seen: HashMap<Vec<u32>, u32> = HashMap::new();
        let mut map = Vec::with_capacity(self.pos.len());
        let mut keep = Vec::new();
        for i in 0..self.pos.len() {
            let mut key: Vec<u32> = self.pos[i].iter().chain(&self.nrm[i]).map(|v| (*v as f32).to_bits()).collect();
            key.extend(self.uv[i].iter().map(|v| v.to_bits()));
            if let Some((b, w)) = self.skin.get(i) {
                key.extend(b.iter().map(|&b| b as u32));
                key.extend(w.iter().map(|v| v.to_bits()));
            }
            let next = keep.len() as u32;
            let id = *seen.entry(key).or_insert_with(|| {
                keep.push(i);
                next
            });
            map.push(id);
        }
        if keep.len() == self.pos.len() {
            return;
        }
        for t in &mut self.tris {
            for i in t.iter_mut() {
                *i = map[*i as usize];
            }
        }
        self.pos = keep.iter().map(|&i| self.pos[i]).collect();
        self.nrm = keep.iter().map(|&i| self.nrm[i]).collect();
        self.uv = keep.iter().map(|&i| self.uv[i]).collect();
        if !self.skin.is_empty() {
            self.skin = keep.iter().map(|&i| self.skin[i]).collect();
        }
    }

    /// Vertex clustering with the finest grid that leaves at most `limit` used vertices; vertices merge
    /// within one material and cell, attributes averaged (skin taken from the cell's first vertex).
    fn decimate(&mut self, limit: usize) {
        let Some((lo, hi)) = self.bounds() else { return };
        let size = (0..3).map(|i| hi[i] - lo[i]).fold(0f64, f64::max).max(1e-6);
        let mut vmat = vec![0usize; self.pos.len()];
        for (t, &m) in self.tris.iter().zip(&self.tri_mat).rev() {
            for &i in t {
                vmat[i as usize] = m;
            }
        }
        let cluster = |cells: f64| {
            let mut ids: HashMap<(i64, i64, i64, usize), u32> = HashMap::new();
            let map: Vec<u32> = self.pos.iter().zip(&vmat).map(|(p, &m)| {
                let q = |k: usize| ((p[k] - lo[k]) / size * cells).floor() as i64;
                let next = ids.len() as u32;
                *ids.entry((q(0), q(1), q(2), m)).or_insert(next)
            }).collect();
            let mut used = HashSet::new();
            for t in &self.tris {
                let c = t.map(|i| map[i as usize]);
                if c[0] != c[1] && c[1] != c[2] && c[0] != c[2] {
                    used.extend(c);
                }
            }
            (map, ids.len(), used.len())
        };
        let (mut lo_c, mut hi_c, mut best) = (1u32, 1u32 << 20, None);
        while lo_c <= hi_c {
            let mid = lo_c + (hi_c - lo_c) / 2;
            let r = cluster(mid as f64);
            if r.2 <= limit {
                best = Some(r);
                lo_c = mid + 1;
            } else {
                hi_c = mid - 1;
            }
        }
        let Some((map, n, _)) = best else { return };
        let mut pos = vec![[0.; 3]; n];
        let mut nrm = vec![[0.; 3]; n];
        let mut uv = vec![[0f32; 2]; n];
        let mut count = vec![0f64; n];
        let mut skin = vec![([0u8; 4], [1f32, 0., 0., 0.]); if self.skin.is_empty() { 0 } else { n }];
        let mut first = vec![true; n];
        for (i, &c) in map.iter().enumerate() {
            let c = c as usize;
            for k in 0..3 {
                pos[c][k] += self.pos[i][k];
                nrm[c][k] += self.nrm[i][k];
            }
            uv[c][0] += self.uv[i][0];
            uv[c][1] += self.uv[i][1];
            count[c] += 1.;
            if first[c] && !skin.is_empty() {
                skin[c] = self.skin[i];
            }
            first[c] = false;
        }
        for c in 0..n {
            pos[c] = pos[c].map(|v| v / count[c]);
            nrm[c] = normalize(nrm[c]);
            uv[c] = uv[c].map(|v| v / count[c] as f32);
        }
        for t in &mut self.tris {
            for i in t.iter_mut() {
                *i = map[*i as usize];
            }
        }
        (self.pos, self.nrm, self.uv, self.skin) = (pos, nrm, uv, skin);
        let keep = vec![true; self.mats.len()];
        self.prune(&keep);
    }
}

fn same_material(a: &Mat, b: &Mat) -> bool {
    a.color == b.color && a.texture.as_deref().map(str::to_lowercase) == b.texture.as_deref().map(str::to_lowercase)
}

fn normalize(v: [f64; 3]) -> [f64; 3] {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if l < 1e-12 { [0., 0., 1.] } else { v.map(|x| x / l) }
}

fn bounds<'a>(points: impl Iterator<Item = &'a [f64; 3]>) -> Option<([f64; 3], [f64; 3])> {
    let mut b: Option<([f64; 3], [f64; 3])> = None;
    for p in points {
        let (lo, hi) = b.get_or_insert((*p, *p));
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    b
}

fn overlap(a: ([f64; 3], [f64; 3]), b: ([f64; 3], [f64; 3])) -> bool {
    (0..3).all(|k| {
        let pad = 0.25 + 0.1 * (a.1[k] - a.0[k]).max(b.1[k] - b.0[k]);
        a.0[k] - pad <= b.1[k] && b.0[k] - pad <= a.1[k]
    })
}

fn score(a: ([f64; 3], [f64; 3]), b: ([f64; 3], [f64; 3])) -> f64 {
    (0..3).map(|k| (a.0[k] - b.0[k]).abs() + (a.1[k] - b.1[k]).abs()).sum()
}

fn world(d: &Dff, i: usize) -> Xf {
    let mut x = Xf::from_mat4(&d.frames[i].transform);
    let mut p = d.frames[i].parent;
    let mut guard = 0;
    while p >= 0 && guard < 1024 {
        x = Xf::from_mat4(&d.frames[p as usize].transform) * x;
        p = d.frames[p as usize].parent;
        guard += 1;
    }
    x
}

fn norm_name(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace() && *c != '_').flat_map(char::to_lowercase).collect()
}

fn special_atomic(name: &str) -> bool {
    let n = name.to_lowercase();
    n.ends_with("_dam") || n.ends_with("_vlo") || n.starts_with("gunflash") || n.starts_with("muzzle")
}

/// The mesh's parts: (frame, mesh in that frame's space) for every atomic.
fn parts_of(d: &Dff) -> Vec<(usize, Mesh)> {
    d.atomics.iter().map(|a| (a.frame, Mesh::from_geometry(&d.geometries[a.geometry]))).collect()
}

/// HAnim nodes of a clump (from the frame that carries the hierarchy), as (bone id) per skin index.
fn hanim_nodes(d: &Dff) -> Vec<i32> {
    d.frames.iter().filter_map(|f| f.hanim.as_ref()).find(|h| !h.nodes.is_empty()).map(|h| h.nodes.iter().map(|n| n.id).collect()).unwrap_or_default()
}

fn frame_of_bone(d: &Dff, id: i32) -> Option<usize> {
    d.frames.iter().position(|f| f.hanim.as_ref().is_some_and(|h| h.id == id))
}

/// Texture and colour rules (see the module doc); `None` drops the material.
fn resolve(m: &Mat, job: &Job, report: &mut Report) -> Option<Mat> {
    let name = m.texture.clone().unwrap_or_default();
    let low = name.to_lowercase();
    let have = |n: &str| job.textures.is_empty() || job.textures.contains(&n.to_lowercase());
    let tex = |n: &str| Some(n.to_string());
    if job.vehicle {
        for (kind, grunge) in [("vehiclecolor", false), ("vehiclesolid", false), ("vehiclegrunge", true)] {
            if let Some(i) = low.strip_prefix(kind).and_then(|r| r.parse::<usize>().ok()).filter(|i| (1..=4).contains(i)) {
                let c = PAINT[i - 1];
                return Some(Mat { texture: grunge.then(|| "vehiclegrunge256".into()), color: [c[0], c[1], c[2], 255] });
            }
        }
        if let Some(rest) = low.strip_prefix("vehiclelight_")
            && let Some((_, c)) = LIGHTS.iter().find(|(k, _)| rest.starts_with(k))
        {
            return Some(Mat { texture: tex("vehiclelights128"), color: [c[0], c[1], c[2], 255] });
        }
        if low.starts_with("vehicleplateback") {
            return Some(Mat { texture: tex("carpback"), color: [255; 4] });
        }
        if low == "vehicleplate" {
            return Some(Mat { texture: tex("carplate"), color: [255; 4] });
        }
        if low == "transparentcar" {
            return None;
        }
        if low == "vehicle_mirror_base" {
            return Some(Mat { texture: None, color: [160, 160, 160, 255] });
        }
    }
    if name.is_empty() || low == "color" {
        return Some(Mat { texture: None, color: m.color });
    }
    if have(&name) {
        return Some(m.clone());
    }
    if let Some(r) = job.rename.get(&low)
        && have(r)
    {
        return Some(Mat { texture: Some(r.clone()), color: m.color });
    }
    let wanted = job.rename.get(&low).cloned().unwrap_or(name);
    let wanted: String = wanted.chars().take(31).collect();
    if !report.missing_textures.contains(&wanted) {
        report.missing_textures.push(wanted.clone());
    }
    Some(Mat { texture: Some(wanted), color: m.color })
}

/// Material plugins (MatFX, reflection, specular) of a base material with the same texture (and colour).
fn effects_from(base: &Dff, m: &Mat) -> Vec<Chunk> {
    let mut fallback = None;
    for g in &base.geometries {
        for b in &g.materials {
            if b.texture.as_ref().map(|t| t.name.to_lowercase()) == m.texture.as_ref().map(|t| t.to_lowercase()) {
                if b.color[..3] == m.color[..3] {
                    return b.plugins.clone();
                }
                fallback.get_or_insert_with(|| b.plugins.clone());
            }
        }
    }
    fallback.unwrap_or_default()
}

/// Writes `mesh` into base geometry `gi`: materials resolved, effects and prelight from the old geometry.
fn store(base: &mut Dff, gi: usize, mut mesh: Mesh, job: &Job, report: &mut Report, label: &str, ibm: Option<Vec<rage_formats::Mat4>>) -> Result<Vec<Chunk>> {
    let resolved: Vec<Option<Mat>> = mesh.mats.iter().map(|m| resolve(m, job, report)).collect();
    let keep: Vec<bool> = resolved.iter().map(Option::is_some).collect();
    mesh.mats = resolved.into_iter().map(|m| m.unwrap_or(Mat { texture: None, color: [0; 4] })).collect();
    mesh.prune(&keep);
    // Resolved materials may now coincide.
    let mut mats: Vec<Mat> = Vec::new();
    let remap: Vec<usize> = mesh.mats.iter().map(|m| mats.iter().position(|x| same_material(x, m)).unwrap_or_else(|| {
        mats.push(m.clone());
        mats.len() - 1
    })).collect();
    mesh.tri_mat = mesh.tri_mat.iter().map(|&m| remap[m]).collect();
    mesh.mats = mats;
    mesh.weld();
    if mesh.pos.len() > VERTEX_LIMIT {
        let before = mesh.pos.len();
        mesh.decimate(VERTEX_LIMIT);
        report.decimated.push((label.to_string(), before, mesh.pos.len()));
    }
    ensure!(mesh.pos.len() <= VERTEX_LIMIT, "{label}: {} vertices after decimation", mesh.pos.len());
    let old = Mesh::from_geometry(&base.geometries[gi]);
    let materials: Vec<Material> = mesh.mats.iter().map(|m| {
        let mut out = Material::new(RW_VERSION);
        out.color = m.color;
        out.texture = m.texture.as_ref().map(|t| TextureRef::new(t.clone(), String::new(), 0x1106, RW_VERSION));
        out.plugins = effects_from(base, m);
        out
    }).collect();
    let g = &mut base.geometries[gi];
    // Prelight: from the nearest old vertex, day and night together.
    let (colors, night) = if !g.colors.is_empty() && !old.pos.is_empty() {
        let near = nearest(&old.pos, &mesh.pos);
        let day = near.iter().map(|&i| g.colors.get(i).copied().unwrap_or([255; 4])).collect();
        let night = g.night_colors.as_ref().map(|n| NightColors::new(near.iter().map(|&i| n.colors.get(i).copied().unwrap_or([0, 0, 0, 255])).collect()));
        (day, night)
    } else {
        (Vec::new(), None)
    };
    let uv_sets = if mesh.uv.is_empty() { Vec::new() } else if g.uv_sets.len() > 1 { vec![mesh.uv.clone(), mesh.uv.clone()] } else { vec![mesh.uv.clone()] };
    let triangles: Vec<Triangle> = mesh.tris.iter().zip(&mesh.tri_mat).map(|(t, &m)| Triangle { indices: *t, material: m as u32 }).collect();
    let positions: Vec<Vec3> = mesh.pos.iter().map(|p| Vec3::new(p[0] as f32, p[1] as f32, p[2] as f32)).collect();
    let normals: Vec<Vec3> = mesh.nrm.iter().map(|p| Vec3::new(p[0] as f32, p[1] as f32, p[2] as f32)).collect();
    let (lo, hi) = mesh.bounds().unwrap_or(([0.; 3], [0.; 3]));
    let center = [(lo[0] + hi[0]) / 2., (lo[1] + hi[1]) / 2., (lo[2] + hi[2]) / 2.];
    let radius = mesh.pos.iter().map(|p| ((p[0] - center[0]).powi(2) + (p[1] - center[1]).powi(2) + (p[2] - center[2]).powi(2)).sqrt()).fold(0., f64::max);
    let mut morph: MorphTarget = g.morph_targets.first().cloned().context("geometry has no morph target")?;
    morph.center = Vec3::new(center[0] as f32, center[1] as f32, center[2] as f32);
    morph.radius = radius as f32;
    morph.positions = positions;
    morph.normals = normals;
    g.morph_targets = vec![morph];
    g.flags |= 0x2 | 0x10 | 0x40;
    g.colors = colors;
    g.night_colors = night;
    g.uv_sets = uv_sets;
    if g.bin_mesh.is_some() {
        g.bin_mesh = Some(BinMesh::from_triangles(&triangles));
    }
    g.triangles = triangles;
    g.materials = materials;
    if let Some(ibm) = ibm {
        let (indices, weights): (Vec<[u8; 4]>, Vec<[f32; 4]>) = mesh.skin.iter().copied().unzip();
        g.skin = Some(Skin::new(indices, weights, ibm)?);
    } else {
        g.skin = None;
    }
    report.triangles += g.triangles.len();
    // Plugins that do not index vertices are put back after the build (see `reinsert`).
    let kept: Vec<Chunk> = g.plugins.iter().filter(|p| KEPT_PLUGINS.contains(&p.kind)).cloned().collect();
    g.plugins.retain(|p| matches!(p.kind, 0x50e | 0x116 | 0x253f2f9));
    Ok(kept)
}

/// Index of the nearest `src` point for every `dst` point (uniform grid, exact).
fn nearest(src: &[[f64; 3]], dst: &[[f64; 3]]) -> Vec<usize> {
    use rayon::prelude::*;
    let Some((lo, hi)) = bounds(src.iter()) else { return vec![0; dst.len()] };
    let span = (0..3).map(|k| hi[k] - lo[k]).fold(1e-6, f64::max);
    let cell = (span / (src.len() as f64).cbrt().max(1.)).max(1e-3);
    let key = |p: &[f64; 3]| [0, 1, 2].map(|k| ((p[k] - lo[k]) / cell).floor() as i64);
    let mut grid: HashMap<[i64; 3], Vec<usize>> = HashMap::new();
    for (i, p) in src.iter().enumerate() {
        grid.entry(key(p)).or_default().push(i);
    }
    let d2 = |a: &[f64; 3], b: &[f64; 3]| (0..3).map(|k| (a[k] - b[k]).powi(2)).sum::<f64>();
    dst.par_iter().map(|p| {
        let c = key(p);
        let mut best = (f64::MAX, 0usize);
        let mut r = 0i64;
        loop {
            for x in -r..=r {
                for y in -r..=r {
                    for z in -r..=r {
                        if x.abs().max(y.abs()).max(z.abs()) != r {
                            continue;
                        }
                        if let Some(list) = grid.get(&[c[0] + x, c[1] + y, c[2] + z]) {
                            for &i in list {
                                let d = d2(&src[i], p);
                                if d < best.0 {
                                    best = (d, i);
                                }
                            }
                        }
                    }
                }
            }
            // Any point outside the searched cube is at least r*cell away.
            if best.0 <= ((r as f64) * cell).powi(2) || r > 4096 {
                return best.1;
            }
            r += 1;
        }
    }).collect()
}

/// Upper bound of CVehicleModelInfo::gRestoreEntries entries the rendered atomics use (wheels four times).
fn restore_entries(d: &Dff) -> usize {
    let mut total = 0;
    for a in &d.atomics {
        let name = d.frames[a.frame].name.to_lowercase();
        if name.ends_with("_vlo") {
            continue;
        }
        let mut n = 0;
        for m in &d.geometries[a.geometry].materials {
            let t = m.texture.as_ref().map(|t| t.name.to_lowercase()).unwrap_or_default();
            if t == "vehiclelights128" {
                n += 3;
            } else if PAINT.iter().any(|c| c[..] == m.color[..3]) {
                n += 1;
            }
            if t.starts_with('#') {
                n += 1;
            }
            if m.color[3] < 255 {
                n += 1;
            }
        }
        total += n * if name == "wheel" { 4 } else { 1 };
    }
    total
}

/// Bounds of every atomic in model space.
fn model_bounds(d: &Dff) -> Option<([f64; 3], [f64; 3])> {
    let pts: Vec<[f64; 3]> = d.atomics.iter().flat_map(|a| {
        let w = world(d, a.frame);
        Mesh::from_geometry(&d.geometries[a.geometry]).pos.into_iter().map(move |p| w.point(p))
    }).collect();
    bounds(pts.iter())
}

/// Puts kept geometry plugins back into the built clump's geometry list.
fn reinsert(bytes: Vec<u8>, kept: &HashMap<usize, Vec<Chunk>>) -> Result<Vec<u8>> {
    // A base read from an IMG keeps its sector padding after its chunks (a UV animation dictionary may come
    // before the clump); the padding is not a chunk and is dropped.
    let mut end = 0;
    while end + 12 <= bytes.len() && !bytes[end..].iter().all(|b| *b == 0) {
        let len = u32::from_le_bytes(bytes[end + 4..end + 8].try_into().unwrap()) as usize;
        end = (end + 12 + len).min(bytes.len());
    }
    let end = if end == 0 { bytes.len() } else { end };
    if kept.values().all(Vec::is_empty) {
        return Ok(bytes[..end].to_vec());
    }
    let mut top = parse_chunks(&bytes[..end]).context("reading the built clump")?;
    let clump = top.iter_mut().find(|c| c.kind == 0x10).context("no clump")?;
    let mut nodes = parse_chunks(&clump.payload)?;
    let list = nodes.iter_mut().find(|c| c.kind == 0x1A).context("no geometry list")?;
    let mut geometries = parse_chunks(&list.payload)?;
    for (gi, chunks) in kept {
        let Some(g) = geometries.iter_mut().filter(|c| c.kind == 0xF).nth(*gi) else { bail!("geometry {gi} missing after build") };
        let mut parts = parse_chunks(&g.payload)?;
        let ext = match parts.iter_mut().find(|c| c.kind == 3) {
            Some(e) => e,
            None => {
                parts.push(Chunk { kind: 3, version: g.version, payload: Vec::new() });
                parts.last_mut().unwrap()
            }
        };
        let mut inner = parse_chunks(&ext.payload)?;
        inner.retain(|c| !chunks.iter().any(|k| k.kind == c.kind));
        inner.extend(chunks.iter().cloned());
        ext.payload = write_chunks(&inner)?;
        g.payload = write_chunks(&parts)?;
    }
    list.payload = write_chunks(&geometries)?;
    clump.payload = write_chunks(&nodes)?;
    write_chunks(&top)
}

fn quat_xf(p: &[f64; 7], conjugate: bool) -> Xf {
    let s = if conjugate { -1. } else { 1. };
    let (x, y, z, w) = (s * p[3], s * p[4], s * p[5], p[6]);
    let m = [
        [1. - 2. * (y * y + z * z), 2. * (x * y - z * w), 2. * (x * z + y * w)],
        [2. * (x * y + z * w), 1. - 2. * (x * x + z * z), 2. * (y * z - x * w)],
        [2. * (x * z - y * w), 2. * (y * z + x * w), 1. - 2. * (x * x + y * y)],
    ];
    Xf { m, t: [p[0], p[1], p[2]] }
}

/// Runs one merge and returns the new DFF.
pub fn merge(job: &Job) -> Result<(Vec<u8>, Report)> {
    let mut report = Report::default();
    let mut base = Dff::parse(&job.base).context("base DFF")?;
    let src = Dff::parse(&job.mesh).context("mesh DFF")?;
    // Mesh parts in mesh model space.
    let mut parts: Vec<(usize, Mesh)> = parts_of(&src).into_iter().map(|(f, m)| (f, m.transform(&world(&src, f)))).collect();
    let src_nodes = hanim_nodes(&src);
    for (data, frame, socket_from) in &job.attach {
        let a = Dff::parse(data).context("attachment DFF")?;
        // Names may have been cut to San Andreas' 23 characters.
        let by_name = |d: &Dff, n: &str| d.frames.iter().position(|x| x.name.eq_ignore_ascii_case(n) || (n.len() > 23 && n.is_char_boundary(23) && x.name.eq_ignore_ascii_case(&n[..23])));
        let (f, at) = match by_name(&src, frame) {
            Some(f) => (f, world(&src, f)),
            None => {
                let borrowed = match socket_from {
                    Some(other) => {
                        let o = Dff::parse(other).context("socket DFF")?;
                        by_name(&o, frame).and_then(|sf| {
                            let parent = o.frames[sf].parent;
                            let bone = by_name(&src, &o.frames[usize::try_from(parent).ok()?].name)?;
                            Some((bone, world(&src, bone) * Xf::from_mat4(&o.frames[sf].transform)))
                        })
                    }
                    None => None,
                };
                let Some(found) = borrowed else {
                    report.notes.push(format!("attachment left out: no frame {frame}"));
                    continue;
                };
                report.notes.push(format!("attachment {frame}: socket taken from another skeleton"));
                found
            }
        };
        let mut mesh = Mesh::default();
        for (af, m) in parts_of(&a) {
            mesh.append(&m.transform(&(at * world(&a, af))));
        }
        // Rigidly on the nearest ancestor that is a skin bone.
        let mut bone = f as i32;
        let mut node = None;
        while bone >= 0 {
            if let Some(h) = &src.frames[bone as usize].hanim {
                node = src_nodes.iter().position(|&id| id == h.id);
                if node.is_some() {
                    break;
                }
            }
            bone = src.frames[bone as usize].parent;
        }
        if let (Some(k), true) = (node, parts.iter().any(|(_, m)| !m.skin.is_empty())) {
            mesh.skin = vec![([k as u8, 0, 0, 0], [1., 0., 0., 0.]); mesh.pos.len()];
            let (_, target) = parts.iter_mut().find(|(_, m)| !m.skin.is_empty()).unwrap();
            target.append(&mesh);
        } else {
            parts.push((f, mesh));
        }
    }
    let base_bounds = model_bounds(&base);
    let mesh_bounds = bounds(parts.iter().flat_map(|(_, m)| m.pos.iter()));
    let (Some(bb), Some(mb)) = (base_bounds, mesh_bounds) else { bail!("base or mesh has no geometry") };
    if !overlap(bb, mb) {
        // A mesh in world space: undo the placement that fits best.
        let mut best: Option<(f64, Xf)> = None;
        for p in &job.placements {
            for conj in [true, false] {
                let inv = quat_xf(p, conj).inverse();
                let mut corners = Vec::new();
                for i in 0..8 {
                    let c = [if i & 1 == 0 { mb.0[0] } else { mb.1[0] }, if i & 2 == 0 { mb.0[1] } else { mb.1[1] }, if i & 4 == 0 { mb.0[2] } else { mb.1[2] }];
                    corners.push(inv.point(c));
                }
                let b = bounds(corners.iter()).unwrap();
                if overlap(bb, b) && best.as_ref().is_none_or(|(s, _)| score(bb, b) < *s) {
                    best = Some((score(bb, b), inv));
                }
            }
        }
        let Some((_, inv)) = best else { bail!("mesh bounds overlap neither the base model nor any of its placements") };
        parts = parts.into_iter().map(|(f, m)| (f, m.transform(&inv))).collect();
        report.world_space = true;
    }
    let base_skinned = base.atomics.iter().position(|a| base.geometries[a.geometry].skin.is_some());
    let mesh_skinned = parts.iter().any(|(_, m)| !m.skin.is_empty());
    let mut kept_plugins: HashMap<usize, Vec<Chunk>> = HashMap::new();
    let mut done: HashSet<usize> = HashSet::new();
    if let (Some(ai), true) = (base_skinned, mesh_skinned) {
        rebind(&mut base, ai, &src, &src_nodes, parts, job, &mut report, &mut kept_plugins)?;
        done.insert(base.atomics[ai].frame);
    } else {
        let names: HashMap<String, usize> = base.frames.iter().enumerate().map(|(i, f)| (f.name.to_lowercase(), i)).collect();
        let by_frame: HashMap<usize, usize> = base.atomics.iter().enumerate().map(|(i, a)| (a.frame, i)).collect();
        let whole = parts.clone();
        // Skinned mesh parts onto a rigid base: split by dominant bone.
        let mut rigid = Vec::new();
        for (f, m) in parts {
            if m.skin.is_empty() || src_nodes.is_empty() {
                rigid.push((f, m));
                continue;
            }
            let mut by_bone: HashMap<u8, Vec<usize>> = HashMap::new();
            for (t, tri) in m.tris.iter().enumerate() {
                let dom: Vec<u8> = tri.iter().map(|&v| {
                    let (b, w) = m.skin[v as usize];
                    b[(0..4).max_by(|&i, &j| w[i].total_cmp(&w[j])).unwrap()]
                }).collect();
                let bone = if dom[1] == dom[2] { dom[1] } else { dom[0] };
                by_bone.entry(bone).or_default().push(t);
            }
            for (bone, tris) in by_bone {
                let frame = src_nodes.get(bone as usize).and_then(|&id| frame_of_bone(&src, id)).unwrap_or(f);
                let mut part = m.clone();
                part.skin.clear();
                let keep: HashSet<usize> = tris.into_iter().collect();
                let (t2, m2): (Vec<_>, Vec<_>) = part.tris.iter().zip(&part.tri_mat).enumerate().filter(|(i, _)| keep.contains(i)).map(|(_, (t, m))| (*t, *m)).unzip();
                part.tris = t2;
                part.tri_mat = m2;
                part.prune(&vec![true; part.mats.len()]);
                rigid.push((frame, part));
            }
        }
        let multi = rigid.iter().map(|(f, _)| *f).collect::<HashSet<_>>().len() > 1 || job.vehicle;
        let mut groups: HashMap<usize, Mesh> = HashMap::new();
        if multi {
            for (f, m) in rigid {
                let mut at = f as i32;
                let mut target = None;
                while at >= 0 {
                    if let Some(&i) = names.get(&src.frames[at as usize].name.to_lowercase())
                        && by_frame.contains_key(&i)
                    {
                        target = Some(i);
                        break;
                    }
                    at = src.frames[at as usize].parent;
                }
                let name = src.frames[f].name.clone();
                if target.is_none() && !name.to_lowercase().ends_with("_dam") {
                    target = job.fallback_frame.as_ref().and_then(|n| names.get(&n.to_lowercase())).copied().filter(|i| by_frame.contains_key(i));
                    if target.is_some() {
                        report.notes.push(format!("{name} onto {}", job.fallback_frame.as_deref().unwrap_or("")));
                    }
                }
                let Some(t) = target else {
                    report.unmatched.push(name);
                    continue;
                };
                let local = m.transform(&world(&base, t).inverse());
                groups.entry(t).or_default().append(&local);
            }
        }
        if groups.is_empty() {
            ensure!(!job.vehicle, "no mesh part matches a base frame");
            // One piece onto the main atomic.
            let main: Vec<usize> = base.atomics.iter().enumerate().filter(|(_, a)| !special_atomic(&base.frames[a.frame].name)).map(|(i, _)| i).collect();
            ensure!(!main.is_empty(), "base has no main atomic");
            let mut all = Mesh::default();
            for (_, m) in &whole {
                let mut m = m.clone();
                m.skin.clear();
                all.append(&m);
            }
            let named: Vec<usize> = main.iter().copied().filter(|&i| base.frames[base.atomics[i].frame].name.eq_ignore_ascii_case(&base.frames[0].name)).collect();
            if main.len() == 1 || named.len() == 1 {
                let frame = base.atomics[if main.len() == 1 { main[0] } else { named[0] }].frame;
                groups.insert(frame, all.transform(&world(&base, frame).inverse()));
            } else {
                // Several pieces in the base (e.g. the moving parts of an animated object): every triangle goes to
                // the piece whose geometry is nearest, so each part keeps its own frame (and animation).
                let (mut pts, mut owner) = (Vec::new(), Vec::new());
                for &ai in &main {
                    let a = &base.atomics[ai];
                    let w = world(&base, a.frame);
                    for p in Mesh::from_geometry(&base.geometries[a.geometry]).pos {
                        pts.push(w.point(p));
                        owner.push(ai);
                    }
                }
                ensure!(!pts.is_empty(), "base has {} main atomics and no geometry", main.len());
                let centroids: Vec<[f64; 3]> = all.tris.iter().map(|t| {
                    let [a, b, c] = t.map(|i| all.pos[i as usize]);
                    [0, 1, 2].map(|k| (a[k] + b[k] + c[k]) / 3.)
                }).collect();
                let near = nearest(&pts, &centroids);
                for &ai in &main {
                    let mut piece = all.clone();
                    let keep: Vec<bool> = near.iter().map(|&n| owner[n] == ai).collect();
                    let (tris, tri_mat): (Vec<_>, Vec<_>) = piece.tris.iter().zip(&piece.tri_mat).zip(&keep).filter(|(_, k)| **k).map(|((t, m), _)| (*t, *m)).unzip();
                    piece.tris = tris;
                    piece.tri_mat = tri_mat;
                    piece.prune(&[]);
                    if piece.tris.is_empty() {
                        report.notes.push(format!("{} keeps its own geometry: no part of the mesh is nearest to it", base.frames[base.atomics[ai].frame].name));
                        continue;
                    }
                    let frame = base.atomics[ai].frame;
                    groups.insert(frame, piece.transform(&world(&base, frame).inverse()));
                }
                report.notes.push(format!("one-piece mesh split over {} base pieces by proximity", main.len()));
            }
        }
        for (data, frame, mirror) in &job.parts {
            let Some(&f) = names.get(&frame.to_lowercase()) else { continue };
            let Some(&ai) = by_frame.get(&f) else { continue };
            let p = Dff::parse(data).context("part DFF")?;
            let mut mesh = Mesh::default();
            for (pf, m) in parts_of(&p) {
                mesh.append(&m.transform(&world(&p, pf)));
            }
            if *mirror {
                let old = Mesh::from_geometry(&base.geometries[base.atomics[ai].geometry]);
                let side = |m: &Mesh| m.pos.iter().map(|p| p[0]).sum::<f64>().signum();
                if !old.pos.is_empty() && !mesh.pos.is_empty() && side(&old) != side(&mesh) {
                    let flip = Xf { m: [[-1., 0., 0.], [0., 1., 0.], [0., 0., 1.]], t: [0.; 3] };
                    mesh = mesh.transform(&flip);
                }
            }
            groups.insert(f, mesh);
        }
        for (frame, mesh) in groups {
            let ai = by_frame[&frame];
            let gi = base.atomics[ai].geometry;
            let label = base.frames[frame].name.clone();
            let kept = store(&mut base, gi, mesh, job, &mut report, &label, None)?;
            kept_plugins.insert(gi, kept);
            done.insert(frame);
        }
    }
    report.kept = base.atomics.iter().filter(|a| !done.contains(&a.frame)).map(|a| base.frames[a.frame].name.clone()).collect();
    if job.vehicle {
        report.restore_entries = restore_entries(&base);
        ensure!(report.restore_entries <= 255, "{} editable-material entries exceed CVehicleModelInfo's 256", report.restore_entries);
    }
    let flat = |b: ([f64; 3], [f64; 3])| [b.0[0], b.0[1], b.0[2], b.1[0], b.1[1], b.1[2]];
    report.base_bounds = flat(bb);
    report.bounds = flat(model_bounds(&base).unwrap_or(bb));
    for f in &base.frames {
        ensure!(f.name.len() < 24, "frame name {} is 24 characters or more", f.name);
    }
    let bytes = reinsert(base.build()?, &kept_plugins)?;
    Dff::parse(&bytes).context("merged DFF failed validation")?;
    Ok((bytes, report))
}

/// Re-binds the skinned mesh parts onto the base's skinned atomic `ai`.
#[allow(clippy::too_many_arguments)]
fn rebind(base: &mut Dff, ai: usize, src: &Dff, src_nodes: &[i32], parts: Vec<(usize, Mesh)>, job: &Job, report: &mut Report, kept: &mut HashMap<usize, Vec<Chunk>>) -> Result<()> {
    let gi = base.atomics[ai].geometry;
    let base_skin = base.geometries[gi].skin.clone().context("base atomic is not skinned")?;
    let base_nodes = hanim_nodes(base);
    let base_ibm: Vec<Xf> = base_skin.inverse_bind_matrices.iter().map(Xf::from_mat4).collect();
    ensure!(base_ibm.len() <= 64, "base skeleton has {} bones", base_ibm.len());
    let base_node_of: HashMap<String, usize> = base_nodes.iter().enumerate().filter_map(|(k, &id)| frame_of_bone(base, id).map(|f| (norm_name(&base.frames[f].name), k))).collect();
    // Mesh node -> base node, by name or the nearest named ancestor.
    let mut remap = Vec::with_capacity(src_nodes.len());
    for &id in src_nodes {
        let mut f = frame_of_bone(src, id).map(|f| f as i32).unwrap_or(-1);
        let mut hit = None;
        while f >= 0 {
            if let Some(&k) = base_node_of.get(&norm_name(&src.frames[f as usize].name)) {
                hit = Some(k);
                break;
            }
            f = src.frames[f as usize].parent;
        }
        if hit.is_none() {
            report.notes.push(format!("bone {} not in the base skeleton", frame_of_bone(src, id).map(|f| src.frames[f].name.clone()).unwrap_or_default()));
        }
        remap.push(hit.unwrap_or(0));
    }
    let src_ibm: Vec<Xf> = src.geometries.iter().find_map(|g| g.skin.as_ref()).map(|s| s.inverse_bind_matrices.iter().map(Xf::from_mat4).collect()).unwrap_or_default();
    ensure!(src_ibm.len() >= src_nodes.len(), "mesh skin has fewer matrices than bones");
    // Per mesh bone: base bind world * inverse(mesh bind world).
    let corr: Vec<Xf> = (0..src_nodes.len()).map(|k| base_ibm[remap[k]].inverse() * src_ibm[k]).collect();
    let mut all = Mesh::default();
    for (_, m) in parts {
        if m.skin.is_empty() {
            continue;
        }
        let mut out = m.clone();
        for (v, (b, w)) in m.skin.iter().enumerate() {
            let total: f32 = w.iter().sum::<f32>().max(1e-6);
            let (mut p, mut n) = ([0.; 3], [0.; 3]);
            let mut nb = [0u8; 4];
            let mut nw = [0f32; 4];
            for i in 0..4 {
                let wi = (w[i] / total) as f64;
                let k = b[i] as usize;
                nb[i] = remap.get(k).copied().unwrap_or(0) as u8;
                nw[i] = w[i] / total;
                if wi <= 0. || k >= corr.len() {
                    continue;
                }
                let pp = corr[k].point(m.pos[v]);
                let nn = corr[k].dir(m.nrm[v]);
                for j in 0..3 {
                    p[j] += wi * pp[j];
                    n[j] += wi * nn[j];
                }
            }
            if nw.iter().all(|w| *w <= 0.) {
                nw = [1., 0., 0., 0.];
                p = m.pos[v];
            }
            out.pos[v] = p;
            out.nrm[v] = normalize(n);
            out.skin[v] = (nb, nw);
        }
        all.append(&out);
    }
    let ibm = base_skin.inverse_bind_matrices.clone();
    let kept_here = store(base, gi, all, job, report, "skin", Some(ibm))?;
    kept.insert(gi, kept_here);
    // Only the first atomic may be skinned (CClumpModelInfo); other base atomics stay as they are.
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padding_is_dropped_and_leading_chunks_kept() {
        let chunks = [Chunk { kind: 0x2B, version: RW_VERSION, payload: vec![1, 2, 3, 4] }, Chunk { kind: 0x10, version: RW_VERSION, payload: vec![5; 8] }];
        let mut bytes = write_chunks(&chunks).unwrap();
        let len = bytes.len();
        bytes.resize(2048, 0);
        let out = reinsert(bytes, &HashMap::new()).unwrap();
        assert_eq!(out.len(), len);
        assert_eq!(parse_chunks(&out).unwrap(), chunks);
    }

    fn quad(z: f64) -> Mesh {
        Mesh {
            pos: vec![[0., 0., z], [1., 0., z], [1., 1., z], [0., 1., z]],
            nrm: vec![[0., 0., 1.]; 4],
            uv: vec![[0., 0.], [1., 0.], [1., 1.], [0., 1.]],
            tris: vec![[0, 1, 2], [0, 2, 3]],
            tri_mat: vec![0, 0],
            mats: vec![Mat { texture: Some("a".into()), color: [255; 4] }],
            skin: Vec::new(),
        }
    }

    #[test]
    fn welding_merges_only_identical_vertices() {
        let mut m = quad(0.);
        let mut dup = quad(0.);
        dup.nrm[0] = [1., 0., 0.];
        m.append(&dup);
        m.weld();
        assert_eq!(m.pos.len(), 5, "three shared, the one with another normal kept");
        assert_eq!(m.tris.len(), 4);
    }

    #[test]
    fn decimation_respects_the_limit_and_keeps_shape() {
        let mut m = Mesh::default();
        for i in 0..40 {
            m.append(&quad(i as f64 * 0.001));
        }
        m.decimate(20);
        assert!(m.pos.len() <= 20 && !m.tris.is_empty(), "{}", m.pos.len());
        let (lo, hi) = m.bounds().unwrap();
        assert!(hi[0] - lo[0] > 0.9 && hi[1] - lo[1] > 0.9);
    }

    #[test]
    fn nearest_points_are_exact() {
        let src: Vec<[f64; 3]> = (0..500).map(|i| [(i % 10) as f64, (i / 10 % 10) as f64, (i / 100) as f64]).collect();
        let dst = vec![[3.2, 4.9, 2.1], [-5., -5., -5.], [9.4, 9.6, 4.4]];
        let got = nearest(&src, &dst);
        for (d, g) in dst.iter().zip(got) {
            let best = (0..src.len()).min_by(|&a, &b| {
                let da: f64 = (0..3).map(|k| (src[a][k] - d[k]).powi(2)).sum();
                let db: f64 = (0..3).map(|k| (src[b][k] - d[k]).powi(2)).sum();
                da.total_cmp(&db)
            }).unwrap();
            assert_eq!(g, best);
        }
    }

    #[test]
    fn vehicle_materials_become_recolour_colours() {
        let job = Job { vehicle: true, ..Default::default() };
        let mut r = Report::default();
        let m = |t: &str| Mat { texture: Some(t.into()), color: [255; 4] };
        assert_eq!(resolve(&m("VehicleColor2"), &job, &mut r).unwrap().color, [255, 0, 175, 255]);
        let g = resolve(&m("VehicleGrunge1"), &job, &mut r).unwrap();
        assert_eq!((g.texture.as_deref(), g.color), (Some("vehiclegrunge256"), [60, 255, 0, 255]));
        let l = resolve(&m("VehicleLight_RR"), &job, &mut r).unwrap();
        assert_eq!((l.texture.as_deref(), l.color), (Some("vehiclelights128"), [255, 60, 0, 255]));
        assert!(resolve(&m("TransparentCar"), &job, &mut r).is_none());
    }

    #[test]
    fn missing_textures_are_renamed_or_reported() {
        let job = Job {
            textures: ["infernus92interior128".to_string()].into_iter().collect(),
            rename: [("infernus92interior_wheel".to_string(), "infernus92interior128".to_string())].into_iter().collect(),
            ..Default::default()
        };
        let mut r = Report::default();
        let m = |t: &str| Mat { texture: Some(t.into()), color: [255; 4] };
        assert_eq!(resolve(&m("infernus92interior_wheel"), &job, &mut r).unwrap().texture.as_deref(), Some("infernus92interior128"));
        resolve(&m("bfori_skin"), &job, &mut r);
        assert_eq!(r.missing_textures, vec!["bfori_skin".to_string()]);
    }

    #[test]
    fn placements_undo_world_space() {
        let p = [100., 50., 10., 0., 0., (0.5f64).sqrt(), (0.5f64).sqrt()];
        let fwd = quat_xf(&p, false);
        let back = fwd.inverse().point(fwd.point([1., 2., 3.]));
        assert!((back[0] - 1.).abs() < 1e-9 && (back[1] - 2.).abs() < 1e-9 && (back[2] - 3.).abs() < 1e-9);
    }
}
