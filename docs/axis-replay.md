# Rust 排轴与固定轴复核

在工作区根目录运行；数据是 `dde48a7` 的 4.8.0 战斗子集，默认 `target/tbg-480`，也可用 `HSR_AXIS_DATA` 指向同一份数据。示例不写数据目录。

```sh
mise x rust@1.99.1 -- cargo run --offline --locked -p hsr_kernel --example axis_replay
mise x rust@1.99.1 -- cargo run --offline --locked -p hsr_kernel --example axis_replay -- review.json
mise x rust@1.99.1 -- cargo run --offline --locked -p hsr_kernel --example axis_replay -- --peak-431
mise x rust@1.99.1 -- cargo run --offline --locked -p hsr_kernel --example axis_replay -- --peak-431 --holdouts
```

`--peak-431` 直接运行冻结的三段原件、录制时固定的来源与正式满练配置，输出开发种子 71/99 两局的自然重建摘要；加 `--holdouts` 则只复核事先锁定的 **v2** 独立 32 局，每个种子一行。两种调用都不接受额外配置或临时改招。

无参时用正式满练配置、种子 71 和 99、空前缀各自重建，逐行输出 JSON。示例是审计工具，**面向玩家时只转发 `playerView`**，不要转发整行。它的 `anchor` 和 `prefix` 只有显示坐标，不含提交所需的来源。`review.json` 的最小复核请求：

```json
{"steps":[],"searchSeeds":[71,99],"verificationSeeds":[11,3301],"traceSeed":11}
```

用固定操作序列替换 `steps`。调用方须如实列出全部搜索种子；验证集合非空、不得重复或与搜索集合重叠。每个种子独立从头运行；`traceSeed` 可省略，指定时仅重放该验证局、核对摘要并输出快照与日志。换配置时接着传第二个文件路径，复用命令而非旧世界。示例种子只演示接口，不代表通过率样本。

## 录制新的操作轴

可信宿主调用 `session.advance()`，只对 `Boundary::Decision(offered)` 提供菜单。将该份 `offered` 与当前世界和一次性请求绑定，玩家只拿 `session.player_view()` 并返回该菜单上的选项序号。别把旧请求的序号套到新菜单。下例亦在 [`Session::submit`](../crates/hsr_kernel/src/axis/session.rs) 做编译检查：

```rust
use hsr_kernel::axis::session::{Session, Step};
use hsr_kernel::simulator::strict::{Decision, Receipt, Reject};

fn submit_index(session: &mut Session<'_>, offered: &Decision, index: usize)
    -> Result<Receipt, Reject>
{
    let command = offered.legal.get(index)
        .ok_or_else(|| Reject::Illegal("index outside offered menu".into()))?;
    session.submit(&Step { anchor: offered.anchor.clone(), command: command.clone() })
}

fn recording(session: &Session<'_>) -> serde_json::Result<String> {
    serde_json::to_string(session.prefix())
}
```

越界直接拒绝；过期、异源或不可用由原严格入口拒绝，不补招。每次提交后继续 `advance()`。选定轴后把同一份 `BattleInput` 和 `recording(&session)?` 输出的数组冻结；数组可直接作为 `review.json` 的 `steps`，不需要手工写来源副件。用库时将该数组反序列化为 `Vec<Step>`，调用 `verify_axis(&config, &mut loader, &steps, &search_seeds, &verification_seeds)`。它只拿配置与固定输入，不继承探索局、控制或玩家投影。[真实调用测试](../crates/hsr_kernel/src/axis/session/tests.rs)中 `strict_axis_fork_batch_and_replay` 包括从头建局、提交、分叉和独立复核。

`Step.anchor` 的波次、回合、实体、出生代、行动序号 `action`、窗口种类、决策序号须全部匹配，**还要匹配 `source`**。`action` 是战斗行动序号，不是玩家命令数。即使角色、按钮和来源都相同，多一次追击、少一次救援都可能改变资源或目标；略过漂移会把命令移到另一段战斗历史。v2 仍按原锚拒绝，不按相同 AV 或同名按钮重新对齐。只确认按钮的随机映射不作为预选命令；该父操作下的确认次序仍然要核。

旧轴仅可用 `diagnose_legacy_axis(&config, &mut loader, &old_steps, recording_seed)` 单局诊断。它只接受全无来源的 v1 轴，按原七字段和原命令逐步核对；`summary.legacy_diagnostic=true`，不能当独立验证。迁移只可在原录制种子核完所有步骤、查实结果后冻结真实 `session.prefix()`，不可用留出分支补来源。缺来源或混合输入在 `verify_axis` 返回 `Err`，在 `replay_axis` 返回无活局的 `Unknown`，包括未执行的尾项。

## 读取一次提交的实际结果

`session.submit(&step)` 成功表示接收了这条输入，而不是后续整套动作已经结算。`trace.prefix[i]` 与 `trace.receipts[i]` 一一对应。回执是返回时的值；遇到 `Chance` 时不要重交原招。`resolve_random` 返回的 `Some(receipt)` 和 `trace.receipts` 中原位置都更新到这次续点；自动事件返回 `None`，不会追加玩家输入。每次仍按 `advance()` 的真实边界继续，不猜下一招。

