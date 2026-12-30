# 排轴内核：原生胜败、成绩与跨路记录（4.8.0）

数据版本：`DimbreathBot/TurnBasedGameData@dde48a7383175f4f12782d145f57c3054d3a5c93`。下文的 `ExcelOutput`、`Config`、`TextMap` 均相对此版本。正式第 12 期王棋输入见 [`axis480-peak-12-extreme-max.json`](../crates/hsr_kernel/examples/axis480-peak-12-extreme-max.json)。操作轴、随机控制与复核接口另见 [axis-replay.md](axis-replay.md)。

## 先看什么结果

- `Session::new` 经 `BattleInput::build_with_judge` 把同一份关卡、规则和历史绑定到世界与 `ModeJudge`。直接调用内核时使用这一对对象，不要拿新挑的判定器套旧世界。
- `session.snapshot().mode_progress` 是只读 `Result<ModeProgress, String>`；`Ok` 表示能读进度，不表示已通关。`ModeProgress::Peak` 和 `::MemoryOfChaos` 报剩余轮及阵亡，前者另报目标完成轮数，后者另报每波消耗。`::ApocalypticShadow` 报时钟、取整前后余量、当前行动值分和可证的 HP 表达式。时间推进不由查询触发。
- `Session::advance()` 的 `Boundary::Terminal(ModeScore)` 才是本场原生结果。`outcome()` / `reason()` 对应本场胜败和触发依据；`ModeScore::Challenge` 下，`node` 是本路，`floor` 才是整层。`Win` 不代表目标全达成，也不代表整层已通。
- 成绩中的 `null` 表示缺证或该模式不适用，不是 `0`、`false` 或空记录。`targets[]` 的 `threshold`、`actual`、`met` 分别是门槛、事实和是否达成。能证明胜负但不能证明星级时，保留胜负和已知明细，星级留空。`snapshot()` 和复核 `Summary` 的 `history_gap` 另列跨路缺口；无缺口才省略该字段。

### 终局门槛

`Config/Level/StageCommonTemplate.json:664–704,1113–1300` 区分普通清场、无限波刷新、结束回合与写入结果。`stage::modes` 识别 `Stage_WriteLocalWin/Lose`、末日关卡配置的 `Level_SpecialWin/Lose` 及下列模式时限。时限和胜利信号冲突、手动退出、模式时钟不符或 VM 未实现时，报缺口而不猜胜败。

若调度只报告 `SideEnded`，不能直接当清场。必须先排除未决行动、插入、攻击、濒死与死亡收尾。全灭要看到我方正式角色的已派发死亡事件；胜利还要求我方仍有在场存活角色、已结束当前回合、无后续波或无限补位、末波表定怪物均有最终阶段死亡证据，场上敌方及部件亦已完成死亡。同名怪按出现次数核对。血条清零、暂离、变身、锁血、濒死和待复活不是这些证据。此路径是对已核实模板条件的判断，**不是**声称通用关卡图已完整执行。

`maxTurns` 只防运行过长；决策处命令不足、错锚、非法、保护截断、机制未知与真实失败分别报告。不能用某个 AV（包括王棋 500 AV）、总伤害或“无可选目标”替代模式判据。

## 异相仲裁：第 12 期

`endgame.mode = ANOMALY_ARBITRATION`。按 `stageId` 解析 `ChallengePeakGroupConfig`、`ChallengePeakConfig` 和 `ChallengePeakBossConfig`，核对难度、关卡强化顺序、`StageInfiniteGroup`、倒计时事件及插件；普通和绝境的怪物 ID 都是 `503501202`，不能据此选难度。

| `tier` | `stageId` | 事件 / 轮限 / 狂暴窗 | 目标（均要求胜利） |
|---|---|---|---|
| `knight` | `30512011`、`30512012`、`30512013` | `30502` / 7 / 4 | 3001 ≤4 轮、3002 ≤2 轮、3000 无人无法战斗 |
| `king` | `30512021`，100 级、精英组 369 | `30503` / 7 / 4 | 3003/3004/3005 分别 ≤6/4/2 轮 |
| `extreme` | `30512022`，120 级、精英组 169 | `30504` / 3 / 0 | 3007 ≤2 轮；`hard_target` 单列，不折算普通王棋星 |

