# 4.8.0 固定轴搜索器

给定队伍、配装、关卡与目标，从空串开始搜一串**事先确定的按键**。每条随机历史都必须照同一串执行，不能根据暴击、选靶或插队临时改招。先看 `report.md` 的中文时间表；要复核请保留 `report.json`，它还记录了每个窗口的完整来源、确认绑定和目标顺序。

## 在仓库根目录用冻结模型搜一局

**构建前提**：本版配套的是 `19f7910` 工作树及其中原已存在的内核扩展，不是该提交的干净检出。若缺 `axis::coverage`、`Session::from_prepared_before_entry` 等 API，须先取得匹配的内核。增量包不包含用户预存改动，请勿用 `git reset` 或覆盖工作区来尝试修复。

在**仓库根目录**执行，以下使用 Bash、Python 3.12 和 Rust 1.99.1。已有锁版数据时跳过第一步。下载脚本需要 Git 和网络，准备的是 `TurnBasedGameData@dde48a7383175f4f12782d145f57c3054d3a5c93` 的战斗子集，不读取账号。

```sh
bash scripts/prepare-axis480.sh
mise x rust@1.99.1 -- cargo build -j1 --release --locked -p hsr_kernel --example axis_search
```

仓库和发布包中的 `examples/axis-search/model.npz` 是同一份推理权重。在 Python 3.12 环境中安装 NumPy（实测 2.5.5；如缺少，可在虚拟环境中运行 `python -m pip install numpy`）。**只需 CPU**，无需重新训练。以下先搜，再用相同冷验预算逐条复核，两个输出目录均需不存在：

```sh
python tools/axis/axis.py search examples/axis-search/silver-base.json \
  --model examples/axis-search/model.npz --alpha .8 --av 180 --cycles 0 --seed 480 \
  --simulations 16 --depth 32 --cap 32 --verify-cap 512 --top 3 --focus-limit 2 \
  --out target/axis-model-demo
python tools/axis/axis.py verify target/axis-model-demo/report.json \
  --cap 512 --out target/axis-model-verify
```

这是冻结网络引导的树搜索。改为 `--simulations 0`、换新 `--out` 即是裸网，不再用树补招。推理权重不含续训用的优化器；若没有权重，可先跑以下无网命令或在下文自行训练。

## 不需要模型的起点

```sh
python tools/axis/axis.py search examples/axis-search/break-base.json \
  --uniform --alpha 0.8 --av 180 --cycles 0 --seed 480 \
  --simulations 8 --depth 32 --cap 32 --verify-cap 512 --top 3 \
  --out target/axis-demo
```

`--uniform` 用均匀先验做树搜索，不加载模型。每条命令的 `--out` 必须是**新目录**；重复运行要改名。正常退出表示已生成报告，不表示过线。若 `axes` 非空，可从入场前用更大预算重新计算第一条：

```sh
python tools/axis/axis.py verify target/axis-demo/report.json \
  --axis 1 --cap 4096 --out target/axis-check
```

不传 `--axis` 时复核报告的全部候选。复核不读模型、旧分数或搜索缓存。若只有完整 `Button[]` JSON，改为 `verify 按键文件 --config 建局文件 ...`，不能据被复核局补造锚点或绑定。`Wait`、`Confirm` 各占一次输入；`Confirm` 的原技能及目标在 `binding`。时间表中的 AV 范围来自实际成功提交的窗口，不是可随意移动按键的区间。

`--exe` 和 `--data` 可指定内核可执行文件和同版数据目录，默认 `target/release/examples/axis_search`（Windows 加 `.exe`）和 `target/tbg-480`。未用 `mise` 时可直接用同版 `cargo`。本机单实例加载完整技能与紧凑表，四队开局峰值提交约 910 MiB（不含 Python）；分叉、缓存和模型另计。建议先在 CPU 上单进程、小预算试跑。

## 换队、换目标

复制任一 [示例 JSON](../../examples/axis-search/) 再改，不要改冻结的评测文件。输入是严格的 `BattleInput`，包括有序 `avatars`、`stageId`、`endgame`、训练与初始资源；`preBattle` 是建局配置，不是战斗内的示范轴。见[练度与装备](../../docs/axis-loadout.md)和[模式规则](../../docs/axis-modes.md)。

