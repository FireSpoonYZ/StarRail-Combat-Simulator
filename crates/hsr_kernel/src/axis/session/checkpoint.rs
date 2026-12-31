//! Versioned live state. Only immutable compiled resources come from `PreparedBattle`.
use super::*;
use crate::builder::EntryContinuation;
use crate::vm::ir::CompiledAbilityBundle;
use ciborium_ll::{Decoder, Header};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

const MAGIC: &[u8; 8] = b"HSR480\0\x03";
const MAX_BYTES: usize = 128 << 20;
const MAX_DEPTH: usize = 128;
const MAX_ITEMS: usize = 1 << 20;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State<'s> {
    seed: u64,
    sim: Cow<'s, Box<TurnSimulator>>,
    entry: Option<Cow<'s, EntryContinuation>>,
    prefix: Cow<'s, History<Step>>,
    receipts: Cow<'s, History<Receipt>>,
    controls: Cow<'s, History<ControlChange>>,
    bp: Shared<Vec<SPRecord>>,
    stopped: Option<Stop>,
}

// A latched gap is a historical event, not a request to derive another one on resume.
#[derive(Serialize, Deserialize)]
enum Stop {
    Terminal(ModeScore),
    Truncated,
    Unknown {
        attempted: Option<Step>,
        source: String,
        detail: String,
        event: Option<Event>,
        data_sources: BTreeMap<String, String>,
        controls: Vec<ControlChange>,
        remaining_random_script: Option<usize>,
        controlled_draws: Vec<RandomEvent>,
        pending_random: Option<RandomPoint>,
        unresolved_target: Option<UnresolvedTarget>,
    },
}

impl<'cfg> Session<'cfg> {
    /// Number of tasks already executed, including those before an unfinished callback.
    pub fn task_count(&self) -> u64 {
        self.sim.world.task_count
    }

    /// Atomically save the open world, including a not-yet-observed or latched boundary.
    /// `identity` is the caller's SHA-256 (hex) of the engine executable and data set.
    pub fn save_checkpoint(&self, path: impl AsRef<Path>, identity: &str) -> Result<(), String> {
        let binding = binding(identity, self.config, &self.sim.world.bundle)?;
        self.validate_checkpoint()?;
        let stopped = match self.stopped.as_deref() {
            None => None,
            Some(Boundary::Terminal(score)) => Some(Stop::Terminal(score.clone())),
            Some(Boundary::Truncated) => Some(Stop::Truncated),
            Some(Boundary::Unknown(gap)) => Some(Stop::Unknown {
                attempted: gap.attempted.clone(),
                source: gap.source.to_owned(),
                detail: gap.detail.clone(),
                event: gap.event.clone(),
                data_sources: gap.data_sources.clone(),
                controls: gap.controls.clone(),
                remaining_random_script: gap.remaining_random_script,
                controlled_draws: gap.controlled_draws.clone(),
                pending_random: gap.pending_random.clone(),
                unresolved_target: gap.unresolved_target.clone(),
            }),
            Some(_) => return Err("invalid latched boundary".into()),
        };
        let state = State {
            seed: self.seed,
            sim: Cow::Borrowed(&self.sim),
            entry: self.entry.as_ref().map(|e| Cow::Borrowed(&e.tail)),
            prefix: Cow::Borrowed(&self.prefix),
            receipts: Cow::Borrowed(&self.receipts),
            controls: Cow::Borrowed(&self.controls),
            bp: self.bp.clone(),
            stopped,
        };
        let mut bytes = Vec::new();
        ciborium::into_writer(&state, &mut bytes).map_err(|e| e.to_string())?;
        check_wire(&bytes)?;
        write_checkpoint(path.as_ref(), &binding, &bytes).map_err(|e| e.to_string())
    }

