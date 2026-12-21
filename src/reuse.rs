//! On-demand source hints for an agent. No Cargo, shell, network, cache
//! writes or persistent source index. A match is evidence for review only.
use crate::{Result, cache, share};
use rustc_lexer::{TokenKind as K, tokenize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

const USAGE: &str = "usage: rba reuse [DIR ...] [--observed] [--nested] [--find NAME] [--json]";
const MAX_BYTES: usize = 4 << 20;
const MAX_FILE: usize = 256 << 10;
const MAX_FILES: usize = 256;
const MAX_ENTRIES: usize = 4096;
const MAX_FUNCTIONS: usize = 4096;
const MAX_ROOTS: usize = 32;
const MAX_RESULTS: usize = 12;
const MAX_LOCATIONS: usize = 6;
const MIN_BODY_TOKENS: usize = 10;

struct Location {
    file: usize,
    name: String,
    line: usize,
    end_line: usize,
    module: Option<String>,
    receiver: Option<String>,
}

impl Location {
    fn json(self, paths: &[PathBuf]) -> Value {
        let mut out = json!({"path":paths[self.file],"name":self.name,"line":self.line,"end_line":self.end_line});
        if self.module.is_some() {
            out["module"] = json!(self.module);
            out["receiver"] = json!(self.receiver);
        }
        out
    }
}

#[derive(Default)]
struct Group {
    count: usize,
    locations: Vec<Location>,
}

// Keep literal contents and token boundaries,
// omit the function's own name to catch copies that have been renamed.
#[derive(Default)]
struct Scan {
    nested: bool,
    skipped_scopes: usize,
    paths: Vec<PathBuf>,
    bytes: usize,
    entries: usize,
    functions: usize,
    skipped: usize,
    limited: bool,
    groups: BTreeMap<Vec<u8>, Group>,
    matches: Vec<Location>,
}

// Retain only identifiers from simple item headers. Never print an impl's
// full signature, comments, generic arguments, constraints or source body.
enum Scope<'a> {
    Module(&'a str),
    Impl(&'a str),
}

fn scope<'a>(header: &[(&'a str, K)]) -> Option<Scope<'a>> {
    let ident = |s: &str, k: K| matches!(k, K::Ident | K::RawIdent) && s.len() <= 128;
    if let [("mod", _), (name, k)] = header
        && ident(name, *k)
    {
        return Some(Scope::Module(name));
    }
    if header.first()?.0 != "impl" {
        return None;
    }
    let mut depth = 0usize;
    let mut name = None;
    for &(word, kind) in &header[1..] {
        match word {
            "<" => depth += 1,
            ">" => depth = depth.checked_sub(1)?,
            _ if depth > 0 => (),
            "for" => name = None,
            "where" => break,
            ":" => (),
            _ if ident(word, kind) => name = Some(word),
            _ => return None,
        }
    }
    if depth != 0 {
        return None;
    }
    name.map(Scope::Impl)
}