| `Receipt.phase` | `completed` | 含义 |
| --- | --- | --- |
| `Wait` | 是 | 接受等待，不施放技能、不扣费。 |
| `BeforeSkill` | 否 | 支付相关监听暂停，尚未进入请求的技能；`ability`、`executed_targets` 仍为 `None`。 |
| `InSkill` | 否 | 已进技能，尚有挂起的执行帧。 |
| `AwaitConfirm` | 是 | 本次输入帧已完成，但同一行动还要按确认。 |
| `Resolved` | 是 | 本次输入帧已结算，不代表下一窗、后续排队动作或整场战斗结束。 |

- `command` 保留请求，`Confirm` 的真实按键映射另见 `confirmation`。`ability` 和 `executed_targets` 是技能入口及实际主目标组。`Some([])` 与未进技能的 `None` 不同。后续扩散或弹射击中其他人不表示主目标被替换；看 `trace.damage` 的逐击记录、`trace.random` 的重选落点。
- `bp_spent`、`boost_spent`、`energy_spent` 分别是输入实际支付的团队战技点、额外点、能量；`*_before` / `*_after` 是前后读数，不能用净差代替毛支出。续点里的支出是同一笔，不要重复相加。`dmg_log_start..dmg_log_end` 是截至当前点、本输入连同即时监听产生的伤害半开区间，不含提交后另由 `advance()` 出队的行动。它与 `trace.turns`、`trace.auto_ultras` 引用同一份伤害，不能叠加。
- 已验证的严格玩家终结技直接支付、执行，不走另一个排队请求。菜单前被撤销的自动插入没有玩家回执；`WrongAnchor`、`Illegal` 和执行缺口也不是成功或退款凭证。没有实证的取消、退款或主目标重定向，不从血量、伤害或回执净差反推。

例如正式 71 的第 3 步银狼大招实付能量 60，结算后仍有 41，并非只付 19。第 5–8 步同属 a13，前 3 份是 `AwaitConfirm`，最后一份是 `Resolved`；各自区间 `[48,82)`、`[82,132)`、`[132,168)`、`[168,190)` 刚好分完这次行动的 `[48,190)`。打开 `pause_random_chances` 和 `pause_random_configs` 后，第 18 步依次出现 `BeforeSkill`、`InSkill`、`Resolved`，仍只有一条输入、一次 1 BP 支付。见 [check_input_receipts](../crates/hsr_kernel/src/axis/session/tests.rs)。

## 玩家观测与内部诊断

`Session::player_view()` 只在冻结的决策窗口返回 `Some(PlayerView)`。它只读同一个活局，不推进时钟、列队或抽取。自动推进中、`Chance`、终局和缺口都返回 `None`。客户端只拿投影，不拿 `Session`。原始 `decision().unavailable` 可能含条件表达式；`snapshot`、`trace`、`entity_dynamic`、`Gap`、`Chance`、复核摘要及控制记录均不属于玩家视图。

- `PlayerView.prefix` 是全部已接收输入的脱敏投影；`Session::prefix()` 才是可信宿主保存的完整轴。`legal` 直接取内核冻结的合法命令；`target_options(actor, kind, skill_key)` 每项是一整组可提交目标，群攻只有一组，不能拆为多个可自由选择的单体。目标顺序属于命令，不能重排。`Confirm` 没有选靶选项，当前映射见 `confirmation`。
- AV、BP/上限、笑点、欢愉时刻、模式进度、倒计时和欢愉事件的剩余 AV 都来自当前状态。单位按名字稳定排列，不代表队列顺序；展示在场队友及可见敌人的血量、盾、角色能量/额外点、敌方韧性/阶段和可读的剩余 AV。`None` 不是 0；模式进度不可得时只在 `snapshot().mode_progress` 查缺口。敌人是否可受某一技能选取，以 `legal` 为准。
- 标记仅给出已核 4.8.0 `AvatarStatusConfig`、`MonsterStatusConfig`、`StatusConfig` 子集的 `status_id`、层数和剩余时间，按公开值排序，不是完整客户端状态表。`250350102` 是被藏角色（`Monster_W5_Gluttony_00_Ability.json:17242–17255` 明示显示），`66000084` 是鳞甲。命中后才可能见到嘲讽 `30020010` 和怒噪 `30020029`（`GlobalModifier_Common_Specific.json:2792–2807,5096–5116`）；不能由标记替代合法菜单或猜测强制攻击。两杯身份 `250350103/104` 共用 `Game01_Unknown` 图标，原名、UID、占位标记、优先级、队列及动态值均不传。不根据未仿真的特效猜测提示或揭示时点。

`axis_review` 的 `player_view_hides_the_cup_at_both_decision_windows` 从同一探索局只改变已确认的同一抽取结果：两杯时分别检验等待后的窗口、插大后选杯前的窗口；四杯时逐窗检验第 36 至 44 步输入后。内部快照中的杯主人确实不同，同一窗口的玩家投影必须全等。该对照只检查信息隔离，不计入下列自然复核。

## 库入口