    /// Resume without entering combat, replaying commands, polling a boundary or drawing RNG.
    pub fn load_checkpoint(
        prepared: &PreparedBattle<'cfg>,
        path: impl AsRef<Path>,
        identity: &str,
    ) -> Result<Self, String> {
        let bundle = prepared.checkpoint_bundle();
        let expected = binding(identity, prepared.config, bundle)?;
        let bytes = read_checkpoint(path.as_ref(), &expected).map_err(|e| e.to_string())?;
        check_wire(&bytes)?;
        let mut reader = bytes.as_slice();
        let state: State = ciborium::de::from_reader_with_recursion_limit(&mut reader, MAX_DEPTH)
            .map_err(|e| format!("invalid checkpoint state: {e}"))?;
        if !reader.is_empty() {
            return Err("trailing checkpoint data".into());
        }
        let mut sim = state.sim.into_owned();
        sim.world.bundle = bundle.clone();
        let prefix = state.prefix.into_owned();
        let config = prepared.config;
        let seed = state.seed;
        let stopped = match state.stopped {
            None => None,
            Some(Stop::Terminal(score)) => Some(Boundary::Terminal(score)),
            Some(Stop::Truncated) => Some(Boundary::Truncated),
            Some(Stop::Unknown {
                attempted,
                source,
                detail,
                event,
                data_sources,
                controls,
                remaining_random_script,
                controlled_draws,
                pending_random,
                unresolved_target,
            }) => Some(Boundary::Unknown(Box::new(Gap {
                config,
                seed,
                prefix: prefix.to_vec(),
                attempted,
                source: match source.as_str() {
                    "enter_battle" => "enter_battle",
                    "resume_entry" => "resume_entry",
                    "resume_strict" => "resume_strict",
                    "advance_strict_until" => "advance_strict_until",
                    "submit_strict" => "submit_strict",
                    _ => return Err("unknown checkpoint gap source".into()),
                },
                detail,
                event,
                data_sources,
                controls,
                remaining_random_script,
                controlled_draws,
                pending_random,
                unresolved_target,
            }))),
        };
        let result = Self {
            config,
            seed,
            sim,
            entry: state
                .entry
                .map(|e| prepared.checkpoint_entry(e.into_owned())),
            judge: prepared.checkpoint_judge(),
            index: prepared.index.clone(),
            prefix,
            receipts: state.receipts.into_owned(),
            controls: state.controls.into_owned(),
            bp: state.bp,
            stopped: stopped.map(Arc::new),
        };
        result.validate_checkpoint()?;
        Ok(result)
    }