骑士无插件。两种王棋从 `3033096`、`3033060`、`3033066` 中选一个 `selectedBuffId`；绝境输入的 `tagBuffIds` 是 `[3033094,3033052,3033072]`，不能以插件替换。各关独立计轮，首轮加长，换波不重置。

**时限和目标是两个事件。** `Config/ConfigAbility/BattleEventAbility_ChallengePeakBattle.json:29258–29274,29705–29754` 的首波 `SetLevelChallengeTurnLimit(Lose)` 与指定倒计时实体 `OnPhase1 → LevelChallengeTurnAcc` 决定时限，`PeakScore.cycles` 是实际消耗。`BattleTargetConfig` 对应的 `BattleTarget_TurnLimit_PeakBattle_*` 在 `OnListenTurnEnd` 检查 `CurrentTurnOwnerEntity` 的 `BattleVersusBarWarningEvent`，才给目标加一（例如 3007 见 `:30513–30580`）。按事件 ID 和回合去重；开局 ready、回合尚未结束或缺少真实回调时，`target_turns`/轮数目标的 `actual` 不从时限计数补齐。超时可先判败，胜利条件已不成立，`met=false`。3000 按 `BattleEvent/Heliobus_Level_Ability.json:3568–3669` 的我方正式角色 `OnListenCharacterDie` 记录，排除战斗事件、忆灵及变身目标；同一次倒下只记一次，复活后再倒可再记。

`activeKnights` 接收当前**同时生效**的 `PeakScore`。校验同一期的实际关卡、目标、胜负与星数，不合并同一骑士不同次挑战的星；缺关或目标未决时 `active_knight_stars=null`。绝境直胜视同三骑士各 3 星，记作 `credited_knight_stars=9`，既不虚构骑士记录，也不证明王棋普通星级。历史最佳使用 `ModeJudge::best_knight_stars(&mut loader, snapshots: &[Vec<PeakScore>])`：每个内层数组代表同一时刻全部有效的骑士成绩，逐个核验同一期的实际关卡、时限、目标、星级与占用，再比较完整快照的总星。例如 `[3,2,1]`、`[1,3,3]` 和重置后的两关记录得到 `Some(7)`，不是 9；只有不完整记录时返回 `None`。重置当前记录不等于抹去最佳或撤销已生效的削弱。内核不持久化账号最佳战绩，不从缺史推测解锁。依据：`TextMapCHS` 键 `7795447035405450900`、`11300734569765157571`、`4429088892318770032`、`4060858115664570856`、`2308537234688475763`。

## 混沌回忆与末日幻影

以下是**替换字段**，其余建局字段仍须提供。`groupId` 和 `tierce` 必填；同一末日 StageID 可能在 3023、3024 两期复用。常规双路与星启三路共享账号三星挑战记录，但**不能混用单路成绩**：星启第三路必须同时汇总星启的前两路，本次裁决不推导账号最高纪录。`challengeHistory` 接收其他节点的 `NodeScore`，不是 `ChallengeScore` 或 `floor`。请原样传入本次实际 `score.node` 的序列化结果，不要手写汇总分；外层配置为 camelCase，记录字段按返回的 snake_case。不与仲裁的 `activeKnights` 混用。

```json
{"stageId":30128011,"endgame":{"mode":"MEMORY_OF_CHAOS","groupId":1038,"tierce":false}}
```

```json
{"stageId":420601,"endgame":{"mode":"APOCALYPTIC_SHADOW","groupId":3024,"tierce":false,"selectedBuffId":3111092}}
```

### 混沌回忆

