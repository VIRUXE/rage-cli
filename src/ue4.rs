//! Unreal Engine 4.26 cooked packages (`.uasset` + `.uexp`, unversioned, editor data filtered) as the
//! GTA Trilogy Definitive Edition ships them, and its StaticMesh / SkeletalMesh render data (the most
//! detailed LOD present) converted to a RenderWare 3.6 DFF (the GTA San Andreas layout).
//!
//! Conversion: centimetres to metres, Unreal's left-handed Y axis mirrored (x, -y, z). Skeletal bones
//! become named frames; a mesh whose vertices each follow one bone (a rigid mesh, such as a vehicle) is
//! split into one geometry per bone, any other skeletal mesh becomes one skinned geometry with an HAnim
//! hierarchy. The Definitive Edition names its material instances after the classic material they
//! replace (`MI_<texture>` or `MI_<texture>_<RRGGBBAA>`), so a material's texture is the instance name
//! without `MI_` and colour suffix, and the suffix becomes the material colour.
use anyhow::{bail, ensure, Context, Result};
use rage_formats::renderware::dff::Dff;
use rage_formats::renderware::geometry::Triangle;
use rage_formats::renderware::plugins::{BinMesh, HAnim, HAnimNode, Skin};
use rage_formats::renderware::{write_chunks, Chunk};
use rage_formats::Mat4;

/// RenderWare 3.6.0.3, the library stamp GTA San Andreas writes.
const RW: u32 = 0x1803_FFFF;
const TAG: u32 = 0x9E2A_83C1;

struct Rd<'a> {
    b: &'a [u8],
    at: usize,
}
impl<'a> Rd<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, at: 0 }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.at.checked_add(n).context("UE4 length overflow")?;
        let s = self.b.get(self.at..end).with_context(|| format!("truncated UE4 data at {}", self.at))?;
        self.at = end;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into()?))
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into()?))
    }
    fn i32(&mut self) -> Result<i32> {
        Ok(self.u32()? as i32)
    }
    fn i64(&mut self) -> Result<i64> {
        Ok(i64::from_le_bytes(self.take(8)?.try_into()?))
    }
    fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_le_bytes(self.take(4)?.try_into()?))
    }
    fn count(&mut self) -> Result<usize> {
        let n = self.i32()?;
        ensure!((0..=50_000_000).contains(&n), "implausible UE4 array length {n} at {}", self.at - 4);
        Ok(n as usize)
    }
    fn string(&mut self) -> Result<String> {
        let n = self.i32()?;
        Ok(if n >= 0 {
            String::from_utf8_lossy(self.take(n as usize)?).trim_end_matches('\0').to_string()
        } else {
            let units: Vec<u16> = self.take(n.unsigned_abs() as usize * 2)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            String::from_utf16_lossy(&units).trim_end_matches('\0').to_string()
        })
    }
    /// `TArray` written with `BulkSerialize`: element size, count, bytes.
    fn bulk(&mut self) -> Result<(usize, usize, &'a [u8])> {
        let size = self.count()?;
        let n = self.count()?;
        Ok((size, n, self.take(size.checked_mul(n).context("UE4 bulk overflow")?)?))
    }
    fn skip_u16s(&mut self) -> Result<Vec<u16>> {
        let n = self.count()?;
        (0..n).map(|_| self.u16()).collect()
    }
}

pub struct Import {
    pub name: String,
    /// The import this one sits in (a package, for top-level objects); 0 for none.
    pub outer: i32,
}
pub struct Export {
    pub class: i32,
    pub name: String,
    /// The object this export sits in (an export index, 1-based; 0 for the package itself), so the
    /// components of a level's actors, which share names such as `Mesh`, can be told apart.
    pub outer: i32,
    offset: i64,
    size: i64,
}

/// A cooked package: the `.uasset` header with the `.uexp` export data that follows it.
pub struct Package<'a> {
    names: Vec<String>,
    pub imports: Vec<Import>,
    pub exports: Vec<Export>,
    header: usize,
    uexp: &'a [u8],
}

impl<'a> Package<'a> {
    pub fn parse(uasset: &[u8], uexp: &'a [u8]) -> Result<Self> {
        let mut r = Rd::new(uasset);
        ensure!(r.u32()? == TAG, "not an Unreal package");
        let legacy = r.i32()?;
        ensure!(legacy == -7, "package file version {legacy} is not supported (only UE 4.26's -7)");
        r.i32()?;
        let (ue4, _licensee) = (r.i32()?, r.i32()?);
        ensure!(ue4 == 0, "versioned packages are not supported (only unversioned cooked ones)");
        let custom = r.count()?;
        r.take(custom * 20)?;
        let header = r.count()?;
        r.string()?;
        let flags = r.u32()?;
        ensure!(flags & 0x2000 == 0, "unversioned property serialization is not supported");
        let (name_count, name_offset) = (r.count()?, r.count()?);
        r.take(8)?; // gatherable text data
        let (export_count, export_offset, import_count, import_offset) = (r.count()?, r.count()?, r.count()?, r.count()?);
        let mut names = Vec::with_capacity(name_count);
        r.at = name_offset;
        for _ in 0..name_count {
            names.push(r.string()?);
            r.u32()?; // case-preserving hashes
        }
        let mut p = Package { names, imports: Vec::new(), exports: Vec::new(), header, uexp };
        r.at = import_offset;
        for _ in 0..import_count {
            r.take(16)?; // class package, class
            let outer = r.i32()?;
            let name = p.name(&mut r)?;
            p.imports.push(Import { name, outer });
        }
        r.at = export_offset;
        for _ in 0..export_count {
            let class = r.i32()?;
            r.take(8)?; // super, template
            let outer = r.i32()?;
            let name = p.name(&mut r)?;
            r.u32()?;
            let (size, offset) = (r.i64()?, r.i64()?);
            r.take(12 + 16 + 4 + 8 + 20)?;
            p.exports.push(Export { class, name, outer, offset, size });
        }
        Ok(p)
    }

    fn name(&self, r: &mut Rd) -> Result<String> {
        let (i, n) = (r.i32()?, r.i32()?);
        let s = self.names.get(usize::try_from(i)?).with_context(|| format!("name index {i} out of range"))?;
        Ok(if n == 0 { s.clone() } else { format!("{s}_{}", n - 1) })
    }

    /// The object name an index refers to (imports negative, exports positive).
    pub fn object(&self, index: i32) -> Option<&str> {
        match index {
            0 => None,
            i if i < 0 => self.imports.get((-i - 1) as usize).map(|x| x.name.as_str()),
            i => self.exports.get((i - 1) as usize).map(|x| x.name.as_str()),
        }
    }

    /// The package an import lives in (`/Game/...`), following its outers.
    pub fn import_package(&self, index: i32) -> Option<&str> {
        let mut i = index;
        for _ in 0..64 {
            let imp = self.imports.get(usize::try_from(-i - 1).ok()?)?;
            if imp.outer == 0 {
                return Some(&imp.name);
            }
            i = imp.outer;
        }
        None
    }

    pub fn class_of(&self, e: &Export) -> Option<&str> {
        self.object(e.class)
    }

    fn data(&self, e: &Export) -> Result<&'a [u8]> {
        let start = usize::try_from(e.offset)?.checked_sub(self.header).context("export before the header end")?;
        self.uexp.get(start..start + usize::try_from(e.size)?).with_context(|| format!("export {} outside the .uexp", e.name))
    }
}

/// Tagged property values; only the kinds the meshes need are decoded.
#[derive(Debug)]
enum Val {
    Obj(i32),
    Bool(bool),
    Int(i32),
    Float(f32),
    Name(String),
    Vec3([f32; 3]),
    Props(Vec<(String, Val)>),
    List(Vec<Val>),
    Other,
}
fn find<'v>(props: &'v [(String, Val)], name: &str) -> Option<&'v Val> {
    props.iter().find(|(n, _)| n == name).map(|(_, v)| v)
}

const NATIVE_STRUCTS: [&str; 14] = [
    "Vector", "Vector2D", "Vector4", "Rotator", "Quat", "LinearColor", "Color", "Guid", "Box", "IntPoint",
    "PerPlatformFloat", "PerPlatformInt", "SoftObjectPath", "BoxSphereBounds",
];

