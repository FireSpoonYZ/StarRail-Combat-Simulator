//! Opt-in measurement of live forks, not sequential replays. Run alone; see docs/axis-replay.md.

use hsr_data::{AbilityIndex, GameDataLoader};
use hsr_kernel::axis::session::{advance_batch, Boundary, Session, Step};
use hsr_kernel::axis::BattleInput;
use hsr_kernel::priority_table::ActionKind;
use hsr_kernel::simulator::strict::Command;
use std::{path::PathBuf, time::Instant};

mod common;
use common::private_bytes;

#[test]
#[ignore = "requires fixed 4.8.0 tables; process-private memory is measured only on Windows"]
fn retained_session_batch() {
    let data = std::env::var_os("HSR_AXIS_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tbg-480"));
    let index = AbilityIndex::load_with_cache(&data, None).unwrap();
    let mut loader = GameDataLoader::with_ability_index(data, index.into());
    let config: BattleInput =
        serde_json::from_str(include_str!("../examples/axis480-peak-12-extreme-max.json")).unwrap();
    let mut root = Session::new(&config, &mut loader, 71).unwrap();
    let Boundary::Decision(d) = root.advance() else {
        panic!("expected a decision")
    };
    let command = d.legal.iter().find(|c| matches!(c, Command::Cast { kind: ActionKind::Basic, targets, .. } if targets == &["Monster_503501202"])).unwrap().clone();
    let step = Step {
        anchor: d.anchor,
        command,
    };
    let baseline = private_bytes();
    println!("root_private_bytes={baseline:?} step={step:?}");
    for retained in [8, 32, 128] {
        let t = Instant::now();
        let mut worlds = root.fork_batch(retained).collect::<Vec<_>>();
        let fork = t.elapsed();
        let forked_bytes = private_bytes();
        let t = Instant::now();
        let rows = advance_batch(worlds.iter_mut().map(|world| (world, Some(&step))));
        let advance = t.elapsed();
        let advanced_bytes = private_bytes();
        assert_eq!(rows.len(), retained);
        assert!(matches!(&rows[0], Ok(Boundary::Decision(d)) if d.anchor.actor == "UID_1511"));
        assert!(rows.iter().all(|row| row == &rows[0]));
        assert!(worlds
            .iter()
            .all(|world| world.prefix() == std::slice::from_ref(&step)));
        let t = Instant::now();
        drop((worlds, rows));
        let release = t.elapsed();
        println!("retained={retained} fork={fork:?} advance={advance:?} release={release:?} forked_private_bytes={forked_bytes:?} advanced_private_bytes={advanced_bytes:?}");
    }
}
