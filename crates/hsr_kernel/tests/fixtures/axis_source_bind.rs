// Only for checked-in fixtures. No live world or verification seed is consulted when binding.
use hsr_kernel::axis::session::Step;
use hsr_kernel::simulator::strict::SourceAnchor;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Sources {
    fnv1a64: String,
    sources: Vec<SourceAnchor>,
}

// Same FNV-1a as hsr_data::ability_index; detects accidental mismatches, not authenticity.
fn fingerprint(recorded: &[Step]) -> String {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in serde_json::to_vec(recorded).unwrap() {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

pub fn encode(legacy: &[Step], recorded: &[Step]) -> String {
    assert_eq!(legacy.len(), recorded.len(), "incomplete recording");
    let sources = legacy
        .iter()
        .zip(recorded)
        .map(|(old, step)| {
            let mut bare = step.clone();
            let source = bare.anchor.source.take().expect("missing recorded source");
            assert_eq!(old, &bare, "recording differs from original input");
            source
        })
        .collect();
    serde_json::to_string(&Sources {
        fnv1a64: fingerprint(recorded),
        sources,
    })
    .unwrap()
}

pub fn bind(mut legacy: Vec<Step>, json: &str) -> Vec<Step> {
    let sidecar: Sources = serde_json::from_str(json).unwrap();
    assert_eq!(legacy.len(), sidecar.sources.len(), "wrong source count");
    for (step, source) in legacy.iter_mut().zip(sidecar.sources) {
        assert!(step.anchor.source.is_none(), "source already present");
        step.anchor.source = Some(source);
    }
    assert_eq!(
        fingerprint(&legacy),
        sidecar.fnv1a64,
        "wrong axis, order or sources"
    );
    legacy
}
