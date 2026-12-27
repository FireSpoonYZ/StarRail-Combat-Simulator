//! ConfigAbility / ConfigGlobalModifier / ConfigGlobalTaskListTemplate indexer
//! with presentation pruning and zero-dependency binary disk cache.

use crate::prunable::{prune_ability, prune_modifier, pruned_tasks};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value;
use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

const CACHE_MAGIC: &[u8; 8] = b"HSRABI01";
const CACHE_VERSION: u32 = 3;

#[derive(Debug, Default)]
pub struct AbilityIndex {
    pub abilities: FxHashMap<String, Value>,
    pub global_modifiers: FxHashMap<String, Value>,
    pub global_target_aliases: FxHashMap<String, Value>,
    pub global_templates: FxHashMap<String, Vec<Value>>,
    /// Maps `inner_modifier_name -> (ability_name, rel_path)`.
    pub ability_modifier_sources: FxHashMap<String, (String, String)>,
    /// Maps `symbol_name -> rel_path`.
    pub symbol_sources: FxHashMap<String, String>,
    pub files_scanned: usize,
    pub loaded_from_cache: bool,
}

enum Definition {
    Ability(String, Value),
    Modifier(String, Value),
    Alias(String, Value),
    Template(String, Vec<Value>),
}

fn template(definitions: &mut Vec<Definition>, value: &mut Value) {
    let Some(name) = value
        .get("Name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    let name = name.to_owned();
    let tasks = match value.get_mut("TaskList").map(Value::take) {
        Some(Value::Array(tasks)) => pruned_tasks(tasks),
        _ => Vec::new(),
    };
    definitions.push(Definition::Template(name, tasks));
}

// Keep the original within-file order: the first definition and source of each name win.
fn definitions(mut value: Value) -> Vec<Definition> {
    let mut result = Vec::new();
    let Some(data) = value.as_object_mut() else {
        return result;
    };
    if let Some(Value::Array(list)) = data.remove("AbilityList") {
        for mut ability in list {
            if let Some(name) = ability
                .get("Name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let name = name.to_owned();
                prune_ability(&mut ability);
                result.push(Definition::Ability(name, ability));
            }
        }
    }
    let modifiers = |result: &mut Vec<Definition>, map: Option<Value>| {
        if let Some(Value::Object(map)) = map {
            for (name, mut modifier) in map {
                if !name.is_empty() && modifier.is_object() {
                    prune_modifier(&mut modifier);
                    result.push(Definition::Modifier(name, modifier));
                }
            }
        }
    };
    modifiers(&mut result, data.remove("GlobalModifiers"));
    if let Some(Value::Object(aliases)) = data.remove("GlobalTargetAlias") {
        for (name, alias) in aliases {
            if !name.is_empty() && alias.is_object() {
                result.push(Definition::Alias(name, alias));
            }
        }
    }
    if let Some(Value::Array(list)) = data.get_mut("GlobalTemplates") {
        for entry in list {
            template(&mut result, entry);
        }
    }
    if value.get("TaskList").is_some_and(Value::is_array) {
        template(&mut result, &mut value);
    }
    if let Some(Value::Array(list)) = value.get_mut("TaskListTemplate") {
        for entry in list {
            template(&mut result, entry);
        }
    }
    modifiers(&mut result, value.get_mut("ModifierMap").map(Value::take));
    result
}

// As before, malformed JSON contributes nothing; I/O and UTF-8 errors still propagate.
fn parse_definitions(raw: &str) -> Vec<Definition> {
    serde_json::from_str(raw)
        .map(definitions)
        .unwrap_or_default()
}

impl AbilityIndex {
    /// Load from binary cache if valid (matching file_count & max_mtime_ns),
    /// otherwise scan & prune all Config JSON files and write the cache atomically.
    pub fn load_from_root(data_root: &Path) -> io::Result<Self> {
        Self::load_with_cache(data_root, default_cache_path(data_root).as_deref())
    }

    pub fn load_with_cache(data_root: &Path, cache_path: Option<&Path>) -> io::Result<Self> {
        let (files, max_mtime_ns) = scan_ability_files(data_root)?;
        let abs_root = fs::canonicalize(data_root).unwrap_or_else(|_| data_root.to_path_buf());
        let abs_root_str = abs_root.to_string_lossy().replace('\\', "/");
        let file_count = files.len() as u64;

        if let Some(cp) = cache_path {
            if cp.is_file() {
                if let Ok(mut idx) = read_binary_cache(cp, &abs_root_str, file_count, max_mtime_ns)
                {
                    idx.files_scanned = files.len();
                    idx.loaded_from_cache = true;
                    return Ok(idx);
                }
            }
        }

        let idx = Self::load_files(&files)?;
        if let Some(cp) = cache_path {
            let _ = write_binary_cache_atomic(cp, &abs_root_str, file_count, max_mtime_ns, &idx);
        }
        Ok(idx)
    }

    fn load_files(files: &[(String, PathBuf)]) -> io::Result<Self> {
        let workers = if cfg!(target_arch = "wasm32") {
            1
        } else {
            std::thread::available_parallelism()
                .map_or(1, usize::from)
                .min(8)
                .min(files.len())
        };
        let mut parsed: Vec<_> = files.iter().map(|_| Ok(Vec::new())).collect();
        let work = Mutex::new(files.iter().zip(&mut parsed));
        let read = || loop {
            let Some(((_, path), output)) = work.lock().unwrap().next() else {
                break;
            };
            *output = fs::read_to_string(path).map(|raw| parse_definitions(&raw));
        };
        std::thread::scope(|scope| {
            for _ in 1..workers {
                if std::thread::Builder::new()
                    .spawn_scoped(scope, read)
                    .is_err()
                {
                    break;
                }
            }
            read();
        });
        // Install and propagate read errors in path order, independent of worker completion.
        let mut idx = Self::default();
        for ((rel_path, _), result) in files.iter().zip(parsed) {
            idx.install(rel_path, result?);
            idx.files_scanned += 1;
        }
        Ok(idx)
    }

    /// Parse a raw ConfigAbility / GlobalModifier / GlobalTemplate JSON string and ingest it.
    pub fn ingest_json_str(&mut self, rel_path: &str, raw: &str) -> io::Result<()> {
        self.install(rel_path, parse_definitions(raw));
        Ok(())
    }

    /// Ingest an already-parsed ConfigAbility / GlobalModifier / GlobalTemplate JSON value
    /// (performing presentation pruning).
    pub fn ingest_json_value(&mut self, rel_path: &str, val: &Value) {
        self.install(rel_path, definitions(val.clone()));
    }

    fn install(&mut self, rel_path: &str, definitions: Vec<Definition>) {
        for definition in definitions {
            let name = match definition {
                Definition::Ability(name, ability) => {
                    if self.abilities.contains_key(&name) {
                        continue;
                    }
                    if let Some(Value::Object(mods)) = ability.get("Modifiers") {
                        for inner in mods.keys().filter(|s| !s.is_empty()) {
                            self.ability_modifier_sources
                                .entry(inner.clone())
                                .or_insert_with(|| (name.to_owned(), rel_path.to_owned()));
                        }
                    }
                    self.abilities.insert(name.clone(), ability);
                    name
                }
                Definition::Modifier(name, modifier) => {
                    if self.global_modifiers.contains_key(&name) {
                        continue;
                    }
                    self.global_modifiers.insert(name.clone(), modifier);
                    name
                }
                Definition::Alias(name, alias) => {
                    if self.global_target_aliases.contains_key(&name) {
                        continue;
                    }
                    self.global_target_aliases.insert(name.clone(), alias);
                    name
                }
                Definition::Template(name, tasks) => {
                    if self.global_templates.contains_key(&name) {
                        continue;
                    }
                    self.global_templates.insert(name.clone(), tasks);
                    name
                }
            };
            self.symbol_sources
                .entry(name)
                .or_insert_with(|| rel_path.to_owned());
        }
    }

    /// Merge another `AbilityIndex` into `self` (existing keys are preserved).
    pub fn merge(&mut self, other: AbilityIndex) {
        for (k, v) in other.abilities {
            self.abilities.entry(k).or_insert(v);
        }
        for (k, v) in other.global_modifiers {
            self.global_modifiers.entry(k).or_insert(v);
        }
        for (k, v) in other.global_target_aliases {
            self.global_target_aliases.entry(k).or_insert(v);
        }
        for (k, v) in other.global_templates {
            self.global_templates.entry(k).or_insert(v);
        }
        for (k, v) in other.ability_modifier_sources {
            self.ability_modifier_sources.entry(k).or_insert(v);
        }
        for (k, v) in other.symbol_sources {
            self.symbol_sources.entry(k).or_insert(v);
        }
    }

    /// Merge pre-pruned ability / modifier / alias / template entries from a web data chunk JSON.
    pub fn merge_web_chunk(&mut self, chunk: &Value) -> io::Result<()> {
        let Some(obj) = chunk.as_object() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "web chunk must be a JSON object",
            ));
        };

        if let Some(Value::Object(abs)) = obj.get("abilities") {
            for (name, ab) in abs {
                if name.is_empty() || self.abilities.contains_key(name) {
                    continue;
                }
                if let Some(Value::Object(mods)) = ab.get("Modifiers") {
                    for inner_name in mods.keys() {
                        if !inner_name.is_empty()
                            && !self.ability_modifier_sources.contains_key(inner_name)
                        {
                            self.ability_modifier_sources.insert(
                                inner_name.clone(),
                                (name.clone(), "web_chunk".to_string()),
                            );
                        }
                    }
                }
                self.abilities.insert(name.clone(), ab.clone());
            }
        }

        if let Some(Value::Object(gmods)) = obj.get("global_modifiers") {
            for (name, mval) in gmods {
                if !name.is_empty() && !self.global_modifiers.contains_key(name) {
                    self.global_modifiers.insert(name.clone(), mval.clone());
                }
            }
        }

        if let Some(Value::Object(aliases)) = obj.get("global_target_aliases") {
            for (name, aval) in aliases {
                if !name.is_empty() && !self.global_target_aliases.contains_key(name) {
                    self.global_target_aliases.insert(name.clone(), aval.clone());
                }
            }
        }

        if let Some(Value::Object(tpls)) = obj.get("global_templates") {
            for (name, tval) in tpls {
                if !name.is_empty() && !self.global_templates.contains_key(name) {
                    if let Some(arr) = tval.as_array() {
                        self.global_templates.insert(name.clone(), arr.clone());
                    }
                }
            }
        }

        Ok(())
    }

    /// Serialize this `AbilityIndex` to an in-memory binary blob (`HSRABI01` format).
    pub fn to_bytes(&self) -> io::Result<Vec<u8>> {
        let mut buf = Vec::with_capacity(64 * 1024);
        write_index_payload(&mut buf, "", 0, 0, self)?;
        Ok(buf)
    }

    /// Deserialize an `AbilityIndex` from an in-memory binary blob (`HSRABI01` format).
    pub fn from_bytes(bytes: &[u8]) -> io::Result<Self> {
        let mut cursor = io::Cursor::new(bytes);
        read_index_payload(&mut cursor, None)
    }

    #[inline]
    pub fn get_ability(&self, name: &str) -> Option<&Value> {
        self.abilities.get(name)
    }

    #[inline]
    pub fn get_global_modifier(&self, name: &str) -> Option<&Value> {
        self.global_modifiers.get(name)
    }

    #[inline]
    pub fn get_global_template(&self, name: &str) -> Option<&[Value]> {
        self.global_templates.get(name).map(Vec::as_slice)
    }

    #[inline]
    pub fn get_global_target_alias(&self, name: &str) -> Option<&Value> {
        self.global_target_aliases.get(name)
    }

    /// Recursively collect all transitively referenced ability names starting from `seeds`.
    /// Also reports whether `AttachAvatarChange` was encountered and any explicit `NewAvatarID`s.
    pub fn collect_transitive_abilities<'a>(
        &'a self,
        seeds: impl IntoIterator<Item = &'a str>,
    ) -> (Vec<String>, bool, FxHashSet<i64>) {
        self.traversal().collect(seeds, |_, _| {})
    }

    /// Reuse direct references when event/character discovery adds another set of roots.
    /// Both passes borrow this exact index; no derived state survives a data change.
    pub fn traversal(&self) -> AbilityTraversal<'_> {
        AbilityTraversal {
            index: self,
            references: FxHashMap::default(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Reference<'a> {
    Ability(&'a str),
    Template(&'a str),
    Modifier(&'a str),
    AvatarChange(Option<i64>),
}

pub struct AbilityTraversal<'a> {
    index: &'a AbilityIndex,
    references: FxHashMap<Reference<'a>, Vec<Reference<'a>>>,
}

impl<'a> AbilityTraversal<'a> {
    /// Preserve breadth-first ability order and inline expansion of global templates/modifiers.
    /// `visit` sees local tasks once, in JSON order, on the first scan of each ability.
    pub fn collect<'s>(
        &mut self,
        seeds: impl IntoIterator<Item = &'s str>,
        mut visit: impl FnMut(&str, &Value),
    ) -> (Vec<String>, bool, FxHashSet<i64>) {
        let index = self.index;
        let mut queue: VecDeque<_> = seeds
            .into_iter()
            .filter(|s| !s.is_empty())
            .filter_map(|s| index.abilities.get_key_value(s))
            .collect();
        let mut loaded = FxHashSet::default();
        let mut order = Vec::new();
        let mut scanned_globals = FxHashSet::default();
        let mut has_avatar_change = false;
        let mut avatar_change_ids = FxHashSet::default();
        let mut stack = Vec::new();
        while let Some((name, doc)) = queue.pop_front() {
            if !loaded.insert(name.as_str()) {
                continue;
            }
            order.push(name.clone());
            let refs = self
                .references
                .entry(Reference::Ability(name))
                .or_insert_with(|| {
                    let mut refs = Vec::new();
                    visit_tasks(doc, &mut |kind, task| {
                        visit(kind, task);
                        collect_reference(kind, task, &mut refs);
                    });
                    refs
                });
            stack.extend(refs.iter().rev().copied());
            while let Some(reference) = stack.pop() {
                let docs = match reference {
                    Reference::Ability(name) => {
                        if !loaded.contains(name) {
                            if let Some(entry) = index.abilities.get_key_value(name) {
                                queue.push_back(entry);
                            }
                        }
                        continue;
                    }
                    Reference::AvatarChange(id) => {
                        has_avatar_change = true;
                        if let Some(id) = id.filter(|&id| id > 0) {
                            avatar_change_ids.insert(id);
                        }
                        continue;
                    }
                    Reference::Template(name) => index.get_global_template(name),
                    Reference::Modifier(name) => {
                        index.get_global_modifier(name).map(std::slice::from_ref)
                    }
                };
                if let Some(docs) = docs {
                    if scanned_globals.insert(reference) {
                        let refs = self.references.entry(reference).or_insert_with(|| {
                            let mut refs = Vec::new();
                            for doc in docs {
                                visit_tasks(doc, &mut |kind, task| {
                                    collect_reference(kind, task, &mut refs)
                                });
                            }
                            refs
                        });
                        stack.extend(refs.iter().rev().copied());
                    }
                }
            }
        }
        (order, has_avatar_change, avatar_change_ids)
    }
}

fn collect_reference<'a>(kind: &str, task: &'a Value, refs: &mut Vec<Reference<'a>>) {
    match kind {
        "RPG.GameCore.TriggerAbility"
        | "RPG.GameCore.TurnInsertAbility"
        | "RPG.GameCore.TurnInsertAction"
        | "RPG.GameCore.OwnerEntityAddAbility"
        | "RPG.GameCore.AddStageAbilityByName" => {
            if let Some(name) = extract_str_or_value(task.get("AbilityName")) {
                refs.push(Reference::Ability(name));
            }
            if let Some(Value::Array(items)) = task.get("AbilityNameList") {
                for item in items {
                    if let Some(name) = extract_str_or_value(Some(item)) {
                        refs.push(Reference::Ability(name));
                    }
                }
            }
        }
        "RPG.GameCore.TriggerParallelAbility" => {
            if let Some(Value::Array(items)) = task.get("ParallelAbilityList") {
                for item in items {
                    if let Some(name) = extract_str_or_value(item.get("AbilityName")) {
                        refs.push(Reference::Ability(name));
                    }
                }
            }
        }
        "RPG.GameCore.IncludeTaskListTemplate" => {
            if let Some(name) = extract_str_or_value(task.get("Name")) {
                refs.push(Reference::Template(name));
            }
        }
        "RPG.GameCore.AddModifier" => {
            if let Some(name) = extract_str_or_value(task.get("ModifierName")) {
                refs.push(Reference::Modifier(name));
            }
        }
        "RPG.GameCore.AttachAvatarChange" => {
            refs.push(Reference::AvatarChange(
                task.get("NewAvatarID").and_then(extract_fixed_i64),
            ));
        }
        _ => {}
    }
}

/// Visit typed nodes in the same pre-order as the dependency walk.
pub fn visit_tasks<'a>(value: &'a Value, visit: &mut impl FnMut(&'a str, &'a Value)) {
    match value {
        Value::Object(obj) => {
            if let Some(kind) = obj.get("$type").and_then(Value::as_str) {
                visit(kind, value);
            }
            for child in obj.values() {
                if child.is_object() || child.is_array() {
                    visit_tasks(child, visit);
                }
            }
        }
        Value::Array(items) => {
            for child in items {
                if child.is_object() || child.is_array() {
                    visit_tasks(child, visit);
                }
            }
        }
        _ => {}
    }
}