- `hsr_kernel::axis::session::Session::new(&config, &mut loader, seed)` 创建活局；`advance()` 推到边界，`decision()` 只读冻结菜单，`submit(&step)` 严格校验，返回实际 `Receipt` 或 `Reject`。命令错误不会被补招、换靶或延后。`Reject::Gap` 后再调 `advance()` 读取保存的缺口。
- 若要在**入场第一抽之前**设控制，用 `Session::new_before_entry(&config, &mut loader, seed, controls)` 或 `Session::from_prepared_before_entry(&prepared, seed, controls)`。`controls` 为 `EntryControls`；队伍与首波实体已建好，秘技、入场回调和倒计时还未结算。先登记名单、暂停或精确锁，再 `advance()`；准备失败在构造时返回，入场缺口在推进或恢复时报告。原 `new` / `from_prepared` 及其 `with_controls` 版本仍同步结算入场，返回后再开暂停不追溯以前的抽取。
- 入场和换波的装备、被动、场地 `OnAdd`、秘技 `OnStart`、角色创建和 `OnEnterBattle` 在可续任务链上支持连续 `Chance`。这时没有玩家回执，`fork()` 后 `resolve_random(&id, None)` 按当前控制放行，显式选候选则标为 `Forced`；用 `advance()` 继续，无需重放秘技或重提操作。严格换波根也保留 `OnWaveMonster`、`OnEnterBattle` 和自动技能的剩余调度与收尾。嵌套触发、多目标与时间戳并行、命中监听、伤害分摊、护盾和共享 HP 保留各自的剩余步骤。技能前后和回合调度的部分宿主事件、独立击破/死亡、销毁、属性与动态值监听等仍有同步祖先，请求暂停时报缺口，不等于零概率。见[入场测试](../crates/hsr_kernel/src/axis/session/tests.rs)和[跨波回归](../crates/hsr_kernel/tests/axis_random_resume.rs)。
- 若要核对全暴条件，非期望的入场前探索局可先 `audit_deterministic_crits()`，另开 `pause_crits(true)` 处理真实抽取。`first_zero_crit()` 单独返回首次可判暴但有效率 ≤0 的 `id`、`rate` 与下一抽 `cursor`，不消费随机；同一次归还中的后续抽取或缺口不会覆盖这条证据。有效率 ≥1 的判定不耗随机，强制结果、敌方属性源和不可判暴伤害不产生零率证据。审计本身不改变伤害、代选候选或计算整轴概率。
- `snapshot()` 借用当前资源、实体、状态、倒计时和各调度队列，不推进时钟；`mode_progress` 是原生判定器的只读进度或缺口，不等于终局分数。`trace()` 按需展开输入、回执、行动、BP、逐次伤害和随机事件。快照不是存档，恢复用 `fork()` 保留活状态。`turns` 和独立被动触发明细 `auto_ultras` 的 `dmg_log_start..dmg_log_end` 都引用同一份 `damage`，不能重复计入相邻行动。`auto_ultras` 为空时省略；每条给出 `after_action`、触发者、技能、目标和能量前后值，不占用操作或新增行动序号。
- `entity_dynamic(actor, key_hash)` 只读角色级原始计数，缺键返回 `None`，不会沿别的作用域补值。例如 `entity_dynamic("UID_1501", -473346646)` 是火花的连小计数，不是剩余奖池。
- `Trace.target_selections` 与 `Trace.random` 分列：前者记录有据的确定性选择，`cursor` 是选择发生时的抽取位置；没有对应随机抽取，不能把个人 HP/盾当概率。选择依据不足时 `Gap.unresolved_target` 保留候选和未决规则，不回填目标。
- `fork_batch(n)` 按需复制 `n` 个世界；`advance_batch` 接收 `(&mut Session, Option<&Step>)` 迭代器，逐条返回，`None` 仅推进而非等待。世界可留在调用方容器或用 `release(self)`/`drop` 释放。此接口没有预分配十万局，也没有承诺十万常驻容量。
- 探索局可用 `force_random(id, value)` 锁定一个未来事件，或 `set_random_script(rolls)` 按顺序指定抽取值；`finish_random_controls()` 检查多余脚本和未命中锁。两类控制不能混用，指定抽取结果不代表在抽取前已挂起。
- 全员模式：探索用 `Session::from_prepared_with_controls` 或 `Session::new_with_controls`，传 `EntryControls { round_robin_all: true, ..Default::default() }`，从首次入场回调起生效。活局可用 `round_robin_all_bounces(true)` 从下一次抽取开始，传 `false` 取消。只替换 `Bounce` 随机落点，每个施放者实例独立从首个合法目标开始，下一次沿候选池顺序循环；上次目标离场时优先选它后面仍合法的目标。后进场的施放者自动适用，分叉保留进度。脚本或强制弹射抽取不能与全员轮询混用。关闭不改变已发生的受控记录。
- 原名单模式：`round_robin_bounces_for(&actors)` 一次替换轮询名单，空列表关闭；原 `round_robin_bounces(Some(actor))` / `None` 仍可设置单人或关闭。各施放者从零独立计数，逐发按当次原生弹射候选池取模，分叉保留各自进度，不固定敌人数或伤害。事件 `source` 标明 `RoundRobin`，不能用作正式复核。
- `Trace.controls` 与 `Gap.controls` 另记成功设置的锁、完整脚本、轮询、暂停开关和结束控制，附调用时已接收步数、任务数、随机游标、决策锚或待决随机 ID。复现探索缺口要在原位置按序应用这些变动；`pending_random` 是当前未抽点，`remaining_random_script` 是活动脚本余量（缺字段表示无脚本，`0` 表示耗尽但尚未结束），`Gap.controlled_draws` 是已提交的非自然结果，含手选续点。锁和手选不能在同一抽重复指定。普通 `replay_axis` 只复核自然局，不还原这些设置。
- 七个开关 `pause_random_configs`、`pause_random_chances`、`pause_modifier_chances`、`pause_enemy_targets`、`pause_retargets`、`pause_bounces`、`pause_crits` 分别控制配置与范围、非确定 `ByRandomChance`、状态命中、敌方选靶、重选与洗牌、弹射和暴击。传 `true` 请求在可续执行栈上抽前停下；`advance()` 返回 `Chance` 时，可 `fork()` 后对同一 `id` 分别 `resolve_random(&id, Some(&candidate.value))`。传 `None` 交回内核抽取，原有脚本或锁若未结束仍生效。随后再用 `advance()` 取下一边界。未覆盖的执行栈报告缺口，不声称每次暴击都能暂停。
- `pause_retargets`：`Retarget.ByRandom` 缺 `MaxNumber` 时，过滤后按 4.8 逆序 Fisher–Yates 洗全池，不截断。`TargetShuffle` 使用同一算法：余 `m` 项时均匀选 `[0,m)` 的槽与 `m−1` 交换，直至只余一项。各次抽取给新的 `id` 和当时的条件概率，选齐才执行后续任务。正上限沿用旧轴逐次无放回抽取、保留余池相对顺序的约定，并非逐抽复刻客户端洗牌。例：[混沌 1038 上路 30128101](../crates/hsr_kernel/tests/axis_random_resume.rs) 无秘技、满队、种子 3301，13 步后游标 28 处四人各 1/4，游标 29 处余三人各 1/3，12 个有序分支都要选齐才挂标。自然选择 1511→1503，七开关逐抽放行 30 次与无控重建相同。
- `RandomSelectInTargetList` 也由 `pause_retargets` 控制，均匀选取**能力实例原列表**的槽，单项仍抽一次。重复实体按 `索引:实体名` 区分，当前 `AbilityTargetEntity` 随选择改变，`AbilityTargetGroup`、`ParamEntity` 和弹射轮询不跟着改。空池或失效实体报缺口。
- `pause_random_configs`：单抽 `RandomConfig` 按原序有符号权重求和 `S`，取第一个累计和大于 `[0,S)` 抽值的分支。每项概率来自在该区间新覆盖的长度，不是把负权清零再归一。`[-0.035,1.035]` 给 `[0,1]`，实际仍消耗一抽；零概率不能强制。总和非正、未知参数、未支持的掩码或多抽报告缺口。
- `SetDynamicValueByRandom` 同属配置开关。原 `Min≥Max` 写 0 不抽；`IsInt=true` 时先对两端就近取整（正中取偶），上界排除，取整后两端重合则仍抽一次并写该值。超出 i32 或候选数超过 65536 时报告缺口。连续 `[Min,Max)` 可自然或脚本抽取，事件的 `continuous` 记录区间与样本，`selected_candidate()` 返回 `None`；兼容字段只记一个概率质量为 0 的观测值。不能强制、枚举或据此计算路径概率，申请暂停时在消耗前报告缺口。见[规则回归](../crates/hsr_kernel/src/vm/random/rules_tests.rs)。
- 内核的固定种子只用于复现；已有可交换或纯表现的遍历、非负权仅一项可选及普通敌方单目标沿用旧轴不消耗的约定。若对已省略的遍历也补抽，原 431 步轴在接收 35 步后即错锚；只给原非负单正配置补抽则第 185 步错锚。这些兼容处理不等于客户端随机流逐位一致，也不能拿重放种子命中率代替分叉概率。
- `build_with_judge` 用同一关卡和历史构造模拟器与原生判定器。仲裁 `activeKnights` 只接受当前同时生效的实战记录；`active_knight_stars` 缺史为 `null`，不等于绝境胜利奖励 `credited_knight_stars`。混沌与末日的 `endgame` 需显式 `groupId` 和 `tierce`，跨路数据用 `challengeHistory`，不可混用仲裁记录。只在无法按原生规则建局时返回建局缺口；若单路仍可运行，摘要与快照的 `history_gap` 报告历史或装备占用的未核项。缺必要角色身份时不推断整层/骑士汇总；缺装备实例号不以相同模板判冲突。
- `verify_axis` 返回按验证种子顺序排列的摘要；`replay_axis` 从头复查指定局并保留可读活局，建局失败时无活局。均禁用探索控制和期望近似，不接收已有世界。
- `Victory`、`EarlyVictory`（轴仍有余项）、`Defeat` 仅来自原生模式判定。`WrongAnchor`、`Illegal`、`Exhausted`（到达下一次决策仍无命令）、`Truncated`（保护上限）各自独立。`Unknown` 不算输；保留配置、种子、已接收前缀、失败尝试和内核报告的位置/原因。没有原生证据时，单侧结束不能推断胜负。