impl Package<'_> {
    fn props(&self, r: &mut Rd) -> Result<Vec<(String, Val)>> {
        let mut out = Vec::new();
        loop {
            let name = self.name(r)?;
            if name == "None" {
                return Ok(out);
            }
            let kind = self.name(r)?;
            let size = r.count()?;
            r.i32()?;
            let (mut structure, mut inner, mut flag) = (String::new(), String::new(), false);
            match kind.as_str() {
                "StructProperty" => {
                    structure = self.name(r)?;
                    r.take(16)?;
                }
                "BoolProperty" => flag = r.u8()? != 0,
                "ByteProperty" | "EnumProperty" => {
                    self.name(r)?;
                }
                "ArrayProperty" | "SetProperty" => inner = self.name(r)?,
                "MapProperty" => {
                    self.name(r)?;
                    self.name(r)?;
                }
                _ => {}
            }
            if r.u8()? != 0 {
                r.take(16)?;
            }
            let start = r.at;
            let end = start.checked_add(size).context("property size overflow")?;
            ensure!(end <= r.b.len(), "property {name} runs past its export");
            let val = match kind.as_str() {
                "ObjectProperty" => Val::Obj(r.i32()?),
                "BoolProperty" => Val::Bool(flag),
                "IntProperty" => Val::Int(r.i32()?),
                "FloatProperty" => Val::Float(r.f32()?),
                "NameProperty" => Val::Name(self.name(r)?),
                "StructProperty" if structure == "Vector" || structure == "Rotator" => Val::Vec3([r.f32()?, r.f32()?, r.f32()?]),
                "StructProperty" if !NATIVE_STRUCTS.contains(&structure.as_str()) => {
                    self.props(r).map(Val::Props).unwrap_or(Val::Other)
                }
                "ArrayProperty" if inner == "ObjectProperty" => {
                    let n = r.count()?;
                    Val::List((0..n).map(|_| r.i32().map(Val::Obj)).collect::<Result<_>>()?)
                }
                "ArrayProperty" if inner == "StructProperty" => {
                    let n = r.count()?;
                    self.name(r)?;
                    self.name(r)?;
                    r.take(8)?;
                    let element = self.name(r)?;
                    r.take(16)?;
                    if r.u8()? != 0 {
                        r.take(16)?;
                    }
                    if NATIVE_STRUCTS.contains(&element.as_str()) {
                        Val::Other
                    } else {
                        (0..n).map(|_| self.props(r).map(Val::Props)).collect::<Result<Vec<_>>>().map(Val::List).unwrap_or(Val::Other)
                    }
                }
                _ => Val::Other,
            };
            r.at = end;
            out.push((name, val));
        }
    }
}

/// One mesh in San Andreas space (metres, right-handed Z-up).
#[derive(Default)]
struct Lod {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    colors: Vec<[u8; 4]>,
    /// (material slot, first index, triangle count)
    sections: Vec<(usize, usize, usize)>,
    indices: Vec<u32>,
    /// Per vertex: up to four (skeleton bone, weight 0..255).
    influences: Vec<[(u16, u8); 4]>,
}

fn sa_vector(v: [f32; 3], scale: f32) -> [f32; 3] {
    [v[0] * scale, -v[1] * scale, v[2] * scale]
}

/// `FPositionVertexBuffer`, `FStaticMeshVertexBuffer` (UV 0 and normals) and the vertex count.
fn vertex_buffers(r: &mut Rd, lod: &mut Lod) -> Result<usize> {
    r.u32()?; // stride
    let n = r.count()?;
    let (size, count, data) = r.bulk()?;
    ensure!(size == 12 && count == n, "unexpected position buffer ({size}-byte x {count})");
    lod.positions = data.chunks_exact(12).map(|c| {
        let f = |i: usize| f32::from_le_bytes(c[i * 4..i * 4 + 4].try_into().unwrap());
        sa_vector([f(0), f(1), f(2)], 0.01)
    }).collect();
    r.take(2)?;
    let (uv_sets, count) = (r.u32()? as usize, r.count()?);
    let (full_uvs, wide_tangents) = (r.i32()? != 0, r.i32()? != 0);
    ensure!(count == n && uv_sets >= 1, "vertex buffer disagrees with positions");
    let (_, tn, tangents) = r.bulk()?;
    let (_, un, uvs) = r.bulk()?;
    ensure!(tn == n && un > 0, "vertex buffer sizes disagree");
    let tangent_size = if wide_tangents { 16 } else { 8 };
    ensure!(tangents.len() == n * tangent_size, "tangent buffer size");
    lod.normals = tangents.chunks_exact(tangent_size).map(|t| {
        let v = if wide_tangents {
            let s = |i: usize| i16::from_le_bytes([t[8 + i * 2], t[9 + i * 2]]) as f32 / 32767.;
            [s(0), s(1), s(2)]
        } else {
            [t[4] as i8 as f32 / 127., t[5] as i8 as f32 / 127., t[6] as i8 as f32 / 127.]
        };
        sa_vector(v, 1.)
    }).collect();
    let uv_size = if full_uvs { 8 } else { 4 };
    ensure!(uvs.len() == n * uv_sets * uv_size, "UV buffer size");
    lod.uvs = uvs.chunks_exact(uv_size * uv_sets).map(|c| {
        if full_uvs {
            [f32::from_le_bytes(c[0..4].try_into().unwrap()), f32::from_le_bytes(c[4..8].try_into().unwrap())]
        } else {
            [half(u16::from_le_bytes([c[0], c[1]])), half(u16::from_le_bytes([c[2], c[3]]))]
        }
    }).collect();
    Ok(n)
}

fn half(h: u16) -> f32 {
    let (sign, exp, frac) = ((h >> 15) as u32, ((h >> 10) & 0x1f) as u32, (h & 0x3ff) as u32);
    let bits = match exp {
        0 if frac == 0 => sign << 31,
        0 => {
            let mut e = 127 - 15 + 1;
            let mut f = frac;
            while f & 0x400 == 0 {
                f <<= 1;
                e -= 1;
            }
            (sign << 31) | (e << 23) | ((f & 0x3ff) << 13)
        }
        31 => (sign << 31) | 0x7f80_0000 | (frac << 13),
        _ => (sign << 31) | ((exp + 127 - 15) << 23) | (frac << 13),
    };
    f32::from_bits(bits)
}

/// `FColorVertexBuffer`: BGRA in the file, RGBA out.
fn color_buffer(r: &mut Rd, n: usize) -> Result<Vec<[u8; 4]>> {
    r.take(2)?;
    r.u32()?;
    if r.count()? == 0 {
        return Ok(Vec::new());
    }
    let (size, count, data) = r.bulk()?;
    ensure!(size == 4 && count == n, "colour buffer disagrees with positions");
    Ok(data.chunks_exact(4).map(|c| [c[2], c[1], c[0], c[3]]).collect())
}

fn index_buffer(size: usize, data: &[u8]) -> Result<Vec<u32>> {
    Ok(match size {
        2 => data.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]) as u32).collect(),
        4 => data.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect(),
        1 => bail!("unsupported 1-byte index buffer"),
        _ => bail!("unsupported {size}-byte index buffer"),
    })
}

struct Socket {
    name: String,
    location: [f32; 3],
    rotation: [f32; 3],
}

struct StaticMesh {
    materials: Vec<i32>,
    lod: Lod,
    sockets: Vec<Socket>,
}