- 主测混沌回忆 `MEMORY_OF_CHAOS` 的单路上半。不能传非空 `challengeHistory`，不汇总整层星数。兼容 `ANOMALY_ARBITRATION` 原生胜败与耗轮，不额外证明王棋特殊目标。`APOCALYPTIC_SHADOW` 没有对应原生轮次，本入口拒绝。
- 默认 `--alpha .8 --av 180 --cycles 0`：原生获胜、全员生还、无阵亡、整串执行完、总 AV 在限内、原生总耗轮在限内，且满足硬条件的**联合概率**至少 80%。混沌按每波记录求和，0 轮不是 0 AV。`maxTurns` 只是内核运行保护，不替代目标。
- `--simulations 32` 是每个滚动根的模拟预算，不是整题次数。`--depth 20` 限按键数，`--top 3` 限保留候选数，`--seed 0` 控制探索与并列选择，不指定战斗随机结果。`--focus-limit 2` 允许每条路径主动关注至多两次已出现的随机事件，设 0 关闭；最终验收始终撤去探索锁。
- 搜索的 `--cap 32` 是每次探测新增随机分裂的初始上限。没有菜单和胜局且预算截断时可递增重试，最多 4 倍且重试不超过 `--verify-cap`。`--verify-cap 4096` 是每个候选的冷验预算。`verify`、`probe` 只用 `--cap`，默认分别 4096、128。花费以 `stats.probes`、`stats.chances` 和实耗时间为准。

### 读结果

`axes[].price` 中，`low` 是已证联合成功质量，`high` 还包含可能成功的未决质量，分母始终是原始全体历史。候选权重按内核 binary64 精确还原，每抽归一化，再沿历史相乘；不是搜索命中频率。门槛按 `Fraction(str(alpha))` 比较，命令行拒绝无法按浮点数最短十进制保真的 `--alpha`、`--av`。显示值舍入后贴线时以 `status` 为准。极小的正概率甚至可能显示为 0；用 `has_unknown` 判断是否仍有未决，不要只判断 `unknown == 0`。

| 结果 | 含义 |
|---|---|
| `pass` | 下界已过线。`price.av` 是在目标内最早能证明过线的总 AV；有未决时它是上界，不保证最快。 |
| `fail` | 上界仍低于门槛，只能否定这条固定串在这个目标下达标。 |
| `unknown` | 上下界夹住门槛。可增大冷验预算；未实现机制等缺口不一定能靠加预算消除。 |
| `axes: []` | 本次预算没产出候选，不能据此断言无解。 |

`unknown_by_status` 分列预算截断 `budget`、机制等缺口 `unknown`、偏离探索锁 `off_focus` 的原始质量；无锁冷验不应有 `off_focus`。要追查原因，使用相同配置、同额或更大的验收预算，重放有疑问的候选：

```sh
python tools/axis/axis.py probe examples/axis-search/break-base.json \
  --buttons target/axis-demo/report.json --axis 1 --cap 4096 --out target/axis-reason
```

在 `probe.json` 的 `rows` 中，`at` 是已提交的按键数，`trail` 给出依次发生的抽取，`status` 与 `detail` 说明停在哪里。`split cap` 可尝试提高预算；`draw depth limit` 是独立的抽取深度保护。遇 `submit:`、`resolve_random:` 或机制缺口，请保留相关行复查，不能记作成功或直接当作失败。

`times` 也会列出满足耗轮与条件但超 AV 的胜局，超时部分不计成功。`explanation` 非空时给出枚举支持上的等价条件；`null` 表示未给完整证书，不等于没有随机要求。模型的概率、AV 预测以及搜索访问数都不是证据。

### 指定随机硬条件

先 `probe` 看动态随机点与合法菜单。例如：

```sh
python tools/axis/axis.py probe examples/axis-search/silver-base.json \
  --cap 32 --out target/axis-events
```

