//! Optional agent hints. Advice is independent of Cargo policy and never
//! authorizes cleanup. Only active warnings need a small, bounded memory.
use super::{real_dir, space};
use crate::{Result, layout::key};
use std::{
    env,
    fs::{self, File},
    io::{self, Write},
    path::Path,
};

const SETTING: &str = "disk-alerts";
const ACTIVE: &str = "active-alerts-v1";
const MAX_SESSIONS: usize = 32;

fn parse(value: &str) -> Result<&'static str> {
    match value {
        "auto" => Ok("auto"),
        "always" => Ok("always"),
        "off" => Ok("off"),
        _ => Err("expected disk alerts auto, always or off".into()),
    }
}

fn read(path: &Path, max: u64) -> Result<Option<String>> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Ok(m) if m.is_file() && m.len() <= max => Ok(Some(fs::read_to_string(path)?)),
        _ => Err("invalid disk alert file".into()),
    }
}

pub(super) fn mode(base: &Path) -> Result<&'static str> {
    match env::var("RBA_DISK_ALERTS") {
        Ok(value) => parse(&value),
        Err(env::VarError::NotPresent) => {
            parse(read(&base.join(SETTING), 16)?.as_deref().unwrap_or("auto"))
        }
        Err(e) => Err(e.into()),
    }
}

fn replace(base: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    fs::create_dir_all(base)?;
    if !real_dir(base) {
        return Err("invalid cache root".into());
    }
    let tmp = base.join(format!(".{name}-{}", std::process::id()));
    let mut f = File::create_new(&tmp)?;
    if let Err(err) = f
        .write_all(bytes)
        .and_then(|_| fs::rename(&tmp, base.join(name)))
    {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    Ok(())
}

pub(super) fn set(base: &Path, value: &str) -> Result<()> {
    let mode = parse(value)?;
    if mode == "auto" {
        if real_dir(base) && read(&base.join(SETTING), 16)?.is_some() {
            fs::remove_file(base.join(SETTING))?;
        }
        return Ok(());
    }
    replace(base, SETTING, mode.as_bytes())
}

// Store only opaque session and warning identifiers, never paths, commands,
// readings or conversation text. Concurrent hooks may duplicate a hint;
// notification bookkeeping must never delay or block the tool.
fn changed(base: &Path, id: &str, warning: Option<String>) -> Result<bool> {
    let path = base.join(ACTIVE);
    let mut active: Vec<(String, String)> = match read(&path, 4096)? {
        Some(data) => serde_json::from_str(&data)?,
        None if warning.is_none() => return Ok(false),
        None => Vec::new(),
    };
    let session = key(id);
    let previous = active.iter().find(|(s, _)| *s == session).map(|(_, v)| v);
    if previous == warning.as_ref() {
        return Ok(false);
    }
    active.retain(|(s, _)| *s != session);
    if let Some(value) = warning {
        active.truncate(MAX_SESSIONS - 1);
        active.insert(0, (session, value));
    }
    if active.is_empty() {
        if real_dir(base) {
            fs::remove_file(path)?;
        }
    } else {
        replace(base, ACTIVE, &serde_json::to_vec(&active)?)?;
    }
    Ok(true)
}

pub(crate) fn hint(base: &Path, cwd: &Path, session: Option<&str>, start: bool) -> Option<String> {
    let mode = mode(base).ok()?;
    if mode == "off" {
        return None;
    }
    let reading = space::current(base, cwd).ok()?;
    let active = reading.alert();
    let notify = if mode == "auto" && (active || reading.healthy()) {
        session.filter(|id| !id.is_empty()).map_or(active, |id| {
            changed(base, id, active.then(|| key(&reading.signature()))).unwrap_or(active)
        })
    } else {
        false
    };
    if mode == "always" || active && (start || notify) {
        Some(reading.message())
    } else if notify && reading.healthy() {
        Some("Disk pressure cleared.".into())
    } else if start {
        Some("Disk checks 'rba storage --json'.".into())
    } else {
        None
    }
}