fn static_mesh(p: &Package, e: &Export) -> Result<StaticMesh> {
    let mut r = Rd::new(p.data(e)?);
    let props = p.props(&mut r)?;
    let materials = match find(&props, "StaticMaterials") {
        Some(Val::List(items)) => items.iter().map(|m| match m {
            Val::Props(m) => match find(m, "MaterialInterface") { Some(Val::Obj(i)) => *i, _ => 0 },
            _ => 0,
        }).collect(),
        _ => Vec::new(),
    };
    let mut sockets = Vec::new();
    if let Some(Val::List(list)) = find(&props, "Sockets") {
        for s in list {
            let Val::Obj(i) = s else { continue };
            let Some(se) = usize::try_from(*i - 1).ok().and_then(|i| p.exports.get(i)) else { continue };
            let sp = p.props(&mut Rd::new(p.data(se)?))?;
            let v = |n| match find(&sp, n) { Some(Val::Vec3(v)) => *v, _ => [0.; 3] };
            let name = socket_name(p, se).unwrap_or_else(|_| se.name.clone());
            sockets.push(Socket { name, location: v("RelativeLocation"), rotation: v("RelativeRotation") });
        }
    }
    r.i32()?; // object GUID flag
    let strip = r.take(2)?;
    ensure!(strip[0] & 1 != 0, "static mesh with editor data is not supported");
    ensure!(r.i32()? != 0, "uncooked static mesh");
    r.take(8 + 16)?; // body setup, nav collision, lighting GUID
    let n = r.count()?;
    r.take(4 * n)?;
    // The first LOD with data: LODs cooked out for the platform carry only their sections.
    let (mut lod, mut found) = (Lod::default(), false);
    for _ in 0..r.count()? {
        let flags = r.take(2)?;
        let n = r.count()?;
        lod = Lod::default();
        for _ in 0..n {
            let (material, first, triangles) = (r.i32()?, r.u32()?, r.u32()?);
            r.take(4 * 6)?;
            lod.sections.push((usize::try_from(material)?, first as usize, triangles as usize));
        }
        r.f32()?;
        let (cooked_out, inlined) = (r.i32()? != 0, r.i32()? != 0);
        if cooked_out {
            continue;
        }
        ensure!(inlined && flags[0] & 2 == 0, "LOD is streamed or stripped (not supported)");
        found = true;
        break;
    }
    ensure!(found, "static mesh has no LOD with data");
    r.take(2)?;
    let n = vertex_buffers(&mut r, &mut lod)?;
    lod.colors = color_buffer(&mut r, n)?;
    r.i32()?; // 32-bit flag; the bulk element size says it
    let (size, _, data) = r.bulk()?;
    lod.indices = index_buffer(if size == 1 { 2 } else { size }, data)?;
    Ok(StaticMesh { materials, lod, sockets })
}

fn socket_name(p: &Package, e: &Export) -> Result<String> {
    let mut r = Rd::new(p.data(e)?);
    loop {
        let name = p.name(&mut r)?;
        ensure!(name != "None", "socket has no name");
        let kind = p.name(&mut r)?;
        let size = r.count()?;
        r.i32()?;
        match kind.as_str() {
            "StructProperty" => {
                p.name(&mut r)?;
                r.take(16)?;
            }
            "BoolProperty" => {
                r.u8()?;
            }
            "ByteProperty" | "EnumProperty" | "ArrayProperty" | "SetProperty" => {
                p.name(&mut r)?;
            }
            "MapProperty" => {
                p.name(&mut r)?;
                p.name(&mut r)?;
            }
            _ => {}
        }
        if r.u8()? != 0 {
            r.take(16)?;
        }
        if name == "SocketName" && kind == "NameProperty" {
            return p.name(&mut r);
        }
        r.take(size)?;
    }
}

struct Bone {
    name: String,
    parent: i32,
    /// Local transform in SA space.
    local: Xf,
}

struct SkeletalMesh {
    materials: Vec<i32>,
    bones: Vec<Bone>,
    lod: Lod,
}

fn skeletal_mesh(p: &Package, e: &Export) -> Result<SkeletalMesh> {
    let mut r = Rd::new(p.data(e)?);
    let props = p.props(&mut r)?;
    let colors = matches!(find(&props, "bHasVertexColors"), Some(Val::Bool(true)));
    let materials = skeletal_materials(p, &mut r)?.into_iter().map(|(m, _)| m).collect();
    let mut bones = Vec::new();
    for _ in 0..r.count()? {
        let name = p.name(&mut r)?;
        bones.push(Bone { name, parent: r.i32()?, local: Xf::IDENTITY });
    }
    let n = r.count()?;
    ensure!(n == bones.len(), "bone pose count disagrees with bones");
    for bone in &mut bones {
        let f: Vec<f32> = (0..10).map(|_| r.f32()).collect::<Result<_>>()?;
        bone.local = Xf::from_ue([f[0], f[1], f[2], f[3]], [f[4], f[5], f[6]], [f[7], f[8], f[9]]);
    }
    for (i, b) in bones.iter().enumerate() {
        ensure!(b.parent < i as i32, "bone {} is listed before its parent", b.name);
    }
    let n = r.count()?;
    r.take(n * 12)?; // name to index map
    ensure!(r.i32()? != 0, "uncooked skeletal mesh");
    ensure!(r.count()? >= 1, "skeletal mesh has no LODs");
    r.take(2)?;
    let (cooked_out, inlined) = (r.i32()? != 0, r.i32()? != 0);
    ensure!(!cooked_out && inlined, "LOD 0 is streamed (not supported)");
    r.skip_u16s()?; // required bones
    struct Section {
        material: usize,
        first: usize,
        triangles: usize,
        base: usize,
        vertices: usize,
        bone_map: Vec<u16>,
    }
    let mut sections = Vec::new();
    for _ in 0..r.count()? {
        let strip = r.take(2)?;
        let material = r.u16()? as usize;
        let (first, triangles) = (r.u32()? as usize, r.u32()? as usize);
        r.take(9)?; // recompute tangent, its mask channel, cast shadow
        let base = r.u32()? as usize;
        ensure!(r.count()? == 0, "cloth sections are not supported");
        let bone_map = r.skip_u16s()?;
        let vertices = r.count()?;
        r.take(4 + 2 + 20)?; // max influences, cloth asset index, clothing data
        if strip[1] & 1 == 0 {
            let n = r.count()?;
            r.take(4 * n)?;
            let n = r.count()?;
            r.take(8 * n)?;
        }
        r.i32()?; // disabled
        sections.push(Section { material, first, triangles, base, vertices, bone_map });
    }
    r.skip_u16s()?; // active bones
    r.u32()?; // buffers size
    r.take(2)?;
    r.u8()?;
    let (size, _, data) = r.bulk()?;
    let mut lod = Lod { indices: index_buffer(size, data)?, ..Default::default() };
    let n = vertex_buffers(&mut r, &mut lod)?;
    // FSkinWeightVertexBuffer
    r.take(2)?;
    let variable = r.i32()? != 0;
    ensure!(!variable, "variable bones per vertex is not supported");
    let max = r.u32()? as usize;
    r.u32()?;
    ensure!(r.count()? == n, "skin weights disagree with positions");
    let wide = r.i32()? != 0;
    let (_, _, weights) = r.bulk()?;
    let index_size = if wide { 2 } else { 1 };
    let stride = max * (index_size + 1);
    ensure!((1..=12).contains(&max) && weights.len() == n * stride, "skin weight buffer size");
    let mut owner = vec![usize::MAX; n];
    for (s, sec) in sections.iter().enumerate() {
        let end = (sec.base + sec.vertices).min(n);
        owner[sec.base.min(end)..end].fill(s);
    }
    lod.influences = Vec::with_capacity(n);
    for v in 0..n {
        let w = &weights[v * stride..(v + 1) * stride];
        let map = &sections.get(owner[v]).context("vertex outside every section")?.bone_map;
        let mut out = [(0u16, 0u8); 4];
        let mut pairs: Vec<(u16, u8)> = (0..max).map(|k| {
            let local = if wide { u16::from_le_bytes([w[k * 2], w[k * 2 + 1]]) } else { w[k] as u16 };
            (map.get(local as usize).copied().unwrap_or(0), w[max * index_size + k])
        }).filter(|x| x.1 > 0).collect();
        pairs.sort_by_key(|p| std::cmp::Reverse(p.1));
        for (k, pair) in pairs.into_iter().take(4).enumerate() {
            out[k] = pair;
        }
        ensure!(out.iter().all(|(b, _)| (*b as usize) < bones.len()), "skin weight bone out of range");
        lod.influences.push(out);
    }
    if colors {
        // The colour buffer follows the skin weight lookup buffer's header (no data at fixed
        // bones per vertex). Colours are optional: a layout surprise drops them, not the mesh.
        lod.colors = r.take(14).and_then(|_| color_buffer(&mut r, n)).unwrap_or_default();
    }
    lod.sections = sections.iter().map(|s| (s.material, s.first, s.triangles)).collect();
    Ok(SkeletalMesh { materials, bones, lod })
}