impl Scan {
    fn source(&mut self, file: usize, text: &str, find: Option<&str>) {
        // Function names are matched literally against slices of the source.
        // A negative substring check also rules out raw identifiers.
        if find.is_some_and(|query| !text.contains(query)) {
            return;
        }
        let (mut offset, mut line) = (0, 1);
        let mut stack = Vec::new();
        let mut scopes = Vec::new();
        let mut header = Vec::new();
        let mut pending = None;
        let mut function = None;
        let mut key = Vec::new();
        let mut qualifiers = Vec::new();
        let mut previous = "";
        let mut attribute = false;
        let mut test = false;
        let mut body_tokens = 0;
        let mut in_body = false;
        for token in tokenize(text) {
            let word = &text[offset..offset + token.len];
            let here = line;
            line += word.bytes().filter(|b| *b == b'\n').count();
            offset += token.len;
            match token.kind {
                K::Whitespace | K::LineComment | K::BlockComment { terminated: true } => continue,
                K::BlockComment { terminated: false } | K::Unknown => {
                    self.skipped += 1;
                    return;
                }
                _ => (),
            }
            let before = std::mem::replace(&mut previous, word);
            if let Some(start) = pending.take()
                && matches!(token.kind, K::Ident | K::RawIdent)
            {
                function = Some((word, start, std::mem::take(&mut test)));
                body_tokens = 0;
                in_body = false;
                continue;
            }
            if stack.len() == scopes.len() {
                if function.is_none() {
                    attribute = before == "#" && token.kind == K::OpenBracket;
                    if self.nested {
                        if !header.is_empty() {
                            match token.kind {
                                K::OpenBrace => {
                                    if scopes.len() < 12
                                        && header.len() <= 128
                                        && let Some(item) = scope(&header)
                                    {
                                        scopes.push(item);
                                    } else {
                                        self.skipped += 1;
                                        self.skipped_scopes += 1;
                                    }
                                    header.clear();
                                }
                                K::Semi => header.clear(),
                                _ if header.len() <= 128 => header.push((word, token.kind)),
                                _ => (),
                            }
                        } else if matches!(word, "mod" | "impl") {
                            header.push((word, token.kind));
                        }
                    }
                    if word == "fn" && header.is_empty() {
                        pending = Some(here);
                        key.clear();
                        key.append(&mut qualifiers);
                        continue;
                    }
                    if matches!(word, ";" | "{" | "mod" | "impl" | "struct" | "enum") {
                        test = false;
                    }
                    if matches!(word, "async" | "unsafe" | "const" | "extern" | "safe")
                        || (before == "extern" && matches!(token.kind, K::Literal { .. }))
                    {
                        qualifiers.extend_from_slice(word.as_bytes());
                        qualifiers.push(0);
                    } else {
                        qualifiers.clear();
                    }
                } else if token.kind == K::Semi {
                    function = None;
                } else if token.kind == K::OpenBrace {
                    // Braces inside angle brackets (e.g. N<{1 + 2}>) or
                    // a type macro can end before the real function body.
                    if matches!(before, "<" | "," | "=" | "!") {
                        self.skipped += 1;
                        function = None;
                    } else {
                        in_body = true;
                    }
                }
            } else if attribute
                && stack.len() == scopes.len() + 1
                && matches!(word, "test" | "bench")
            {
                // Keep named test entry points searchable, but never suggest
                // factoring matching assertions into production code.
                test = true;
            }
            if function.is_some() {
                if find.is_none() {
                    key.extend_from_slice(word.as_bytes());
                    key.push(0);
                }
                if in_body {
                    body_tokens += 1;
                }
            }
            match token.kind {
                K::OpenBrace => stack.push(K::CloseBrace),
                K::OpenParen => stack.push(K::CloseParen),
                K::OpenBracket => stack.push(K::CloseBracket),
                K::CloseBrace | K::CloseParen | K::CloseBracket
                    if stack.pop() != Some(token.kind) =>
                {
                    self.skipped += 1;
                    return;
                }
                _ => (),
            }
            if stack.len() < scopes.len() {
                scopes.pop();
                header.clear();
                test = false;
            }
            if stack.len() == scopes.len()
                && token.kind == K::CloseBrace
                && let Some((name, start, test)) = function.take()
            {
                if self.functions >= MAX_FUNCTIONS {
                    self.limited = true;
                    return;
                }
                self.functions += 1;
                if name.len() > 128 {
                    self.skipped += 1;
                    continue;
                }
                if name == "main" {
                    continue;
                }
                let location = || Location {
                    file,
                    name: name.to_owned(),
                    line: start,
                    end_line: here,
                    module: self.nested.then(|| {
                        scopes
                            .iter()
                            .filter_map(|s| match s {
                                Scope::Module(m) => Some(*m),
                                _ => None,
                            })
                            .collect::<Vec<_>>()
                            .join("::")
                    }),
                    receiver: scopes.iter().find_map(|s| match s {
                        Scope::Impl(name) => Some(name.to_string()),
                        _ => None,
                    }),
                };
                if let Some(query) = find {
                    if name.contains(query) {
                        if self.matches.len() < MAX_RESULTS {
                            self.matches.push(location());
                        } else {
                            // The response is already full and at least one match
                            // would be omitted. No further file can change it.
                            self.limited = true;
                            return;
                        }
                    }
                } else if !test && body_tokens >= MIN_BODY_TOKENS {
                    let group = self.groups.entry(std::mem::take(&mut key)).or_default();
                    group.count += 1;
                    if group.locations.len() < MAX_LOCATIONS {
                        group.locations.push(location());
                    }
                }
            }
        }
        if !stack.is_empty() || function.is_some() {
            self.skipped += 1;
        }
    }

