//! Persistent per-RBA_HOME settings. A configuration change never deletes data.
use super::{DAY, GIB, MIB, real_dir};
use crate::Result;
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{self, Write},
    path::Path,
};

const SETTING: &str = "storage.json";
const USAGE: &str = "usage: rba storage [--json | --alerts auto|always|off | --strict --max-mib N [--min-free-mib N] | --reset]";

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Policy {
    pub budget: u64,
    pub ttl: u64,
    pub strict: bool,
    pub reserve: u64,
}

fn units(n: u64, unit: u64, name: &str) -> Result<u64> {
    n.checked_mul(unit)
        .filter(|&v| v != 0)
        .ok_or_else(|| format!("invalid {name}").into())
}

fn mib(n: u64) -> Result<u64> {
    n.checked_mul(MIB)
        .ok_or_else(|| "MiB value too large".into())
}

fn number(name: &str) -> Result<Option<u64>> {
    match env::var(name) {
        Ok(v) => Ok(Some(v.parse().map_err(|_| format!("invalid {name}"))?)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn available(base: &Path) -> io::Result<u64> {
    Ok(super::space::stats(base)?.available_space())
}

impl Policy {
    pub fn load(base: &Path) -> Result<Self> {
        let path = base.join(SETTING);
        let (mut budget, mut reserve, mut strict) = match path.symlink_metadata() {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                (20 * GIB, 0, false)
            }
            Ok(meta) if meta.is_file() && meta.len() <= 1024 => {
                let data: Value = serde_json::from_slice(&fs::read(path)?)?;
                let budget = units(
                    data["max_mib"].as_u64().ok_or("invalid max_mib")?,
                    MIB,
                    "max_mib",
                )?;
                let reserve = mib(data["min_free_mib"]
                    .as_u64()
                    .ok_or("invalid min_free_mib")?)?;
                (budget, reserve, true)
            }
            _ => return Err("cannot read storage settings".into()),
        };
        if let Some(n) = number("RBA_MAX_MIB")? {
            budget = units(n, MIB, "RBA_MAX_MIB")?;
        } else if let Some(n) = number("RBA_MAX_GIB")? {
            budget = units(n, GIB, "RBA_MAX_GIB")?;
        }
        if let Some(n) = number("RBA_MIN_FREE_MIB")? {
            reserve = mib(n)?;
        }
        if let Some(n) = number("RBA_STRICT")? {
            strict = match n {
                0 => false,
                1 => true,
                _ => return Err("RBA_STRICT must be 0 or 1".into()),
            };
        }
        let ttl = units(
            number("RBA_MAX_AGE_DAYS")?.unwrap_or(14),
            DAY,
            "RBA_MAX_AGE_DAYS",
        )?;
        Ok(Self {
            budget,
            ttl,
            strict,
            reserve,
        })
    }

    // Check the real user-available space, never projected GC savings.
    pub fn check(&self, base: &Path) -> Result<()> {
        if self.reserve > 0 {
            let free = available(base)?;
            if free < self.reserve {
                return Err(format!(
                    "low disk space at {base:?} ({} MiB available, {} MiB required). Build stopped. Check 'rba storage --json' and preview 'rba gc --aggressive --json'.",
                    free/MIB,self.reserve/MIB
                ).into());
            }
        }
        Ok(())
    }
}

pub(super) fn limits(max: u64, free: u64, ttl: u64) -> Result<Policy> {
    Ok(Policy {
        budget: units(max, MIB, "--max-mib")?,
        reserve: mib(free)?,
        strict: true,
        ttl,
    })
}

pub(super) fn save(base: &Path, policy: Option<Policy>, expected: Option<Policy>) -> Result<()> {
    if policy.is_none() && expected.is_none() && !base.try_exists()? {
        return Ok(());
    }
    fs::create_dir_all(base)?;
    if !real_dir(base) {
        return Err("invalid cache root".into());
    }
    // Serialize the compare-and-save across CLI processes and browser sessions.
    // Readers, including every ordinary build, do not take this lock.
    let _writer = super::gc::writer(base)?;
    if let Some(expected) = expected
        && Policy::load(base)? != expected
    {
        return Err("settings changed, refresh the dashboard".into());
    }
    let path = base.join(SETTING);
    let Some(policy) = policy else {
        return match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        };
    };
    if policy.reserve >= fs2::total_space(base)? {
        return Err("reserve must be smaller than the cache filesystem".into());
    }
    let bytes = serde_json::to_vec(
        &json!({"max_mib":policy.budget/MIB,"min_free_mib":policy.reserve/MIB}),
    )?;
    let tmp = base.join(format!(".storage-{}", std::process::id()));
    let mut file = fs::File::create_new(&tmp)?;
    if let Err(err) = file.write_all(&bytes).and_then(|_| fs::rename(&tmp, &path)) {
        let _ = fs::remove_file(tmp);
        return Err(err.into());
    }
    Ok(())
}

pub fn configure(base: &Path, args: &[&str]) -> Result<()> {
    match args {
        ["-h" | "--help"] => {
            println!(
                "{USAGE}\n--json reads filesystem capacity and pressure without scanning cache files.\n--alerts sets agent disk notices independently of cleanup and build protection.\n--strict saves a post-build budget. --min-free-mib guards managed builds before launch.\nUse 'rba gc --aggressive --json' to preview a one-time recovery."
            );
            return Ok(());
        }
        [] => (),
        ["--json"] => {
            println!("{}", super::space::snapshot(base, &env::current_dir()?)?);
            return Ok(());
        }
        ["--alerts", value] => super::alerts::set(base, value)?,
        ["--reset"] => save(base, None, None)?,
        ["--strict", "--max-mib", max, rest @ ..] => {
            let reserve = match rest {
                [] => 0,
                ["--min-free-mib", n] => n.parse()?,
                _ => return Err(USAGE.into()),
            };
            let policy = limits(max.parse()?, reserve, 14 * DAY)?;
            save(base, Some(policy), None)?;
        }
        _ => return Err(USAGE.into()),
    }
    let policy = Policy::load(base)?;
    println!(
        "Effective storage policy: {} | budget {} MiB | min free {} MiB | automatic GC {} | alerts {}",
        if policy.strict { "strict" } else { "normal" },
        policy.budget / MIB,
        policy.reserve / MIB,
        if super::auto_enabled() { "on" } else { "off" },
        super::alerts::mode(base)?
    );
    if policy.strict {
        println!(
            "Unlocked recent builds may be evicted after Cargo exits. In-flight usage can exceed the budget."
        );
    }
    Ok(())
}
