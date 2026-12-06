//! This is a typical Rust clap derive-style cli app.

use std::io::Write;
use std::path::PathBuf;

use anyhow::Context;
use cargo_toml::Manifest;
use clap::Parser;
use clap::builder::Styles;
use clap::builder::styling::AnsiColor;
use formulaic::{
    Asset, FormulaContext, GenericManifest, create_base_context, create_base_context_from_generic, extract_platforms,
    get_binaries_from_manifest, local_digest, matches_target, parse_owner_repo, render_to_string,
};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use roctogen::endpoints::repos;
use roctogen::models::ReleaseAsset;
use roctokit::adapters::client;
use roctokit::auth::Auth;

#[derive(Debug, Clone, Parser)]
#[clap(author, version, styles = v3_styles())]
/// Generates Homebrew formula files for Rust binaries from their Cargo manifest,
/// or for any project with a formulaic.toml file.
///
/// Requires a valid github token in GITHUB_ACCESS_TOKEN or GITHUB_TOKEN.
struct Args {
    /// Path to the manifest file (Cargo.toml or formulaic.toml).
    /// If omitted, looks for .config/formulaic.toml, .formulaic.toml,
    /// formulaic.toml, then Cargo.toml in the current directory.
    manifest: Option<String>,
    /// Use the `gh` cli download strategy; useful for private tap repos
    #[arg(long = "gh-cli-strategy", short = 'g')]
    use_gh_strategy: bool,
    /// If you have no repo-reading API permissions, we'll use only local data
    #[arg(long = "local", short = 'l')]
    local: bool,
    /// Exact release tag to use (default: v<manifest version>)
    #[arg(long, value_name = "TAG", value_parser = clap::builder::NonEmptyStringValueParser::new())]
    tag: Option<String>,
    /// Generate formula for specific binary only
    #[arg(long = "bin")]
    bin: Option<String>,
    /// Generate formulas for all binaries; default if there is more than one
    #[arg(long = "all")]
    all: bool,
    /// Output directory for formula files
    #[arg(long = "output-dir", short = 'o')]
    output_dir: Option<PathBuf>,
    /// Preview formulas without writing files
    #[arg(long = "dry-run")]
    dry_run: bool,
    /// Path to a custom formula template file (upon/Jinja2 syntax)
    #[arg(long = "template", short = 't')]
    template: Option<PathBuf>,
}

fn v3_styles() -> Styles {
    Styles::styled()
        .header(AnsiColor::Yellow.on_default())
        .usage(AnsiColor::Green.on_default())
        .literal(AnsiColor::Green.on_default())
        .placeholder(AnsiColor::Green.on_default())
}

/// What kind of manifest we resolved.
enum ResolvedManifest {
    Cargo { path: String, manifest: Box<Manifest> },
    Generic { manifest: GenericManifest },
}

/// Resolve which manifest to use.
///
/// 1. If a path is given explicitly, detect type by filename.
/// 2. Otherwise try `.config/formulaic.toml`, `.formulaic.toml`,
///    `formulaic.toml`, then `Cargo.toml` in cwd.
fn resolve_manifest(explicit: Option<&str>) -> anyhow::Result<ResolvedManifest> {
    if let Some(path) = explicit {
        if path.ends_with("formulaic.toml") {
            let manifest = GenericManifest::from_path(path.as_ref())?;
            return Ok(ResolvedManifest::Generic { manifest });
        }
        let manifest = Manifest::from_path(path).with_context(|| format!("Failed to read manifest at {path}"))?;
        return Ok(ResolvedManifest::Cargo {
            path: path.to_string(),
            manifest: Box::new(manifest),
        });
    }

    // Auto-detect: try formulaic.toml variants, then Cargo.toml
    let candidates = [".config/formulaic.toml", ".formulaic.toml", "formulaic.toml"];
    for candidate in &candidates {
        let path = PathBuf::from(candidate);
        if path.exists() {
            let manifest = GenericManifest::from_path(&path)?;
            return Ok(ResolvedManifest::Generic { manifest });
        }
    }

    let cargo_path = "./Cargo.toml";
    let manifest = Manifest::from_path(cargo_path).context(
        "No formulaic.toml (or .formulaic.toml, .config/formulaic.toml) or Cargo.toml found in current directory",
    )?;
    Ok(ResolvedManifest::Cargo {
        path: cargo_path.to_string(),
        manifest: Box::new(manifest),
    })
}