- `ChallengeGroupConfig`、`ChallengeMazeConfig`、`ChallengeMazeTierce`、`ChallengeTargetConfig` 绑定期号、楼层、节点和目标。例：1038 的第 12 层为 `30128121/2`，星启增加 `30128123`，环境 `3030151`、事件 `30151`；时限分别 30/45 轮。无可选插件。
- `StageCommonTemplate.json:207–237` 加载默认 `BattleEventAbility_ChallengeTurnLimit`，`Config/ConfigGlobalModifier/GlobalModifier_Common_Specific.json:8797–8960` 的倒计时实际执行 `LevelChallengeTurnAcc`。`wave_turns` 逐波记账，换波行动条重排不清空已用轮；下路初值 = 整层预算 − 前路各波消耗。缺前路、前路未胜、重复/错期/错层/错模式、波数不符或已耗尽时拒绝建局，不补满轮。
- `avatar_deaths` 是已发生的阵亡序列，`incapacitated` 是结算时仍确认无法战斗的角色；复活等导致口径不一致时，不擅自判定目标的人数。253、603 的 `ChallengeTargetParam1` 缺失，同版 `endgame-schedules.json` 对应 `param1` 也为空。`TextMapCHS:32348` / `TextMapEN:1718` 键 `15997122175768211822` 明确为“无法战斗角色不超过 N 名”。**不用猜 N：全路胜利且从未阵亡时，0 名一定满足非负人数门槛**，即 `threshold=null, actual=0, met=true`。真实阵亡 1 人则报实数，若门槛不明，是否满足仍未知。复活使阵亡事件数和结算人数不同时，只在两种口径结论相同时判定；不确定项不覆盖另外两个轮数目标。星启棱彩星要求 3 星且余轮至少 33（`TextMapCHS` 键 `9326850012892598439`）。

### 末日幻影

- `ChallengeBoss{GroupConfig,MazeConfig,MazeTierce,GroupExtra,TargetConfig}` 绑定环境、分路插件与目标。例：3024 难度 4 的 `420594/420604`，星启增加 `420614`。每路独立计时，可以单路重打；缺其他节点仍返回本场结果，`floor=null`。全节点已知才检查通关并合计可证分数。常规分数目标 4000/5200/6600；星启棱彩星要求通关且至少 10200 分（`TextMapCHS` 键 `7039255158974959772`）。
- `ScoringGroup` 902、`ScoringConfig` 和 `ConstValueChallengeCommon` 对应 `Config/ConfigAbility/BattleEvent/StrongChallenge_Scoring_Ability.json`。90005 `:936–1101` 的动态初值 `MaxDelaySlice=RemainDelaySlice=2000` 来自同版冻结原片 `actions.raw.jsonl:7714`，`k=3880`、offset `14131090`，ZigZag 键 `237991194/2344327005` 对应 `118995597/-1172163503`。文件 SHA-256 `b9cf05165974c25b9351442ad735f229fef5cebdd9c4883f92e2ad285da8530e`。仅作静态数值依据；运行时校验公开配置的键、公式和回调，不依赖该文件。
- `OnListenGlobalActionDelayChanged` 取 `ParamValue2`：`remaining_raw = 2000 − GlobalActionDelay × 10`，`remaining = max(0, floor(remaining_raw))`。先减后向下取整，不是对已耗 AV 取整。余量为零触发 `TimeLimit`，在下一个行动前停。90005 按 `remaining / 2000 × 2000`，非胜离场归零；快照的 `delay_points` 为离场覆盖前值。内核运算用 `f64`，不宣称与客户端定点数在所有整数边界逐位一致。
- 胜利记满额 HP 分 2000，再加行动值分。未胜只计 HP；90004 `:600–832` 普通分支写入前为 `(当前首领总血量 − 剩余血量) / (全波首领总血量 + 召唤计入量 − 排除量) × 2000`。仅在可识别的单波单普通首领、阶段与剩余血量完整且没有未结伤害时返回原始表达式；快照 `hp_raw_if_ended` 不是已写入的分数。多首领、仆从、特殊标记或计血项未证时不推导原始值。图中省略 `ModifyFunction` 且未证明最终整数化；未胜即使中间值刚好是整数，也不据此填 `hp_points`、`total` 或整层分数。

## 队伍与装备占用

`BattleInput::build_with_judge` 调用 `ModeJudge::validate_lineup`，实际使用的角色和装备身份随 `NodeScore` / `PeakScore` 返回。`avatar_ids` 按本场站位存原始角色 ID；`relic_count` 是实际总件数。`light_cone_instance_ids`、`relic_instance_ids` 只保存有身份的实例，空数组省略。直接使用低层判定器而未校验编队时，不给跨路汇总。来源：`TextMapCHS` 键 `7795447035405450900`、`12697321424460418143`、`4152160454965757369`、`7039255158974959772`、`9326850012892598439`。