固定数据回归需较大线程栈：

```sh
RUST_MIN_STACK=33554432 mise x rust@1.99.1 -- cargo test --offline --locked -p hsr_kernel --lib axis::session -- --include-ignored
RUST_MIN_STACK=33554432 mise x rust@1.99.1 -- cargo test --offline --locked -p hsr_kernel --test axis_review -- --ignored --nocapture --test-threads=1
```

第一条还会检查混沌与末日的首个决策、倒计时和缺史。`axis480-moc-5701-node2.json` 仅作调用方提供上路历史的**格式案例**：它来自本项目先前版本、种子 3301、混沌 1038 第 5701 层。原槽 2/3 无秘技上路曾使用不可信的敌方选靶，第 22 步后的三候选 `FriendSelect` 现已在[模式测试](../crates/hsr_kernel/tests/axis_modes.rs)单独验证，但不能以旧记录证明现版上路或整层成绩。本测试只给定该历史，验证原槽 0/1、秘技顺序 1→0 的下路七步及正常胜、提前胜、保护截断的优先级。当前跨路实测另见[模式判定](axis-modes.md)。

第二条与本文共用唯一原件 `crates/hsr_kernel/tests/fixtures/axis480-peak-cup-14.json`（SHA-256 `c9328731e3602be9bb12515a7b87b88ae69a478b74ea4b1eec02aaff7457b5e5`）。先取前 11 步，分别固定第 12 步为等待、虚照终结技，核验四个回归种子，并抽取一局从头复查选人和两杯抽取。只有在已核选择器、无强制改靶且实时 HP 加个人盾有明确唯一最高时使用玩家实测支持的选择规则；不是官方算法。

