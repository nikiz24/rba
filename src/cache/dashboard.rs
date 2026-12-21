//! The local dashboard has a deliberately narrow set of operations. It can
//! preview a policy and save that exact policy, never delete a cache.
use super::{GIB, Policy, doctor, gc, storage};
use crate::{Result, share};
use serde_json::{Value, json};
use std::{
    env,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub struct Session {
    base: PathBuf,
    target: Option<PathBuf>,
    pending: Option<(Policy, Policy)>,
    revision: u64,
}

fn overrides() -> Vec<&'static str> {
    [
        "RBA_MAX_MIB",
        "RBA_MAX_GIB",
        "RBA_STRICT",
        "RBA_MIN_FREE_MIB",
    ]
    .into_iter()
    .filter(|n| env::var_os(n).is_some())
    .collect()
}

fn observed(base: &Path) -> Result<Value> {
    let Some(parent) = share::configured(base)? else {
        return Ok(json!({"projects":{},"unverified":[]}));
    };
    let graph = share::observed(base, &parent)?;
    Ok(json!({"projects":graph.projects,"unverified":graph.unknown}))
}

impl Session {
    pub fn new() -> Result<Self> {
        Ok(Self {
            base: super::root()?,
            target: None,
            pending: None,
            revision: 0,
        })
    }

    pub fn snapshot(&mut self) -> Result<Value> {
        self.pending = None;
        let policy = Policy::load(&self.base)?;
        // Do not run a second Cargo metadata query just to locate target/.
        let project = doctor::inspect(&self.base, policy, &["check"])?;
        self.target = project["target"].as_str().map(PathBuf::from);
        let mut report = gc::preview(&self.base, policy)?;
        // Registry and git checkouts can contain hundreds of thousands of
        // files. Only count them on explicit request or for a complete export.
        report["unmanaged"] = Value::Null;
        Ok(json!({
            "project":project,
            "report":report,
            "observed":observed(&self.base)?,"overrides":overrides(),
            "timestamp":SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
            "version":env!("CARGO_PKG_VERSION")
        }))
    }

    pub fn external(&self) -> Value {
        Value::Array(gc::external(self.target.clone()))
    }

    pub fn preview(&mut self, settings: Option<(u64, u64)>) -> Result<Value> {
        self.pending = None;
        let previous = Policy::load(&self.base)?;
        let proposed = match settings {
            Some((max, free)) => storage::limits(max, free, previous.ttl)?,
            None => Policy {
                strict: false,
                budget: 20 * GIB,
                reserve: 0,
                ..previous
            },
        };
        let mut view = gc::preview(&self.base, proposed)?;
        if view["complete"] == true && overrides().is_empty() {
            self.revision += 1;
            view["revision"] = json!(self.revision);
            self.pending = Some((previous, proposed));
        }
        Ok(view)
    }

    pub fn commit(&mut self, revision: u64) -> Result<Value> {
        if revision != self.revision {
            return Err("stale preview".into());
        }
        let (previous, proposed) = self.pending.take().ok_or("preview a policy first")?;
        if !overrides().is_empty() {
            return Err("settings changed, refresh the dashboard".into());
        }
        storage::save(
            &self.base,
            proposed.strict.then_some(proposed),
            Some(previous),
        )?;
        Ok(json!({"saved":true}))
    }
}
