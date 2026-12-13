//! `rage resource gltf`: DFF models (loose, or inside an IMG archive) to binary glTF (see `crate::gltf`).

use anyhow::{bail, Context, Result};
use rayon::prelude::*;
use std::path::{Path, PathBuf};

use crate::rpf::Archive;
use crate::utils::matches_pattern;

#[derive(clap::Args)]
pub struct GltfArgs {
    /// A .dff file, or an IMG archive holding .dff files
    pub input: PathBuf,

    /// Entry patterns for an archive (`*` crosses nothing special, `adm*.dff`); default: every .dff
    pub patterns: Vec<String>,

    /// Directory for the .glb files, named after the model (`<name>.glb`)
    #[arg(short, long, value_name = "DIR")]
    pub output: PathBuf,

    /// Text file with one model name (`admiral` or `admiral.dff`) per line; only those archive entries are converted
    #[arg(long, value_name = "FILE")]
    pub list: Option<PathBuf>,

    /// Extension of the texture image URIs written into the GLB (`<texture name>.<ext>`)
    #[arg(long, default_value = "png")]
    pub texture_ext: String,

    /// Write one JSON line per model (name, vertices, triangles, bounds, textures) to this file
    #[arg(long, value_name = "FILE")]
    pub report: Option<PathBuf>,
}

fn stem(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    base.strip_suffix(".dff").or_else(|| base.strip_suffix(".DFF")).unwrap_or(base).to_string()
}

pub fn run(args: &GltfArgs) -> Result<()> {
    let options = crate::gltf::Options { texture_ext: args.texture_ext.clone() };
    std::fs::create_dir_all(&args.output)?;
    let is_dff = args.input.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("dff"));
    let mut jobs: Vec<(String, Vec<u8>)> = Vec::new();
    if is_dff {
        let data = std::fs::read(&args.input).with_context(|| format!("reading {}", args.input.display()))?;
        jobs.push((stem(&args.input.to_string_lossy()), data));
    } else {
        let archive = Archive::open(&args.input, None)?;
        let wanted: Option<std::collections::HashSet<String>> = match &args.list {
            Some(p) => Some(std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()))?.lines().map(|l| stem(l.trim()).to_lowercase()).filter(|l| !l.is_empty()).collect()),
            None => None,
        };
        for file in archive.list_files() {
            if !file.name.to_lowercase().ends_with(".dff") {
                continue;
            }
            if let Some(w) = &wanted {
                if !w.contains(&stem(&file.name).to_lowercase()) {
                    continue;
                }
            }
            if !args.patterns.is_empty() && !args.patterns.iter().any(|p| matches_pattern(&file.name.to_lowercase(), &p.to_lowercase())) {
                continue;
            }
            match archive.extract(&file, None) {
                Ok(data) => jobs.push((stem(&file.name), data)),
                Err(e) => eprintln!("failed: {}: {e:#}", file.name),
            }
        }
    }
    if jobs.is_empty() {
        bail!("no DFF models selected");
    }
    let results: Vec<(String, Result<crate::gltf::Stats>)> = jobs.par_iter().map(|(name, data)| {
        let result = crate::gltf::dff_to_glb(data, &options).and_then(|(glb, stats)| {
            let path: PathBuf = Path::new(&args.output).join(format!("{name}.glb"));
            std::fs::write(&path, glb).with_context(|| format!("writing {}", path.display()))?;
            Ok(stats)
        });
        (name.clone(), result)
    }).collect();
    let mut report = String::new();
    let mut failed = 0;
    for (name, r) in &results {
        match r {
            Ok(s) => report += &json::object! {
                name: name.as_str(), ok: true, vertices: s.vertices, triangles: s.triangles,
                min: s.min.to_vec(), max: s.max.to_vec(), textures: s.textures.clone()
            }.dump(),
            Err(e) => {
                failed += 1;
                eprintln!("failed: {name}: {e:#}");
                report += &json::object! { name: name.as_str(), ok: false, error: format!("{e:#}") }.dump();
            }
        }
        report.push('\n');
    }
    if let Some(p) = &args.report {
        std::fs::write(p, report).with_context(|| format!("writing {}", p.display()))?;
    }
    println!("wrote {} glb file(s) to {} ({failed} failed)", results.len() - failed, args.output.display());
    if failed == results.len() {
        bail!("no model could be converted");
    }
    Ok(())
}