若保留了排轴器的两个原始反馈包，可额外跑[旧缺口回归](../crates/hsr_kernel/examples/axis_random_rules.rs)。需显式提供目录，指定后缺件、错锚或分叉偏离均非零退出。混沌 `moc-retarget-7f31ea53` 的第 35 步后在游标 386 暂停，放行至 402（第 2 波 t6 a49，`UID_1506 Insert`）；王棋 `peak-weight-b7652b24` 193 步，游标 1756→1757（第 1 波 t26 a188，`UID_1501 Primary`）。两条均为 `Exhausted`，即等下一条合法输入，不是通关。

```sh
mise x rust@1.99.1 -- cargo run --release --offline --locked -p hsr_kernel --example axis_random_rules -- ../starrail/planner480/target/engine-feedback-480
```

## v2 来源锚与独立复核

原命令文件保持不变。录制种子 71 下逐步核对完整原件，431 步原生胜、157 步原生超时败，所有回执完成，分别 3709 和 244 次自然抽取，无控制。只把录制时的 `source` 按原顺序放入副件。测试与示例的 [装载器](../crates/hsr_kernel/tests/fixtures/axis_sources.rs) 不读活局，先校验来源条数和完整 `Vec<Step>` 紧凑序列化的 FNV-1a 64，再按需截取前缀。该校验只防错配、错序，不证明真实性。SHA-256 如下，紧凑 JSON 无末尾换行：

| 原件对应的完整轴 | 仅来源副件 | 装载后全部 `Step` |
| --- | --- | --- |
| 431（含 8、327） | [verdict](../crates/hsr_kernel/tests/fixtures/axis480-peak-verdict-sources.json) `74208d18237e628c19a6cc9c154c1eeaab638d6a4d968de7f595c0379ffb1332` | `8d583766fd5c83af25c1b5fd62ea40950ef79d20a5fd6b564f14e046a91b3a91` |
| 157（含 14） | [timeout](../crates/hsr_kernel/tests/fixtures/axis480-peak-timeout-sources.json) `7eca19ec672a09a9adf40d6a70e5406659587f414067cc60e6f437b26249565a` | `d04a2396690f84253fe0617008b8ffc64ca0c9578a63ea7377005a420bd78251` |

例如第 6–8 步同为 `Confirm`，同属真珠给银狼的 `Pearl_Skill03_ExtraTurn`，`step=0`，`press=1/2/3`。第 9、53 步的银狼 Rank02 插入来自 `MAvatar_SilverWolf999_00_Rank02_SumScore` 的 `DynamicValue{watch:0,range:0,event:OnChange}`，本地任务路径 `[2,0,0]`；第 181 步则是同名修饰器的 `Callback(1)`、`[0,0,0]`。来源按入队站点及同源序号区分，取消项也占序号；不含随机开盒的映射、种子、AV 或运行时载荷编号。

`--peak-431 --holdouts` 的 v2 预登记：同一正式满练配置 `ace20925…`，排除 [v1 种子文件](../crates/hsr_kernel/tests/fixtures/axis480-peak-verdict-seeds.json) 中的 56 + 32 个已见种子，按原顺序拼入 `searchSeeds`。新 `verificationSeeds` 按 `0x0301_54e9_886c_1abd + ((i as u64) << 59)`，`i=0..31`；全部 120 个互异。按字段顺序紧凑序列化 `{steps, searchSeeds, verificationSeeds}`，无换行请求 SHA-256 `f991ebfbd740a785418e127bb2afeb7277b3596582fbc45626cd129cf3f986c5`。种子保留 `u64`，不要经浮点数中转。

### 431 步首次独立复核结果

**31 次 `WrongAnchor`、1 次 `Illegal`，没有一局到达原生裁决。** 胜、提前胜、败、耗尽、截断和未知各 0。不能把这组结果算成 32 次败北，或据此估计通关率。开发种子 71 在 v2 仍收齐 431 步并获原生胜；99 收 28 步后在第 29 步错锚。这两局不在下面的样本中。

