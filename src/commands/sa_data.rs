// `rage ide` and `rage ipl`: item definitions (GTA III, Vice City, San Andreas) and San Andreas
// placements, read as the game reads them (commas count as spaces, `#` starts a comment).

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

use crate::rpf::Archive;

#[derive(clap::Args)]
pub struct IdeArgs {
    /// .ide files, or a game folder: the IDE files its data/default.dat and data/gta.dat load, in that order
    #[arg(required = true)]
    pub paths: Vec<PathBuf>,
    /// One JSON document instead of a line per definition
    #[arg(long)]
    pub json: bool,
}

#[derive(clap::Args)]
pub struct IplArgs {
    /// Text or binary .ipl files, IMG archives (every .ipl inside), or a game folder: the IPL files its
    /// data/default.dat and data/gta.dat load, then the binary ones in models/gta3.img
    #[arg(required = true)]
    pub paths: Vec<PathBuf>,
    /// One JSON document instead of a line per placement
    #[arg(long)]
    pub json: bool,
}

/// Sections whose lines define a model: id, model, texture dictionary, then the section's own fields.
const MODEL_SECTIONS: &[&str] = &["objs", "tobj", "anim", "peds", "cars", "weap", "hier"];
const SECTIONS: &[&str] = &["objs", "tobj", "anim", "peds", "cars", "weap", "hier", "txdp", "path", "2dfx", "inst", "cull",
    "zone", "pick", "occl", "grge", "enex", "jump", "tcyc", "auzo", "mult"];

/// The lines of each section, fields split as the game splits them.
fn sections(text: &str) -> Vec<(String, Vec<String>)> {
    let mut out = Vec::new();
    let mut section: Option<String> = None;
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let low = line.to_ascii_lowercase();
        match &section {
            None => {
                if SECTIONS.contains(&low.as_str()) {
                    section = Some(low);
                }
            }
            Some(_) if low == "end" => section = None,
            Some(name) => out.push((name.clone(), line.replace(',', " ").split_whitespace().map(str::to_string).collect())),
        }
    }
    out
}

/// A file named in a game folder, found whatever its case on a case-sensitive file system.
fn resolve(root: &Path, rel: &str) -> Option<PathBuf> {
    let mut path = root.to_path_buf();
    for part in rel.split(['\\', '/']).filter(|p| !p.is_empty()) {
        let exact = path.join(part);
        if exact.exists() {
            path = exact;
            continue;
        }
        let found = std::fs::read_dir(&path).ok()?.flatten().find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(part))?;
        path = found.path();
    }
    Some(path)
}

/// The files of `kind` ("IDE", "IPL") a game folder's default.dat and gta.dat load, in that order.
fn loaded(root: &Path, kind: &str) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for dat in ["data/default.dat", "data/gta.dat"] {
        let Some(path) = resolve(root, dat) else { continue };
        let text = std::fs::read(&path).with_context(|| format!("failed to read {}", path.display()))?;
        for raw in String::from_utf8_lossy(&text).lines() {
            let line = raw.split('#').next().unwrap_or("").trim();
            let mut words = line.splitn(2, char::is_whitespace);
            if words.next().is_some_and(|w| w.eq_ignore_ascii_case(kind)) {
                let rel = words.next().unwrap_or("").trim();
                match resolve(root, rel) {
                    Some(p) => out.push(p),
                    None => eprintln!("warning: {} names {rel}, which is not there", path.display()),
                }
            }
        }
    }
    if out.is_empty() {
        bail!("{} has no data/default.dat or data/gta.dat naming {kind} files", root.display());
    }
    Ok(out)
}

fn read_text(path: &Path) -> Result<String> {
    Ok(String::from_utf8_lossy(&std::fs::read(path).with_context(|| format!("failed to read {}", path.display()))?).into_owned())
}

