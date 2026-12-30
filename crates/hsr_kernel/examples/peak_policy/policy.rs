//! One logit per offered command. Only public, pre-action information may enter this file.
use hsr_kernel::{
    axis::session::{PlayerUnit, PlayerView},
    priority_table::ActionKind,
    simulator::strict::{Command, Window},
};
use serde::{Deserialize, Serialize};

const TEAM: [&str; 4] = ["UID_1506", "UID_1501", "UID_1511", "UID_1503"];
pub const BOSS: &str = "Monster_503501202";
const WINDOWS: [Window; 9] = [
    Window::Opening,
    Window::BeforeAction,
    Window::BetweenEnemyActions,
    Window::Primary,
    Window::Insert,
    Window::Continuous,
    Window::Confirm,
    Window::AfterAction,
    Window::AfterTurn,
];

fn identity(actor: &str) -> usize {
    TEAM.iter().position(|&a| a == actor).unwrap_or(4)
}

fn button(c: &Command) -> usize {
    match c {
        Command::Wait => 0,
        Command::Confirm => 1,
        Command::Cast { actor, kind, .. } => {
            let slot = match kind {
                ActionKind::Basic => 0,
                ActionKind::Skill => 1,
                ActionKind::Ultimate => 2,
                _ => panic!("unsupported player button: {kind:?}"),
            };
            2 + 3 * identity(actor) + slot
        }
    }
}

fn one_hot(x: &mut Vec<f32>, n: usize, k: usize) {
    x.extend((0..n).map(|i| f32::from(i == k)));
}

fn ratio(a: f64, b: f64) -> f32 {
    if b > 0.0 {
        (a / b) as f32
    } else {
        0.0
    }
}

fn marker(u: &PlayerUnit, id: u32) -> f32 {
    u.markers
        .iter()
        .find(|m| m.status_id == id)
        .map_or(0.0, |m| m.layer as f32)
}

fn state(v: &PlayerView) -> Vec<f32> {
    let mut x = vec![
        v.bp as f32 / 8.,
        v.max_bp as f32 / 8.,
        v.elation_points as f32 / 100.,
        v.av as f32 / 500.,
        v.countdown_remaining_av.unwrap_or(-1.) as f32 / 150.,
        v.elation_remaining_av.unwrap_or(-1.) as f32 / 150.,
        f32::from(v.in_elation_time),
        v.units.iter().filter(|u| u.is_enemy).count() as f32 / 5.,
    ];
    x.extend(WINDOWS.map(|w| f32::from(v.anchor.window == w)));
    one_hot(&mut x, 5, identity(v.anchor.actor));
    let mut available = [0.; 17];
    for c in v.legal {
        available[button(c)] = 1.;
    }
    x.extend(available);
    one_hot(
        &mut x,
        17,
        v.prefix.last().map_or(17, |p| button(p.command)),
    );
    for ally in TEAM {
        if let Some(u) = v.units.iter().find(|u| u.name == ally) {
            x.extend([
                1.,
                ratio(u.hp, u.max_hp),
                ratio(u.shield, u.max_hp),
                ratio(u.energy.unwrap_or(0.), u.max_energy.unwrap_or(0.)),
                u.remaining_av.unwrap_or(-1.) as f32 / 150.,
                u.boost_points.unwrap_or(0.) as f32 / 8.,
                marker(u, 250350102),
                marker(u, 10015032),
                marker(u, 10015061),
                marker(u, 10015111),
            ]);
        } else {
            x.extend([0.; 10]);
        }
    }
    let boss = v.units.iter().find(|u| u.name == BOSS);
    one_hot(&mut x, 4, boss.and_then(|u| u.phase).unwrap_or(0) as usize);
    x.extend(boss.map_or([0.; 4], |u| {
        [
            ratio(u.hp, u.max_hp),
            ratio(u.toughness.unwrap_or(0.), u.max_toughness.unwrap_or(0.)),
            u.remaining_av.unwrap_or(-1.) as f32 / 150.,
            marker(u, 66000084) / 20.,
        ]
    }));
    x
}

fn candidate(v: &PlayerView, c: &Command) -> Vec<f32> {
    let mut x = Vec::new();
    one_hot(&mut x, 17, button(c));
    let (skill, targets) = match c {
        Command::Cast {
            skill_key, targets, ..
        } => (skill_key.as_str(), targets.as_slice()),
        _ => ("", &[][..]),
    };
    x.extend(
        ["Skill01", "Skill02", "Skill03", "Skill11", "Skill21"].map(|s| f32::from(s == skill)),
    );
    // A group cast is a single choice. Never encode the concealed identity of a cup.
    let target = match targets {
        [t] => t.as_str(),
        _ => "",
    };
    one_hot(&mut x, 4, identity(target));
    let enemy_slot = v
        .units
        .iter()
        .filter(|u| u.is_enemy)
        .position(|u| u.name == target);
    one_hot(&mut x, 5, enemy_slot.unwrap_or(5));
    x.extend([f32::from(target == BOSS), f32::from(targets.len() > 1)]);
    x.extend(
        v.units
            .iter()
            .find(|u| u.name == target)
            .map_or([0.; 3], |u| {
                [
                    ratio(u.hp, u.max_hp),
                    ratio(u.energy.unwrap_or(0.), u.max_energy.unwrap_or(0.)),
                    ratio(u.toughness.unwrap_or(0.), u.max_toughness.unwrap_or(0.)),
                ]
            }),
    );
    x
}

#[derive(Serialize)]
pub struct Menu {
    pub state: Vec<f32>,
    pub actions: Vec<Vec<f32>>,
}

impl Menu {
    pub fn from(v: &PlayerView) -> Self {
        Self {
            state: state(v),
            actions: v.legal.iter().map(|c| candidate(v, c)).collect(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Network {
    pub version: u32,
    layers: Vec<Layer>,
}

#[derive(Deserialize)]
struct Layer {
    weight: Vec<Vec<f32>>,
    bias: Vec<f32>,
}

impl Network {
    pub fn load(path: &str) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let net: Self = serde_json::from_slice(&std::fs::read(path)?)?;
        let mut n = 104 + 36;
        if net.version != 1 || net.layers.is_empty() {
            return Err("unsupported policy".into());
        }
        for layer in &net.layers {
            if layer.bias.is_empty()
                || layer.weight.len() != layer.bias.len()
                || layer
                    .weight
                    .iter()
                    .any(|w| w.len() != n || w.iter().any(|x| !x.is_finite()))
                || layer.bias.iter().any(|x| !x.is_finite())
            {
                return Err("invalid policy tensor".into());
            }
            n = layer.bias.len();
        }
        if n != 1 {
            return Err("expected one logit per candidate".into());
        }
        Ok(net)
    }

    pub fn scores(&self, menu: &Menu) -> Vec<f32> {
        menu.actions
            .iter()
            .map(|a| {
                let mut x = menu.state.clone();
                x.extend(a);
                for (i, layer) in self.layers.iter().enumerate() {
                    assert_eq!(x.len(), layer.weight[0].len());
                    x = layer
                        .weight
                        .iter()
                        .zip(&layer.bias)
                        .map(|(row, b)| {
                            let z = row.iter().zip(&x).map(|(w, v)| w * v).sum::<f32>() + b;
                            if i + 1 == self.layers.len() {
                                z
                            } else {
                                z.max(0.)
                            }
                        })
                        .collect();
                }
                assert!(x[0].is_finite());
                x[0]
            })
            .collect()
    }
}