/// Rigid transform (rotation columns + translation) in SA space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Xf {
    pub(crate) m: [[f64; 3]; 3],
    pub(crate) t: [f64; 3],
}
impl Xf {
    /// From a RenderWare frame matrix as rage-formats keeps it (right, up, at, position rows).
    pub(crate) fn from_mat4(x: &Mat4) -> Xf {
        let f = &x.0;
        let mut m = [[0.; 3]; 3];
        for (i, row) in m.iter_mut().enumerate() {
            for (j, v) in row.iter_mut().enumerate() {
                *v = f[4 * j + i] as f64;
            }
        }
        Xf { m, t: [f[12] as f64, f[13] as f64, f[14] as f64] }
    }
    pub(crate) fn det(&self) -> f64 {
        let a = &self.m;
        a[0][0] * (a[1][1] * a[2][2] - a[1][2] * a[2][1]) - a[0][1] * (a[1][0] * a[2][2] - a[1][2] * a[2][0])
            + a[0][2] * (a[1][0] * a[2][1] - a[1][1] * a[2][0])
    }
    const IDENTITY: Xf = Xf { m: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]], t: [0.; 3] };
    /// Unreal (quaternion x y z w, translation cm, scale), mirrored into SA space.
    fn from_ue(q: [f32; 4], t: [f32; 3], s: [f32; 3]) -> Xf {
        let [x, y, z, w] = q.map(|v| v as f64);
        let len = (x * x + y * y + z * z + w * w).sqrt().max(1e-12);
        let (x, y, z, w) = (x / len, y / len, z / len, w / len);
        let r = [
            [1. - 2. * (y * y + z * z), 2. * (x * y - z * w), 2. * (x * z + y * w)],
            [2. * (x * y + z * w), 1. - 2. * (x * x + z * z), 2. * (y * z - x * w)],
            [2. * (x * z - y * w), 2. * (y * z + x * w), 1. - 2. * (x * x + y * y)],
        ];
        let sign = [1., -1., 1.];
        let mut m = [[0.; 3]; 3];
        for i in 0..3 {
            for j in 0..3 {
                m[i][j] = sign[i] * sign[j] * r[i][j] * s[j] as f64;
            }
        }
        Xf { m, t: [t[0] as f64 / 100., -t[1] as f64 / 100., t[2] as f64 / 100.] }
    }
    pub(crate) fn mul(&self, o: &Xf) -> Xf {
        let mut m = [[0.; 3]; 3];
        for i in 0..3 {
            for j in 0..3 {
                m[i][j] = (0..3).map(|k| self.m[i][k] * o.m[k][j]).sum();
            }
        }
        Xf { m, t: self.point(o.t) }
    }
    pub(crate) fn point(&self, p: [f64; 3]) -> [f64; 3] {
        let mut out = self.t;
        for i in 0..3 {
            for k in 0..3 {
                out[i] += self.m[i][k] * p[k];
            }
        }
        out
    }
    pub(crate) fn dir(&self, p: [f64; 3]) -> [f64; 3] {
        let mut out = [0.; 3];
        for i in 0..3 {
            for k in 0..3 {
                out[i] += self.m[i][k] * p[k];
            }
        }
        out
    }
    pub(crate) fn inverse(&self) -> Xf {
        let a = &self.m;
        let det = a[0][0] * (a[1][1] * a[2][2] - a[1][2] * a[2][1]) - a[0][1] * (a[1][0] * a[2][2] - a[1][2] * a[2][0])
            + a[0][2] * (a[1][0] * a[2][1] - a[1][1] * a[2][0]);
        let d = if det.abs() < 1e-12 { 1. } else { 1. / det };
        let m = [
            [(a[1][1] * a[2][2] - a[1][2] * a[2][1]) * d, (a[0][2] * a[2][1] - a[0][1] * a[2][2]) * d, (a[0][1] * a[1][2] - a[0][2] * a[1][1]) * d],
            [(a[1][2] * a[2][0] - a[1][0] * a[2][2]) * d, (a[0][0] * a[2][2] - a[0][2] * a[2][0]) * d, (a[0][2] * a[1][0] - a[0][0] * a[1][2]) * d],
            [(a[1][0] * a[2][1] - a[1][1] * a[2][0]) * d, (a[0][1] * a[2][0] - a[0][0] * a[2][1]) * d, (a[0][0] * a[1][1] - a[0][1] * a[1][0]) * d],
        ];
        let inv = Xf { m, t: [0.; 3] };
        let t = inv.dir(self.t);
        Xf { m, t: [-t[0], -t[1], -t[2]] }
    }
    /// RenderWare frame matrix: right, up, at (the rotation's columns), position.
    fn rw(&self) -> [f32; 12] {
        let m = &self.m;
        [m[0][0], m[1][0], m[2][0], m[0][1], m[1][1], m[2][1], m[0][2], m[1][2], m[2][2], self.t[0], self.t[1], self.t[2]].map(|v| v as f32)
    }
    fn mat4(&self) -> Mat4 {
        let f = self.rw();
        Mat4([f[0], f[1], f[2], 0., f[3], f[4], f[5], 0., f[6], f[7], f[8], 0., f[9], f[10], f[11], 1.])
    }
}

/// A DFF material: texture name (if any) and colour.
#[derive(Clone, Debug, PartialEq)]
pub struct Material {
    pub texture: Option<String>,
    pub color: [u8; 4],
}

/// Texture and colour for a material instance, following the Definitive Edition's naming.
pub fn material_from(instance: &str) -> Material {
    let stem = instance.strip_prefix("MI_").or_else(|| instance.strip_prefix("Mi_")).or_else(|| instance.strip_prefix("mi_")).unwrap_or(instance);
    let (stem, color) = match stem.rsplit_once('_') {
        Some((head, hex)) if hex.len() == 8 && hex.chars().all(|c| c.is_ascii_hexdigit()) => {
            let v = u32::from_str_radix(hex, 16).unwrap();
            (head, v.to_be_bytes())
        }
        _ => (stem, [255; 4]),
    };
    Material { texture: (!stem.is_empty()).then(|| stem.to_string()), color }
}

pub struct Frame {
    pub name: String,
    pub parent: i32,
    xf: Xf,
    pub hanim: Option<HAnim>,
}
pub struct Geometry {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub colors: Vec<[u8; 4]>,
    pub triangles: Vec<Triangle>,
    pub materials: Vec<Material>,
    pub skin: Option<Skin>,
}

/// A clump: frames, geometries and (frame, geometry) atomics.
pub struct Model {
    pub frames: Vec<Frame>,
    pub geometries: Vec<Geometry>,
    pub atomics: Vec<(usize, usize)>,
}