pub fn run_ide(args: &IdeArgs) -> Result<()> {
    let mut files = Vec::new();
    for path in &args.paths {
        if path.is_dir() {
            files.extend(loaded(path, "IDE")?);
        } else {
            files.push(path.clone());
        }
    }
    let (mut models, mut parents) = (json::JsonValue::new_array(), json::JsonValue::new_array());
    for file in &files {
        let name = file.display().to_string();
        for (section, fields) in sections(&read_text(file)?) {
            if MODEL_SECTIONS.contains(&section.as_str()) && fields.len() >= 3 {
                let Ok(id) = fields[0].parse::<i64>() else { continue };
                if args.json {
                    let rest: Vec<json::JsonValue> = fields[3..].iter().map(|f| f.as_str().into()).collect();
                    models.push(json::object! { file: name.as_str(), section: section.as_str(), id: id,
                        model: fields[1].as_str(), txd: fields[2].as_str(), fields: rest })?;
                } else {
                    println!("{id}\t{}\t{}\t{section}\t{name}", fields[1], fields[2]);
                }
            } else if section == "txdp" && fields.len() >= 2 {
                if args.json {
                    parents.push(json::object! { file: name.as_str(), txd: fields[0].as_str(), parent: fields[1].as_str() })?;
                } else {
                    println!("txdp\t{}\t{}\t\t{name}", fields[0], fields[1]);
                }
            }
        }
    }
    if args.json {
        let files: Vec<json::JsonValue> = files.iter().map(|f| f.display().to_string().into()).collect();
        println!("{}", json::object! { files: files, models: models, txdp: parents }.pretty(1));
    }
    Ok(())
}

/// One `inst` line: model id, model name (empty in binary files), interior, position, rotation (x, y, z, w), LOD index.
struct Inst {
    id: i32,
    model: String,
    interior: i32,
    pos: [f32; 3],
    rot: [f32; 4],
    lod: i32,
}

fn text_insts(text: &str) -> Vec<Inst> {
    sections(text)
        .into_iter()
        .filter(|(s, f)| s == "inst" && f.len() >= 11)
        .filter_map(|(_, f)| {
            let n = |i: usize| f[i].parse::<f32>().ok();
            Some(Inst {
                id: f[0].parse().ok()?,
                model: f[1].clone(),
                interior: f[2].parse().ok()?,
                pos: [n(3)?, n(4)?, n(5)?],
                rot: [n(6)?, n(7)?, n(8)?, n(9)?],
                lod: f[10].parse().ok()?,
            })
        })
        .collect()
}

/// A binary ("bnry") IPL: a header holding the instance count at 4 and their offset at 28, then
/// 40-byte instances (position, rotation, model id, interior, LOD index).
fn binary_insts(data: &[u8]) -> Result<Vec<Inst>> {
    let word = |at: usize| -> Result<[u8; 4]> { data.get(at..at + 4).and_then(|b| b.try_into().ok()).context("binary IPL truncated") };
    let count = i32::from_le_bytes(word(4)?).max(0) as usize;
    let offset = i32::from_le_bytes(word(28)?).max(0) as usize;
    (0..count)
        .map(|i| {
            let at = offset + i * 40;
            let f = |k: usize| -> Result<f32> { Ok(f32::from_le_bytes(word(at + k * 4)?)) };
            let n = |k: usize| -> Result<i32> { Ok(i32::from_le_bytes(word(at + k * 4)?)) };
            Ok(Inst { id: n(7)?, model: String::new(), interior: n(8)?, pos: [f(0)?, f(1)?, f(2)?], rot: [f(3)?, f(4)?, f(5)?, f(6)?], lod: n(9)? })
        })
        .collect()
}

fn insts(data: &[u8]) -> Result<Vec<Inst>> {
    if data.starts_with(b"bnry") {
        binary_insts(data)
    } else {
        Ok(text_insts(&String::from_utf8_lossy(data)))
    }
}

/// Every .ipl inside an IMG archive, by name.
fn read_archive(path: &Path, sources: &mut Vec<(String, Vec<u8>)>) -> Result<()> {
    let archive = Archive::open(path, None)?;
    let mut files: Vec<_> = archive.list_files().into_iter().filter(|f| f.path.to_ascii_lowercase().ends_with(".ipl")).collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    for f in files {
        sources.push((format!("{}:{}", path.display(), f.path), archive.extract(f, None)?));
    }
    Ok(())
}