- 本队、同层不同节点、同时生效的不同骑士之间不得重复使用角色或同类装备实例。按 `AvatarConfig` 和 `MultiplePathAvatarConfig.BaseAvatarID` 比对：8001–8010 共用 8001，1001/1224 共用 1001；不按名字合并 1413、1002/1213、1006/1506 等独立角色。重打同一骑士保留原成员，可换命途、重配不冲突的装备。重新编队或占用其他队装备时，调用方先撤下对应失效的记录；内核拒绝相互矛盾的有效记录，不自动丢弃。王棋队伍只检查本队，允许复用骑士角色和装备。
- 在[建局输入](axis-loadout.md)的角色上可给 `lightConeInstanceId`，每件遗器可给 `instanceId`。两者各自使用非空、不带首尾空白的原始字符串，分开判重。模板 ID 相同不等于装备相同。缺少任一实例身份或旧史没有遗器总件数时，`history_gap` 含 `equipment occupancy unverified`，**不抹去**其余证据充分的成绩；明确冲突则在任何操作前拒绝。
- 历史缺 `avatar_ids` 但不影响时钟时，可继续模拟单路，`history_gap` 含 `missing avatar_ids`，不给整层或当前骑士总星。缺混沌前路轮数等无法正确开局的资料仍拒绝。记录与原生胜败依据、目标、阵亡 ID 或终态互相矛盾也拒绝。
- 上层须提供同一账号的实际有效记录。末日单路重打需要原命途与原装备，重新编队后须重新挑战；本接口只接其他节点，未持有被重打节点的首次存档，不能验证这部分历史或账号解锁。能核对传入的明确身份与冲突，不鉴定记录的真实性，也不在无证时拼接跨次最佳。

## 复现及证据范围

使用上面的固定数据，工作区根执行（缺省 `target/tbg-480`；也可设 `HSR_AXIS_DATA` 指向同一数据）：

```sh
RUST_MIN_STACK=16777216 mise x rust@1.99.1 -- cargo test --offline --locked -p hsr_data -p hsr_kernel --lib -- modes::tests rules_ challenge_tests --include-ignored
RUST_MIN_STACK=33554432 mise x rust@1.99.1 -- cargo test --offline --locked -p hsr_kernel --test axis_modes -- --ignored --nocapture
```

第一条含表绑定与[构造的历史边界测试](../crates/hsr_kernel/src/stage/modes/tests/history.rs)，实测星启混沌余 33/32、末日总分 10200/10199 的棱彩分界、装备与骑士快照；注入式结算不等于真实通关。第二条 [`axis_modes.rs`](../crates/hsr_kernel/tests/axis_modes.rs) 从正式满练输入派生下列场景（槽位从 0 开始，未标种子处均为 3301）。菜单只选合法的等待或首个普攻，混沌新上路首步例外。终局用相同命令从头自然重放，比较判定、模式进度及随机游标。下表是开发回归，**不是实机、独立留出胜率或绝境王棋通关证据**。

| 场景 | 已接收操作 | 本次观察 |
|---|---:|---|
| 骑士 30512012，原四人 | 382 | `30502` 在首波完成 4 次、第二波完成 2 次 `TurnEnd`；第七次时限先到，`cycles=7`，目标轮数未知，实际败北，未用到 `maxTurns=140` |
| 混沌 1038/5701，30128011，原槽 2、3 无秘技，虚照首步战技给真珠 | 60 | 胜，`wave_turns=[0,1]`，无阵亡；本次 `score.node` 经 JSON 往返给下路 |
| 30128012，原槽 0、1，秘技 1→0、0 开战 | 7 | 继承 29 轮，胜，`[0,0]`；整层余 29，251/252 满足，253 无人阵亡必满足，本次 3 星，装备实例占用未核实 |
| 同下路，撤去上路记录的身份字段 | 7 | 同一单路成绩和时钟，`floor=null`；另测重复使用上路 1511/1503 时建局拒绝，前缀为空 |
| 末日 3024/420601，3111092，原四人 | 33 | 胜，`GlobalActionDelay=11.385987834072`，`2000+1886=3886`；无前路，整层未知 |
| 同末日节点，仅原槽 3 无秘技，种子 99 | 36 | 怒噪两次均抵抗，t125 a197 时限归零，原生 `TimeLimit` 败；HP 原始表达式约 `123.027891095`，不报整数及总分 |

