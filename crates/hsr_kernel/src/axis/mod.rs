//! Strict data-backed battle inputs for fixed-axis execution.
mod loadout;
pub mod pool;
pub mod session;
mod setup;

pub use loadout::{Avatar, Relic, Roll};
pub(crate) use setup::PreparedBattle;
pub use setup::{
    BattleInput, BuildSummary, ChallengeOptions, Endgame, MemberSummary, PeakOptions, PreBattle,
    Tier, Training,
};
