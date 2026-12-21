//! Explain the route for a plain build, without creating a slot, registering
//! a dependency, starting a build or modifying any RBA or Codex setting.
use super::{Policy, explicit_location, has_native_build, open_owner, real_dir, storage};
use crate::{
    Result,
    layout::{Layout, Probe, key},
    share,
};
use serde_json::{Value, json};
use std::{env, io, path::Path};

fn check_owner(slot: &Path, expected: &str) -> Result<()> {
    match slot.symlink_metadata() {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err.into()),
        Ok(_) => (),
    }
    if open_owner(slot)?.1 != expected {
        return Err("cache key collision".into());
    }
    if let Ok(meta) = slot.join("build").symlink_metadata()
        && !meta.is_dir()
    {
        return Err("invalid build directory".into());
    }
    Ok(())
}

fn predict(
    base: &Path,
    policy: Policy,
    info: &mut Value,
    args: &[&str],
) -> Result<(&'static str, String)> {
    let manifest = !crate::manageable(args);
    let mut layout = if manifest {
        match super::manifest::resolve(args, info) {
            Ok(layout) => layout,
            Err(code) => {
                info["reason_code"] = json!(code);
                return Ok(("native", code.replace('_', " ")));
            }
        }
    } else {
        if !env::current_dir()?
            .ancestors()
            .any(|dir| dir.join("Cargo.toml").is_file())
        {
            return Ok(("none", "no Cargo.toml found".into()));
        }
        if explicit_location() {
            return Ok(("native", "explicit Cargo directory".into()));
        }
        Layout::query()?
    };
    info["workspace"] = json!(layout.root);
    if !layout.standard {
        return Ok(("native", "custom Cargo layout".into()));
    }
    info["target"] = json!(layout.root.join("target"));
    layout.complete()?;
    let owner = layout.owner()?;
    let private = base.join(key(&owner));
    check_owner(&private, &owner)?;
    let existing = real_dir(&private.join("build"));
    if !existing && has_native_build(&layout.root, args) {
        info["reason_code"] = json!("native_intermediates");
        info["build_dir"] = json!(layout.root.join("target"));
        return Ok(("native", "existing native intermediates".into()));
    }
    policy.check(base)?;
    info["build_dir"] = json!(private.join("build"));
    if manifest {
        info["reason_code"] = json!("private_manifest_path");
        return Ok(("private", "explicit private manifest cache".into()));
    }
    if existing {
        return Ok(("private", "existing private build".into()));
    }
    let Some(probe) = Probe::new().filter(|p| !p.configured) else {
        return Ok((
            "private",
            "Cargo configuration or nonstandard project layout".into(),
        ));
    };
    let shared = match share::select(
        base,
        &layout,
        &private,
        &probe,
        &owner,
        args.first() == Some(&"clippy"),
        false,
    ) {
        Ok(share::Selection::Shared(pool)) => pool,
        Ok(share::Selection::Isolated { owner, reason }) => {
            let dir = base.join(key(&owner));
            check_owner(&dir, &owner)?;
            info["build_dir"] = json!(dir.join("build"));
            return Ok(("private", reason.into()));
        }
        Err(err) => return Ok(("private", err.to_string())),
    };
    let check = || -> Result<_> {
        let pool = base.join(key(&shared.owner));
        check_owner(&pool, &shared.owner)?;
        shared.bind(&pool, false)?;
        Ok(pool)
    };
    match check() {
        Err(err) => Ok(("private", err.to_string())),
        Ok(pool) => {
            info["build_dir"] = json!(pool.join("build"));
            Ok(("shared", "eligible trusted project".into()))
        }
    }
}

pub(super) fn inspect(base: &Path, policy: Policy, args: &[&str]) -> Result<Value> {
    let mut info = json!({"cwd":env::current_dir()?,"workspace":null,"build_dir":null,
        "cache_root":base, "share_root":share::configured(base)?,"strict":policy.strict,
        "automatic":super::auto_enabled(),"budget_bytes":policy.budget,"min_free_bytes":policy.reserve,
        "available_bytes":storage::available(base).ok()});
    let (route, reason) = predict(base, policy, &mut info, args).unwrap_or_else(|err| {
        (
            if policy.strict || policy.reserve > 0 {
                "blocked"
            } else {
                "native"
            },
            err.to_string(),
        )
    });
    let busy = match route {
        "shared" | "private" => info["build_dir"]
            .as_str()
            .and_then(|s| super::locks::busy(Path::new(s))),
        _ => None,
    };
    info["cache_busy"] = json!(busy);
    if info["reason_code"].is_null() {
        info["reason_code"] = json!(route);
    }
    info["route"] = json!(route);
    info["reason"] = json!(reason);
    Ok(info)
}

pub fn doctor(args: &[&str]) -> Result<()> {
    let json = args.first() == Some(&"--json");
    let cargo = match &args[usize::from(json)..] {
        [] => &["check"][..],
        ["--", "cargo", command @ ..] if !command.is_empty() => command,
        _ => return Err("usage: rba doctor [--json] [-- cargo <command> [args...]]".into()),
    };
    let base = super::root()?;
    let info = inspect(&base, Policy::load(&base)?, cargo)?;
    if json {
        println!("{info}");
        return Ok(());
    }
    println!(
        "Expected route: {} ({})",
        info["route"].as_str().unwrap(),
        info["reason"].as_str().unwrap()
    );
    if info["cache_busy"] == true {
        println!(
            "Managed cache in use or protected. Concurrent builds of the same profile may wait."
        );
    }
    for (field, title) in [
        ("workspace", "Workspace"),
        ("build_dir", "Build directory"),
        ("share_root", "Trusted root"),
    ] {
        if let Some(path) = info[field].as_str() {
            println!("{title}: {path:?}")
        }
    }
    println!(
        "Automatic GC: {} | strict: {} | budget: {} MiB",
        info["automatic"],
        info["strict"],
        info["budget_bytes"].as_u64().unwrap() / super::MIB
    );
    Ok(())
}