/// A nonstandard tag is an explicit mapping; never silently choose "latest".
fn release_tag(version: &str, requested: Option<String>) -> anyhow::Result<String> {
    let Some(tag) = requested else {
        return Ok(format!("v{version}"));
    };
    let tag_version = tag.strip_prefix('v').unwrap_or(&tag);
    if cargo_toml::SemVer::parse(tag_version).is_ok() && tag_version != version && tag != version {
        anyhow::bail!("Release tag {tag} does not match manifest version {version}");
    }
    Ok(tag)
}

// Encode a single URL path segment. In particular, '/' inside a tag is not a path separator.
fn path_segment(value: &str) -> String {
    const RESERVED: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');
    utf8_percent_encode(value, RESERVED).to_string()
}

fn release_assets(owner: &str, repo: &str, tag: &str) -> anyhow::Result<Vec<ReleaseAsset>> {
    let token = std::env::var("GITHUB_ACCESS_TOKEN")
        .or_else(|_| std::env::var("GITHUB_TOKEN"))
        .context("GitHub token required in GITHUB_ACCESS_TOKEN or GITHUB_TOKEN")?;
    let github = client(&Auth::Token(token))?;
    let release = repos::new(&github)
        .get_release_by_tag(owner, repo, &path_segment(tag))
        .map_err(|e| anyhow::anyhow!("Unable to get release {tag} for {owner}/{repo}: {e:?}"))?;
    Ok(release.assets.unwrap_or_default())
}

fn collect_github_assets(context: &mut FormulaContext, assets: &[ReleaseAsset]) -> anyhow::Result<()> {
    let prefix = format!("{}-", context.executable);
    for asset in assets {
        if let Some(name) = &asset.name
            && name.ends_with(".tar.gz")
            && name.strip_prefix(&prefix).is_some_and(matches_target)
        {
            context
                .assets
                .extend(Asset::assets_from_release_asset(asset).with_context(|| format!("Invalid asset {name}"))?);
        }
    }

    if context.assets.is_empty() {
        anyhow::bail!("No compatible assets found for Homebrew platforms (macOS/Linux)");
    }

    Ok(())
}

fn fetch_local_assets(
    context: &mut FormulaContext,
    owner: &str,
    repo: &str,
    tag: &str,
    manifest_dir: &std::path::Path,
) -> anyhow::Result<()> {
    let dist_dir = manifest_dir.join("dist");

    if !dist_dir.is_dir() {
        anyhow::bail!("No dist/ directory found at {} for local mode", dist_dir.display());
    }

    for entry in std::fs::read_dir(&dist_dir)
        .with_context(|| format!("Failed to read dist directory: {}", dist_dir.display()))?
    {
        let entry = entry?;
        let fullpath = entry.path();

        if fullpath.is_file() {
            let Some(basename) = fullpath.file_name() else {
                continue;
            };

            let basename_str = basename.to_string_lossy();

            let expected_prefix = format!("{}-", context.executable);
            if basename_str.starts_with(&expected_prefix) {
                let after_prefix = &basename_str[expected_prefix.len()..];

                if after_prefix.ends_with(".tar.gz") && matches_target(after_prefix) {
                    let url = format!(
                        "https://github.com/{owner}/{repo}/releases/download/{}/{}",
                        path_segment(tag),
                        path_segment(&basename_str)
                    );
                    let digest = local_digest(&fullpath)
                        .with_context(|| format!("Cannot compute digest for {}", fullpath.display()))?;
                    for (os, cpu) in extract_platforms(after_prefix) {
                        context.assets.push(Asset {
                            cpu: cpu.to_string(),
                            os: os.to_string(),
                            digest: digest.clone(),
                            url: url.clone(),
                        });
                    }
                }
            }
        }
    }

    if context.assets.is_empty() {
        anyhow::bail!("No compatible assets found in dist/ directory for Homebrew platforms");
    }

    Ok(())
}

