//! File-backed read-only indexes for setup. The original, editable maps take precedence.

use super::*;
use std::hash::Hash;
use std::ops::Range;

pub(super) enum Row {
    Original {
        text: Arc<String>,
        span: Range<usize>,
        value: OnceLock<Value>,
    },
    Parsed(Arc<Vec<Value>>, usize),
}

type Rows<K> = FxHashMap<K, Row>;

#[derive(Default)]
pub(super) struct Compact {
    pub stages: Option<Rows<i64>>,
    pub monsters: Option<Rows<i64>>,
    pub monster_skills: Option<Rows<i64>>,
    pub avatar_skills: Option<Rows<(i64, i64)>>,
}

// Debugging each Row would print the entire shared source once per key.
impl std::fmt::Debug for Compact {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Compact")
            .field("stages", &self.stages.as_ref().map(Rows::len))
            .field("monsters", &self.monsters.as_ref().map(Rows::len))
            .field(
                "monster_skills",
                &self.monster_skills.as_ref().map(Rows::len),
            )
            .field("avatar_skills", &self.avatar_skills.as_ref().map(Rows::len))
            .finish()
    }
}

/// Borrowed view of a loaded index. Reading an original row expands it once per loader.
pub struct RowLookup<'a, K> {
    full: Option<&'a FxHashMap<K, Value>>,
    compact: Option<&'a Rows<K>>,
}

impl<'a, K: Hash + Eq> RowLookup<'a, K> {
    fn new(full: Option<&'a FxHashMap<K, Value>>, compact: Option<&'a Rows<K>>) -> Option<Self> {
        (full.is_some() || compact.is_some()).then_some(Self { full, compact })
    }

    pub fn get(&self, key: &K) -> Option<&'a Value> {
        if let Some(full) = self.full {
            return full.get(key);
        }
        Some(match self.compact?.get(key)? {
            Row::Parsed(rows, i) => &rows[*i],
            Row::Original { text, span, value } => value.get_or_init(|| {
                serde_json::from_str(&text[span.clone()]).expect("validated Excel row")
            }),
        })
    }

    pub(crate) fn contains_key(&self, key: &K) -> bool {
        if let Some(full) = self.full {
            return full.contains_key(key);
        }
        self.compact.is_some_and(|map| map.contains_key(key))
    }
}

// Whitespace only proposes cuts. Each fragment must parse as a singleton array,
// including the original nesting depth. Rejoining their interiors restores every byte.
fn spans<T: Send>(text: &str, key: impl Fn(&Value) -> T + Sync) -> Option<Vec<(T, Range<usize>)>> {
    let body = text
        .strip_prefix('[')?
        .trim_end_matches([' ', '\n', '\r', '\t'])
        .strip_suffix(']')?;
    let space = &body[..body.find('{')?];
    if space.len() > 32 || !space.bytes().all(|b| b.is_ascii_whitespace()) {
        return None;
    }
    let separator = format!(",{space}{{");
    let mut ranges = Vec::new();
    let mut start = 1;
    for (i, _) in body.match_indices(&separator) {
        ranges.push(start..i + 1);
        start = i + 2;
    }
    ranges.push(start..body.len() + 1);
    let parse = |part: &[Range<usize>]| {
        let mut scratch = String::new();
        part.iter()
            .map(|span| {
                scratch.clear();
                scratch.push('[');
                scratch.push_str(&text[span.clone()]);
                scratch.push(']');
                let [row] = serde_json::from_str::<[Value; 1]>(&scratch).ok()?;
                Some((key(&row), span.clone()))
            })
            .collect::<Option<Vec<_>>>()
    };
    let workers = if cfg!(target_family = "wasm") {
        1
    } else {
        std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(8)
            .min((text.len() / (128 * 1024)).max(1))
    };
    std::thread::scope(|scope| {
        let mut parts = ranges.chunks(ranges.len().div_ceil(workers));
        let first = parts.next()?;
        let mut jobs = Vec::new();
        for part in parts {
            jobs.push(
                std::thread::Builder::new()
                    .spawn_scoped(scope, move || parse(part))
                    .ok()?,
            );
        }
        let mut rows = parse(first)?;
        for job in jobs {
            rows.extend(job.join().unwrap()?);
        }
        Some(rows)
    })
}