下表保留全部 32 个种子下标（从 0 开始），各局只记首个无法执行的命令（从 1 开始）。`consumed` 为该命令号减一。31 处错锚均只有 `action` 不同，**来源及其他字段相同**，没有跳步、追到后续同名窗口或换招。

| 种子下标 i | 命令号 | v2 首差异 |
| --- | ---: | --- |
| 0、3、28 | 29 | `WrongAnchor`，t3 银狼 `Primary` a32→33 |
| 12、14、16 | 34 | `WrongAnchor`，t5 王棋 `BetweenEnemyActions` a35→36 |
| 4、5、9、17、19、23、25 | 36 | `WrongAnchor`，t6 火花 `Insert` a43→42 |
| 24 | 51 | `Illegal`，t6 a58 火花 `Continuous` 战技 `Skill21` 需要 1 BP，实有 0 BP 和 0 额外点 |
| 1、2、10、11、13、15、18、20、27、29、31 | 53 | `WrongAnchor`，t6 银狼 `Insert` a60→61 |
| 6、7、8、21、22、26、30 | 64 | `WrongAnchor`，t9 银狼 `Primary` a72→71 |

已编译 debug 示例首测耗时 62.660 秒，含索引加载、32 次建局，共接受 1491 步。标准输出为原序 `{"summary":…}` JSONL（每行末尾 LF），25,569 字节，SHA-256 `33aa1e128a684c473fc61e99eb1e9864f8637f33885a2ee930848f0198694714`。复跑同组只是回归。下文的旧 8、14、157、327 步样本也已在 v2 作回归，各自的首停、确认映射或原生判定与首次记录一致；不算作新增留出。

### 两个已见样本的短复现

将带来源的 431 步取下列前缀作为 `review.json` 的 `steps`，保持原 `searchSeeds`，`verificationSeeds` 只填该一个种子，`traceSeed` 填同值。必须包含那条未被接收的命令，否则只会得到 `Exhausted`。这两条诊断已从头重放，摘要分别与原行全等；`trace.prefix` 和完成的回执只含已接收命令，所有抽取为 `Natural`。

- i=0，`216547619083393725`，取前 29 步。收 28 步，随机游标 282。火花普攻 a30 后，`trace.turns` 的 a31–33 是银狼三次 `Avatar_SilverWolf999_00_Item_Insert`。下个主窗唯一合法命令恰好就是请求的银狼 `Skill11` 和原目标组，来源也同为 `Turn`，但实际 a33 而非要求的 a32，故 `WrongAnchor`。
- i=24，`14051605674365557437`，取前 51 步。收 50 步，随机游标 432，最后一次回执 a58 显示 BP 1→0。当前来源与请求均为火花该次插入的 `Continuous`、`step=15`，但已无额外点，只剩普攻 `Skill11` 合法。原战技 `Skill21` 被判 `Illegal`，未换成普攻。

## v1 历史样本

以下 14、157、8、327 和 431 步的首测在来源锚上线前完成，只核七个坐标及合法命令，不能证明同坐标插入来自同一站点。原件和首次结果保留；当前严格测试通过 [axis_sources.rs](../crates/hsr_kernel/tests/fixtures/axis_sources.rs) 加载录制种子 71 冻结的仅来源副件，不按待验局补锚。下列原件哈希均不含副件。对已见种子的复跑只算回归。

### 14 步原轴的独立复核

原测试将整个文件交给 `verify_axis`，逐行输出 16 份 JSON 摘要。第 12 步固定虚照终结技，第 13 步固定左杯 `Monster_503202301_1`，第 14 步只认火花 `Insert` 的原锚，普攻本体。复核前已冻结新种子 `0x07d8_96e1_54bc_a231 + i * 0x1000_0000_0000_0000`，`i=0..15`；以下为首次执行记录，复跑这些种子属于回归而不是再一次独立采样。

| 种子下标 i | 实耗命令 | 首个无法继续的边界 |
| --- | ---: | --- |
| 0、2、7、8、9、12、15 | 13 | `WrongAnchor`，第 14 步要求 `w1 t5 UID_1501 spawn=2 Insert occurrence=13 action=18`，实际同窗身份但 `action=19`。未执行第 14 步。 |
| 1、3、4、5、6、10、11、13、14 | 14 | `Exhausted`，下一窗 `w1 t5 BattleEvent_70002 spawn=9 BeforeAction occurrence=14 action=19`。 |

首个错锚样本 `565367647768453681` 与首个耗尽样本 `1718289152375300657` 的指定重放表明：在 `Monster_W5_Gluttony_00_Skill03_Phase02` 的双杯抽取（当时 cursor=41，各 0.5）分别抽到索引 0 / 1。二者均在 action=18 选左杯，前者救援追加 `Monster_W5_Gluttony_00_Skill03_Insert`，因此火花的输入锚多了一次行动；后者没有该插入。整个过程不改命令，不跳过错锚；两组都不是原生胜负，不能计算通关率。

### 157 步原轴的独立复核

