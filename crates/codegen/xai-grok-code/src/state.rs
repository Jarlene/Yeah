use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::PRELUDE;
use serde_json::{Value, json};
use tempfile::NamedTempFile;
use xai_js_repl::Repl;

const MAX_BYTES: u64 = 64 * 1024 * 1024;
const MAX_FILE: u64 = 4 * 1024 * 1024;

fn string<'a>(data: &'a Value, key: &str) -> Result<&'a str, String> {
    data[key]
        .as_str()
        .ok_or_else(|| format!("expected string {key}"))
}

fn read(path: &Path, limit: u64) -> io::Result<String> {
    if !fs::metadata(path)?.is_file() {
        return Err(io::Error::other("expected regular file"));
    }
    let file = fs::File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("expected regular file"));
    }
    let mut text = String::new();
    file.take(limit + 1).read_to_string(&mut text)?;
    if text.len() as u64 > limit {
        return Err(io::Error::other("file too large"));
    }
    Ok(text)
}

fn stage(path: &Path, bytes: &[u8]) -> io::Result<NamedTempFile> {
    let mut tmp = NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    Ok(tmp)
}

pub fn names(repl: &Repl) -> Vec<&String> {
    repl.variables()
        .keys()
        .filter(|k| !k.starts_with('_'))
        .collect()
}

// Only these tokens may be interpolated into a fresh realm's declarations.
// The values themselves always travel as quoted JSON strings.
fn identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '$')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
        && !matches!(name, "JSON" | "eval" | "arguments")
}

fn limit(req: &Value, key: &str, default: u64) -> Result<u64, String> {
    match req.get(key) {
        None => Ok(default),
        Some(v) => v
            .as_u64()
            .filter(|n| *n > 0)
            .map(|n| n.min(MAX_BYTES))
            .ok_or_else(|| format!("invalid {key}")),
    }
}

pub async fn save(repl: &mut Repl, req: &Value) -> Result<Value, String> {
    let path = Path::new(string(req, "path")?);
    let manifest = Path::new(string(req, "manifest_path")?);
    if path == manifest {
        return Err("manifest and snapshot paths must differ".into());
    }
    let total = limit(req, "max_bytes", MAX_BYTES)?;
    let per_name = limit(req, "max_variable_bytes", 16 * 1024 * 1024)?;
    let mut values = repl.export_data().await.map_err(|e| e.to_string())?;
    let mut saved = BTreeMap::new();
    let mut skipped = Vec::new();
    let mut size = 2u64;
    for name in names(repl) {
        let reason = if let Some(value) = values.remove(name).filter(|_| identifier(name)) {
            let bytes = value.to_string().len() as u64;
            let entry = bytes + name.len() as u64 + 3 + u64::from(!saved.is_empty());
            if bytes > per_name {
                "exceeds per-variable snapshot size cap"
            } else if size + entry > total {
                "exceeds aggregate snapshot size cap"
            } else {
                saved.insert(name, value);
                size += entry;
                continue;
            }
        } else {
            "not a portable JSON binding"
        };
        skipped.push(json!({"name":name,"reason":reason}));
    }
    if size > total {
        return Err("snapshot size cap too small".into());
    }
    let bytes = serde_json::to_vec(&saved).map_err(|e| e.to_string())?;
    let keys = saved.keys().collect::<Vec<_>>();
    let info = json!({"version":1,"javascript":"JillClimb","savedNames":keys,"skipped":skipped,"pruned":[],"bytes":bytes.len()});
    let snapshot = stage(path, &bytes).map_err(|e| e.to_string())?;
    let metadata = stage(manifest, info.to_string().as_bytes()).map_err(|e| e.to_string())?;
    snapshot.persist(path).map_err(|e| e.to_string())?;
    metadata.persist(manifest).map_err(|e| e.to_string())?;
    Ok(json!({"saved":keys,"skipped":skipped,"pruned":[],"bytes":bytes.len()}))
}