fn chunk(kind: u32, payload: Vec<u8>) -> Chunk {
    Chunk { kind, version: RW, payload }
}
fn put(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn putf(out: &mut Vec<u8>, v: f32) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn rw_string(s: &str) -> Vec<u8> {
    let mut b = s.as_bytes().to_vec();
    b.push(0);
    b.resize(b.len().div_ceil(4) * 4, 0);
    b
}

impl Model {
    /// Writes the clump as a GTA SA DFF, read back through rage-formats before it is returned.
    pub fn dff(&self) -> Result<Vec<u8>> {
        let mut frames = Vec::new();
        put(&mut frames, self.frames.len() as u32);
        let mut extensions = Vec::new();
        for f in &self.frames {
            for v in f.xf.rw() {
                putf(&mut frames, v);
            }
            put(&mut frames, f.parent as u32);
            put(&mut frames, 0);
            let mut plugins = Vec::new();
            if let Some(h) = &f.hanim {
                plugins.push(chunk(0x11E, h.build()?));
            }
            if !f.name.is_empty() {
                // San Andreas copies frame names into 24-byte buffers: keep 23 bytes.
                let name = &f.name.as_bytes()[..f.name.len().min(23)];
                plugins.push(chunk(0x253F2FE, name.to_vec()));
            }
            extensions.push(chunk(3, write_chunks(&plugins)?));
        }
        let mut frame_list = vec![chunk(1, frames)];
        frame_list.extend(extensions);
        let mut geometries = vec![chunk(1, (self.geometries.len() as u32).to_le_bytes().to_vec())];
        for g in &self.geometries {
            geometries.push(g.chunk()?);
        }
        let mut clump = Vec::new();
        put(&mut clump, self.atomics.len() as u32);
        put(&mut clump, 0);
        put(&mut clump, 0);
        let mut nodes = vec![chunk(1, clump), chunk(0xE, write_chunks(&frame_list)?), chunk(0x1A, write_chunks(&geometries)?)];
        for (frame, geometry) in &self.atomics {
            let mut a = Vec::new();
            for v in [*frame as u32, *geometry as u32, 5, 0] {
                put(&mut a, v);
            }
            nodes.push(chunk(0x14, write_chunks(&[chunk(1, a), chunk(3, Vec::new())])?));
        }
        nodes.push(chunk(3, Vec::new()));
        let bytes = write_chunks(&[chunk(0x10, write_chunks(&nodes)?)])?;
        Dff::parse(&bytes).context("converted DFF failed validation")?;
        Ok(bytes)
    }
}

impl Geometry {
    fn chunk(&self) -> Result<Chunk> {
        let n = self.positions.len();
        ensure!(n <= 65535, "geometry has {n} vertices (DFF limit 65535)");
        let textured = !self.uvs.is_empty();
        let mut flags = 0x2 | 0x10 | 0x20 | 0x40;
        if textured {
            flags |= 0x4 | (1 << 16);
        }
        if !self.colors.is_empty() {
            flags |= 0x8;
        }
        let mut s = Vec::new();
        for v in [flags, self.triangles.len() as u32, n as u32, 1] {
            put(&mut s, v);
        }
        for c in &self.colors {
            s.extend_from_slice(c);
        }
        for uv in &self.uvs {
            putf(&mut s, uv[0]);
            putf(&mut s, uv[1]);
        }
        for t in &self.triangles {
            for v in [t.indices[1], t.indices[0], t.material, t.indices[2]] {
                s.extend_from_slice(&(v as u16).to_le_bytes());
            }
        }
        let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
        for p in &self.positions {
            for i in 0..3 {
                lo[i] = lo[i].min(p[i]);
                hi[i] = hi[i].max(p[i]);
            }
        }
        let center = if n == 0 { [0.; 3] } else { [(lo[0] + hi[0]) / 2., (lo[1] + hi[1]) / 2., (lo[2] + hi[2]) / 2.] };
        let radius = self.positions.iter().map(|p| ((p[0] - center[0]).powi(2) + (p[1] - center[1]).powi(2) + (p[2] - center[2]).powi(2)).sqrt()).fold(0f32, f32::max);
        for v in center {
            putf(&mut s, v);
        }
        putf(&mut s, radius);
        put(&mut s, 1);
        put(&mut s, 1);
        for p in self.positions.iter().chain(&self.normals) {
            for v in p {
                putf(&mut s, *v);
            }
        }
        let mut list = Vec::new();
        put(&mut list, self.materials.len() as u32);
        for _ in &self.materials {
            put(&mut list, u32::MAX);
        }
        let mut materials = vec![chunk(1, list)];
        for m in &self.materials {
            let mut d = Vec::new();
            put(&mut d, 0);
            d.extend_from_slice(&m.color);
            put(&mut d, 0);
            put(&mut d, m.texture.is_some() as u32);
            for _ in 0..3 {
                putf(&mut d, 1.);
            }
            let mut nodes = vec![chunk(1, d)];
            if let Some(t) = &m.texture {
                nodes.push(chunk(6, write_chunks(&[chunk(1, 0x1106u32.to_le_bytes().to_vec()), chunk(2, rw_string(t)), chunk(2, rw_string("")), chunk(3, Vec::new())])?));
            }
            nodes.push(chunk(3, Vec::new()));
            materials.push(chunk(7, write_chunks(&nodes)?));
        }
        let mut plugins = vec![chunk(0x50E, BinMesh::from_triangles(&self.triangles).build()?)];
        if let Some(skin) = &self.skin {
            plugins.push(chunk(0x116, skin.build(n)?));
        }
        Ok(chunk(0xF, write_chunks(&[chunk(1, s), chunk(8, write_chunks(&materials)?), chunk(3, write_chunks(&plugins)?)])?))
    }
}

type SkinFor<'a> = &'a dyn Fn(&[u32]) -> Result<Skin>;

/// Splits triangles into geometries of at most `limit` vertices each.
fn build_geometries(lod: &Lod, tris: &[(usize, [u32; 3])], materials: &[Material], to_local: &dyn Fn([f32; 3], bool) -> [f32; 3], skin: Option<SkinFor>, limit: usize) -> Result<Vec<Geometry>> {
    let mut out = Vec::new();
    let mut start = 0;
    while start < tris.len() {
        let mut remap = std::collections::HashMap::new();
        let mut order: Vec<u32> = Vec::new();
        let mut end = start;
        while end < tris.len() {
            let new = tris[end].1.iter().filter(|v| !remap.contains_key(*v)).count();
            if order.len() + new > limit {
                break;
            }
            for v in tris[end].1 {
                remap.entry(v).or_insert_with(|| {
                    order.push(v);
                    order.len() as u32 - 1
                });
            }
            end += 1;
        }
        ensure!(end > start, "triangle cannot fit a geometry");
        let mut used = Vec::new();
        let mut triangles = Vec::new();
        for (m, t) in &tris[start..end] {
            let slot = used.iter().position(|u| u == m).unwrap_or_else(|| {
                used.push(*m);
                used.len() - 1
            });
            triangles.push(Triangle { indices: t.map(|v| remap[&v]), material: slot as u32 });
        }
        let g = |i: u32| i as usize;
        out.push(Geometry {
            positions: order.iter().map(|&v| to_local(lod.positions[g(v)], true)).collect(),
            normals: order.iter().map(|&v| to_local(lod.normals[g(v)], false)).collect(),
            uvs: order.iter().map(|&v| lod.uvs[g(v)]).collect(),
            colors: if lod.colors.is_empty() { Vec::new() } else { order.iter().map(|&v| lod.colors[g(v)]).collect() },
            triangles,
            materials: used.iter().map(|&m| materials.get(m).cloned().unwrap_or(Material { texture: None, color: [255; 4] })).collect(),
            skin: skin.map(|f| f(&order)).transpose()?,
        });
        start = end;
    }
    Ok(out)
}

fn triangles(lod: &Lod) -> Result<Vec<(usize, [u32; 3])>> {
    let mut out = Vec::new();
    for &(material, first, count) in &lod.sections {
        for t in 0..count {
            let i = lod.indices.get(first + t * 3..first + t * 3 + 3).context("section outside the index buffer")?;
            ensure!(i.iter().all(|&v| (v as usize) < lod.positions.len()), "index outside the vertex buffer");
            if i[0] != i[1] && i[1] != i[2] && i[0] != i[2] {
                out.push((material, [i[0], i[1], i[2]]));
            }
        }
    }
    Ok(out)
}

const VERTEX_LIMIT: usize = 65535;

/// A skeletal mesh's material slots (material object, slot name), read after its tagged properties.
fn skeletal_materials(p: &Package, r: &mut Rd) -> Result<Vec<(i32, String)>> {
    r.i32()?;
    ensure!(r.take(2)?[0] & 1 != 0, "skeletal mesh with editor data is not supported");
    r.take(28)?; // imported bounds
    let mut materials = Vec::new();
    for _ in 0..r.count()? {
        let m = r.i32()?;
        let slot = p.name(r)?;
        if r.i32()? != 0 {
            p.name(r)?;
        }
        r.take(24)?; // UV channel data
        materials.push((m, slot));
    }
    Ok(materials)
}

/// A socket's transform: Unreal location (cm), rotator (pitch, yaw, roll in degrees, applied roll, pitch,
/// yaw) and scale, in SA space.
fn socket_xf(location: [f32; 3], rotation: [f32; 3], scale: [f32; 3]) -> Xf {
    let [pitch, yaw, roll] = rotation.map(|d| (d as f64).to_radians() / 2.);
    let (cr, sr, cp, sp, cy, sy) = (roll.cos(), roll.sin(), pitch.cos(), pitch.sin(), yaw.cos(), yaw.sin());
    let q = [cr * sp * sy - sr * cp * cy, -cr * sp * cy - sr * cp * sy, cr * cp * sy - sr * sp * cy, cr * cp * cy + sr * sp * sy];
    Xf::from_ue(q.map(|v| v as f32), location, scale)
}

/// The sockets of a Skeleton package: (socket name, bone name, transform relative to the bone).
fn skeleton_sockets(p: &Package) -> Result<Vec<(String, String, Xf)>> {
    let mut out = Vec::new();
    for e in p.exports.iter().filter(|e| p.class_of(e) == Some("SkeletalMeshSocket")) {
        let props = p.props(&mut Rd::new(p.data(e)?))?;
        let name = |n| match find(&props, n) { Some(Val::Name(s)) => s.clone(), _ => String::new() };
        let v = |n, d| match find(&props, n) { Some(Val::Vec3(v)) => *v, _ => d };
        let xf = socket_xf(v("RelativeLocation", [0.; 3]), v("RelativeRotation", [0.; 3]), v("RelativeScale", [1.; 3]));
        out.push((name("SocketName"), name("BoneName"), xf));
    }
    Ok(out)
}

/// Converts a mesh export to a clump. `resolve` maps a material object index to its material.
fn convert_export(p: &Package, e: &Export, resolve: &dyn Fn(i32) -> Material, sockets: &[(String, String, Xf)]) -> Result<Option<Model>> {
    match p.class_of(e) {
        Some("StaticMesh") => {
            let mesh = static_mesh(p, e)?;
            let materials: Vec<Material> = mesh.materials.iter().map(|&i| resolve(i)).collect();
            let mut frames = vec![Frame { name: e.name.clone(), parent: -1, xf: Xf::IDENTITY, hanim: None }];
            for s in &mesh.sockets {
                frames.push(Frame { name: s.name.clone(), parent: 0, xf: socket_xf(s.location, s.rotation, [1.; 3]), hanim: None });
            }
            let tris = triangles(&mesh.lod)?;
            let geometries = build_geometries(&mesh.lod, &tris, &materials, &|v, _| v, None, VERTEX_LIMIT)?;
            let atomics = (0..geometries.len()).map(|g| (0, g)).collect();
            Ok(Some(Model { frames, geometries, atomics }))
        }
        Some("SkeletalMesh") => {
            let mesh = skeletal_mesh(p, e)?;
            let materials: Vec<Material> = mesh.materials.iter().map(|&i| resolve(i)).collect();
            let mut world = Vec::with_capacity(mesh.bones.len());
            for b in &mesh.bones {
                let w = if b.parent < 0 { b.local } else { world[b.parent as usize] * b.local };
                world.push(w);
            }
            let lod = &mesh.lod;
            let rigid = lod.influences.iter().all(|i| i[0].1 == 255);
            let mut frames = vec![Frame { name: e.name.clone(), parent: -1, xf: Xf::IDENTITY, hanim: None }];
            for b in &mesh.bones {
                frames.push(Frame { name: b.name.clone(), parent: b.parent + 1, xf: b.local, hanim: None });
            }
            let bone_count = frames.len();
            let tris = triangles(lod)?;
            let mut geometries = Vec::new();
            let mut atomics = Vec::new();
            if rigid {
                for (bone, w) in world.iter().enumerate() {
                    let inv = w.inverse();
                    let own: Vec<_> = tris.iter().filter(|(_, t)| lod.influences[t[0] as usize][0].0 as usize == bone).cloned().collect();
                    if own.is_empty() {
                        continue;
                    }
                    let local = |v: [f32; 3], point: bool| {
                        let v = v.map(|x| x as f64);
                        (if point { inv.point(v) } else { inv.dir(v) }).map(|x| x as f32)
                    };
                    for g in build_geometries(lod, &own, &materials, &local, None, VERTEX_LIMIT)? {
                        atomics.push((bone + 1, geometries.len()));
                        geometries.push(g);
                    }
                }
            } else {
                // HAnim nodes in depth-first order; skin bone indices refer to node positions.
                let mut order = Vec::new();
                fn visit(b: usize, bones: &[Bone], order: &mut Vec<usize>) {
                    order.push(b);
                    for (c, x) in bones.iter().enumerate() {
                        if x.parent == b as i32 {
                            visit(c, bones, order);
                        }
                    }
                }
                for (b, x) in mesh.bones.iter().enumerate() {
                    if x.parent < 0 {
                        visit(b, &mesh.bones, &mut order);
                    }
                }
                ensure!(order.len() <= 255, "{} bones exceed the skin plugin's 255", order.len());
                let mut node_of = vec![0u8; mesh.bones.len()];
                let nodes = order.iter().enumerate().map(|(k, &b)| {
                    node_of[b] = k as u8;
                    let children = mesh.bones.iter().filter(|x| x.parent == b as i32).count();
                    let last = mesh.bones.iter().rposition(|x| x.parent == mesh.bones[b].parent).is_some_and(|l| l == b);
                    HAnimNode { id: b as i32, index: k as u32, flags: (children == 0) as u32 | (!last as u32) << 1 }
                }).collect();
                for (b, f) in frames.iter_mut().skip(1).enumerate() {
                    f.hanim = Some(HAnim::new(b as i32, Vec::new()));
                }
                if let Some(&root) = order.first() {
                    frames[root + 1].hanim = Some(HAnim::new(root as i32, nodes));
                }
                let ibm: Vec<Mat4> = order.iter().map(|&b| world[b].inverse().mat4()).collect();
                let skin = |verts: &[u32]| -> Result<Skin> {
                    let mut indices = Vec::new();
                    let mut weights = Vec::new();
                    for &v in verts {
                        let inf = lod.influences[v as usize];
                        let total: f32 = inf.iter().map(|x| x.1 as f32).sum::<f32>().max(1.);
                        indices.push(inf.map(|x| if x.1 > 0 { node_of[x.0 as usize] } else { 0 }));
                        weights.push(inf.map(|x| x.1 as f32 / total));
                    }
                    Skin::new(indices, weights, ibm.clone())
                };
                for g in build_geometries(lod, &tris, &materials, &|v, _| v, Some(&skin), VERTEX_LIMIT)? {
                    atomics.push((0, geometries.len()));
                    geometries.push(g);
                }
            }
            // The skeleton's sockets as frames on their bones (after the bones, so HAnim order is unchanged).
            for (name, bone, xf) in sockets {
                if let Some(b) = mesh.bones.iter().position(|x| x.name.eq_ignore_ascii_case(bone)) {
                    frames.push(Frame { name: name.clone(), parent: b as i32 + 1, xf: *xf, hanim: None });
                }
            }
            debug_assert!(frames.len() >= bone_count);
            Ok(Some(Model { frames, geometries, atomics }))
        }
        _ => Ok(None),
    }
}

impl std::ops::Mul for Xf {
    type Output = Xf;
    fn mul(self, o: Xf) -> Xf {
        Xf::mul(&self, &o)
    }
}

/// Loads another package by its path (`/Game/...`) as (`.uasset`, `.uexp`).
pub type Loader<'l> = &'l dyn Fn(&str) -> Option<(Vec<u8>, Vec<u8>)>;

/// Converts the mesh in a package to a DFF; `None` when the package holds no mesh. A skeletal mesh's
/// Skeleton package, when `load` finds it, adds its sockets as frames.
pub fn mesh_to_dff(uasset: &[u8], uexp: &[u8], load: Loader) -> Result<Option<Vec<u8>>> {
    let p = Package::parse(uasset, uexp)?;
    let resolve = |index: i32| material_from(p.object(index).unwrap_or(""));
    for e in &p.exports {
        let mut sockets = Vec::new();
        if p.class_of(e) == Some("SkeletalMesh") {
            let props = p.props(&mut Rd::new(p.data(e)?))?;
            if let Some(Val::Obj(i)) = find(&props, "Skeleton")
                && let Some((a, x)) = p.import_package(*i).and_then(load)
            {
                sockets = skeleton_sockets(&Package::parse(&a, &x)?).context("reading the skeleton's sockets")?;
            }
        }
        if let Some(model) = convert_export(&p, e, &resolve, &sockets).with_context(|| format!("converting {}", e.name))? {
            return model.dff().map(Some);
        }
    }
    Ok(None)
}

impl Val {
    fn json(&self, p: &Package) -> json::JsonValue {
        match self {
            Val::Obj(i) => p.object(*i).map_or(json::JsonValue::Null, Into::into),
            Val::Bool(b) => (*b).into(),
            Val::Int(i) => (*i).into(),
            Val::Float(f) => (*f).into(),
            Val::Name(s) => s.clone().into(),
            Val::Vec3(v) => json::JsonValue::Array(v.iter().map(|x| (*x).into()).collect()),
            Val::Props(props) => props_json(props, p),
            Val::List(items) => json::JsonValue::Array(items.iter().map(|v| v.json(p)).collect()),
            Val::Other => json::JsonValue::Null,
        }
    }
}

fn props_json(props: &[(String, Val)], p: &Package) -> json::JsonValue {
    let mut o = json::JsonValue::new_object();
    for (k, v) in props {
        o[k.as_str()] = v.json(p);
    }
    o
}

/// The tagged properties of every export of a package (`.uasset`, or a level's `.umap`) as JSON
/// (`{"exports": [{index, outer, class, name, properties}]}`; `index` is the export's 1-based index and
/// `outer` the index of the export it sits in, 0 for the package); property types this reader does not
/// decode are null.
pub fn package_json(uasset: &[u8], uexp: &[u8]) -> Result<json::JsonValue> {
    let p = Package::parse(uasset, uexp)?;
    let mut exports = Vec::new();
    for (i, e) in p.exports.iter().enumerate() {
        let mut r = p.data(e).map(Rd::new);
        let props = r.as_mut().map_err(|e| anyhow::anyhow!("{e}")).and_then(|r| p.props(r)).map(|v| props_json(&v, &p)).unwrap_or(json::JsonValue::Null);
        let outer = if e.outer > 0 { e.outer } else { 0 };
        let mut entry = json::object! { index: i + 1, outer: outer, class: p.class_of(e), name: e.name.clone(), properties: props };
        // A skeletal mesh's material slots are native data after its properties.
        if p.class_of(e) == Some("SkeletalMesh")
            && let Ok(slots) = r.map_err(|e| anyhow::anyhow!("{e}")).and_then(|mut r| skeletal_materials(&p, &mut r))
        {
            entry["materials"] = slots.iter().map(|(m, slot)| json::object! { slot: slot.as_str(), material: p.object(*m) }).collect::<Vec<_>>().into();
        }
        exports.push(entry);
    }
    Ok(json::object! { exports: exports })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a minimal unversioned UE 4.26 package around one export's bytes.
    struct Builder {
        names: Vec<String>,
    }
    impl Builder {
        fn name(&mut self, s: &str) -> [u8; 8] {
            let i = self.names.iter().position(|n| n == s).unwrap_or_else(|| {
                self.names.push(s.to_string());
                self.names.len() - 1
            });
            let mut b = [0; 8];
            b[..4].copy_from_slice(&(i as u32).to_le_bytes());
            b
        }
        fn package(&mut self, imports: &[(&str, &str, i32)], exports: &[(i32, &str, Vec<u8>)]) -> (Vec<u8>, Vec<u8>) {
            let mut imp = Vec::new();
            for (class, name, outer) in imports {
                imp.extend(self.name("/Script/Engine"));
                imp.extend(self.name(class));
                imp.extend(outer.to_le_bytes());
                imp.extend(self.name(name));
            }
            let mut exp_names = Vec::new();
            for (_, n, _) in exports {
                exp_names.push(self.name(n));
            }
            let mut names = Vec::new();
            for n in &self.names {
                names.extend(((n.len() + 1) as i32).to_le_bytes());
                names.extend(n.as_bytes());
                names.push(0);
                names.extend([0; 4]);
            }
            let summary = 4 + 4 + 4 + 4 + 4 + 4 + 4 + 9 + 4 + 8 + 8 + 16;
            let (name_at, import_at) = (summary, summary + names.len());
            let export_at = import_at + imp.len();
            let header = export_at + exports.len() * 104;
            let mut h = Vec::new();
            h.extend(TAG.to_le_bytes());
            h.extend((-7i32).to_le_bytes());
            h.extend([0; 12]);
            h.extend(0u32.to_le_bytes());
            h.extend((header as u32).to_le_bytes());
            h.extend(5i32.to_le_bytes());
            h.extend(b"None\0");
            h.extend(0x8000_0000u32.to_le_bytes());
            for v in [self.names.len(), name_at, 0, 0, exports.len(), export_at, imports.len(), import_at] {
                h.extend((v as u32).to_le_bytes());
            }
            assert_eq!(h.len(), summary);
            h.extend(names);
            h.extend(imp);
            let mut data = Vec::new();
            for ((class, _, bytes), name) in exports.iter().zip(exp_names) {
                h.extend(class.to_le_bytes());
                h.extend([0; 12]);
                h.extend(name);
                h.extend(0u32.to_le_bytes());
                h.extend((bytes.len() as i64).to_le_bytes());
                h.extend(((header + data.len()) as i64).to_le_bytes());
                h.extend([0; 60]);
                data.extend(bytes);
            }
            assert_eq!(h.len(), header);
            (h, data)
        }
    }

    fn bulk(out: &mut Vec<u8>, size: u32, bytes: &[u8]) {
        out.extend(size.to_le_bytes());
        out.extend((bytes.len() as u32 / size).to_le_bytes());
        out.extend(bytes);
    }

    /// A one-triangle static mesh with one material slot, after `cooked_out` LODs without data.
    fn triangle_mesh(b: &mut Builder, cooked_out: u32) -> Vec<u8> {
        let mut d = Vec::new();
        // StaticMaterials: one element with MaterialInterface = import -1.
        d.extend(b.name("StaticMaterials"));
        d.extend(b.name("ArrayProperty"));
        let mut element = Vec::new();
        element.extend(b.name("MaterialInterface"));
        element.extend(b.name("ObjectProperty"));
        element.extend(4u32.to_le_bytes());
        element.extend(0u32.to_le_bytes());
        element.push(0);
        element.extend((-1i32).to_le_bytes());
        element.extend(b.name("None"));
        let mut array = 1u32.to_le_bytes().to_vec();
        array.extend(b.name("StaticMaterials"));
        array.extend(b.name("StructProperty"));
        array.extend((element.len() as u32).to_le_bytes());
        array.extend(0u32.to_le_bytes());
        array.extend(b.name("StaticMaterial"));
        array.extend([0; 16]);
        array.push(0);
        array.extend(element);
        d.extend((array.len() as u32).to_le_bytes());
        d.extend(0u32.to_le_bytes());
        d.extend(b.name("StructProperty"));
        d.push(0);
        d.extend(array);
        d.extend(b.name("None"));
        d.extend(0u32.to_le_bytes());
        d.extend([1, 0]);
        d.extend(1u32.to_le_bytes());
        d.extend([0; 24]);
        d.extend(0u32.to_le_bytes()); // sockets
        d.extend((1 + cooked_out).to_le_bytes()); // LODs
        for _ in 0..cooked_out {
            d.extend([1, 0]);
            d.extend(1u32.to_le_bytes());
            for v in [0u32, 0, 9, 0, 9, 1, 1, 0, 1, 0] {
                d.extend(v.to_le_bytes()); // section, max deviation
            }
            d.extend(1u32.to_le_bytes()); // cooked out
            d.extend(1u32.to_le_bytes());
        }
        d.extend([1, 0]);
        d.extend(1u32.to_le_bytes());
        for v in [0u32, 0, 1, 0, 2, 1, 1, 0, 1] {
            d.extend(v.to_le_bytes());
        }
        d.extend(0f32.to_le_bytes());
        d.extend(0u32.to_le_bytes());
        d.extend(1u32.to_le_bytes());
        d.extend([1, 0]);
        d.extend(12u32.to_le_bytes());
        d.extend(3u32.to_le_bytes());
        let mut pos = Vec::new();
        for v in [0f32, 0., 0., 100., 0., 0., 0., 100., 0.] {
            pos.extend(v.to_le_bytes());
        }
        bulk(&mut d, 12, &pos);
        d.extend([1, 0]);
        for v in [1u32, 3, 1, 0] {
            d.extend(v.to_le_bytes());
        }
        // Normal (0, 0, 1) as signed bytes after a tangent.
        bulk(&mut d, 8, &[127, 0, 0, 127, 0, 0, 127, 127].repeat(3));
        let mut uv = Vec::new();
        for v in [0f32, 0., 1., 0., 0., 1.] {
            uv.extend(v.to_le_bytes());
        }
        bulk(&mut d, 8, &uv);
        d.extend([1, 0]);
        d.extend(0u32.to_le_bytes());
        d.extend(0u32.to_le_bytes());
        d.extend(0u32.to_le_bytes());
        // Unreal's front faces wind the other way once Y is mirrored.
        bulk(&mut d, 2, &[0, 0, 2, 0, 1, 0]);
        d
    }

    #[test]
    fn static_mesh_becomes_a_dff() {
        let mut b = Builder { names: vec!["None".into()] };
        let data = triangle_mesh(&mut b, 0);
        let (h, x) = b.package(&[("MaterialInstanceConstant", "MI_crate_FF0000FF", -2), ("Package", "/Game/Props/MI_crate_FF0000FF", 0), ("Class", "StaticMesh", 0)], &[(-3, "SM_crate", data)]);
        let dff = mesh_to_dff(&h, &x, &|_| None).unwrap().unwrap();
        let dff = Dff::parse(&dff).unwrap();
        assert_eq!(dff.frames[0].name, "SM_crate");
        let g = &dff.geometries[0];
        assert_eq!(g.vertex_count(), 3);
        assert_eq!(g.materials[0].texture.as_ref().unwrap().name, "crate");
        assert_eq!(g.materials[0].color, [255, 0, 0, 255]);
        let p = &g.morph_targets[0].positions;
        // 100 cm along Unreal's Y is 1 m along SA's -Y.
        assert!((p[1].y + 1.).abs() < 1e-6 && (p[2].x - 1.).abs() < 1e-6, "{p:?}");
        // Winding stays front-facing for the mirrored normal (0, 0, 1).
        let t = &g.effective_triangles()[0];
        let [a, b2, c] = t.indices.map(|i| p[i as usize]);
        let n = (b2 - a).cross(c - a);
        assert!(n.z * g.morph_targets[0].normals[0].z > 0.);
    }

    #[test]
    fn lods_cooked_out_for_the_platform_are_skipped() {
        let mut b = Builder { names: vec!["None".into()] };
        let data = triangle_mesh(&mut b, 2);
        let (h, x) = b.package(&[("MaterialInstanceConstant", "MI_crate", -2), ("Package", "/Game/Props/MI_crate", 0), ("Class", "StaticMesh", 0)], &[(-3, "SM_crate", data)]);
        let dff = Dff::parse(&mesh_to_dff(&h, &x, &|_| None).unwrap().unwrap()).unwrap();
        assert_eq!(dff.geometries[0].vertex_count(), 3);
    }

    fn name_prop(b: &mut Builder, out: &mut Vec<u8>, name: &str, value: &str) {
        out.extend(b.name(name));
        out.extend(b.name("NameProperty"));
        out.extend(8u32.to_le_bytes());
        out.extend(0u32.to_le_bytes());
        out.push(0);
        out.extend(b.name(value));
    }

    fn vector_prop(b: &mut Builder, out: &mut Vec<u8>, name: &str, kind: &str, v: [f32; 3]) {
        out.extend(b.name(name));
        out.extend(b.name("StructProperty"));
        out.extend(12u32.to_le_bytes());
        out.extend(0u32.to_le_bytes());
        out.extend(b.name(kind));
        out.extend([0; 16]);
        out.push(0);
        for x in v {
            out.extend(x.to_le_bytes());
        }
    }

    #[test]
    fn skeleton_sockets_sit_on_their_bones() {
        let mut b = Builder { names: vec!["None".into()] };
        let mut d = Vec::new();
        name_prop(&mut b, &mut d, "SocketName", "SM_hat");
        name_prop(&mut b, &mut d, "BoneName", "Head");
        vector_prop(&mut b, &mut d, "RelativeLocation", "Vector", [10., 20., 0.]);
        vector_prop(&mut b, &mut d, "RelativeRotation", "Rotator", [0., 90., 0.]);
        d.extend(b.name("None"));
        let (h, x) = b.package(&[("Class", "SkeletalMeshSocket", 0)], &[(-1, "SkeletalMeshSocket_0", d)]);
        let p = Package::parse(&h, &x).unwrap();
        let sockets = skeleton_sockets(&p).unwrap();
        assert_eq!((sockets[0].0.as_str(), sockets[0].1.as_str()), ("SM_hat", "Head"));
        let xf = sockets[0].2;
        // 20 cm along Unreal Y is -0.2 m along SA Y; yaw 90 turns Unreal X to Y, mirrored to SA -Y.
        assert!((xf.t[0] - 0.1).abs() < 1e-6 && (xf.t[1] + 0.2).abs() < 1e-6, "{:?}", xf.t);
        let x_axis = xf.dir([1., 0., 0.]);
        assert!((x_axis[1] + 1.).abs() < 1e-6, "{x_axis:?}");
        let json = package_json(&h, &x).unwrap();
        assert_eq!(json["exports"][0]["properties"]["BoneName"], "Head");
        assert_eq!(json["exports"][0]["properties"]["RelativeLocation"][1], 20.0);
    }

    #[test]
    fn level_components_name_their_actor() {
        let mut b = Builder { names: vec!["None".into()] };
        let mut actor = Vec::new();
        actor.extend(b.name("RootComponent"));
        actor.extend(b.name("ObjectProperty"));
        actor.extend(4u32.to_le_bytes());
        actor.extend(0u32.to_le_bytes());
        actor.push(0);
        actor.extend(2i32.to_le_bytes());
        actor.extend(b.name("None"));
        let mut mesh = Vec::new();
        vector_prop(&mut b, &mut mesh, "RelativeLocation", "Vector", [100., -250., 30.]);
        vector_prop(&mut b, &mut mesh, "RelativeRotation", "Rotator", [0., 45., 0.]);
        mesh.extend(b.name("None"));
        let (mut h, x) = b.package(&[("Class", "BP_tree_C", 0), ("Class", "StaticMeshComponent", 0)], &[(-1, "BP_tree_C_1", actor), (-2, "Mesh", mesh)]);
        // The second export (the component) sits in the first (the actor): its outer field.
        let export_at = u32::from_le_bytes(h[61..65].try_into().unwrap()) as usize;
        h[export_at + 104 + 12..export_at + 104 + 16].copy_from_slice(&1i32.to_le_bytes());
        let json = package_json(&h, &x).unwrap();
        let (a, m) = (&json["exports"][0], &json["exports"][1]);
        assert_eq!((a["index"].as_i32(), a["outer"].as_i32()), (Some(1), Some(0)));
        assert_eq!(a["properties"]["RootComponent"], "Mesh");
        assert_eq!((m["index"].as_i32(), m["outer"].as_i32(), m["class"].as_str()), (Some(2), Some(1), Some("StaticMeshComponent")));
        assert_eq!(m["properties"]["RelativeLocation"][1], -250.0);
        assert_eq!(m["properties"]["RelativeRotation"][1], 45.0);
    }

    #[test]
    fn material_names_follow_the_definitive_edition() {
        assert_eq!(material_from("MI_vehiclegeneric256_FFFFFF73"), Material { texture: Some("vehiclegeneric256".into()), color: [255, 255, 255, 0x73] });
        assert_eq!(material_from("MI_ak47").texture.as_deref(), Some("ak47"));
        assert_eq!(material_from("MI_Color_000000FF"), Material { texture: Some("Color".into()), color: [0, 0, 0, 255] });
    }

    #[test]
    fn mirrored_bone_transforms_compose() {
        // 90 degrees about Unreal Z, then mirrored: the rotation reverses.
        let s = std::f32::consts::FRAC_1_SQRT_2;
        let x = Xf::from_ue([0., 0., s, s], [100., 200., 0.], [1.; 3]);
        assert!((x.t[1] + 2.).abs() < 1e-9);
        let p = x.dir([1., 0., 0.]);
        assert!((p[1] + 1.).abs() < 1e-6, "{p:?}");
        let back = x.inverse() * x;
        assert!((0..3).all(|i| (back.m[i][i] - 1.).abs() < 1e-9 && back.t[i].abs() < 1e-9));
    }

    #[test]
    fn half_floats() {
        assert_eq!(half(0x3c00), 1.);
        assert_eq!(half(0xc000), -2.);
        assert_eq!(half(0x3800), 0.5);
    }
}