原 157 步测试将上面 14 步与 `tests/fixtures/axis480-peak-timeout-tail.json` 的 143 步原样拼接（完整数组紧凑序列化、不含末尾换行的 SHA-256 `5bcfb19190dee680d41a7eb202968c2559368e377b2d6a939b5ef48828c089a6`）。这条诊断轴来自本 Rust 内核、种子 71，在复核前已冻结。另取 16 个新种子 `0x0dc7_b0f4_18ed_9263 + i * 0x1000_0000_0000_0000`，`i=0..15`，排除前述两组及编轴用种子。以下是原测试打印的后 16 份 JSON 对应的逐种子结果。

| 种子下标 i | 实耗命令 | 首个无法继续的边界 |
| --- | ---: | --- |
| 0、4、5、8、9 | 13 | `WrongAnchor`，第 14 步，`w1 t5 UID_1501 spawn=2 Insert occurrence=13`，预期 action=18，实际 19。 |
| 1、2、3、6、7、10、11、12、13、15 | 45 | `WrongAnchor`，第 46 步，`w1 t14 UID_1501 spawn=2 Insert occurrence=45`，预期 action=42，实际 41。 |
| 14（`17133857869791072867`） | 157 | `Defeat`，30504 的 `SetLevelChallengeTurnLimit(Lose)/LevelChallengeTurnAcc` 原生计满三次，无人阵亡，3007 未达标；不是 maxTurns 截断。 |

第 46 步错锚样本 `2145878309902062179` 与实际到终局样本分别在 t11 的四杯随机（`Skill03_Phase03`，本次 cursor=88，各 0.25）抽到索引 0 / 1。两者都按第 45 步选同一左外杯，前者少了一次救援插入。终局样本另从头核验，时限已归零而最后一次目标 `TurnEnd` 尚未发生，`target_turns` 留空。15 次错锚、1 次原生失败是 16 条独立结果，不是 16 次失败，也不是剔除错锚后的一条样本。

### 8 步强化普攻与确认

`axis_review` 的 `fixed_confirmations` 使用 `tests/fixtures/axis480-peak-confirm-8.json`（SHA-256 `3080d9f46ceb75242565256bab71d5e2410e5e6e0b7cfcd79e65d80b6e3eec2c`）。最后三条命令都是无参数的 `"Confirm"`。只在内核已决定唯一操作、玩家只能按键确认的 `Window::Confirm` 有效；`Decision.confirmation` 和 `Receipt.confirmation` 分别给出只能确认的真实映射及其目标。普通可选技能、选杯等仍必须显式 `Cast`，不能用确认代选。

另一组事先冻结的新种子是 `0x096d_3735_e2ab_57c1 + i * 0x2000_0000_0000_0000`，`i=0..7`。各局从头自然执行并再次重放摘要一致；首次记录的三个技能号后缀按种子顺序是 `13/14/12`、`12/14/12`、`12/13/12`、`12/14/12`、`13/12/14`、`12/13/12`、`12/14/12`、`12/14/13`。银狼每局 100 次弹射落点和 3 次道具抽取分开计数。八局实际输入均相同，止于同一后续 `UID_1506 Insert` 的 `Exhausted`，不是八次通关。

### 327 步阶段轴的独立复核

`fixed_phases_327_keeps_each_first_divergence` 的原轴是八步原件与 `tests/fixtures/axis480-peak-phases-tail.json` 的 319 步原样拼接（紧凑无换行 SHA-256 `f6f208c81436788a4ae82fa51ada52b4477bb291f90c5fea0b0764814ee75d15`）。诊断种子 71 实走到 P3，不是独立样本。另在首跑前固定四个分散种子，排除 71/99。一次 debug `verify_axis` 首测 9.02 秒，含逐局建局，不含初次数据索引；实际共执行 167 条命令，并非 4 × 327 步耗时。各局从头自然重放核对摘要和日志：

| 种子 | 已接受步数 | 首次无法提交的命令与对照 71 的行动差异 |
| --- | ---: | --- |
| `1979662186176285987` | 52 | 第 53 步 `t6 UID_1506 Insert`，a60→62；火花普攻后银狼多两次 `Item_Insert`。 |
| `6591348204603673891` | 28 | 第 29 步 `t3 UID_1506 Primary`，a32→33；火花普攻后银狼 `Item_Insert` 从两次变三次。 |
| `11203034223031061795` | 52 | 第 53 步 `t6 UID_1506 Insert`，a60→62；银狼多两次 `Item_Insert`。 |
| `15814720241458449699` | 35 | 第 36 步 `t6 UID_1501 Insert`，a43→42；同选左杯，缺少 `Skill03_Insert` 救援。 |

四次都是 `WrongAnchor`，不是胜负。`summary.consumed = n` 表示已接受 `steps[..n]`；错锚时 `steps[n]` 未执行，`expected` 与 `actual` 分别给出要求与实际的锚。指定 `traceSeed` 只从头重放该局；对照编轴局，筛选两边 `trace.turns` 中 `action_seq` 大于最后一条已接收输入的 `anchor.action` 且不超过各自下一锚的记录，即可查看这段新增行动的来源和目标。若要比较更早的随机差异，再按 `RandomId`、候选和结果回查 `trace.random`，不能假定不同局同一游标指同一事件。动作序不同不放宽窗口、不换招。要试另一条轴则从探索局共同前缀 `fork()`，另存新命令；已看的种子不能再称独立留出。

### 431 步裁决轴：先锁输入，再独立复核

