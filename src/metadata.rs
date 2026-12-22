//! Cargo metadata can include many megabytes of manifests, registry metadata,
//! feature lists and duplicate dependency information. Discard these fields
//! during deserialization, before they can become a second in-memory graph.
use crate::Result;
use serde_core::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use std::{
    fmt,
    io::BufReader,
    process::{Command, Stdio},
};

#[derive(Clone, Copy)]
enum Fields {
    Leaf,
    Layout,
    Sharing,
    LocalPackage,
    Dependency,
    LocalPath,
    Members,
    Graph,
    #[cfg(unix)]
    Checks,
    #[cfg(unix)]
    CheckPackage,
    Package,
    Resolve,
    Node,
    HasFeatures,
    Target,
}

impl Fields {
    fn field(self, name: &str) -> Option<Self> {
        use Fields::*;
        Some(match (self, name) {
            #[cfg(unix)]
            (
                Checks,
                "workspace_root" | "target_directory" | "build_directory" | "workspace_members",
            ) => Leaf,
            #[cfg(unix)]
            (Checks, "packages") => CheckPackage,
            #[cfg(unix)]
            (CheckPackage, "id" | "name" | "manifest_path" | "source") => Leaf,
            (
                Layout | Sharing | Members | Graph,
                "workspace_root" | "target_directory" | "build_directory",
            ) => Leaf,
            (Members | Graph, "workspace_members") => Leaf,
            (Members | Graph, "packages") => Package,
            (Layout | Sharing, "packages") => LocalPackage,
            (LocalPackage, "manifest_path" | "name") => Leaf,
            (LocalPackage, "dependencies") => Dependency,
            (Package, "dependencies") => LocalPath,
            (LocalPath, "path") => Leaf,
            (Dependency, "source" | "path") => Leaf,
            (Graph, "resolve") => Resolve,
            (Resolve, "nodes") => Node,
            (Node, "id" | "dependencies") => Leaf,
            (Node, "features") => HasFeatures,
            (Package, "id" | "name" | "manifest_path" | "source") => Leaf,
            (Package, "targets") => Target,
            (Target, "kind" | "src_path") => Leaf,
            _ => return None,
        })
    }
}

impl<'de> DeserializeSeed<'de> for Fields {
    type Value = Value;
    fn deserialize<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Fields {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a Cargo metadata object or array")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> std::result::Result<Value, M::Error> {
        let mut result = serde_json::Map::new();
        while let Some(key) = map.next_key::<String>()? {
            match self.field(&key) {
                None => {
                    map.next_value::<IgnoredAny>()?;
                }
                Some(Fields::Leaf) => {
                    result.insert(key, map.next_value()?);
                }
                Some(child) => {
                    result.insert(key, map.next_value_seed(child)?);
                }
            }
        }
        Ok(Value::Object(result))
    }

    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> std::result::Result<Value, S::Error> {
        // The planner only needs to know whether the list is empty.
        if matches!(self, Self::HasFeatures) {
            let mut enabled = false;
            while seq.next_element::<IgnoredAny>()?.is_some() {
                enabled = true;
            }
            return Ok(Value::Bool(enabled));
        }
        let mut result = Vec::new();
        while let Some(item) = seq.next_element_seed(self)? {
            // Registry nodes can have thousands of edges. Keep only path
            // dependencies here, as resolve.nodes already supplies the graph.
            if !matches!(self, Self::LocalPath) || item["path"].is_string() {
                result.push(item);
            }
        }
        Ok(Value::Array(result))
    }
}

pub fn layout() -> Result<Value> {
    query(Fields::Layout, "--no-deps")
}

// --no-deps still describes the sources of all declared direct dependencies,
// including optional, dev, build and target-specific dependencies.
pub fn local_package(manifest: &std::path::Path) -> Result<Value> {
    read(Fields::Sharing, "--no-deps", Some(manifest))
}

pub fn for_plan(try_single: bool) -> Result<Value> {
    // Single-member workspaces have no other consumers to discover. Cargo
    // can describe their targets without resolving crates for other platforms.
    if try_single {
        let meta = query(Fields::Members, "--no-deps")?;
        if meta["workspace_members"]
            .as_array()
            .is_some_and(|m| m.len() == 1)
        {
            return Ok(meta);
        }
    }
    query(Fields::Graph, "--locked")
}

fn query(fields: Fields, mode: &str) -> Result<Value> {
    read(fields, mode, None)
}

fn read(fields: Fields, mode: &str, manifest: Option<&std::path::Path>) -> Result<Value> {
    let mut cmd = Command::new("cargo");
    cmd.args(["metadata", "--offline", "--format-version", "1"])
        .arg(mode);
    if let Some(path) = manifest {
        cmd.arg("--manifest-path").arg(path);
    }
    parse(cmd, fields)
}

#[cfg(unix)]
pub fn locked_graph(
    manifest: &std::path::Path,
    features: &[&str],
    target: Option<&std::path::Path>,
) -> Result<Value> {
    let mut cmd = Command::new("cargo");
    cmd.args([
        "metadata",
        "--offline",
        "--locked",
        "--format-version",
        "1",
        "--manifest-path",
    ])
    .arg(manifest)
    .args(features);
    if let Some(target) = target {
        cmd.env("CARGO_TARGET_DIR", target);
    }
    parse(cmd, Fields::Checks)
}

fn parse(mut cmd: Command, fields: Fields) -> Result<Value> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?;
    let parsed = {
        let reader = BufReader::new(child.stdout.take().unwrap());
        let mut de = serde_json::Deserializer::from_reader(reader);
        fields.deserialize(&mut de).and_then(|value| {
            de.end()?;
            Ok(value)
        })
    };
    if !child.wait()?.success() {
        return Err("Cargo metadata unavailable offline".into());
    }
    Ok(parsed?)
}