    fn file(&mut self, path: &Path, find: Option<&str>) -> io::Result<()> {
        let meta = path.symlink_metadata()?;
        if !meta.is_file() || path.to_str().is_none() || meta.len() > MAX_FILE as u64 {
            self.skipped += 1;
            return Ok(());
        }
        if self.paths.len() >= MAX_FILES || meta.len() as usize > MAX_BYTES - self.bytes {
            self.limited = true;
            return Ok(());
        }
        let mut bytes = Vec::new();
        fs::File::open(path)?
            .take(meta.len() + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 != meta.len() {
            self.skipped += 1;
            return Ok(());
        }
        self.bytes += bytes.len();
        let file = self.paths.len();
        self.paths.push(path.to_owned());
        match std::str::from_utf8(&bytes) {
            Ok(src) if !src.contains('\0') => self.source(file, src, find),
            _ => self.skipped += 1,
        }
        Ok(())
    }

    fn directory(&mut self, dir: &Path, depth: usize, find: Option<&str>) -> io::Result<()> {
        if depth > 12 || !dir.symlink_metadata()?.is_dir() {
            self.skipped += 1;
            return Ok(());
        }
        let mut children = Vec::new();
        for child in fs::read_dir(dir)? {
            if self.entries >= MAX_ENTRIES {
                self.limited = true;
                break;
            }
            self.entries += 1;
            let child = child?;
            let name = child.file_name();
            if name.as_encoded_bytes().starts_with(b".") || name == "target" {
                continue;
            }
            children.push(child);
        }
        children.sort_unstable_by_key(|c| c.file_name());
        for child in children {
            let path = child.path();
            let kind = child.file_type()?;
            let result = if kind.is_dir() {
                self.directory(&path, depth + 1, find)
            } else if kind.is_symlink() {
                self.skipped += 1;
                Ok(())
            } else if path.extension().is_some_and(|e| e == "rs") {
                self.file(&path, find)
            } else {
                Ok(())
            };
            if result.is_err() {
                self.skipped += 1;
            }
            if self.limited {
                break;
            }
        }
        Ok(())
    }
}

fn package(path: &Path) -> Result<PathBuf> {
    let mut prefix = PathBuf::new();
    for part in path.components() {
        prefix.push(part);
        if prefix.symlink_metadata()?.is_symlink() {
            return Err(format!("symlink in package path {path:?}").into());
        }
    }
    let dir = path.canonicalize()?;
    if !dir.is_dir()
        || !dir
            .join("Cargo.toml")
            .symlink_metadata()
            .is_ok_and(|m| m.is_file())
    {
        return Err(format!("expected a package directory with Cargo.toml at {path:?}").into());
    }
    Ok(dir)
}

pub fn run(args: &[&str]) -> Result<()> {
    if matches!(args, ["-h" | "--help"]) {
        println!(
            "{USAGE}\nSearch file-level functions under src. Add --nested for inline modules and impl methods. Review context and behavior before extracting shared code.\n--find NAME searches names instead of grouping copies. --observed adds verified local projects and path dependencies."
        );
        return Ok(());
    }
    let (mut observed, mut json, mut nested) = (false, false, false);
    let mut find = None;
    let mut roots = BTreeSet::new();
    let mut options = args.iter();
    while let Some(&arg) = options.next() {
        match arg {
            "--observed" if !observed => observed = true,
            "--nested" if !nested => nested = true,
            "--json" if !json => json = true,
            "--find" if find.is_none() => {
                let query = *options.next().ok_or(USAGE)?;
                if query.is_empty() || query.starts_with('-') || query.len() > 128 {
                    return Err(USAGE.into());
                }
                find = Some(query);
            }
            dir if !dir.starts_with('-') && !dir.is_empty() => {
                roots.insert(package(Path::new(dir))?);
            }
            _ => return Err(USAGE.into()),
        }
    }
    let mut unverified = 0;
    if observed {
        let base = cache::root()?;
        let parent = share::configured(&base)?
            .ok_or("sharing is off, specify package directories instead")?;
        let graph = share::observed(&base, &parent)?;
        unverified = graph.unknown.len();
        for (project, deps) in graph.projects {
            roots.insert(PathBuf::from(project));
            roots.extend(deps);
        }
    } else if roots.is_empty() {
        let cwd = std::env::current_dir()?;
        roots.insert(package(
            cwd.ancestors()
                .find(|p| p.join("Cargo.toml").is_file())
                .ok_or("no Cargo.toml found")?,
        )?);
    }

    let mut scan = Scan {
        nested,
        ..Scan::default()
    };
    let mut visited = 0;
    for root in roots.iter().take(MAX_ROOTS) {
        if scan.limited {
            break;
        }
        visited += 1;
        if scan.directory(&root.join("src"), 0, find).is_err() {
            scan.skipped += 1;
        }
    }
    scan.limited |= visited < roots.len();
    let mut candidates = scan
        .groups
        .into_values()
        .filter(|v| v.count > 1)
        .collect::<Vec<_>>();
    candidates.sort_by_key(|v| std::cmp::Reverse(v.count));
    let mut truncated = candidates.len() > MAX_RESULTS;
    let results = if find.is_some() {
        scan.matches
            .into_iter()
            .map(|loc| loc.json(&scan.paths))
            .collect::<Vec<_>>()
    } else {
        candidates
            .into_iter()
            .take(MAX_RESULTS)
            .map(|group| {
                let count = group.count;
                truncated |= count > MAX_LOCATIONS;
                let locations = group
                    .locations
                    .into_iter()
                    .map(|loc| loc.json(&scan.paths))
                    .collect::<Vec<_>>();
                json!({"count":count,"locations":locations})
            })
            .collect()
    };
    let mode = if find.is_some() {
        "name_search"
    } else {
        "similar_functions"
    };
    truncated |= scan.limited;
    let mut report = json!({
        "mode":mode,"scope":if nested {"functions_and_methods_in_src"}else{"file_level_functions_in_src"},"observed":observed,
        "projects_visited":visited,"unverified_projects":unverified,
        "files_read":scan.paths.len(),"bytes_read":scan.bytes,"skipped":scan.skipped,
        "truncated":truncated,"review_required":true,
        "incomplete":truncated || unverified > 0 || scan.skipped > 0 || scan.paths.is_empty(),
        "results":results
    });
    if nested {
        report["skipped_scopes"] = json!(scan.skipped_scopes);
        let mut reasons = Vec::new();
        if scan.skipped_scopes > 0 {
            reasons.push("unsupported_or_deep_scope");
        }
        if scan.skipped > scan.skipped_scopes {
            reasons.push("unreadable_oversized_or_ambiguous_source");
        }
        if scan.limited {
            reasons.push("scan_or_match_limit");
        }
        if truncated && !scan.limited {
            reasons.push("output_limit");
        }
        report["limitations"] = json!(reasons);
    }
    if scan.paths.is_empty() {
        report["hint"] = json!(
            "Pass package directories containing Cargo.toml and src, including individual workspace members."
        );
    }
    if json {
        println!("{report}");
    } else {
        println!(
            "Reuse hints (review behavior and context before extraction). {} source files, {} skipped, {} unverified projects, truncated={}.",
            scan.paths.len(),
            scan.skipped,
            unverified,
            report["truncated"]
        );
        if let Some(hint) = report["hint"].as_str() {
            println!("{hint}");
        }
        let show = |v: &Value| {
            let name = ["module", "receiver", "name"]
                .iter()
                .filter_map(|&field| v[field].as_str())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("::");
            println!("  {}:{}  {name}", v["path"], v["line"]);
        };
        for result in &results {
            if let Some(locations) = result["locations"].as_array() {
                println!("{} matching functions", result["count"]);
                for location in locations {
                    show(location);
                }
            } else {
                show(result);
            }
        }
    }
    Ok(())
}
