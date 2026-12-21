//! Explicit manifests keep the caller's Cargo configuration search path.
//! Never use a cwd-based probe or a trusted sharing root for this route.
use super::explicit_location;
use crate::{layout::Layout, metadata};
use serde_json::{Value, json};
use std::{env, path::Path};

pub(super) fn enabled() -> bool {
    env::var("RBA_MANIFEST_PRIVATE").as_deref() == Ok("1")
}

pub(super) fn resolve(args: &[&str], info: &mut Value) -> Result<Layout, &'static str> {
    let mut flags = Vec::new();
    let mut manifest = None;
    let mut options = args.iter().copied().take_while(|&a| a != "--");
    while let Some(arg) = options.next() {
        let value = if arg == "--manifest-path" {
            options.next().ok_or("invalid_manifest_path")?
        } else if let Some(path) = arg.strip_prefix("--manifest-path=") {
            path
        } else {
            flags.push(arg);
            continue;
        };
        if value.is_empty() || value.starts_with('-') || manifest.replace(value).is_some() {
            return Err("invalid_manifest_path");
        }
    }
    let path = Path::new(manifest.ok_or("explicit_cargo_options")?);
    info["manifest_path"] = json!(path);
    if flags.first() != args.first() || !crate::manageable(&flags) {
        return Err("conflicting_cargo_options");
    }
    let meta = metadata::local_package(path).map_err(|_| "manifest_unresolved")?;
    info["workspace"] = meta["workspace_root"].clone();
    info["target"] = meta["target_directory"].clone();
    info["build_dir"] = meta["build_directory"].clone();
    if explicit_location() {
        return Err("explicit_cargo_directory");
    }
    if !enabled() {
        return Err("explicit_manifest_path");
    }
    let layout = Layout::from_metadata(&meta).map_err(|_| "manifest_unresolved")?;
    if !layout.standard {
        return Err("custom_cargo_layout");
    }
    let cwd = env::current_dir().map_err(|_| "unknown_cwd")?;
    let manifest = cwd.join(path);
    let target = layout.root.join("target");
    if manifest.canonicalize().ok().as_ref() != Some(&manifest)
        || layout.root.canonicalize().ok().as_ref() != Some(&layout.root)
        || !(manifest == layout.root.join("Cargo.toml")
            || meta["packages"].as_array().is_some_and(|packages| {
                packages
                    .iter()
                    .any(|pkg| pkg["manifest_path"].as_str().map(Path::new) == Some(&manifest))
            }))
        || match target.symlink_metadata() {
            Ok(m) => !m.is_dir(),
            Err(e) => e.kind() != std::io::ErrorKind::NotFound,
        }
    {
        return Err("unverified_manifest_layout");
    }
    Ok(layout)
}