- 固定数据 4.8.0 `dde48a7383175f4f12782d145f57c3054d3a5c93`，正式 `examples/axis480-peak-12-extreme-max.json` 原始文件 SHA-256 `ace20925b36e402929d47569d7ba60f6b91418b47b8fa2a8bbf8fe4581a54549`。四秘技是该输入的建局意图，不证明野外组合前置条件。
- [八步](../crates/hsr_kernel/tests/fixtures/axis480-peak-confirm-8.json) + [319 步](../crates/hsr_kernel/tests/fixtures/axis480-peak-phases-tail.json) + [104 步](../crates/hsr_kernel/tests/fixtures/axis480-peak-verdict-tail.json) 依次拼成一个 `Vec<Step>`，紧凑 JSON 无末尾换行 SHA-256 `6f56eee99d33f9dc8f37aa64e46da2a27d0266e76be275de9266abe0280fa10d`。开发种子 71 接受 431 步后原生胜，剩余阶段动作结算至 a432，2 轮无人阵亡、3007 达标；99 接受 28 步后在第 29 步错锚 a32→33。两者不计入留出。
- [预登记种子](../crates/hsr_kernel/tests/fixtures/axis480-peak-verdict-seeds.json) 含 56 个排除项（开发、复核或先前已看过）和 32 个验证项，按 `0x065e_f323_ba49_cd17 + ((i as u64) << 59)`，`i=0..31`。以原字段顺序紧凑序列化 `{steps, searchSeeds, verificationSeeds}`，无换行请求 SHA-256 `eebcb422085c58f8d946f40b022da1fda8309b2f6deabf9744bf93f14cf23678`。处理 JSON 的程序必须保留 `u64`，不要经浮点数中转。

v1 首次 `--peak-431 --holdouts` 的 32 份 `summary` 原序 JSONL（每行末尾 LF）SHA-256 `9b02aed4e927face9cbcba89fce0c863370ef7c94daa4c2c55ff76191ef17fe8`。debug 已编译程序耗时 60.324 秒，含索引加载、32 次建局，共接受 1505 步。下表从 0 编种子下标，命令从 1 编号，每局只记首个无法继续处；`consumed` 为命令号减一。所有错锚均仅 `action` 不同，三次非法均是火花 `Continuous` 战技 `Skill21` 需要 1 BP、实际 0 BP + 0 额外点。

| 种子下标 i | 命令号 | 本次自然复核的首差异 |
| --- | ---: | --- |
| 22 | 27 | `Illegal`，t2 a28 |
| 4、30 | 29 | `WrongAnchor`，t3 银狼 `Primary` a32→31 |
| 2、5、10、12、15、19、21、29 | 29 | `WrongAnchor`，t3 银狼 `Primary` a32→33 |
| 24 | 34 | `WrongAnchor`，t5 王棋 `BetweenEnemyActions` a35→36 |
| 3、11、13、16、17、20、25、26 | 36 | `WrongAnchor`，t6 火花 `Insert` a43→42 |
| 0、18、23、27、28 | 53 | `WrongAnchor`，t6 银狼 `Insert` a60→61 |
| 1、8、9、31 | 64 | `WrongAnchor`，t9 银狼 `Primary` a72→71 |
| 7 | 109 | `WrongAnchor`，t14 火花 `Primary` a110→111 |
| 14 | 120 | `Illegal`，t14 a121 |
| 6 | 148 | `Illegal`，t19 a150 |

**29 次错锚、3 次非法，胜、提前胜、败、耗尽、截断、未知均为 0。** 没有一局走到原生裁决，不能解释成 32 次败北，也不能由此估计通关率。再跑这组只算回归。

v1 首测时的最短复现（当前版本不可将无来源命令直接作为复核请求）：原样取开头 27 步，`review.json` 设 `searchSeeds:[71,99]`，`verificationSeeds:[13141208097488489751]`，`traceSeed:13141208097488489751`。已从头重放，26 个回执，最后一次 BP 1→0，游标 256，只剩普攻 `Skill11` 合法；原第 27 步被拒，未替换为普攻。首个错锚可取前 29 步、种子 `1611993051420019991`，已复现 a31–33 银狼三次 `Item_Insert`，而 71 为两次；即使技能仍合法也不能越过原锚。只取 `consumed` 步会得到下一窗 `Exhausted`，须包含该条未执行命令才复现拒绝。

## 同口径保留世界基准

单独运行以下 Rust 集成测试（不要与其他测试进程混测）；需要时在命令前另设 `HSR_AXIS_DATA`。

```sh
RUST_MIN_STACK=33554432 mise x rust@1.99.1 -- cargo test --offline --locked --release -p hsr_kernel --test axis_batch -- --ignored --nocapture
```

以正式满练配置、种子 71，从火花首次插入窗口分叉 8、32、128 个同时保留的世界（根另计），分别量分叉、批量逐条提交普攻本体至下一决策及释放世界/结果所耗的总墙钟时间。断言每行实际推进并保持同一结果。Windows 以 `Get-Process -Id <当前测试进程>` 读取根局建成后、各档分叉后与推进后的 `PrivateMemorySize64`，不计探针耗时；其他平台不报内存。私有字节含数据索引、运行库、分配器保留页与存活结果，非单局净堆、RSS 或峰值。三档顺序执行、每档结束释放，不能由此宣称已支持十万常驻。
