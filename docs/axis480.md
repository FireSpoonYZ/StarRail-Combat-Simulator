# 4.8.0 Rust 排轴内核入口

内核结算战斗、报告合法输入和未决机制。上层排轴器决定试招、分叉预算、评分、剪枝和选轴。使用 `hsr_kernel::axis`，不需要启动求解器或客户端。

## 从工作区根目录开始

底座 `608ea7a79f3e7bca37642dce9429fc0f33e643e5`，Rust 1.99.1。[准备脚本](../scripts/prepare-axis480.sh)需要 Bash 和支持稀疏检出的 Git，首次使用需要网络。它只在项目的 `target/tbg-480` 准备 `DimbreathBot/TurnBasedGameData` 固定子集（85 张 Excel 表，含 `MonsterRandomPool.json`，以及 3053 个配置文件），不改上游 gitlink。非空非仓目录、其他远端或本地改动会被拒绝，既有未跟踪的 `.cache/` 保留。已备好同版数据可跳过第一条；`--offline` 要求本机已有锁文件所列依赖。

```sh
bash scripts/prepare-axis480.sh
test "$(git -C target/tbg-480 rev-parse HEAD)" = dde48a7383175f4f12782d145f57c3054d3a5c93
export HSR_AXIS_DATA="$(git rev-parse --show-toplevel)/target/tbg-480" RUST_MIN_STACK=67108864
mise x rust@1.99.1 -- cargo run --offline --locked -p hsr_kernel --example axis480
mise x rust@1.99.1 -- cargo run --offline --locked -p hsr_kernel --example axis_replay
mise x rust@1.99.1 -- cargo run --offline --locked -p hsr_kernel --example axis_replay -- --peak-431
```

最后一条用[正式满练输入](../crates/hsr_kernel/examples/axis480-peak-12-extreme-max.json)重放历史 431 步。补齐敌方锁靶抽样后，71 在第 36 步错锚（左杯未救出队友，预期 a43，实际 a42）；99 在第 29 步错锚（预期 a32，实际 a33）。原始输入不改绑。新版胜利及分叉回归用以下命令运行：

```sh
mise x rust@1.99.1 -- cargo test --offline --locked -p hsr_kernel --test axis_random_resume --test axis_branch_audit -- --include-ignored --test-threads=2
```

