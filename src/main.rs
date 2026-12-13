use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::path::{Path, PathBuf};

mod rpf;
mod rdr2;
mod catalog;
mod commands;
mod mcp;
mod navmesh;
mod names;
mod index;
mod extents;
mod lodlights;
mod keys;
mod peds;
mod vehicles;
mod pak;
mod ue4;
mod dff_merge;
mod gltf;
mod sa_maps;
mod ue_texture;
mod paths;
mod plot_inputs;
mod props;
mod region;
mod plot_game;
mod resources;
mod update;
mod utils;

use commands::{info, list, extract, verify, tree, textures, screenshot, create, search, resource, index_cmd, navmesh as navmesh_cmd, paths as paths_cmd, plot, names as names_cmd, ytyp, ymap, manifest, catalog as catalog_cmd, mcp as mcp_cmd};
use commands::update as update_cmd;
use rpf::GtaKeys;

#[derive(Parser)]
#[command(author, version, about, long_about = None)]
#[command(name = "rage")]
#[command(about = "A CLI for RAGE game files: RPF archives, RSC7 resources, textures, renders, navmeshes and path nodes", long_about = None)]
struct Cli {
    /// Enable verbose output
    #[arg(short, long, global = true)]
    verbose: bool,

    /// GTA5.exe (or the folder holding it) to read the keys from; the keys are
    /// cached per game build under ~/.rage-cli/keys (RAGE_KEYS_CACHE overrides)
    #[arg(long, global = true, value_name = "PATH", env = "GTAV_PATH")]
    exe: Option<PathBuf>,

    /// Directory with keys already written out by `extract-keys`; takes
    /// precedence over --exe
    #[arg(long, global = true, value_name = "DIR")]
    keys: Option<PathBuf>,

    /// RDR2 PC Swage/librdr3 secrets.bin containing TFIT2 keys and tables
    #[arg(long, global = true, value_name = "FILE", env = "RAGE_RDR2_KEYS")]
    rdr2_keys: Option<PathBuf>,

    /// Skip the daily background check for a newer release
    /// (also RAGE_NO_UPDATE_CHECK)
    #[arg(long, global = true)]
    no_update_check: bool,

    /// DIR file paired with an IMG1 archive (default: same stem as the IMG)
    #[arg(long, global = true, value_name = "DIR_FILE")]
    img_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Rebuild archives with added, replaced or removed entries
    Archive(commands::archive_rebuild::ArchiveArgs),
    /// Display information about an RPF archive
    Info {
        /// Path to the RPF archive
        archive: PathBuf,
    },

    /// List files in an RPF archive
    List {
        /// Path to the RPF archive
        archive: PathBuf,

        /// Pattern to filter files (e.g., "*.xml")
        pattern: Option<String>,

        /// Show detailed information
        #[arg(short, long)]
        detailed: bool,
    },

    /// Extract files from an RPF archive
    Extract {
        /// Path to the RPF archive
        archive: PathBuf,

        /// Output directory (defaults to archive name without extension)
        #[arg(short, long, value_name = "DIR")]
        output: Option<PathBuf>,

        /// Files or patterns to extract; several may be given and the
        /// archive is opened once for all of them
        #[arg(value_name = "PATTERN")]
        patterns: Vec<String>,

        /// Recurse into nested RPF archives, extracting them to loose files
        /// (resource files get a valid RSC7 header, like CodeWalker)
        #[arg(short, long)]
        recursive: bool,
    },

    /// Find files by name, contents or hash, descending into nested archives without extracting
    Search(search::SearchArgs),

    /// Verify integrity of an RPF archive
    Verify {
        /// Path to the RPF archive
        archive: PathBuf,
    },

    /// Display archive contents in tree format
    Tree {
        /// Path to the RPF archive
        archive: PathBuf,

        /// Maximum depth to display
        #[arg(short, long)]
        depth: Option<usize>,
    },

    /// Export textures from a .ytd/.ydr/.ydd/.yft as PNG/JPG/WebP (or DDS with --dds);
    /// `textures encode` makes DDS from images, `textures build` makes a .ytd
    #[command(alias = "ytd")]
    Textures(textures::TexturesArgs),