fn is_archive(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("img"))
}

pub fn run_ipl(args: &IplArgs) -> Result<()> {
    // (source name, data)
    let mut sources: Vec<(String, Vec<u8>)> = Vec::new();
    for path in &args.paths {
        if path.is_dir() {
            for file in loaded(path, "IPL")? {
                sources.push((file.display().to_string(), std::fs::read(&file).with_context(|| format!("failed to read {}", file.display()))?));
            }
            if let Some(img) = resolve(path, "models/gta3.img") {
                read_archive(&img, &mut sources)?;
            }
        } else if is_archive(path) {
            read_archive(path, &mut sources)?;
        } else {
            sources.push((path.display().to_string(), std::fs::read(path).with_context(|| format!("failed to read {}", path.display()))?));
        }
    }
    let mut all = json::JsonValue::new_array();
    for (name, data) in &sources {
        for i in insts(data).with_context(|| name.clone())? {
            if args.json {
                all.push(json::object! { file: name.as_str(), id: i.id, model: i.model.as_str(), interior: i.interior,
                    pos: i.pos.to_vec(), rot: i.rot.to_vec(), lod: i.lod })?;
            } else {
                let [x, y, z] = i.pos;
                let [rx, ry, rz, rw] = i.rot;
                println!("{}\t{}\t{}\t{x}\t{y}\t{z}\t{rx}\t{ry}\t{rz}\t{rw}\t{}\t{name}", i.id, i.model, i.interior, i.lod);
            }
        }
    }
    if args.json {
        println!("{}", json::object! { inst: all }.pretty(1));
    }
    Ok(())
}

#[derive(clap::Args)]
pub struct ColArgs {
    /// DFF files: each becomes one COL3 entry named after the file (at most 21 characters), its
    /// geometries' triangles merged into one collision mesh in the model's space (frame transforms
    /// are not applied)
    #[arg(required = true)]
    pub dffs: Vec<PathBuf>,
    /// The COL archive to write
    #[arg(short, long, value_name = "FILE")]
    pub output: PathBuf,
    /// Surface (material) ID of every face, as surfinfo.dat numbers them
    #[arg(long, default_value_t = 0)]
    pub surface: u8,
    /// Uniform scale applied to the vertices (for a model always placed scaled: the game's collision
    /// does not follow a drawn-only scale)
    #[arg(long, default_value_t = 1.0)]
    pub scale: f32,
}

/// `rage col`: a COL archive of mesh collision made from DFF geometry.
pub fn run_col(args: &ColArgs) -> Result<()> {
    use rage_formats::renderware::dff::Dff;
    let mut out = Vec::new();
    for path in &args.dffs {
        let data = std::fs::read(path).with_context(|| format!("failed to read {}", path.display()))?;
        let dff = Dff::parse(&data).with_context(|| format!("{} is not a DFF", path.display()))?;
        let (mut positions, mut faces) = (Vec::new(), Vec::new());
        for g in &dff.geometries {
            let Some(target) = g.morph_targets.first() else { continue };
            let base = positions.len() as u32;
            positions.extend(target.positions.iter().map(|p| [p.x * args.scale, p.y * args.scale, p.z * args.scale]));
            faces.extend(g.effective_triangles().iter().map(|t| (t.indices.map(|i| base + i), args.surface)));
        }
        let name = path.file_stem().and_then(|s| s.to_str()).unwrap_or("col");
        out.extend(crate::sa_maps::col3_mesh(name, 0, &positions, &faces).with_context(|| path.display().to_string())?);
        eprintln!("{name}: {} vertices, {} faces", positions.len(), faces.len());
    }
    std::fs::write(&args.output, &out).with_context(|| format!("writing {}", args.output.display()))?;
    eprintln!("wrote {} entries to {}", args.dffs.len(), args.output.display());
    Ok(())
}
