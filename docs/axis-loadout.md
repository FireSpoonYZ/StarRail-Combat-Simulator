# 精确建局：练度与装备（4.8.0）

从仓库根目录运行。已有固定 `dde48a7` 的战斗子集时可跳过准备步骤；默认路径 `target/tbg-480`，也可设 `HSR_AXIS_DATA` 指向同版目录。

```sh
bash scripts/prepare-axis480.sh
mise x rust@1.99.1 -- cargo run --offline --locked -p hsr_kernel --example axis480
RUST_MIN_STACK=33554432 mise x rust@1.99.1 -- cargo test --offline --locked -p hsr_kernel --test axis_loadout -- --include-ignored --test-threads=1
```

`axis480` 用[正式满练输入](../crates/hsr_kernel/examples/axis480-peak-12-extreme-max.json)与种子 71、99 打印入场后的 `setup` 和首个边界。原始 JSON 无须补字段。[缺省输入](../crates/hsr_kernel/examples/axis480-peak-12-extreme.json)不自动加秘技或满级训练。

## `avatars[]` 怎么填

- `level` 与 `lightConeLevel` 独立查 `AvatarPromotionConfig` 和 `EquipmentPromotionConfig`。只有一档能覆盖等级时可省 `promotion` / `lightConePromotion`；20、30、40、50、60、70 级须分别写明是突破前还是突破后。例如 70 级可填 5 或 6，20 级可填 0 或 1。星魂 `rank` 从 0 起，叠影 `lightConeRank` 从 1 起，分别受对应模板 `MaxRank` 限制。
- 根字段 `training: "maxAvailable"` 在**当前**等级和突破上限内逐点训练；不能同时传 `skillTree` 或把任一成员的 `applyTraceStatBonuses` 设为 `false`。省略 `training` 和该成员的 `skillTree` 时，可用点取 1 级，禁用属性加成则属性点取 0。`PrePoint` 仍须满足。
- `skillTree` 是**完整选择**，键为该角色 `AvatarSkillTreeConfig.PointID`，值为训练等级（不是含星魂的技能等级）。`{}` 只开 `DefaultUnlock` 点至 1 级；可选点未列即为 0。每级须满足 `AvatarPromotionLimit`、`AvatarLevelLimit` 和前置关系。未知点、重复键、关闭默认点、越级、缺前置或明确启用已禁的属性点均拒绝。请直接反序列化为 `BattleInput`；若调用者先解析到普通 JSON 对象，重复键可能已丢失。

例如复制缺省输入后，仅替换 `avatars[0]` 的下列字段，其余字段不变：

```json
{
  "level": 70, "promotion": 6, "rank": 3,
  "lightConeLevel": 20, "lightConePromotion": 0,
  "skillTree": {"1506002": 3, "1506420": 4, "1506201": 1, "1506202": 1}
}
```

`BuildSummary.members[0].skillTree` 保留实际训练等级和所有 0 级点。`skillLevels` 则先按 `LevelUpSkillID` 关联多技能，再由内核叠加 `AvatarRankConfig.SkillAddLevelList` 与入场效果。此例 E3 后 150602 为 5，150620 和 150621 均为 5；150629（SkillAha）不属于欢愉技训练点，本队由入场效果从 1 提至 2。不开大行迹时，其额外被动不挂载、对应 `SkillTreeParam` 归零，`BySkillPointActivated` 也按未开处理。未绑定至角色 `SkillList` 的升级项（含尚未接入此入口的忆灵技能）会报错，不靠猜测补级。

## 换装和重复模板

- 光锥白值按突破行及等级计算，异命途保留白值但 `lightConeSkillActive=false`，不应用锥被动和叠影属性。遗器逐件按 `id` 的部位与词条组查表；`subs[].count` 为该副词条出现次数，`steps` 为各次档位之和，不是单次档位或总数值。套装按同一持有人实际件数触发。`relicItems` 返回原始件，`relicSets` 为触发项。同模板不表示同一件。七种静态元素增伤（含非风角色穿戴 110 风套等异元素词条，`Lightning` 对应 `ThunderAddedRatio`）均按元素独立保留，仅在命中同元素伤害时生效；未知属性仍拒绝。
- 有真实实例标识时传角色的 `lightConeInstanceId`、每件遗器的 `instanceId`（非空字符串、无首尾空白，光锥与遗器分开校验）。它们只用于[占用核对](axis-modes.md)，不参与属性计算；没有就省略，不用模板 ID 或槽位伪造。校验战斗配置不等于验证账号持有、材料或低星遗器的掉落来源。

## 同一数据源批量重开

`BattleInput::build_with_summary` 返回 `Result<(TurnSimulator, BuildSummary), String>`。传同一 `GameDataLoader` 可复用数据，不能拿前一局的世界换面板。下面逐项保留错误，不因某一项非法漏掉其他输入：

```rust
let results: Vec<_> = configs.iter()
    .map(|cfg| cfg.build_with_summary(&mut loader, seed))
    .collect();
```

需要按窗口交互时，改用 [`Session::new(cfg, &mut loader, seed)`](axis-replay.md)。用于试装的不同练度不改写正式夹具，也不代表原固定轴验证结果。

[建局回归](../crates/hsr_kernel/tests/axis_loadout.rs)用同一[八步轴](../crates/hsr_kernel/tests/fixtures/axis480-peak-confirm-8.json)和种子 71：只调 1506 为 70 级突破 5 时，八步仍全部匹配；全队角色、光锥都调到 1 级后，第二步实际轮到 1503（槽位 3，`spawn=4`）而不是 1511，返回 `WrongAnchor`，不改靶或跳步。另在 1 级把 `initialEnergyRatio` 设成 0.125，普通初能按 `AvatarConfig.SPNeed` 得到 20 和 22.5；特殊池从零按入场规则结算，并非满练初能的固定拷贝。