    /// Render a .ydr/.ydd/.yft to an image
    Screenshot(screenshot::ScreenshotArgs),

    /// Inspect loose resource files (.ydr/.ytd/.ymap/.ytyp/.ymf/...) or entries inside an archive, or dump metadata as XML/JSON
    Resource(resource::ResourceArgs),

    /// Make .ytyp type files: archetypes declared from .ydr/.ydd/.yft models
    Ytyp(ytyp::YtypArgs),

    /// Make .ymap map files: entities and car generators from a Menyoo spooner XML
    Ymap(ymap::YmapArgs),

    /// Generate a resource's _manifest.ymf from its maps and type files
    Manifest(manifest::ManifestArgs),

    /// Harvest, inspect or query the hash-to-name list used to print metadata
    Names(names_cmd::NamesArgs),

    /// Inspect, fetch, export and build navmesh cells (.ynv)
    Navmesh(navmesh_cmd::NavmeshArgs),

    /// Inspect, fetch, export and rewrite path node cells (.ynd)
    Paths(paths_cmd::PathsArgs),

    /// Draw a top-down plan of an interior: rooms, portals, props, collision, drawables, navmesh and paths to PNG or SVG
    Plot(plot::PlotArgs),

    /// List and extract Unreal Engine 4 .pak archives (version 11), such as the
    /// GTA Trilogy Definitive Edition's
    Pak(commands::pak::PakArgs),
    /// Item definitions of GTA III/VC/SA .ide files, or every IDE a game folder loads
    Ide(commands::sa_data::IdeArgs),
    /// San Andreas placements (`inst`) of text and binary .ipl files, IMG archives or a game folder
    Ipl(commands::sa_data::IplArgs),
    /// Make a San Andreas COL archive (COL3 mesh collision) from DFF geometry
    Col(commands::sa_data::ColArgs),

    /// Check for a newer release, or update this binary in place
    Update(update_cmd::UpdateArgs),

    /// Create an RPF archive from a directory
    Create {
        /// Directory to pack
        input: PathBuf,

        /// Output RPF file path
        #[arg(short, long, value_name = "FILE")]
        output: PathBuf,

        /// RPF version to create (0, 2, 3, 4, 6, 7)
        #[arg(long, default_value = "7")]
        version: u8,

        /// Container to create: rpf, img1 (paired DIR/IMG), img2 or img3
        #[arg(long, default_value = "rpf", value_parser = ["rpf", "img1", "img2", "img3"])]
        format: String,

        /// Encryption mode (none, open, ng)
        #[arg(short, long, default_value = "none")]
        encryption: String,
    },

    /// Build, inspect, or clear the cached game index (built automatically
    /// when needed; this is for troubleshooting)
    #[command(hide = true)]
    Index(index_cmd::IndexArgs),

    /// Build and query a searchable catalogue of every drawable and texture
    /// in the game, with blind review sheets and annotations for agents
    Catalog(catalog_cmd::CatalogArgs),

    /// Serve the catalogue, renders and resource info to an MCP client
    /// (Claude Code, Cursor, ...) as tools over stdio
    Mcp(mcp_cmd::McpArgs),

    /// Write the keys out to disk for reuse with --keys
    ExtractKeys {
        /// Directory to save extracted keys into
        #[arg(short, long, value_name = "DIR")]
        output: PathBuf,
    },
    /// Recover RDR2 PC TFIT2 keys/tables from an unpacked executable or process memory dump
    ExtractRdr2Keys {
        input: PathBuf,
        #[arg(short, long, value_name = "FILE")]
        output: PathBuf,
    },
}