`probe.json` 的 `points` 包含事件及各候选。要看中途的事件，加 `--buttons 同配置的报告.json --axis 1 --length N` 重放前 N 键；不填长度则重放整串。事件身份是 `after`（已成功提交的按键数，0 表示首键前）与**完整** `id`，不要用数组下标或事件种类代替。下面只演示如何把首个事件的第一个候选写成要求，并不表示它有利：

```sh
python - <<'PY'
import json
from pathlib import Path
point = json.loads(Path('target/axis-events/probe.json').read_text('utf-8'))['points'][0]
condition = {'must': {'after': point['after'], 'id': point['id'],
                      'values': [point['candidates'][0]['value']]}}
with open('target/axis-events/condition.json', 'x', encoding='utf-8') as f:
    json.dump(condition, f)
PY
python tools/axis/axis.py search examples/axis-search/silver-base.json \
  --uniform --alpha .70 --av 56 --condition target/axis-events/condition.json \
  --out target/axis-conditioned
```

`must` 要求出现且取值在列表中；`if` 要求若出现则匹配，未出现也满足。`and`、`or` 接非空条件列表，`not` 接单个条件。条件会收紧成功集合，**不会**把分母改成满足条件的质量。`natural`、`evidence`、`conditional` 分别是无条件限制时的成功率界、条件成立率界、可确定时的条件成功率，后者仅供诊断。`verify` 默认沿用原目标与条件；可显式替换目标字段或传另一份 `--condition`，不能用 `null` 文件清空条件。

**硬条件不是主动提案。** 树搜索和冷验用 `--condition` 计算原分母上的联合成功率。v0 裸网不编码自定义硬条件，因此 `--simulations 0` 不能据此更换按键，预测的概率和 AV 也不是该硬条件下的联合预报。主动 `focus` 只帮助探索，最终撤锁，不会额外收紧验收条件。

## 另外两种无网搜索

以下两种方法从空串试按，不读权重或既有操作；输出同样的 `report.md`、`report.json`，可用 `axis.py verify` 独立复核。两者的成绩都**不是模型学会了某条轴**，也不加入后文的五组统计。

```sh
python tools/axis/beam.py examples/axis-search/carry-base.json \
  --width 14 --depth 24 --cap 12 --verify-cap 512 --verify-limit 16 --top 1 \
  --seed 480 --alpha .8 --av 180 --cycles 0 --out target/axis-beam
python tools/axis/lookahead.py examples/axis-search/carry-base.json \
  --attempts 3 --depth 32 --cap 12 --verify-cap 512 \
  --seed 480 --alpha .8 --av 180 --cycles 0 --out target/axis-lookahead
```

- `beam.py`（束搜索）保留多条有竞争力的前缀。按波次、敌方血量和韧性、AV、等待次数等公开进度排序，每层最多保留 `--width` 条。热探可按支持该键的历史加临时锁（`--no-focus` 关闭），回放和重试可能超过初始 `--cap`。最多冷验 `--verify-limit` 串，找到 `--top` 条达标轴即停，**不保证全局最快**。可加 `--condition`；所有正式价格都用无锁重放后的联合概率。`stats.pinned_probes` 记录带临时锁的热探次数。
- `lookahead.py`（单步前瞻）每个窗口试当前可见的所有实际按钮，按公开进展选一个，`--attempts` 为从空串重开的次数。无 `--condition` 或网络选项。启发分只作探索排序，不是通关概率。已见窗口都超时时可能终止这一路采集，不能据此说未决历史全失败。

## 自训与独立评测

均匀搜索、两种无网搜索、探测和复核只需 Python 标准库加内核。训练及模型推理在 CPU 上使用 NumPy。网络有 30,242 个参数，只加载匹配的本地 `.npz` 权重。下面的训练路径独立于发布包：

```sh
python tools/axis/dataset.py
python tools/axis/train.py --out target/axis-train --rounds 2 --seed 480 \
  --simulations 5 --depth 32 --cap 8 --verify-cap 128 --focus-limit 2 \
  --updates 4 --batch 64 --replay 512 --dev-every 1 --device cpu
python tools/axis/axis.py search examples/axis-search/carry-base.json \
  --model target/axis-train/best.npz --simulations 0 --depth 32 --out target/axis-greedy
python tools/axis/evaluate.py --split dev --initial target/axis-train/initial.npz \
  --model target/axis-train/best.npz --out target/axis-dev \
  --simulations 16 --depth 32 --cap 32 --verify-cap 512 --top 3 --focus-limit 2 --seed 480
```