pub async fn restore(repl: &mut Repl, req: &Value) -> Result<Value, String> {
    let path = Path::new(string(req, "path")?);
    let text = match read(path, MAX_BYTES) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(json!({"restored":[],"failed":[],"reason":"snapshot not found"}));
        }
        Err(e) => return Err(e.to_string()),
    };
    let values: BTreeMap<String, Value> = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    if values.len() > 128 {
        return Err("too many snapshot names".into());
    }
    let mut fresh = Repl::start(PRELUDE).await.map_err(|e| e.to_string())?;
    let mut restored = vec![];
    let mut failed = vec![];
    for (name, value) in values {
        if !identifier(&name) || name.len() > 120 {
            failed.push(json!({"name":name,"reason":"invalid binding name"}));
            continue;
        }
        let source = format!(
            "let {name} = JSON.parse({});",
            Value::String(value.to_string())
        );
        match fresh.eval(&source).await {
            Ok(_) => restored.push(name),
            Err(e) => failed.push(json!({"name":name,"reason":e.to_string()})),
        }
    }
    *repl = fresh;
    Ok(json!({"restored":restored,"failed":failed}))
}

#[derive(Default)]
pub(super) struct Store(HashMap<String, Value>);

impl Store {
    pub fn request(&mut self, dir: Option<&Path>, data: &Value) -> Result<Value, String> {
        let key = string(data, "key")?;
        if !matches!(key, "harness" | "runs") {
            return Err("unknown store".into());
        }
        let path = dir.map(|dir| dir.join(format!("grok-code-{key}.json")));
        if let Some(value) = data.get("value") {
            if let Some(path) = path {
                fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
                stage(&path, value.to_string().as_bytes())
                    .map_err(|e| e.to_string())?
                    .persist(path)
                    .map_err(|e| e.to_string())?;
            } else {
                self.0.insert(key.into(), value.clone());
            }
            return Ok(Value::Null);
        }
        if let Some(path) = path {
            return match read(&path, MAX_FILE) {
                Ok(text) => serde_json::from_str(&text).map_err(|e| e.to_string()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Value::Null),
                Err(e) => Err(e.to_string()),
            };
        }
        Ok(self.0.get(key).cloned().unwrap_or_default())
    }
}

#[derive(Default)]
pub(super) struct Files(HashMap<PathBuf, (SystemTime, u64)>);

fn version(path: &Path) -> io::Result<(SystemTime, u64)> {
    let meta = fs::metadata(path)?;
    Ok((meta.modified()?, meta.len()))
}

impl Files {
    pub fn request(&mut self, data: &Value) -> Result<Value, String> {
        let path = Path::new(string(data, "path")?);
        let action = string(data, "action")?;
        let exists = path.try_exists().map_err(|e| e.to_string())?;
        let path = if exists {
            dunce::canonicalize(path)
        } else {
            let name = path.file_name().ok_or("invalid path")?;
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            dunce::canonicalize(parent).map(|dir| dir.join(name))
        }
        .map_err(|e| e.to_string())?;
        if action == "read" {
            let before = version(&path).map_err(|e| e.to_string())?;
            let text = read(&path, MAX_FILE).map_err(|e| e.to_string())?;
            self.0.insert(path, before);
            return Ok(text.into());
        }
        if exists && !self.0.contains_key(&path) {
            return Err("read the file before editing it".into());
        }
        let text = match action {
            "write" => string(data, "text")?.to_owned(),
            "edit" => {
                let old = string(data, "old_text")?;
                let text = read(&path, MAX_FILE).map_err(|e| e.to_string())?;
                if old.is_empty() || text.matches(old).count() != 1 {
                    return Err("expected exactly one match".into());
                }
                text.replacen(old, string(data, "new_text")?, 1)
            }
            _ => return Err("unknown file action".into()),
        };
        if text.len() as u64 > MAX_FILE {
            return Err("file too large".into());
        }
        let tmp = stage(&path, text.as_bytes()).map_err(|e| e.to_string())?;
        if exists {
            let perms = fs::metadata(&path)
                .map_err(|e| e.to_string())?
                .permissions();
            tmp.as_file()
                .set_permissions(perms)
                .map_err(|e| e.to_string())?;
            if self.0.get(&path) != Some(&version(&path).map_err(|e| e.to_string())?) {
                return Err("file changed externally; read it again".into());
            }
            tmp.persist(&path).map_err(|e| e.to_string())?;
        } else {
            tmp.persist_noclobber(&path).map_err(|e| e.to_string())?;
        }
        self.0
            .insert(path.clone(), version(&path).map_err(|e| e.to_string())?);
        Ok(json!({"bytes":text.len()}))
    }
}
