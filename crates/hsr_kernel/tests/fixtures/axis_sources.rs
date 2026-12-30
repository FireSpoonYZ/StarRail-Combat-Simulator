// Load only recording-time sources. Never derive them from a replay under test.
include!("axis_source_bind.rs");

fn steps(json: &str) -> Vec<Step> {
    serde_json::from_str(json).unwrap()
}

/// Seed 71, with enemy lock-on draws. Sources were recorded at submission time.
pub fn peak_current_verdict() -> Vec<Step> {
    steps(include_str!("axis480-peak-verdict-437.json"))
}

/// Historical 431-step recording, before group and single-candidate target draws.
pub fn peak_verdict() -> Vec<Step> {
    let mut axis = steps(include_str!("axis480-peak-confirm-8.json"));
    axis.extend(steps(include_str!("axis480-peak-phases-tail.json")));
    axis.extend(steps(include_str!("axis480-peak-verdict-tail.json")));
    bind(axis, include_str!("axis480-peak-verdict-sources.json"))
}

pub fn peak_timeout() -> Vec<Step> {
    let mut axis = steps(include_str!("axis480-peak-cup-14.json"));
    axis.extend(steps(include_str!("axis480-peak-timeout-tail.json")));
    bind(axis, include_str!("axis480-peak-timeout-sources.json"))
}

/// Mixed crit rates on entry and at the wave change, derived from the fully trained lineup.
pub fn moc_30128041(mut config: hsr_kernel::axis::BattleInput) -> hsr_kernel::axis::BattleInput {
    use hsr_kernel::axis::{ChallengeOptions, Endgame};
    config.stage_id = 30128041;
    config.endgame = Endgame::MemoryOfChaos(ChallengeOptions {
        group_id: 1038,
        tierce: false,
        selected_buff_id: None,
    });
    config.initial_bp = 2;
    config.avatars[0].light_cone_id = 23053;
    config.avatars[1].light_cone_id = 23057;
    config.avatars[1].light_cone_rank = 2;
    config.avatars[1].rank = 1;
    for (slot, piece, counts) in [(1, 4, [1, 1, 1, 5]), (2, 0, [1, 1, 2, 4])] {
        let subs = &mut config.avatars[slot].relics[piece].subs;
        for (roll, count) in subs.iter_mut().zip(counts) {
            roll.count = count;
            roll.steps = count;
        }
    }
    config
}

pub fn moc_upper() -> Vec<Step> {
    let mut axis = steps(include_str!("axis480-moc-5701-node1.json"));
    axis.truncate(54);
    axis.extend(steps(include_str!("axis480-moc-5701-node1-tail.json")));
    bind(axis, include_str!("axis480-moc-5701-node1-sources.json"))
}

pub fn moc_lower() -> Vec<Step> {
    #[derive(Deserialize)]
    struct Lower {
        steps: Vec<Step>,
    }
    let lower: Lower = serde_json::from_str(include_str!("axis480-moc-5701-node2.json")).unwrap();
    bind(
        lower.steps,
        include_str!("axis480-moc-5701-node2-sources.json"),
    )
}