#[inline]
fn extract_str_or_value(v: Option<&Value>) -> Option<&str> {
    let v = v?;
    if let Some(s) = v.as_str() {
        return (!s.is_empty()).then_some(s);
    }
    if let Some(s) = v.get("Value").and_then(Value::as_str) {
        return (!s.is_empty()).then_some(s);
    }
    None
}

#[inline]
fn extract_fixed_i64(v: &Value) -> Option<i64> {
    if let Some(n) = v.as_i64() {
        return Some(n);
    }
    if let Some(n) = v.as_f64() {
        return Some(n.round() as i64);
    }
    if let Some(fv) = v.get("FixedValue") {
        if let Some(n) = fv.as_f64() {
            return Some(n.round() as i64);
        }
        if let Some(n) = fv.get("Value").and_then(Value::as_f64) {
            return Some(n.round() as i64);
        }
    }
    None
}

fn scan_ability_files(data_root: &Path) -> io::Result<(Vec<(String, PathBuf)>, u64)> {
    let subdirs = [
        "ConfigAbility",
        "ConfigGlobalModifier",
        "ConfigGlobalTaskListTemplate",
    ];
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    let mut max_mtime_ns: u64 = 0;

    for sub in subdirs {
        let base = data_root.join("Config").join(sub);
        if !base.is_dir() {
            continue;
        }
        let mut stack = vec![base];
        while let Some(cur) = stack.pop() {
            for entry in fs::read_dir(&cur)? {
                let entry = entry?;
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.is_file() {
                    let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    if fname.ends_with(".json") && !fname.ends_with(".layout.json") {
                        if let Ok(meta) = entry.metadata() {
                            if let Ok(mtime) = meta.modified() {
                                if let Ok(dur) = mtime.duration_since(UNIX_EPOCH) {
                                    let ns = dur.as_nanos() as u64;
                                    if ns > max_mtime_ns {
                                        max_mtime_ns = ns;
                                    }
                                }
                            }
                        }
                        let rel = path
                            .strip_prefix(data_root)
                            .unwrap_or(&path)
                            .to_string_lossy()
                            .replace('\\', "/");
                        files.push((rel, path));
                    }
                }
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok((files, max_mtime_ns))
}

fn fnv1a_64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub fn default_cache_path(data_root: &Path) -> Option<PathBuf> {
    let abs = fs::canonicalize(data_root).unwrap_or_else(|_| data_root.to_path_buf());
    let abs_str = abs.to_string_lossy().replace('\\', "/");
    // Place under <repo_root>/.cache when data_root is .../data/TurnBasedGameData
    let cache_dir = if abs.file_name().and_then(|s| s.to_str()) == Some("TurnBasedGameData") {
        abs.parent()
            .and_then(|p| p.parent())
            .map(|p| p.join(".cache"))
            .unwrap_or_else(|| abs.join(".cache"))
    } else {
        abs.join(".cache")
    };
    let h = fnv1a_64(&abs_str);
    Some(cache_dir.join(format!("rust_ability_index_v{CACHE_VERSION}_{h:016x}.bin")))
}

fn write_str<W: Write>(w: &mut W, s: &str) -> io::Result<()> {
    let bytes = s.as_bytes();
    w.write_all(&(bytes.len() as u32).to_le_bytes())?;
    w.write_all(bytes)
}

fn read_str<R: Read>(r: &mut R) -> io::Result<String> {
    let mut len_buf = [0u8; 4];
    r.read_exact(&mut len_buf)?;
    let len = u32::from_le_bytes(len_buf) as usize;
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    String::from_utf8(buf).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn write_value_map<W: Write>(w: &mut W, map: &FxHashMap<String, Value>) -> io::Result<()> {
    w.write_all(&(map.len() as u32).to_le_bytes())?;
    for (k, v) in map {
        write_str(w, k)?;
        let json_bytes = serde_json::to_vec(v)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        w.write_all(&(json_bytes.len() as u32).to_le_bytes())?;
        w.write_all(&json_bytes)?;
    }
    Ok(())
}

fn read_value_map<R: Read>(r: &mut R) -> io::Result<FxHashMap<String, Value>> {
    let mut cnt_buf = [0u8; 4];
    r.read_exact(&mut cnt_buf)?;
    let cnt = u32::from_le_bytes(cnt_buf) as usize;
    let mut map = FxHashMap::with_capacity_and_hasher(cnt, Default::default());
    for _ in 0..cnt {
        let k = read_str(r)?;
        r.read_exact(&mut cnt_buf)?;
        let vlen = u32::from_le_bytes(cnt_buf) as usize;
        let mut vbuf = vec![0u8; vlen];
        r.read_exact(&mut vbuf)?;
        let v: Value = serde_json::from_slice(&vbuf)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        map.insert(k, v);
    }
    Ok(map)
}

fn write_index_payload<W: Write>(
    w: &mut W,
    abs_root: &str,
    file_count: u64,
    max_mtime_ns: u64,
    idx: &AbilityIndex,
) -> io::Result<()> {
    w.write_all(CACHE_MAGIC)?;
    w.write_all(&CACHE_VERSION.to_le_bytes())?;
    write_str(w, abs_root)?;
    w.write_all(&file_count.to_le_bytes())?;
    w.write_all(&max_mtime_ns.to_le_bytes())?;

    write_value_map(w, &idx.abilities)?;
    write_value_map(w, &idx.global_modifiers)?;
    write_value_map(w, &idx.global_target_aliases)?;

    w.write_all(&(idx.global_templates.len() as u32).to_le_bytes())?;
    for (k, tasks) in &idx.global_templates {
        write_str(w, k)?;
        let json_bytes = serde_json::to_vec(tasks)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        w.write_all(&(json_bytes.len() as u32).to_le_bytes())?;
        w.write_all(&json_bytes)?;
    }

    w.write_all(&(idx.ability_modifier_sources.len() as u32).to_le_bytes())?;
    for (k, (ab, rel)) in &idx.ability_modifier_sources {
        write_str(w, k)?;
        write_str(w, ab)?;
        write_str(w, rel)?;
    }

    w.write_all(&(idx.symbol_sources.len() as u32).to_le_bytes())?;
    for (k, rel) in &idx.symbol_sources {
        write_str(w, k)?;
        write_str(w, rel)?;
    }
    Ok(())
}

fn read_index_payload<R: Read>(
    r: &mut R,
    expected: Option<(&str, u64, u64)>,
) -> io::Result<AbilityIndex> {
    let mut magic = [0u8; 8];
    r.read_exact(&mut magic)?;
    if &magic != CACHE_MAGIC {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad magic"));
    }
    let mut u32_buf = [0u8; 4];
    r.read_exact(&mut u32_buf)?;
    if u32::from_le_bytes(u32_buf) != CACHE_VERSION {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad version"));
    }
    let root = read_str(r)?;
    let mut u64_buf = [0u8; 8];
    r.read_exact(&mut u64_buf)?;
    let count = u64::from_le_bytes(u64_buf);
    r.read_exact(&mut u64_buf)?;
    let mtime = u64::from_le_bytes(u64_buf);
    if let Some((expected_root, expected_count, expected_mtime)) = expected {
        if root != expected_root {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "root mismatch"));
        }
        if count != expected_count {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "count mismatch"));
        }
        if mtime != expected_mtime {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "mtime mismatch"));
        }
    }

    let abilities = read_value_map(r)?;
    let global_modifiers = read_value_map(r)?;
    let global_target_aliases = read_value_map(r)?;

    r.read_exact(&mut u32_buf)?;
    let tpl_cnt = u32::from_le_bytes(u32_buf) as usize;
    let mut global_templates = FxHashMap::with_capacity_and_hasher(tpl_cnt, Default::default());
    for _ in 0..tpl_cnt {
        let k = read_str(r)?;
        r.read_exact(&mut u32_buf)?;
        let vlen = u32::from_le_bytes(u32_buf) as usize;
        let mut vbuf = vec![0u8; vlen];
        r.read_exact(&mut vbuf)?;
        let tasks: Vec<Value> = serde_json::from_slice(&vbuf)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        global_templates.insert(k, tasks);
    }

    r.read_exact(&mut u32_buf)?;
    let am_cnt = u32::from_le_bytes(u32_buf) as usize;
    let mut ability_modifier_sources =
        FxHashMap::with_capacity_and_hasher(am_cnt, Default::default());
    for _ in 0..am_cnt {
        let k = read_str(r)?;
        let ab = read_str(r)?;
        let rel = read_str(r)?;
        ability_modifier_sources.insert(k, (ab, rel));
    }

    r.read_exact(&mut u32_buf)?;
    let sym_cnt = u32::from_le_bytes(u32_buf) as usize;
    let mut symbol_sources = FxHashMap::with_capacity_and_hasher(sym_cnt, Default::default());
    for _ in 0..sym_cnt {
        let k = read_str(r)?;
        let rel = read_str(r)?;
        symbol_sources.insert(k, rel);
    }

    Ok(AbilityIndex {
        abilities,
        global_modifiers,
        global_target_aliases,
        global_templates,
        ability_modifier_sources,
        symbol_sources,
        files_scanned: 0,
        loaded_from_cache: true,
    })
}