impl ExcelTables {
    /// Opt in to compact setup for one fixed data version per directory. Stage, monster,
    /// monster-skill and avatar-skill lookups retain validated source slices, expanding
    /// each queried row once. Use `ensure_stage_tables` / `ensure_avatar_skills` before
    /// editing the public maps. Explicit full reads, unusual formats or many distinct
    /// setups may still materialize whole tables. Release the loader after preparation.
    pub fn compact(root: impl Into<PathBuf>) -> Self {
        let mut tables = Self::new(root);
        tables.compact = Some(Box::default());
        tables
    }

    pub(crate) fn stage_rows(&self) -> Option<RowLookup<'_, i64>> {
        RowLookup::new(
            self.stages.as_ref(),
            self.compact.as_ref().and_then(|c| c.stages.as_ref()),
        )
    }

    pub(crate) fn monster_rows(&self) -> Option<RowLookup<'_, i64>> {
        RowLookup::new(
            self.monsters.as_ref(),
            self.compact.as_ref().and_then(|c| c.monsters.as_ref()),
        )
    }

    pub(crate) fn monster_skill_rows(&self) -> Option<RowLookup<'_, i64>> {
        RowLookup::new(
            self.monster_skills.as_ref(),
            self.compact
                .as_ref()
                .and_then(|c| c.monster_skills.as_ref()),
        )
    }

    /// Skill rows after setup, keyed by (skill ID, level).
    pub fn skill_rows(&self, servant: bool) -> Option<RowLookup<'_, (i64, i64)>> {
        if servant {
            RowLookup::new(self.servant_skills.as_ref(), None)
        } else {
            RowLookup::new(
                self.avatar_skills.as_ref(),
                self.compact.as_ref().and_then(|c| c.avatar_skills.as_ref()),
            )
        }
    }

    fn compact_rows<T: Send>(
        &mut self,
        filename: &str,
        optional: bool,
        key: impl Fn(&Value) -> T + Sync,
    ) -> io::Result<Vec<(T, Row)>> {
        let path = self.root().join("ExcelOutput").join(filename);
        let source = match self.raw_excel_cache.get(filename) {
            Some(rows) => Ok(CachedExcel::Rows(rows.clone())),
            None => excel_source(&path, optional),
        };
        let rows = match source {
            Ok(CachedExcel::Text(text)) => {
                if let Some(rows) = spans(&text, &key) {
                    if let Ok(mut cache) = excel_cache().write() {
                        cache
                            .entry(path)
                            .or_insert_with(|| CachedExcel::Text(text.clone()));
                    }
                    return Ok(rows
                        .into_iter()
                        .map(|(key, span)| {
                            (
                                key,
                                Row::Original {
                                    text: text.clone(),
                                    span,
                                    value: OnceLock::new(),
                                },
                            )
                        })
                        .collect());
                }
                // No reliable cuts: same bytes, parser, errors and cache policy as a full index.
                parse_excel_file(path, filename, optional, ExcelUse::Index, text)?
            }
            Ok(CachedExcel::Rows(rows)) => rows,
            Err(_) if optional => Arc::default(),
            Err(e) => return Err(e),
        };
        if rows.is_empty() {
            self.raw_excel_cache
                .insert(filename.to_owned(), rows.clone());
        }
        Ok(rows
            .iter()
            .enumerate()
            .map(|(i, row)| (key(row), Row::Parsed(rows.clone(), i)))
            .collect())
    }

    pub(super) fn compact_ids(&mut self, file: &str, id: &str) -> io::Result<Rows<i64>> {
        let rows = self.compact_rows(file, false, |row| unwrap_excel_i64(row.get(id), 0))?;
        Ok(rows.into_iter().filter(|(id, _)| *id > 0).collect())
    }

    /// Prepare lookup access without forcing the editable map on compact loaders.
    pub fn ensure_skill_lookup(&mut self) -> io::Result<()> {
        if self.compact.is_none() || self.avatar_skills.is_some() {
            return self.ensure_avatar_skills();
        }
        if self.skill_rows(false).is_some() && self.avatar_skill_max_lv.is_some() {
            return Ok(());
        }
        let mut rows = self.compact_rows("AvatarSkillConfig.json", false, skill_key)?;
        rows.extend(self.compact_rows("AvatarSkillConfigLD.json", true, skill_key)?);
        let (map, max_lv) = index_skills(rows);
        self.avatar_skill_max_lv = Some(max_lv);
        self.compact.as_mut().unwrap().avatar_skills = Some(map);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn compact_skills_preserve_duplicates_ld_originals_and_edits() -> io::Result<()> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(format!("compact-skills-{}", std::process::id()));
        let dir = root.join("ExcelOutput");
        fs::create_dir_all(&dir)?;
        let file = "AvatarSkillConfig.json";
        let raw = r#"[
  {"SkillID":7,"MaxLevel":5,"x":"雪"},
  {"SkillID":0},
  {"SkillID":9,"SkillID":{"Value":8},"n":-0.0,"data":[1,null,{"k":2}]},
  {"SkillID":7,"MaxLevel":3}
]"#;
        fs::write(dir.join(file), raw)?;
        fs::write(
            dir.join("AvatarSkillConfigLD.json"),
            r#"{"z":{"SkillID":7,"MaxLevel":2},"a":{"SkillID":7,"MaxLevel":4}}"#,
        )?;
        let mut compact = ExcelTables::compact(&root);
        compact.ensure_skill_lookup()?;
        let debug = format!("{compact:?}");
        assert!(debug.contains("avatar_skills: Some(2)"));
        assert!(!debug.contains('雪'));
        assert!(compact.avatar_skills.is_none());
        let rows = compact.skill_rows(false).unwrap();
        assert!(rows.get(&(0, 1)).is_none());
        assert_eq!(rows.get(&(7, 1)).unwrap()["MaxLevel"], 2);
        assert_eq!(compact.avatar_skill_max_lv.as_ref().unwrap()[&7], 5);
        let data = &compact
            .compact
            .as_ref()
            .unwrap()
            .avatar_skills
            .as_ref()
            .unwrap()[&(8, 1)];
        assert!(matches!(data, Row::Original { value, .. } if value.get().is_none()));
        fs::remove_file(dir.join(file))?;
        let original: Vec<Value> = serde_json::from_str(raw)?;
        assert_eq!(
            serde_json::to_vec(rows.get(&(8, 1)).unwrap())?,
            serde_json::to_vec(&original[2])?
        );
        assert!(std::ptr::eq(
            rows.get(&(8, 1)).unwrap(),
            rows.get(&(8, 1)).unwrap()
        ));
        assert_eq!(compact.read_excel_rows(file)?, original);
        compact.ensure_avatar_skills()?;
        compact
            .avatar_skills
            .as_mut()
            .unwrap()
            .get_mut(&(7, 1))
            .unwrap()["MaxLevel"] = json!(99);
        compact.ensure_skill_lookup()?;
        assert_eq!(
            compact.skill_rows(false).unwrap().get(&(7, 1)).unwrap()["MaxLevel"],
            99
        );
        let mut other = ExcelTables::compact(&root);
        other.ensure_skill_lookup()?;
        assert_eq!(
            other.skill_rows(false).unwrap().get(&(7, 1)).unwrap()["MaxLevel"],
            2
        );
        compact.invalidate_caches();
        assert!(compact.skill_rows(false).is_none());
        compact.ensure_skill_lookup()?;
        assert_eq!(
            compact.skill_rows(false).unwrap().get(&(7, 1)).unwrap()["MaxLevel"],
            2
        );
        fs::remove_dir_all(root)
    }

    #[test]
    fn compact_stage_fallback_keeps_original_errors_and_editable_maps() -> io::Result<()> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(format!("compact-stage-{}", std::process::id()));
        let dir = root.join("ExcelOutput");
        fs::create_dir_all(&dir)?;
        let file = dir.join("StageConfig.json");
        let mut compact = ExcelTables::compact(&root);
        let mut full = ExcelTables::new(&root);
        for input in [
            None,
            Some("[\n  {\"StageID\":1},\n  {bad}]".as_bytes()),
            Some(b"[\xff]"),
        ] {
            if let Some(raw) = input {
                fs::write(&file, raw)?;
            }
            let a = full.ensure_stage_tables().unwrap_err();
            let b = compact.ensure_stage_lookup().unwrap_err();
            assert_eq!((a.kind(), a.to_string()), (b.kind(), b.to_string()));
        }
        fs::write(&file, r#"[{"StageID":1,"v":1},{"StageID":1,"v":2}]"#)?;
        fs::write(
            dir.join("MonsterConfig.json"),
            r#"[{"MonsterID":3,"nested":[{},{}]}]"#,
        )?;
        fs::write(dir.join("MonsterSkillConfig.json"), r#"[{"SkillID":5}]"#)?;
        for file in [
            "MonsterTemplateConfig.json",
            "HardLevelGroup.json",
            "EliteGroup.json",
            "BattleEventConfig.json",
        ] {
            fs::write(dir.join(file), "[]")?;
        }
        compact.ensure_stage_lookup()?;
        assert!(
            compact.stages.is_none()
                && compact.monsters.is_none()
                && compact.monster_skills.is_none()
        );
        assert_eq!(compact.stage_rows().unwrap().get(&1).unwrap()["v"], 2);
        assert_eq!(
            compact.monster_rows().unwrap().get(&3).unwrap()["nested"],
            json!([{}, {}])
        );
        assert!(compact.monster_skill_rows().unwrap().contains_key(&5));
        compact.ensure_stage_tables()?;
        compact.stages.as_mut().unwrap().get_mut(&1).unwrap()["v"] = json!(3);
        compact.monsters.as_mut().unwrap().clear();
        compact.ensure_stage_lookup()?;
        assert_eq!(compact.stage_rows().unwrap().get(&1).unwrap()["v"], 3);
        assert!(!compact.monster_rows().unwrap().contains_key(&3));
        assert_eq!(compact.read_excel_rows("StageConfig.json")?[0]["v"], 1);
        fs::remove_dir_all(root)
    }

    #[test]
    #[ignore = "requires HSR_AXIS_DATA; compares every indexed field, not a memory benchmark"]
    fn compact_setup_matches_every_indexed_row() -> io::Result<()> {
        let root = PathBuf::from(std::env::var_os("HSR_AXIS_DATA").unwrap());
        let mut compact = ExcelTables::compact(&root);
        compact.ensure_stage_lookup()?;
        compact.ensure_skill_lookup()?;
        let mut full = ExcelTables::new(root);
        full.ensure_stage_tables()?;
        full.ensure_avatar_skills()?;
        fn check<K: Hash + Eq + std::fmt::Debug>(
            full: &FxHashMap<K, Value>,
            lookup: RowLookup<'_, K>,
        ) {
            let rows = lookup.compact.unwrap();
            assert_eq!(rows.len(), full.len());
            for (key, value) in full {
                let other = lookup.get(key).unwrap();
                assert_eq!(
                    serde_json::to_vec(value).unwrap(),
                    serde_json::to_vec(other).unwrap(),
                    "{key:?}"
                );
            }
            println!("{} rows compared", full.len());
        }
        check(full.stages.as_ref().unwrap(), compact.stage_rows().unwrap());
        check(
            full.monsters.as_ref().unwrap(),
            compact.monster_rows().unwrap(),
        );
        check(
            full.monster_skills.as_ref().unwrap(),
            compact.monster_skill_rows().unwrap(),
        );
        check(
            full.avatar_skills.as_ref().unwrap(),
            compact.skill_rows(false).unwrap(),
        );
        assert_eq!(full.avatar_skill_max_lv, compact.avatar_skill_max_lv);
        Ok(())
    }
}