**同关的其他操作、其他种子不能合并算成绩。**

- 混沌上路两条旧路线首步均普攻，槽 2、3 收 22 步，槽 0、1 收 7 步。`Monster_W1_Soldier01_03_AI.json:47–81` 的「鼓舞」经过实际过滤仍有 3 个友方候选（`Monster_1013010`、`Monster_1012021_1`、`Monster_1012021_2`）。4.8 `SelectAISkillTarget` 去重追加，普通 `UseSkill` 选择时才在该池等概率抽 1 个，不按仇恨。两处现均在 `EnemyTarget` 抽前分叉，三个强制分支分别给对应实体挂鼓舞；自然恢复与无控冷重放同到下一合法菜单。未证强制改靶、复杂配置或过滤为空仍报缺口。先前 108 步胜、56 步败不是现版成绩。
- [虚照首步战技的旧 71 步](../crates/hsr_kernel/tests/fixtures/axis480-moc-5701-node1.json)在引入真实嘲讽抽取后收 54 步。t14 a27 的两次施加（概率 0.286、约 0.117603）都被抵抗，但实际消耗两次抽取。第 55 步 t20 a37 期望 `Monster_1013010 BeforeAction`，实际 `UID_1511 Primary`，`WrongAnchor`。上表新 60 步是另一次实走的记录，与旧轴恰有相同前 54 步，再接[新 6 步](../crates/hsr_kernel/tests/fixtures/axis480-moc-5701-node1-tail.json)。下路仅取[原件](../crates/hsr_kernel/tests/fixtures/axis480-moc-5701-node2.json)的 `steps`，不导入其中旧上路历史。
- [末日单真珠 36 步](../crates/hsr_kernel/tests/fixtures/axis480-shadow-420601-timeout.json)的旧录制种子 3301 在首次决策前、71 在第 2 步后就触发怒噪。`Monster_W2_Xuanlu_01_Ability.json:329–353` 施加 `MCommon_CTRL_Crazy`，此时强制技能与随机选靶规则未证，均为 `Unknown`。种子 99 按当时的合法菜单另录，七个原坐标及命令恰好相同；它的超时不代表旧录制或独立验证。`Monster_W2_Xuanlu_00_AI_IF.json:56–97,139–180` 用 `ByAny` 表示 1 或 3、2 或 5，不是固定 1、2；实走 t12 的 3→4、t18 的 5→6 依次执行 `Skill05→07`、`Skill06→09`。

旧混沌 71 步与旧末日 36 步只用 `diagnose_legacy_axis` 定位首停，`legacy_diagnostic=true`。正式重建用原命令和**录制时**的来源，绝不从被复核的世界生成来源。`tests/fixtures/` 中对应的无尾换行副件 SHA-256 如下：

| 录制样例 | 仅来源副件 | SHA-256 |
|---|---|---|
| 混沌上路 60 步，3301 | [node1](../crates/hsr_kernel/tests/fixtures/axis480-moc-5701-node1-sources.json) | `bb6f5946a326610a0a6b4d5a9de1f1b49c1bda754b5b857d8f84b8b760a5d589` |
| 混沌下路 7 步，3301 | [node2](../crates/hsr_kernel/tests/fixtures/axis480-moc-5701-node2-sources.json) | `882b293f8913fa51733b9fedd865a859d926e0aa07c2dc8781f89894cc8cc958` |
| 末日单真珠 36 步，99 | [timeout-99](../crates/hsr_kernel/tests/fixtures/axis480-shadow-420601-timeout-99-sources.json) | `759cb76ce76cd94a909cb71b1160e4ed070d844f23a62b657531c33bea9bac9b` |
