# Axis100：从空串生成固定操作轴

给定 4.8.0 `BattleInput`、联合成功率门槛、总 AV 与耗轮上限，让本地 `.pt` 网络决定下一次真实按键、临时随机提案或停止。**每个候选都是一条固定串**，不能在已知暴击、选靶或插队结果后改按法。模型给出建议；能否过线只由从入场前开始的无锁冷验决定。

## 搜索和独立重放

在仓库根目录执行。需要匹配的 `axis_search` 内核、4.8.0 数据 `target/tbg-480` 和本地可信的 Axis100 权重。内核与数据的构建前提、配装和模式限制见 [v0 说明](../axis/README.md)；本工具直接调用其会话、验价和只读重放，不修改内核。测试环境 Python 3.12.12、NumPy 2.5.5、PyTorch 2.8.0（CUDA 12.8 构建）。默认使用 CPU；有兼容显卡时可加 `--device cuda`。只运行 `verify` 或 `probe` 不需要模型。

以下为 Bash 示例。`MODEL` 指向发布包内的推理权重（若包内文件名不同，以包内清单为准），也可换成自训的 `target/axis100-train/last.pt`。加载前对照包内 SHA-256；不要加载来源不明的权重。`resume.pt` 带优化器，供续训，不必为推理分发。每次 `--out` 传**不存在**的新目录。`dev-0006` 为公开开发题，不是盲测示例，也不保证任意模型能解。

```sh
MODEL=models/l7b.pt
GAME=examples/axis100/dev/dev-0006.json
python tools/axis100/axis100.py search "$GAME" --model "$MODEL" \
  --alpha .8 --av 180 --cycles 0 --seed 480 --depth 32 \
  --simulations 4 --batch-size 8 --focus-limit 2 --cap 12 --verify-cap 128 --top 3 \
  --out target/axis100-search
python tools/axis/axis.py verify target/axis100-search/report.json \
  --cap 128 --out target/axis100-verify
```

先读 `report.md` 的逐键时间表。`report.json` 包含全配置、目标、条件以及每个 `axes[]` 的完整 `buttons`、`windows`、`price`。若没有候选则无串可重放；**程序成功退出不表示已经过线**。换 `--simulations 0` 和新目录即为裸网：从空串逐步按最大策略概率单走，不补招、不试兄弟，最多一条候选。正模拟数时按滚动根计，`--batch-size` 限每批待推理节点数；`--depth` 限按键数，`Wait`（主动等待）和 `Confirm`（含原技能与目标绑定）各占一键。`--seed` 控制探索和并列选择，不控制战斗随机结果。

- `--cap` 是热探每次新增分裂起点，只有预算截断且无菜单、无胜时才会递增重试，重试上限为初始值四倍与 `--verify-cap` 的较小者。`--verify-cap` 限每条候选的冷验分裂，`--top` 只限输出条数，不是额外搜索次数。`--focus-limit 0` 关闭临时锁。内核默认在 `target/release/examples/axis_search`（Windows 加 `.exe`），数据默认在 `target/tbg-480`。若解压包使用外部文件，给每次 `search`、`verify`、`probe`（包括手册末尾的复验命令）追加 `--exe "$EXE" --data "$DATA"`，两个变量分别指向同版可执行文件和数据目录。
- `python tools/axis100/axis100.py verify ...`、`probe ...` 直接转给 v0。`verify` 不接触网络、不信旧分，默认逐条用原条件与目标，可加 `--axis 1` 只验首条。比较时验收 `--cap` 与搜索 `--verify-cap` 保持相同；要继续收窄未知，可用更大 `--cap` 另存结果，不覆盖原价。
- 要换队、站位、练度、光锥、关卡或入场设置，复制一份示例再编辑，见 [练度与装备](../../docs/axis-loadout.md)、[模式规则](../../docs/axis-modes.md) 和 [重放语义](../../docs/axis-replay.md)。不能把旧串、战斗种子或事后世界选择作为输入。窗口 AV 范围只表示实际成功提交时的观测，不是可任意挪键的区间。

## 实战操作手册（离线，只读报告）

```sh
python tools/axis100/player.py target/axis100-search/report.json \
  --config "$GAME" --out target/axis100-search/实战手册.md
```