在 `axis_replay -- --peak-431` 命令后加 `--holdouts` 即可重放[带来源的 v2 复核组](axis-replay.md#v2-来源锚与独立复核)。首次运行的 32 个新种子中，31 个仅行动序号不同，返回 `WrongAnchor`；1 个在第 51 步火花连续战技需要 1 BP、实有 0 BP 和 0 额外点，返回 `Illegal`。没有一局到达原生胜败，不能算作 32 次败北或据此估计通关率。另有一批旧版 v1 留出（29 次错锚、3 次非法），只核七个坐标，不验证插入来源；不合并两批样本。

[建局示例](../crates/hsr_kernel/examples/axis480.rs)从[正式满练输入](../crates/hsr_kernel/examples/axis480-peak-12-extreme-max.json)分别重建 71、99。检查 `result.Ok.setup` 和 `boundary`；`result.Err` 不是输。`setup` 是入场结算后、自动队列清空前的状态，首窗另看 `players`。第 12 期绝境王棋 `30512022` 为 120 级、精英组 169、事件 30504；`maxTurns=140` 不是三轮裁决。空前缀两局均先到 AV 0 火花 `Insert`（a6，occurrence 0），BP 5/8、笑点 16。严格建局按给定目录只读建索引；若改用自备目录、内存或预建索引，调用方须保证同版且数据完整。

`preBattle` 表达开战意图。正式配置按顺序结算火花、虚照、真珠、银狼秘技（150107、151107、150307、150607）与银狼主动攻击（150606），两者分开处理。只验证给定输入进入战斗后的结算，不模拟野外走位、转按、计时、秘技点补给或共存条件；不能据此认定该开场在实机野外可完成。

## 从活局到固定轴

[可运行的库调用](../crates/hsr_kernel/src/axis/session/tests.rs)中 `strict_axis_fork_batch_and_replay` 用正式输入从头建局，`chance_forks_preserve_pending_skill_and_match_natural_replay` 演示抽前分叉和自然对照：

```sh
mise x rust@1.99.1 -- cargo test --offline --locked -p hsr_kernel --lib -- strict_axis_fork_batch_and_replay --include-ignored --test-threads=1
```

1. 将 JSON 直接反序列化为 `axis::BattleInput`。同一 `GameDataLoader` 可复用。查看生效值用 `build_with_summary`；交互用 `axis::session::Session::new(&config, &mut loader, seed)`。参考两个示例在 32 MiB 栈的工作线程运行；跨语言传输须保留完整 `u64` 种子，不要先转成浮点数。
2. `advance()` 到 `Boundary::Decision` 时，**只把 `session.player_view()` 的投影交给玩家**（示例中的 `playerView`）；其他边界返回 `None`。`target_options(actor, kind, skill_key)` 每项是一整组合法目标。可信宿主保留这次冻结的完整 `Decision.anchor`，用它和玩家选择的当前 `legal` 命令组成 `Step { anchor, command }`。`Wait`、`Confirm` 与可选技能不可互换，过期或越界的输入不能套用下一窗。`submit(&step)` 返回回执或拒绝，再 `advance()`。同 AV 不表示同一锚点。`decision().unavailable`、种子及隐藏杯位等诊断不能作为玩家信息。
3. 在已到达的决策或支持的随机点 `fork()`。探索可先 `pause_bounces(true)` 等；遇 `Chance(p)` 时，各分支用 `resolve_random(&p.id, Some(&candidate.value))` 选结果，或在没有脚本、锁和轮询时传 `None` 自然抽。若回执 `completed=false`，沿当前世界继续处理抽取，不要重新提交原技能。`completed=true` 也只表示本次输入帧结束，`AwaitConfirm` 仍须再按确认；实际主目标、毛支出及已结算伤害见[回执说明](axis-replay.md#读取一次提交的实际结果)。`snapshot`、`trace`、`Chance`、控制记录和 `Gap` 是内核诊断，不是玩家提示。
4. 录制时保存 `session.prefix()`，其中每步的 `anchor.source` 标识原始回合、插入来源或父操作下的连续/确认序号。冻结同一份配置和 `Step` 序列，用 `verify_axis(&config, &mut loader, &steps, &search_seeds, &verification_seeds)` 无锁重建每局；如实排除已参与编轴的种子。指定一局用 `replay_axis` 查首差异。缺少来源或混用新旧格式都不能正式复核；无来源的旧轴只用 `diagnose_legacy_axis` 诊断。命令行请求和返回格式见[复核示例](../crates/hsr_kernel/examples/axis_replay.rs)及[复核说明](axis-replay.md)。

[跨进程活局存档](axis-checkpoint.md)保存真实世界与未决栈；[逐抽覆盖审计](axis-branch-audit.md)对比无控与入场前开启全部暂停的自然轨。`Exhausted` 仅说明前缀耗尽，静态可达项也不等于已实际执行。

## 证据与限制

- [练度、实例与换装](axis-loadout.md) · [模式裁决和跨路历史](axis-modes.md) · [保留世界与测量口径](axis-performance.md)。`setup.historyGap` 标记缺史或未核对装备占用；不给缺证的整关结果。
- [八步原件](../crates/hsr_kernel/tests/fixtures/axis480-peak-confirm-8.json)含三次不指定掉落的确认。已实走银狼 100 发和 3 次道具抽取；[逐发对照](../crates/hsr_kernel/tests/axis_bounces.rs)仅在探索中轮询落点。八步耗尽不是胜负。
- **历史版记录**：八步加[319 步阶段后缀](../crates/hsr_kernel/tests/fixtures/axis480-peak-phases-tail.json)到第三阶段，单用这 327 步会在 t41 a332 耗尽。再接[104 步终局后缀](../crates/hsr_kernel/tests/fixtures/axis480-peak-verdict-tail.json)即完整的旧格式命令。加载时逐步绑定[录制种子 71 的来源](../crates/hsr_kernel/tests/fixtures/axis480-peak-verdict-sources.json)，不从复核局补字段；带来源的完整 v2 轴（紧凑 JSON 无尾换行）SHA-256 `8d583766fd5c83af25c1b5fd62ea40950ef79d20a5fd6b564f14e046a91b3a91`。71 的[终局回归](../crates/hsr_kernel/tests/axis_peak.rs)在 t53 a432、AV 410.02050326545003 确认第三阶段本体已死、死亡事件已派发，原生 `Victory`，用 2 轮，无阵亡，3007 达标；`credited_knight_stars=9` 不等于有实际骑士历史。两次抓人使用同版玩家实测支持的特定选择器规则：当前 HP 加个人盾唯一明确最高，非官方通用算法。
- [新版 437 步](../crates/hsr_kernel/tests/fixtures/axis480-peak-verdict-437.json)内含录制时的来源锚。种子 71 前 34 步与旧轴相同，第 35 步选择右杯，后续按当局合法菜单重新录制。原生胜利，1 轮，无阵亡。[全程抽前暂停回归](../crates/hsr_kernel/tests/axis_random_resume.rs)自然放行 3645 次（3037 弹射、54 暴击、325 配置抽取、216 概率判断、13 敌方选靶），443 次行动、2 次自动大招、5890 条伤害。去除暂停开关后轨迹与无控重建逐字节相同，终局快照一致。这是开发回归，不是留出样本。
- 骑士 `30512012`（3301）382 步、7 轮超时败北，637 次抽前暂停，含 86 次状态命中判定和 88 次重定向。9 次五段攻击逐击核对目标。独角兽 `30128101`（3301）在游标 28 消费群攻锁靶，29、30 无放回抽取两人，覆盖 12 种有序分支。
- 另一条 157 步诊断轴的 16 个留出样本有 15 次错锚、1 次原生超时败北，不是通关率。只有原生裁决才能计胜败，`Unknown` 不算输；未覆盖的暂停祖先仍可能报告缺口。10 万个共享前缀句柄不等于 10 万个已分歧常驻世界。

### 其他实测与未证边界

下列是[三模式开发回归](axis-modes.md#复现及证据范围)，不替代满队王棋复核。相同关卡换队、换操作或换种子，仍可能因不同机制未决而停下。

| 场景 | 实测覆盖与未证条件 |
|---|---|
| 仲裁 | 绝境王棋的 431 步包含同波转阶段，不是换波。目标选择器没有证实同分、近分或强制改靶时的完整规则。真珠保命另列下方。 |
| 混沌 `30128011/30128012` | 上路 60 步胜，将本次成绩交下路 7 步胜，余 29 轮、3 星。上路另两条普攻起手路线的「鼓舞」在过滤后的 3 个普通 `FriendSelect` 候选中等概率单取，分叉实测见[模式判定](axis-modes.md)。 |
| 混沌 `30128101`，原四人及秘技，71 | [跨波续射](../crates/hsr_kernel/tests/axis_bounces.rs)共 **7+93 发**：首波单靶 7 发不耗落点随机，双敌均已派发死亡事件。第二波 `OnWaveMonster` 在游标 26 暂停，三个新目标各 1/3；秘技结算后才出现续射按钮。余下每组 31 发，本体待转阶段后只剩两个候选。123 次抽前停下并自然放行，与无控重建相同。三次确认后第 9 步耗尽，非王棋、非通关。 |
| 同关，原四人无秘技，3301 | [受控多选](../crates/hsr_kernel/tests/axis_random_resume.rs)在第 13 步后按 4 人各 1/4、余 3 人各 1/3 无放回抽取，12 个有序分支都要选齐才挂标。`Retarget.ByRandom` 缺 `MaxNumber` 时按逆序 Fisher–Yates 洗全池；`RetargetList.ByRandom` 选齐后只运行一次子表。未证选靶规则、`AddModifier.MaxTargetCount` 或不可续同步祖先仍报缺口。 |
| 末日 `420601` | 满队胜利 3886 分，无前路不报整层。单真珠 3301、71 命中怒噪时，强制技能与随机选靶规则未证，均为 `Unknown`。99 两次抵抗后原生超时败北；未胜时 `90004` 的整数化未证，不报整数或总分，复杂多首领计血也不推断。 |

**真珠的保命与阵亡计数**（`30512022`、种子 71、原装备、无秘技）：[实战回归](../crates/hsr_kernel/tests/axis_peak.rs)的两条四步路线分别让真珠本人、队友虚照受到致命攻击。两人都先进入可复活濒死，未记阵亡；真珠的插入各耗一次，受益者按自身最大生命值的 50% 为基数自治疗。真珠单人 t9 a19→20 实回 2711.264702，虚照和真珠同队时 t6 a10→11 虚照实回 2333.812367，不把后续常规治疗算进保命。无真珠时，火花单人一步后正常全灭，记一次阵亡。

另在火花与真珠同队的 57 步自然诊断中，第 51 步真珠自救、第 57 步救火花，两次用完，火花生命值 1528.742524 / 3057.485049。此时仍有两动间决策窗，不是终局。取消已排入的救援只在活局克隆中验证；三人同帧受致命攻击、次数耗尽后再受击、禁疗和强杀是 VM 边界测试，不能当作实战通关。未证的友方 `ForceKill.AllowRevive=true` 组合仍报缺口。