fn load_keys(exe: Option<&Path>, keys_dir: Option<&Path>) -> Result<Option<GtaKeys>> {
    // Keys win over the executable, so an explicit --keys still works when
    // GTAV_PATH is set in the environment.
    match (keys_dir, exe) {
        (Some(dir), _)  => Ok(Some(GtaKeys::load_from_path(dir)?)),
        (_, Some(exe))  => Ok(Some(keys::from_exe_cached_default(&keys::resolve_exe(exe)?)?)),
        (None, None)    => Ok(None),
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    if let Some(dir) = cli.img_dir.as_ref() { rpf::set_img_dir(dir.clone()); }
    rdr2::set_keys_path(cli.rdr2_keys.clone());

    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or(if cli.verbose { "debug" } else { "info" })
    ).init();

    // Spawned before the command runs but only reported after it succeeds,
    // so a real command never waits on the network and the note prints last.
    let check = update::spawn_background_check(cli.no_update_check);

    let keys = if matches!(cli.command, Commands::Update(_) | Commands::ExtractRdr2Keys { .. } | Commands::Pak(_) | Commands::Ide(_) | Commands::Ipl(_) | Commands::Col(_)) {
        None
    } else {
        load_keys(cli.exe.as_deref(), cli.keys.as_deref())?
    };

    let result = dispatch(cli.command, keys.as_ref(), cli.exe.as_deref(), cli.verbose);

    if result.is_ok() {
        update::report_background_check(check);
    }

    result
}

fn dispatch(command: Commands, keys: Option<&GtaKeys>, exe: Option<&Path>, verbose: bool) -> Result<()> {
    match command {
        Commands::Info        { archive }                    => info::run(&archive, keys),
        Commands::List        { archive, pattern, detailed } => list::run(&archive, pattern.as_deref(), detailed, keys),
        Commands::Extract     { archive, output, patterns, recursive } => extract::run(&archive, output.as_deref(), &patterns, recursive, keys),
        Commands::Search(args)                               => search::run(&args, keys),
        Commands::Verify      { archive }                    => verify::run(&archive, keys),
        Commands::Tree        { archive, depth }             => tree::run(&archive, depth, keys),
        Commands::Textures(args)                             => textures::run(&args, keys),
        Commands::Screenshot(args)                           => screenshot::run(&args, keys, exe),
        Commands::Resource(args)                             => resource::run(&args, keys, exe, verbose),
        Commands::Navmesh(args)                              => navmesh_cmd::run(&args, keys, exe),
        Commands::Paths(args)                                => paths_cmd::run(&args, keys, exe),
        Commands::Plot(args)                                 => plot::run(&args, keys, exe),
        Commands::Update(args)                               => update_cmd::run(&args),
        Commands::Index(args)                                => index_cmd::run(&args, keys, exe),
        Commands::Names(args)                                => names_cmd::run(&args, keys, exe),
        Commands::Ytyp(args)                                 => ytyp::run(&args),
        Commands::Ymap(args)                                 => ymap::run(&args, keys, exe),
        Commands::Manifest(args)                             => manifest::run(&args, keys, exe),
        Commands::Catalog(args)                              => catalog_cmd::run(&args, keys, exe),
        Commands::Mcp(args)                                  => mcp_cmd::run(&args, keys, exe),
        Commands::Pak(args)                                  => commands::pak::run(&args),
        Commands::Ide(args)                                  => commands::sa_data::run_ide(&args),
        Commands::Ipl(args)                                  => commands::sa_data::run_ipl(&args),
        Commands::Col(args)                                  => commands::sa_data::run_col(&args),
        Commands::Archive(args) => commands::archive_rebuild::run(&args, keys),
        Commands::Create { input, output, version, encryption, format } => {
            create::run(&input, &output, version, &encryption, &format, keys)
        }
        Commands::ExtractKeys { output }                     => {
            let exe = exe.context("--exe is required to extract keys")?;
            keys::extract(&keys::resolve_exe(exe)?, &output)
        }
        Commands::ExtractRdr2Keys { input, output } => rdr2::extract_keys(&input, &output),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    /// Ensures clap's own invariants hold for the CLI definition (e.g. no
    /// duplicate short flags within a subcommand). This catches regressions
    /// like `-v` being claimed by both the global `--verbose` and a
    /// subcommand-local argument before they can panic at runtime.
    #[test]
    fn cli_debug_assert() {
        Cli::command().debug_assert();
    }
}