    fn validate_checkpoint(&self) -> Result<(), String> {
        use crate::axis::coverage::{validate_candidates, validate_continuous_sample};
        let w = &self.sim.world;
        let strict = &self.sim.strict;
        let depth = w.task_depth as usize;
        let views = w.entity_views.len();
        if w.crit_mode != CritMode::Sample
            || w.free_run_rng_seed != Some(self.seed)
            || !w.strict_unknown_tasks
            || !w.native_challenge
            || !self.sim.manual_pause_on_insert
            || self.sim.manual_assist_ultra() != self.config.manual_assist_ultra
            || self.sim.auto_ult
            || w.auto_ult
            || self.sim.replay_plan.is_some()
            || w.score_only
            || w.task_count == u64::MAX
            || self.sim.action_seq == u64::MAX
            || w.next_summon_eid == u32::MAX
            || w.next_spawn_seq == usize::MAX
            || w.task_path.len() != depth
            || depth > 120
            || w.task_trace.len() != depth.saturating_sub(99)
            || w.task_path.iter().any(|&i| i >= MAX_ITEMS)
            || [
                w.view_base_snaps.len(),
                w.view_dist_snaps.len(),
                w.view_owner_stat_epochs.len(),
            ]
            .into_iter()
            .any(|n| n != views)
            || !w.modifier_engine.valid_checkpoint(&w.bundle)
        {
            return Err("inconsistent checkpoint world".into());
        }
        let scheduler = &w.scheduler;
        if w.next_payload_id == u64::MAX
            || w.scheduled_payloads
                .keys()
                .any(|&id| id >= w.next_payload_id)
            || scheduler
                .staging_intents
                .iter()
                .chain(&scheduler.immediate_queue)
                .chain(&scheduler.followup_queue)
                .chain(&scheduler.reserved_queue)
                .chain(&scheduler.voyage_queue)
                .any(|intent| !w.scheduled_payloads.contains_key(&intent.payload_id))
        {
            return Err("inconsistent checkpoint scheduler".into());
        }
        if self.prefix.len() != self.receipts.len()
            || self
                .prefix
                .iter()
                .zip(self.receipts.iter())
                .any(|(step, receipt)| {
                    receipt.command != step.command
                        || receipt.dmg_log_start > receipt.dmg_log_end
                        || receipt.dmg_log_end > w.damage_log.len()
                })
            || self.controls.iter().any(|c| {
                c.after_steps > self.prefix.len()
                    || c.tasks > w.task_count
                    || c.random_cursor > w.random_cursor()
            })
        {
            return Err("inconsistent checkpoint history".into());
        }
        if !w.random.borrow().valid_checkpoint() {
            return Err("inconsistent checkpoint RNG".into());
        }
        for draw in w.random_history().iter() {
            let error = match &draw.continuous {
                Some(sample) => validate_continuous_sample(draw, sample),
                None => validate_candidates(&draw.id, &draw.candidates, Some(draw.selected)),
            };
            if let Some(error) = error {
                return Err(error);
            }
        }
        let entry = self.entry.as_ref().and_then(|e| e.tail.ability.as_ref());
        let skill = strict.skill.as_ref().and_then(|s| s.ability.as_ref());
        let enemy = strict.enemy_target.as_deref();
        let valid = match (w.pending_random(), entry, skill, enemy) {
            (None, None, None, None) => depth == 0 && strict.skill.is_none(),
            (Some(p), entry, skill, enemy) => {
                if let Some(error) = validate_candidates(&p.id, &p.candidates, None) {
                    return Err(error);
                }
                self.sim.decision().is_none()
                    && p.id.path == w.task_path
                    && match (entry, skill, enemy) {
                        (Some(vm), None, None) | (None, Some(vm), None) => {
                            vm.valid_checkpoint(&p, &w.task_path)
                        }
                        (None, None, Some(tail)) => tail.valid_checkpoint(&p),
                        _ => false,
                    }
            }
            _ => false,
        };
        if !valid {
            return Err("inconsistent checkpoint continuation".into());
        }
        Ok(())
    }
}

fn binding(
    identity: &str,
    config: &BattleInput,
    bundle: &CompiledAbilityBundle,
) -> Result<[u8; 32], String> {
    if identity.len() != 64 || !identity.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("checkpoint identity must be a SHA-256 hex digest".into());
    }
    let mut hash = Sha256::new();
    hash.update(MAGIC);
    hash.update(env!("CARGO_PKG_VERSION"));
    hash.update(identity.to_ascii_lowercase());
    ciborium::into_writer(&(config, bundle.checkpoint_layout()), &mut hash)
        .map_err(|e| e.to_string())?;
    Ok(hash.finalize().into())
}

// Accept only the definite-length subset we write. Check bounds BEFORE serde sees size hints.
fn check_wire(mut bytes: &[u8]) -> Result<(), String> {
    if bytes.len() > MAX_BYTES {
        return Err("checkpoint too large".into());
    }
    let mut pending = vec![1];
    while let Some(left) = pending.last_mut() {
        if *left == 0 {
            pending.pop();
            continue;
        }
        *left -= 1;
        let item = Decoder::from(&mut bytes)
            .pull()
            .map_err(|_| "invalid checkpoint CBOR")?;
        let count = match item {
            Header::Array(Some(n)) if n <= MAX_ITEMS => n,
            Header::Map(Some(n)) if n <= MAX_ITEMS => 2 * n,
            Header::Text(Some(n)) | Header::Bytes(Some(n)) => {
                bytes = bytes.get(n..).ok_or("truncated checkpoint string")?;
                continue;
            }
            Header::Positive(_)
            | Header::Negative(_)
            | Header::Float(_)
            | Header::Simple(20..=22) => continue,
            _ => return Err("invalid checkpoint type or length".into()),
        };
        if count > bytes.len() || pending.len() >= MAX_DEPTH {
            return Err("invalid checkpoint nesting or length".into());
        }
        pending.push(count);
    }
    if !bytes.is_empty() {
        return Err("trailing checkpoint data".into());
    }
    Ok(())
}