`player.py` 只展示报告原价，不加载模型、索引或游戏数据，也不重新计价。**不要编辑 `report.json` 来改目标或条件**：手册拒绝过线 AV 超限等明显矛盾，但不能从旧价鉴别所有改动。换目标或硬条件请从原报告 `verify` 另存新价，再用新报告生成手册；要让模型重新选键则重新 `search`。`--out` 是**尚不存在的文件**，父目录须已存在。原报告自带配置；可传 `--config` 检查是否与原始 `BattleInput` 一致，不能用它换队保留旧分。手册保留原轴编号，区分模型实走整串、其他搜索串和归属未知。每行对应一次实际输入，窗口拥有者和施放者可能不同；确认依原始技能和整组有序目标，不能拆分或换靶。时间窗未观测不代表任意时刻可按。随机提案仅列在本页能核对完整按键的实走轴下，不套给兄弟轴，也不说明实战必须触发。只有完整条件证书能在本次枚举支持上说明哪些组合等价于成功。

从示例改配置时，`avatars[i]` 是按站位排序的角色，`level`、`rank` 是等级与星魂，`lightConeId`、`lightConeLevel`、`lightConeRank` 是光锥、等级与叠影，`relics` 是逐件遗器及词条。根字段 `initialBP` 为开局战技点（0–5），各槽 `initialEnergyRatio` 为初能比例（0–1），不是特殊能量池或入场回调后的读数。手册槽位从 1 数；`preBattle.techniqueOrder`、`attackerSlot` 都是从 0 数的索引，换站位时同步核对；缺省不由展示层补秘技。`maxTurns` 是仿真保护上限，不是 `--cycles`。角色无已核译名时保留 UID，怪物 ID 不代表屏幕左右。

`axis100.py verify` / `probe` **直接转发 v0**，不是 Axis100 `CheckedKernel` 的负 `max_hp` 拦截器。手册末尾的 `verify` 是复验命令，不自动证明与原报告相等；要核对配置、目标、硬条件及每条完整 `buttons`、`windows`、`price`，不是只核文件名、最后一键或耗时。异常帧不能用作正常成绩。

## 可选：把额外预算集中到一条已有候选

如果原搜索能看到符合要求的胜局，却因分裂预算用尽而无法证明成功率，可以用独立入口 `certify.py`。它从空串启动**同一次**搜索，不以旧成品、旧分数或玩家指定的抽取历史为起点。默认仍为原树；将 `--guided` 放在 `search` **前**则先走裸网，再按模型先验和估值分支搜索，此时 `--simulations` 是每层宽度，另试冷验至多 `2 × top` 次。两种模式下 `--simulations 0` 都只走裸网，最多复核这一次选择，不试兄弟或补键。

```sh
python tools/axis100/certify.py --guided search "$GAME" --model "$MODEL" \
  --alpha .8 --av 180 --cycles 0 --cap 12 --verify-cap 128 --out target/axis100-proof
# 先看 decision.json。仅当产生 supplement 时才有下列额外报告：
python tools/axis/axis.py verify target/axis100-proof/supplement/report.json \
  --cap 8192 --out target/axis100-proof-replay
python tools/axis100/player.py target/axis100-proof/supplement/report.json \
  --original target/axis100-proof/report.json --out target/axis100-proof/补验手册.md
```

- 根目录 `report.json`、`report.md` 是原预算（这里为128）的多轴榜。`decision.json` 说明是否已经达标、未产出、无适合补验的候选，或已选中第几次物理探测的原串。`--verify-cap` 必须小于8192，默认128；提高它会改变整个搜索，不等同于最后只补一串。
- 只有尚未达标时，才从本次**所有已完成初验**的串中筛选：已证联合成功质量 `L` 必须大于0、低于 α，且 `L` 加未被硬条件排除的预算截断质量达到 α。机制缺口不算可补预算。按精确 `L` 最大、预算截断叶数最少、最早完成初验排序，最多取一串。`selection.json` 是该串的初验报告，即使原榜 `--top` 没收录它，仍可用初验上限独立复核。
- 补验重新加载原配置，从入场前撤销临时锁，保留完整按钮、硬条件和目标，使用 v0 冷验器一次，最多8192次分裂。输出 `supplement/report.{json,md}`；这条仍可能未决或不达标，不再换串。新旧结果分开读：原 `stats.selected` 是搜索时实走串的旧价，不能当补验价；新价与 AV 只看 `supplement/report.json` 的 `axes[0].price`。若提示异常或中断，不能将已写的选择文件当成高额证明。
- 补验手册的 `--original` 指向原搜索报告，须保留同目录 `selection.json` 以及原有 `decision.json`。手册核对选择摘要、完整键、配置、目标、条件和模型，按原 `trace` 区分实走与兄弟；不传原报告，或缺能绑定原报告的 `decision.json`（早期离线包为 `receipt.json`），则标归属未知、不展示提案；摘要、选择或上限冲突会报错。手册显示补验价，不回填旧报告。
- `decision.json` 记初搜与选择耗秒；补验报告 `stats` 另记载入至定价的秒数、探针、提交及分裂。读总费用时，将两份 `report.json` 的 `stats.probes / verified / chances / submitted / resumed / replayed / kernel_seconds` 分别相加。`selection.json` 只是同一份初验证据，不是第三次验价。建索引、载入权重、写证据和命令行独立重放也另有墙钟成本。

