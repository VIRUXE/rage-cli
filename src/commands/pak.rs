// `rage pak`: list and extract Unreal Engine 4 `.pak` archives (version 11),
// such as the GTA Trilogy Definitive Edition's, and convert their meshes to DFF.

use anyhow::{ensure, Context, Result};
use std::{fs, path::{Component, Path, PathBuf}};

use crate::pak::Pak;

#[derive(clap::Args)]
pub struct PakArgs {
    #[command(subcommand)]
    pub command: PakCommand,
}

#[derive(clap::Subcommand)]
pub enum PakCommand {
    /// List entries, optionally filtered by glob patterns (`*` crosses folders)
    List {
        pak: PathBuf,
        patterns: Vec<String>,
        /// Show stored and unpacked sizes and the compression method
        #[arg(short, long)]
        detailed: bool,
    },
    /// Extract entries matching glob patterns into a folder, keeping their paths
    Extract {
        pak: PathBuf,
        #[arg(required = true)]
        patterns: Vec<String>,
        #[arg(short, long, value_name = "DIR")]
        output: PathBuf,
    },
    /// Convert StaticMesh/SkeletalMesh packages matching glob patterns to GTA San Andreas DFFs
    /// (most detailed LOD present), written as `<entry path>.dff` in the folder
    Dff {
        pak: PathBuf,
        #[arg(required = true)]
        patterns: Vec<String>,
        #[arg(short, long, value_name = "DIR")]
        output: PathBuf,
    },
}

fn matcher(patterns: &[String]) -> Result<Vec<glob::Pattern>> {
    patterns.iter().map(|p| glob::Pattern::new(p).with_context(|| format!("bad pattern {p:?}"))).collect()
}

fn matches(patterns: &[glob::Pattern], path: &str) -> bool {
    let opts = glob::MatchOptions { case_sensitive: false, require_literal_separator: false, require_literal_leading_dot: false };
    patterns.is_empty() || patterns.iter().any(|p| p.matches_with(path, opts))
}

fn safe_join(root: &Path, path: &str) -> Result<PathBuf> {
    let rel = Path::new(path);
    ensure!(rel.components().all(|c| matches!(c, Component::Normal(_))), "refusing unsafe entry path {path:?}");
    Ok(root.join(rel))
}

pub fn run(args: &PakArgs) -> Result<()> {
    match &args.command {
        PakCommand::List { pak, patterns, detailed } => {
            let pak = Pak::open(pak)?;
            let patterns = matcher(patterns)?;
            let mut n = 0;
            for path in pak.entries.keys().filter(|p| matches(&patterns, p)) {
                n += 1;
                if *detailed {
                    let i = pak.info(path)?;
                    let method = if i.method.is_empty() { "stored" } else { &i.method };
                    println!("{:>12} {:>12} {:<6} {path}", i.packed, i.size, method);
                } else {
                    println!("{path}");
                }
            }
            eprintln!("{n} of {} entries (mount point {})", pak.entries.len(), pak.mount_point);
            Ok(())
        }
        PakCommand::Extract { pak, patterns, output } => {
            let pak = Pak::open(pak)?;
            let patterns = matcher(patterns)?;
            let mut n = 0;
            for path in pak.entries.keys().filter(|p| matches(&patterns, p)) {
                let dest = safe_join(output, path)?;
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::write(&dest, pak.read(path)?).with_context(|| format!("writing {}", dest.display()))?;
                n += 1;
            }
            ensure!(n > 0, "no entry matched");
            eprintln!("extracted {n} entries to {}", output.display());
            Ok(())
        }
        PakCommand::Dff { pak, patterns, output } => {
            use rayon::prelude::*;
            let pak = Pak::open(pak)?;
            let patterns = matcher(patterns)?;
            let assets: Vec<&String> = pak.entries.keys().filter(|p| p.ends_with(".uasset") && matches(&patterns, p)).collect();
            ensure!(!assets.is_empty(), "no .uasset entry matched");
            let results: Vec<(String, Result<bool>)> = assets.par_iter().map(|path| {
                let convert = || -> Result<bool> {
                    let uasset = pak.read(path)?;
                    let uexp = pak.read(&format!("{}.uexp", path.trim_end_matches(".uasset")))?;
                    let Some(dff) = crate::ue4::mesh_to_dff(&uasset, &uexp)? else { return Ok(false) };
                    let dest = safe_join(output, &format!("{}.dff", path.trim_end_matches(".uasset")))?;
                    if let Some(parent) = dest.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    fs::write(&dest, dff).with_context(|| format!("writing {}", dest.display()))?;
                    Ok(true)
                };
                (path.to_string(), convert())
            }).collect();
            let (mut converted, mut other, mut failed) = (0, 0, 0);
            for (path, result) in results {
                match result {
                    Ok(true) => converted += 1,
                    Ok(false) => other += 1,
                    Err(e) => {
                        failed += 1;
                        eprintln!("failed: {path}: {e:#}");
                    }
                }
            }
            eprintln!("converted {converted} meshes to {} ({other} packages were not meshes, {failed} failed)", output.display());
            ensure!(converted > 0 || failed == 0, "no mesh converted");
            Ok(())
        }
    }
}