fn render_formula(
    use_gh: bool,
    custom_template: Option<&str>,
    context: &FormulaContext,
    output_dir: Option<&PathBuf>,
    dry_run: bool,
) -> anyhow::Result<String> {
    let rendered = render_to_string(use_gh, custom_template, context)?;
    let formula_filename = format!("{}.rb", context.executable);

    let formula_path = if let Some(dir) = output_dir {
        dir.join(&formula_filename)
    } else {
        PathBuf::from(&formula_filename)
    };

    if dry_run {
        println!("Would write {}:", formula_path.display());
        println!("{rendered}");
        println!("{}", "=".repeat(80));
    } else {
        if let Some(parent) = formula_path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create output directory {}", parent.display()))?;
        }

        if rendered.is_empty() {
            anyhow::bail!("zero-length formula file indicates trouble in River City.");
        }
        let mut fp = std::fs::File::create(&formula_path)
            .with_context(|| format!("Failed to create formula file {}", formula_path.display()))?;
        fp.write_all(rendered.as_bytes())
            .with_context(|| format!("Failed to write formula file {}", formula_path.display()))?;
    }

    Ok(formula_path.to_string_lossy().to_string())
}

/// Parse arguments and act.
fn main() -> anyhow::Result<()> {
    let args = Args::parse();

    // Load custom template if specified
    let custom_template_content = if let Some(ref path) = args.template {
        Some(
            std::fs::read_to_string(path)
                .with_context(|| format!("Failed to read template file {}", path.display()))?,
        )
    } else {
        None
    };
    let custom_template = custom_template_content.as_deref();

    let resolved = resolve_manifest(args.manifest.as_deref())?;
    let ((owner, repo), version, manifest_path, use_gh, contexts) = match resolved {
        ResolvedManifest::Generic { manifest } => {
            let context = create_base_context_from_generic(&manifest);
            (
                manifest.owner_repo()?,
                manifest.version,
                PathBuf::from(args.manifest.as_deref().unwrap_or("formulaic.toml")),
                args.use_gh_strategy || manifest.use_gh_strategy.unwrap_or(false),
                vec![context],
            )
        }
        ResolvedManifest::Cargo { path, manifest } => {
            let binaries = get_binaries_from_manifest(&manifest, args.bin.as_deref())?;

            let Some(ref package) = manifest.package else {
                anyhow::bail!("The Rust project must have at least one package in it.");
            };

            let repository = package.repository().context("Package must have a repository field")?;
            let contexts = binaries
                .iter()
                .map(|binary| create_base_context(&manifest, binary))
                .collect::<anyhow::Result<Vec<_>>>()?;
            (
                parse_owner_repo(repository)?,
                package.version().to_string(),
                PathBuf::from(path),
                args.use_gh_strategy,
                contexts,
            )
        }
    };

    let tag = release_tag(&version, args.tag)?;
    let assets = if args.local {
        None
    } else {
        Some(release_assets(&owner, &repo, &tag)?)
    };
    let mut generated_files = Vec::new();
    for mut context in contexts {
        if let Some(assets) = &assets {
            collect_github_assets(&mut context, assets)?;
        } else {
            let dir = manifest_path.parent().unwrap_or(std::path::Path::new("."));
            fetch_local_assets(&mut context, &owner, &repo, &tag, dir)?;
        }
        generated_files.push(render_formula(
            use_gh,
            custom_template,
            &context,
            args.output_dir.as_ref(),
            args.dry_run,
        )?);
    }
    if !args.dry_run {
        if let [file] = &generated_files[..] {
            println!("{file}");
        } else {
            println!("Generated {} formula files:", generated_files.len());
            for file in generated_files {
                println!("  {file}");
            }
        }
    }

    Ok(())
}