### 同一题如何区分模型实走与搜索出的其他轴

以公开 `dev-0013` 为例。下列命令分别从空轴运行裸网、树和模型引导搜索，均保留最多三条初验候选。实际使用的运行设备与浮点环境可能影响近似并列的选择。复验固定串不需要同一显卡。

```sh
common=(search examples/axis100/dev/dev-0013.json --model "$MODEL" --alpha .95 --av 230 --cycles 1 --cap 12 --verify-cap 128)
python tools/axis100/certify.py "${common[@]}" --simulations 0 --out target/demo-bare
python tools/axis100/certify.py "${common[@]}" --simulations 4 --out target/demo-tree
python tools/axis100/certify.py --guided "${common[@]}" --simulations 4 --out target/demo-guided
```

对照 `report.json` 的 `stats.trace`：只将含 `action.button` 的步骤按顺序连起来，临时提案和停止不是按键。所得完整串必须等于被比较的 `axes[i].buttons`，才能说是模型实走；即使最后一次按键、按键数、AV 或队伍相同也不能代替整串比较。`stats.selected` 为空表示实走没有冷验成品，其他搜索分支仍可能有成品。**示例实测**：在一版 106,317,826 参数的开发权重 L2B（SHA-256 `87333e4759816b749a8c618da17aace65bc1e0efa815e4b554c6b77945f5ccac`，CUDA）上，裸网 13 键原串补验后仍夹线；树和引导各有一条其他原串补验后全决 P=1，已证 AV 分别约 119.72、68.50。这两条不能算作裸网答对，也不能拿来校准起手预测。这只是展示如何读报告，不是对发布权重输出的承诺。

### 硬条件和主动提案

回到开头的 `dev-0006` 和它的搜索报告。下面查看第一条轴经过首键后的动态事件；须有至少一键的第一条轴，查首键前则去掉 `--buttons`、`--axis`、`--length`。`probe` 只查事件，不接受 `--condition`。

```sh
GAME=examples/axis100/dev/dev-0006.json
REPORT=target/axis100-search/report.json
python tools/axis100/axis100.py probe "$GAME" --buttons "$REPORT" --axis 1 --length 1 \
  --cap 128 --out target/axis100-points
```

查 `probe.json` 的 `points` 与 `rows[].trail`。`--length` 不得超过该轴键数；可增加键数并换新目录。以下仅演示从首个动态事件取第一项写成要求，并不表示它有利；如果没有事件，请先换前缀。`verify` 只对原串按新要求重新计价；`search` 才会按新要求从空串重新搜索。

```sh
python - <<'PY'
import json
from pathlib import Path
out = Path('target/axis100-points')
points = json.loads((out / 'probe.json').read_text(encoding='utf-8'))['points']
if not points:
    raise SystemExit('未观测到事件，请更换前缀')
p = points[0]
rule = {'must': {'after': p['after'], 'id': p['id'], 'values': [p['candidates'][0]['value']]}}
with (out / 'condition.json').open('x', encoding='utf-8') as f:
    json.dump(rule, f)
PY
python tools/axis/axis.py verify "$REPORT" --axis 1 --condition target/axis100-points/condition.json \
  --av 180 --cap 128 --out target/axis100-conditioned
python tools/axis100/player.py target/axis100-conditioned/report.json \
  --config "$GAME" --out target/axis100-conditioned/实战手册.md
```

`search`、`verify` 的 `--condition 文件.json` 采用 `must` / `if` / `and` / `or` / `not` 语法。事件以 `after` 加**完整** `id` 定位，不能用数组下标。`must` 必须发生且匹配，`if` 未发生也满足；条件供模型观察，冷验保留，不保证网络已经学会响应。主动 `focus` 只在探索时引导分裂，最终撤销，**不会**把原分母改成已选目标或已命中的历史。

### 不要把未决当失败，也不要用预测验收

按原生胜利、无阵亡、全串提交、满足总 AV / 原生耗轮 / 硬条件的**联合**历史质量计。每个真实随机点先对 binary64 权重精确归一化，按历史相乘、互斥求和；门槛据十进制 `alpha` 严格比较。显示舍入可能正好贴线，请读 `price.status`，不要拿打印值重新判定。