fn write_binary_cache_atomic(
    cache_path: &Path,
    abs_root: &str,
    file_count: u64,
    max_mtime_ns: u64,
    idx: &AbilityIndex,
) -> io::Result<()> {
    if let Some(parent) = cache_path.parent() {
        fs::create_dir_all(parent)?;
    }
    #[cfg(not(target_arch = "wasm32"))]
    let pid = std::process::id();
    #[cfg(target_arch = "wasm32")]
    let pid = 0u32;
    let tmp_path = cache_path.with_extension(format!("tmp.{pid}"));
    {
        let file = File::create(&tmp_path)?;
        let mut w = BufWriter::with_capacity(256 * 1024, file);
        write_index_payload(&mut w, abs_root, file_count, max_mtime_ns, idx)?;
        w.flush()?;
    }
    fs::rename(&tmp_path, cache_path)?;
    Ok(())
}

fn read_binary_cache(
    cache_path: &Path,
    expected_root: &str,
    expected_count: u64,
    expected_mtime: u64,
) -> io::Result<AbilityIndex> {
    let file = File::open(cache_path)?;
    let mut r = BufReader::with_capacity(256 * 1024, file);
    read_index_payload(&mut r, Some((expected_root, expected_count, expected_mtime)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn config_order_pruning_and_read_errors_survive_parallel_loading() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(format!("config-index-{}", std::process::id()));
        let folder = root.join("Config/ConfigAbility");
        fs::create_dir_all(&folder).unwrap();
        let first = json!({
            "AbilityList":[{"Name":"a", "Modifiers":{"x":{}, "bad":false},
                "OnStart":[{"$type":"RPG.GameCore.TriggerAnimStateWithMove", "EventList":[
                    {"NormalizedTime":{"FixedValue":{"Value":0.125}}, "TaskList":[{"Id":3}]},
                    {"NormalizedTime":{"IsDynamic":true, "FixedValue":{"Value":4}}, "TaskList":[{"Id":1}]},
                    {"TaskList":[{"$type":"RPG.GameCore.PlayVideo"},{"Id":2}]}
                ]}]}],
            "GlobalModifiers":{"m":{"_CallbackList":[null,{}, {"CallbackConfig":false}]}},
            "ModifierMap":{"m":{"wrong":true}},
            "GlobalTemplates":[{"Name":"t", "TaskList":[{"Id":1}]}],
            "Name":"t", "TaskList":[{"Id":2}],
            "TaskListTemplate":[{"Name":"t", "TaskList":[{"Id":3}]}]
        });
        let second = json!({
            "AbilityList":[{"Name":"a", "Modifiers":{"shadowed":{}}}, {"Name":"b", "Modifiers":{"x":{},"y":{}}}],
            "GlobalTargetAlias":{"a":{"v":1}}, "GlobalModifiers":{"m":{"wrong":true}}
        });
        fs::write(folder.join("z.json"), second.to_string()).unwrap();
        fs::write(folder.join("a.json"), first.to_string()).unwrap();
        fs::write(folder.join("b.json"), "not JSON").unwrap();
        fs::write(folder.join("skip.layout.json"), [255]).unwrap();
        let index = AbilityIndex::load_with_cache(&root, None).unwrap();
        assert_eq!(index.files_scanned, 3);
        assert_eq!(
            index.abilities["a"]["OnStart"],
            json!([{"Id":1},{"Id":2},{"Id":3}])
        );
        assert_eq!(
            index.global_modifiers["m"]["_CallbackList"],
            json!([{"CallbackConfig":[]},{"CallbackConfig":[]}])
        );
        assert_eq!(index.global_templates["t"], [json!({"Id":1})]);
        assert_eq!(index.global_target_aliases["a"]["v"], 1);
        assert_eq!(index.symbol_sources["a"], "Config/ConfigAbility/a.json");
        assert_eq!(index.ability_modifier_sources.len(), 2);
        assert_eq!(index.ability_modifier_sources["x"].0, "a");
        assert_eq!(index.ability_modifier_sources["y"].0, "b");
        let mut memory = AbilityIndex::default();
        memory.ingest_json_value("Config/ConfigAbility/a.json", &first);
        memory
            .ingest_json_str("Config/ConfigAbility/z.json", &second.to_string())
            .unwrap();
        assert_eq!(index.to_bytes().unwrap(), memory.to_bytes().unwrap());

        let invalid = folder.join("b.json");
        fs::write(&invalid, [255]).unwrap();
        let missing = folder.join("missing");
        for (paths, kind) in [
            ([&missing, &invalid], io::ErrorKind::NotFound),
            ([&invalid, &missing], io::ErrorKind::InvalidData),
        ] {
            let files = paths.map(|p| (String::new(), p.clone()));
            assert_eq!(AbilityIndex::load_files(&files).unwrap_err().kind(), kind);
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn expanding_roots_replays_reference_order_without_rescanning_abilities() {
        let mut index = AbilityIndex::default();
        index.abilities.insert(
            "a".into(),
            json!([
                {"$type":"RPG.GameCore.IncludeTaskListTemplate", "Name":"shared"},
                {"$type":"RPG.GameCore.TriggerAbility", "AbilityNameList":["d", "missing"]}
            ]),
        );
        index.abilities.insert("b".into(), json!([
            {"$type":"RPG.GameCore.TriggerParallelAbility", "ParallelAbilityList":[{"AbilityName":{"Value":"e"}}]},
            {"$type":"RPG.GameCore.AddModifier", "ModifierName":"shared"}
        ]));
        for name in ["c", "d", "e"] {
            index.abilities.insert(name.into(), json!([]));
        }
        index.global_templates.insert(
            "shared".into(),
            vec![json!({"$type":"RPG.GameCore.AddModifier", "ModifierName":"shared"})],
        );
        index.global_modifiers.insert(
            "shared".into(),
            json!([
                {"$type":"RPG.GameCore.IncludeTaskListTemplate", "Name":"shared"},
                {"$type":"RPG.GameCore.TriggerAbility", "AbilityName":"c"},
                {"$type":"RPG.GameCore.AttachAvatarChange", "NewAvatarID":{"FixedValue": 17}}
            ]),
        );
        let mut walk = index.traversal();
        let mut tasks = 0;
        let (names, change, ids) = walk.collect(["a", "a"], |_, _| tasks += 1);
        assert_eq!(names, ["a", "c", "d"]);
        assert!(change && ids.contains(&17));
        assert_eq!(tasks, 2);
        let second = walk.collect(["b", "a"], |_, _| tasks += 1);
        assert_eq!(second.0, ["b", "a", "e", "c", "d"]);
        assert_eq!(second, index.collect_transitive_abilities(["b", "a"]));
        assert_eq!(tasks, 4);
    }
}
