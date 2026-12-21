//! Explicit diagnostics only. Never add a path to inventory or GC here.
use super::{Report, size};
use serde_json::{Value, json};
use std::{
    io,
    path::{Path, PathBuf},
};

#[derive(Default)]
pub(super) struct Usage {
    logical: u64,
    allocated: u64,
    retained: u64,
    unknown: Option<&'static str>,
    #[cfg(unix)]
    links: std::collections::HashMap<(u64, u64), (u64, u64, u64)>,
}

impl Usage {
    #[cfg(unix)]
    pub(super) fn file(&mut self, meta: &std::fs::Metadata) {
        use std::os::unix::fs::MetadataExt;
        self.logical = self.logical.saturating_add(meta.len());
        if self.unknown.is_some() {
            return;
        }
        let bytes = meta.blocks().saturating_mul(512);
        if meta.nlink() > 1 {
            if self.links.len() >= 65_536 && !self.links.contains_key(&(meta.dev(), meta.ino())) {
                self.unknown = Some("hard_link_limit");
                return;
            }
            let (seen, links, blocks) =
                self.links
                    .entry((meta.dev(), meta.ino()))
                    .or_insert((0, meta.nlink(), bytes));
            *seen += 1;
            if *links != meta.nlink() || *blocks != bytes || *seen > *links {
                self.unknown = Some("links_changed");
                return;
            }
            if *seen == *links {
                self.retained = self.retained.saturating_sub(bytes);
            }
            if *seen > 1 {
                return;
            }
            self.retained = self.retained.saturating_add(bytes);
        }
        self.allocated = self.allocated.saturating_add(bytes);
    }

    #[cfg(not(unix))]
    pub(super) fn file(&mut self, meta: &std::fs::Metadata) {
        self.logical = self.logical.saturating_add(meta.len());
        self.unknown = Some("allocation_unavailable");
    }

    pub(super) fn measure(&mut self, path: &Path) -> io::Result<u64> {
        if !path.symlink_metadata()?.is_dir() {
            return Err(io::Error::other("expected a real directory"));
        }
        size(path, &mut None, &mut None, Some(self), 0)
    }

    pub(super) fn preview(&self, out: &mut Value, selected: u64) -> Option<u64> {
        let reason = if self.logical != selected || out["complete"] != true {
            Some("incomplete_or_changed")
        } else {
            self.unknown
        };
        let reclaimable = reason
            .is_none()
            .then(|| self.allocated.saturating_sub(self.retained));
        out["selected_allocated_bytes"] = json!(reason.is_none().then_some(self.allocated));
        out["retained_hardlink_bytes"] = json!(reason.is_none().then_some(self.retained));
        out["estimated_reclaimable_bytes"] = json!(reclaimable);
        out["estimate_unavailable_reason"] = json!(reason);
        reclaimable
    }
}

fn checked_path(path: &Path) -> io::Result<PathBuf> {
    let mut prefix = PathBuf::new();
    for part in path.components() {
        prefix.push(part);
        if prefix.symlink_metadata()?.is_symlink() {
            return Err(io::Error::other("symlink in read-only path"));
        }
    }
    let dir = path.canonicalize()?;
    if !dir.is_dir() {
        return Err(io::Error::other("expected a directory"));
    }
    Ok(dir)
}

// Sum the union only on request. A parent can cover several reported roots,
// including managed or native trees. Keep the original budget totals intact.
pub(super) fn status(out: &mut Value, report: &Report, extra: &[PathBuf], target: Option<&Path>) {
    let mut risks = Vec::new();
    if let Some(target) = target
        && let Some(workspace) = target.parent()
        && super::super::has_native_build(workspace, &[])
    {
        for item in &report.entries {
            if item["owner"].as_str().map(Path::new) == Some(workspace)
                && item["state"] != "interrupted"
            {
                risks.push(json!({"managed":item["path"],"native":target,"reason_code":"native_and_managed_intermediates"}));
            }
        }
    }
    out["possible_duplicates"] = json!(risks);
    if extra.is_empty() {
        return;
    }
    let mut roots = std::collections::BTreeSet::new();
    let mut issues = Vec::new();
    let mut external = Vec::new();
    for entry in report
        .entries
        .iter()
        .chain(out["unmanaged"].as_array().into_iter().flatten())
    {
        if let Some(path) = entry["path"].as_str() {
            match Path::new(path).canonicalize() {
                Ok(dir) => {
                    roots.insert(dir);
                }
                Err(err) => issues.push(json!({"path":path,"error":err.to_string()})),
            }
        }
    }
    for path in extra {
        match checked_path(path) {
            Ok(dir) => {
                roots.insert(dir.clone());
                if !external.contains(&dir) {
                    external.push(dir);
                }
            }
            Err(err) => issues.push(json!({"path":path.to_string_lossy(),"error":err.to_string()})),
        }
    }
    let mut usage = Usage::default();
    let mut measured = std::collections::BTreeMap::new();
    for root in &roots {
        if root.ancestors().skip(1).any(|p| roots.contains(p)) {
            continue;
        }
        match usage.measure(root) {
            Ok(bytes) => {
                measured.insert(root, bytes);
            }
            Err(err) => issues.push(json!({"path":root,"error":err.to_string()})),
        }
    }
    let mut readonly = Vec::new();
    for dir in external {
        let bytes = if let Some(n) = measured.get(&dir) {
            Some(*n)
        } else if dir.ancestors().skip(1).any(|p| roots.contains(p)) {
            match size(&dir, &mut None, &mut None, None, 0) {
                Ok(n) => Some(n),
                Err(err) => {
                    issues.push(json!({"path":dir,"error":err.to_string()}));
                    None
                }
            }
        } else {
            None
        };
        let free = super::storage::available(&dir)
            .map_err(|err| issues.push(json!({"path":dir,"error":err.to_string()})))
            .ok();
        readonly.push(json!({"path":dir,"bytes":bytes,"available_bytes":free}));
    }
    let complete = issues.is_empty()
        && report.errors.is_empty()
        && out["unmanaged"]
            .as_array()
            .is_some_and(|a| a.iter().all(|item| item["error"].is_null()));
    out["read_only"] = json!(readonly);
    out["usage"] = json!({"logical_bytes":complete.then_some(usage.logical),
        "allocated_bytes":(complete && usage.unknown.is_none()).then_some(usage.allocated),
        "allocation_unavailable_reason":usage.unknown,"errors":issues});
    out["complete"] = json!(complete && usage.unknown.is_none());
}
