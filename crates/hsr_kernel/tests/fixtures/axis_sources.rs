// Load only recording-time sources. Never derive them from a replay under test.
include!("axis_source_bind.rs");

fn steps(json: &str) -> Vec<Step> {
    serde_json::from_str(json).unwrap()
}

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