| 结果 | 含义 |
|---|---|
| `pass` | `low` 已过门槛，`price.av` 是该串最早已证达标总 AV。若 `has_unknown`，这只是上界，不保证最快。 |
| `fail` | `high` 仍低于门槛，仅否定当前整串，不能否定换键或继续搜索。 |
| `unknown` | 已证下界与可能上界夹住门槛。`unknown_by_status` 区分预算与机制缺口；无锁冷验不应出现 `off_focus`。 |
| `axes: []` | 当前预算没有生成成品；不是成功概率 0，也不是无解证明。 |
| `invalid_view` | 公开单位状态出现负的 `max_hp`。搜索明确拒绝；评测保存异常原帧与花费、保留分母、不计达标。 |

`price.natural` 是不加用户硬条件的成功界，`evidence` 是条件本身成立的界，`conditional` 只作诊断。`times` 可列超时胜局，但超时质量不计成功。不要把 `stats.root_prediction`（预测）当成保留轴价格，尤其树搜索的实际走串 `stats.selected` 可能与冷验榜首 `axes[0]` 不同。概率和最早达标 AV 始终取同一条串。

## 从训练集自采、训练与开发评测

以仓库根为工作目录。以下是独立小试，展示数据流，**不是**复刻发布权重的完整训练日程。旧模型、手写按法、玩家日志和开发/盲测答案都不进训练。先搜训练题，检查 `summary.json` 的实际完成量，再编码、训练。`--seconds` 是采集时限，不保证采满 `--count`。若没有可监督记录，训练会拒绝空集；用 `next_offset` 续采到另一目录，`--records` 可列多个 `records` 子目录。

```sh
python tools/axis100/roll.py --method beam --count 96 --seconds 120 \
  --seed 480 --cap 8 --verify-cap 128 --out target/axis100-roll
python tools/axis100/learn.py --records target/axis100-roll/records \
  --prepare-only --out target/axis100-shard
python tools/axis100/learn.py --shards target/axis100-shard --size small \
  --steps 100 --batch 8 --tokens 768 --seed 480 --out target/axis100-train
python tools/axis100/bench.py --model target/axis100-train/last.pt \
  --limit 8 --out target/axis100-screen
```

- 默认 CPU。`--size large` 是从零初始化的 106,317,826 参数网络；`small` 有 717,442 参数。训练或推理可分别加 `--device cuda`；先确认可用内存、显存和磁盘空间。`--tokens` 是补齐后每批行数的上限，单个样本超限时报错，不会静默截菜单。续训另传同规模同清单的 `--resume .../resume.pt`，保留相邻 `checkpoint.json`；没有 `--resume` 则从头训练。
- `roll.py --method beam` 从空串生成冷验证据；已决胜轴上实探兄弟的选择可以蒸馏，不是树访问数。要用自己训练的模型再采，传 `--method tree --model 路径 --model-sha256 摘要`，单独编码成新 shard 时把同一摘要传给 `learn.py --policy-sha256`；使用 `--mix selfplay` 训练时旧公共 shard 在前，新 shard 在后，沿用此摘要，批量为4的倍数，须有足够的独立真访问菜单和已决赢家。均匀树对照不能入训。`--course c1` 是另列的训练课程，若使用须在相关阶段保持清单一致。
- 策略头只监督实际试过的候选；概率头用该次操作整串撤锁后**无未决**的真实联合质量，AV 头还要求同串达标。回放次数、相同前缀的不同后缀和独立配置数不能混用。`events.jsonl` 记录实际更新与采样，`summary.json` 记录损失、留出诊断、来源与文件摘要；训练内留出不等同于开发或盲测。
- `bench.py` 只接受公开开发清单，默认对同一权重跑裸网和树。省略 `--limit` 是全部24题，`--limit 8` 只是快筛。`--wall 2 --probes 128` 是两份**另列**的截榜：只收限额前已完成冷验并定价的串，不把最终赢者追溯到发现时。`run.json` 锁定命令、算法来源、模型、内核、配置和预算；逐题有原报告、初验候选与独立冷验收据。`summary.json` 的 `groups`、`bounded`、`paired_valid` 分别是完整分母、限额和剔除任一臂异常后的配对诊断。`--arms uniform beam b15_bare b15_tree` 可另跑独立对照，不传 `--model`；不能把这些对照当作新网络的训练教师。
- `python tools/axis100/bench.py promote 评测目录A 评测目录B --out 新目录` 只比较相同版本、设备和预算的完整开发双榜。需保留评测时的权重路径、同目录 `summary.json` 与 `events.jsonl`，以及完整逐题收据。按新组合与新主力过题（树权重2、裸权重1）、树总过、裸总过、树达标不同按法数（每题最多3）、较小的总 AV 后悔、较少的探针依次决胜；同分留旧。另列裸网冠军。后悔只比较已达题，参照是本次比较池里同题最快的已证 AV，不保证全局最优。额外一串补验和引导分支不进这份排名。