fn write_checkpoint(path: &Path, binding: &[u8; 32], bytes: &[u8]) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let temp = path.with_file_name(format!(".hsr-{}-{id}.tmp", std::process::id()));
    let mut file = File::create_new(&temp)?;
    let result = (|| {
        file.write_all(MAGIC)?;
        file.write_all(binding)?;
        file.write_all(&(bytes.len() as u64).to_le_bytes())?;
        file.write_all(&Sha256::digest(bytes))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn read_checkpoint(path: &Path, binding: &[u8; 32]) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let mut header = [0; 80];
    file.read_exact(&mut header)?;
    let size = u64::from_le_bytes(header[40..48].try_into().unwrap());
    if &header[..8] != MAGIC || &header[8..40] != binding || size > MAX_BYTES as u64 {
        return Err(io::Error::other(
            "incompatible checkpoint version, engine, data, config or size",
        ));
    }
    let mut bytes = Vec::new();
    file.take(size + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != size || Sha256::digest(&bytes)[..] != header[48..] {
        return Err(io::Error::other("checkpoint size or digest mismatch"));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkpoint_codec_preserves_nullable_values_and_binary_numbers() {
        #[derive(Serialize, Deserialize)]
        struct Fields {
            #[serde(with = "crate::vm::checkpoint_option")]
            value: Option<serde_json::Value>,
            #[serde(with = "crate::vm::checkpoint_option")]
            nested: Option<Option<String>>,
            map: BTreeMap<(String, i32), Vec<f64>>,
        }
        let values = vec![
            0.1,
            -0.0,
            f64::from_bits(1),
            f64::MAX,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NAN,
        ];
        let key = ("owner".into(), -3);
        for (value, nested) in [(None, None), (Some(serde_json::Value::Null), Some(None))] {
            let fields = Fields {
                value,
                nested,
                map: BTreeMap::from([(key.clone(), values.clone())]),
            };
            let mut bytes = vec![];
            ciborium::into_writer(&fields, &mut bytes).unwrap();
            check_wire(&bytes).unwrap();
            let result: Fields = ciborium::from_reader(bytes.as_slice()).unwrap();
            assert_eq!(result.value, fields.value);
            assert_eq!(result.nested, fields.nested);
            let got = &result.map[&key];
            assert_eq!(got.len(), values.len());
            for (a, b) in got.iter().zip(&values) {
                assert!(a.to_bits() == b.to_bits() || a.is_nan() && b.is_nan());
            }
        }
    }

    #[test]
    fn checkpoint_rejects_bad_wire_lengths_version_and_digest_before_decode() {
        for tag in [0x5b, 0x7b, 0x9b, 0xbb] {
            let mut huge = [0xff; 9];
            huge[0] = tag;
            assert!(check_wire(&huge).is_err());
        }
        assert!(check_wire(&[0x81; MAX_DEPTH + 1]).is_err());
        assert!(check_wire(&[0x9f, 0xff]).is_err());
        assert!(check_wire(&[0, 0]).is_err());
        assert!(check_wire(&[0x63, 0]).is_err());
        let dir = std::env::temp_dir().join(format!("hsr-checkpoint-wire-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("state.ckpt");
        let binding = [4; 32];
        write_checkpoint(&path, &binding, &[1]).unwrap();
        write_checkpoint(&path, &binding, &[2]).unwrap();
        assert_eq!(read_checkpoint(&path, &binding).unwrap(), [2]);
        assert!(read_checkpoint(&path, &[0; 32]).is_err());
        let file = fs::read(&path).unwrap();
        for i in [7, 47, 48, 80] {
            let mut changed = file.clone();
            changed[i] ^= 0x80;
            fs::write(&path, changed).unwrap();
            assert!(read_checkpoint(&path, &binding).is_err());
        }
        for changed in [&file[..79], &file[..80], &[file.as_slice(), &[3]].concat()] {
            fs::write(&path, changed).unwrap();
            assert!(read_checkpoint(&path, &binding).is_err());
        }
        let before = fs::read(&path).unwrap();
        assert!(write_checkpoint(&dir, &binding, &[1]).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
        fs::remove_dir_all(&dir).unwrap();
    }
}
