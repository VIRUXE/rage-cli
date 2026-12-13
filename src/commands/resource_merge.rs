//! `rage resource merge`: DFF geometry onto another DFF's frames, for every job of a JSON list
//! (see `crate::dff_merge` for the rules).

use anyhow::{Context, Result};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(clap::Args)]
pub struct MergeArgs {
    /// JSON: {"jobs": [{"base", "mesh", "output", "attach": [{"mesh", "frame", "socket_from"}], "parts": [{"mesh", "frame",
    /// "mirror"}], "txd": [...], "vehicle", "fallback_frame", "placements": [[x, y, z, qx, qy, qz, qw]], "rename": {...}}],
    /// "rename": {"texture": "replacement"}}; paths relative to the file
    pub jobs: PathBuf,

    /// Where to write one JSON report entry per job (default: print a summary only)
    #[arg(long, value_name = "FILE")]
    pub report: Option<PathBuf>,
}

pub fn run(args: &MergeArgs) -> Result<()> {
    use rayon::prelude::*;
    let text = std::fs::read_to_string(&args.jobs).with_context(|| format!("reading {}", args.jobs.display()))?;
    let doc = json::parse(&text).context("jobs file is not JSON")?;
    let root = args.jobs.parent().unwrap_or(Path::new("."));
    let path = |v: &json::JsonValue| root.join(v.as_str().unwrap_or(""));
    let rename: HashMap<String, String> = doc["rename"].entries().filter_map(|(k, v)| Some((k.to_lowercase(), v.as_str()?.to_string()))).collect();
    let txd_cache: Mutex<HashMap<PathBuf, HashSet<String>>> = Mutex::new(HashMap::new());
    let txd_names = |p: PathBuf| -> Result<HashSet<String>> {
        if let Some(n) = txd_cache.lock().unwrap().get(&p) {
            return Ok(n.clone());
        }
        let mut data = std::fs::read(&p).with_context(|| format!("reading {}", p.display()))?;
        // Files taken out of an IMG keep their sector padding after the dictionary chunk.
        if let Some(len) = data.get(4..8).map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize + 12) {
            data.truncate(len.max(12));
        }
        let names: HashSet<String> = rage_formats::renderware::txd::Txd::parse(&data).with_context(|| format!("reading {}", p.display()))?.native_textures.iter().map(|t| t.name.to_lowercase()).collect();
        txd_cache.lock().unwrap().insert(p, names.clone());
        Ok(names)
    };
    let jobs: Vec<&json::JsonValue> = doc["jobs"].members().collect();
    let results: Vec<json::JsonValue> = jobs.par_iter().map(|j| {
        let output = path(&j["output"]);
        let run = || -> Result<crate::dff_merge::Report> {
            let mut job = crate::dff_merge::Job {
                base: std::fs::read(path(&j["base"])).context("reading base")?,
                mesh: std::fs::read(path(&j["mesh"])).context("reading mesh")?,
                vehicle: j["vehicle"].as_bool().unwrap_or(false),
                fallback_frame: j["fallback_frame"].as_str().map(str::to_string),
                rename: {
                    let mut r = rename.clone();
                    r.extend(j["rename"].entries().filter_map(|(k, v)| Some((k.to_lowercase(), v.as_str()?.to_string()))));
                    r
                },
                ..Default::default()
            };
            for a in j["attach"].members() {
                let socket_from = match a["socket_from"].as_str() {
                    Some(_) => Some(std::fs::read(path(&a["socket_from"]))?),
                    None => None,
                };
                job.attach.push((std::fs::read(path(&a["mesh"]))?, a["frame"].as_str().unwrap_or("").to_string(), socket_from));
            }
            for p in j["parts"].members() {
                job.parts.push((std::fs::read(path(&p["mesh"]))?, p["frame"].as_str().unwrap_or("").to_string(), p["mirror"].as_bool().unwrap_or(false)));
            }
            for t in j["txd"].members() {
                job.textures.extend(txd_names(path(t))?);
            }
            for p in j["placements"].members() {
                let v: Vec<f64> = p.members().filter_map(|x| x.as_f64()).collect();
                if v.len() == 7 {
                    job.placements.push([v[0], v[1], v[2], v[3], v[4], v[5], v[6]]);
                }
            }
            let (bytes, report) = crate::dff_merge::merge(&job)?;
            if let Some(parent) = output.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&output, &bytes).with_context(|| format!("writing {}", output.display()))?;
            Ok(report)
        };
        match run() {
            Ok(r) => json::object! {
                output: output.to_string_lossy().to_string(), ok: true,
                missing_textures: r.missing_textures, notes: r.notes, kept: r.kept, unmatched: r.unmatched,
                world_space: r.world_space, restore_entries: r.restore_entries, triangles: r.triangles,
                base_bounds: r.base_bounds.to_vec(), bounds: r.bounds.to_vec(),
                decimated: r.decimated.iter().map(|(n, a, b)| json::array![n.as_str(), *a, *b]).collect::<Vec<_>>()
            },
            Err(e) => json::object! { output: output.to_string_lossy().to_string(), ok: false, error: format!("{e:#}") },
        }
    }).collect();
    let failed = results.iter().filter(|r| !r["ok"].as_bool().unwrap_or(false)).count();
    if let Some(p) = &args.report {
        std::fs::write(p, json::JsonValue::Array(results).pretty(1)).with_context(|| format!("writing {}", p.display()))?;
    }
    eprintln!("merged {} of {} job(s) ({failed} failed)", jobs.len() - failed, jobs.len());
    Ok(())
}