- `train.py` 从零初始化，用训练题自主搜索得到的策略分布和同串冷验标签更新，未决不当 0；达不到门槛时不造 AV 标签。每轮打乱训练题，`--updates` 是有样本时每题更新次数，`--batch` 是每批上限，`--replay` 限回放决策条数。开发集只做无树验证，按通过数、下界总和、通过题的负 AV 总和依次晋级；完全同分取较新轮。
- 默认只用常规树搜索自采。可选两种额外自采，**二选一**：`--explore-attempts 3` 在每轮常规题结束后（除末轮）追加三次单步前瞻；`--beam-explore` 只在首轮常规题结束后追加一次**无锁**束搜索（宽 14、深 24、最多冷验 16 串、留 1 串）。两者都只对本次训练尚未实际选中并完全证实达标的配装生效，每套只用清单首个目标，沿用训练的 `--cap` 和 `--verify-cap`。一轮即结束的训练不会追加采集。
- 额外自采从空串起步，不读旧轴或外部答案。只收本次选中且无锁冷验完全已决、达标的串，按配装和完整按键去重，供**后续**批次使用；每批至多 1/4 来自此池，同一条最多 3 步。只对实际试过的按钮训练该次抉择，不把未评分的提案或停止动作当负例。`kind=exploration` 记录额外开销与入选原件，`exploration_draws` 是实际抽到的额外步数，不计入常规训练题数、开发成绩或盲测。
- `events.jsonl` 记录任务、预算、统计和晋级。训练题的首选候选是冷验排序结果，**不一定**是更新模型的轨迹；`stats.selected`、`selected_p` 和 `selected_av` 对应实际选中的同一串。标签数按决策步计，不等于独立通关轴数。
- `initial.npz` 是本次启动的状态，`last.npz` 为末轮，`best.npz` 为开发集晋级权重。`--resume` 接自己的检查点、另建输出目录，重新开始回放；作未训练对照要留第一次冷启动的 `initial.npz`。`search --model ... --simulations 0` 是裸网单走，不用树补招；设为正数则用网络引导树搜索。
- [切分清单](../../examples/axis-search/split.json) 有 20 套配置、28 题。`break` 流萤击破、`carry` 银枝、`dot` 灼烧混合、`silver` 欢愉各有两套训练装及各一套同阵容未见的开发装和测试装。`alt` 四套整组留出：黑塔、翡翠、飞霄未进其他集合，部分辅助共享。全员 80 级、50% 初能比，初始战技点 2 或 3；混沌 1038 上路主要是 `30128011`，银狼为 `30128041`，`alt-stage2` 为 `30128021`。部分强配很高，例如 `dot` 的 base/dev/test 全队 E6S5、`carry` 主位 E6S5；不是普通账号分布。
- `evaluate.py --split train` 或 `--split dev` 可重复传 `--task 题名` 缩小烟测。**冻结模型与预算后**才用 `--split blind` 全跑 test + holdout，禁止挑题或回流调参。主档 8 套和银狼 AV≤56、α=.70/.80 的两个附加任务分报，不能当作 10 套独立配装。
- 五组对照为初始裸网、冻结裸网、均匀先验树搜索、冻结网络树搜索、关闭主动提案的冻结网络树搜索。`uniform` 同时去掉网络先验和网络估值，不是单独换先验。各组共用深度与分裂预算，但实际工作量不同，请同时看 `probes`、`chances` 和耗时。
- `run.json` 记录版本、哈希、目标和参数；各题各组有 `report.json` 及独立无锁冷验 `audit.json`。`summary.json` 的 `first` 是冷验排序后的首位，不是 `stats.selected`。有达标轴时必排在前面，因此 `first` 与 `any` 的达标数相同；它们不是两次独立尝试。合格轴分别按完整串和去锚后的命令及绑定去重。裸网误差只比较完整已决的同串，AV 误差只统计达标者；各列另报分母。套数少、预算有限，不能外推为所有关卡或实机胜率。
