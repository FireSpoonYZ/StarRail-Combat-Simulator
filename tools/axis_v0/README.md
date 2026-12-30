# Axis Transformer v0 — 纯生成技术验证

**先生成并冻结候选，再接模拟器。** v0 只研究四人、两波、每波至多三个初始敌人的混沌单路；不支持额外随机硬条件、跨路装备核验或任意召唤物点选。不处理 431 键长轴。没有强化学习、价值头、战斗状态、菜单掩码、语法掩码或搜索树。

## 复现

在仓库根目录，使用现有的 4.8 数据 `target/tbg-480`、`tools/axis*`、历史训练档和 CUDA PyTorch 环境。使用**同一版源码**编译两个示例，勿覆盖原实验可执行文件。每次生成用全新的 OUT：

```bash
set -euo pipefail
BUILD=target/axis-transformer-v0/build
OUT=target/axis-transformer-v0/repro-01
mise x rust@1.99.1 -- cargo build --locked --offline -j 2 --release -p hsr_kernel \
  --example axis_search --example axis_v0_review --target-dir "$BUILD"
py() { mise x -- target/peak-venv/Scripts/python.exe -B -X utf8 "$@"; }
for step in generate judge recheck verify report; do
  py "tools/axis_v0/$step.py" "$OUT"
done
```

在本机已有的全量模型上，仅生成 64 条不经修补的字符串（不是验收结果）：

```bash
RUN=target/axis-transformer-v0/current
mise x -- target/peak-venv/Scripts/python.exe -B -X utf8 tools/axis_v0/generate.py "$RUN" --input "$RUN/example-input.json"
```

输入为 `{name, config, target}`。全量模型见过示例，所以不能用这条命令重现**留出**预测。留出预测以原 `candidates.jsonl` 及分折清单为准。保留全量模型权重，不保存六个交叉验证权重。CUDA 采样不保证换设备/版本后逐字一致。

## 实验口径

- `corpus.py`：校验 `target/axis100-night8/learn/l7/reprobe1/axes.jsonl` 整文件和逐条键摘要。134 条轴、697 键，73 个配置，26 种无序队伍。按配置聚合多解；同队留出仅纳入有其他配置的 17 队 64 题；整队留出按四人集合分组；各做三折。全量另跑原 `roster.load_split('dev')` 24 题，配置不重叠，其中 4 队在训练集出现过。未把旧盲测当新榜。
- 输入为目标/初始资源、四角色及静态技能/配装特征、六个敌人位置的静态摘要，不输入题号、参考答案长度、成绩或任何局内观测。复用 Axis100 的静态特征，不等于完整技能模拟。输出为 39 个预定义符号（含 PAD/BOS/EOS）。施法者与变体合为一词，手选目标单独一词；全体和自身不输出名单。
- `generate.py`：6 层、256 宽、8 头的因果自注意力，交叉熵只监督下一个输出词含 EOS，忽略右侧补齐。每折独立从零训练 360 步。每题第 1 条贪心、其余 63 条温度 1 多项式采样，最长 48 词含 BOS，缺 EOS 不修复。检索对照按共有角色数、同槽角色数、静态特征距离排序，取训练集前 64 条原串；重复均占名额。等候选预算而非等去重数、等墙钟。
- `judge.py`：对已生成串逐键匹配，若不同世界有多个可绑定的完整 Button，按已见概率质量选一个。之后只冷验这条固定轴，严格匹配时机、来源、命令、目标与绑定；不跨分支改招或合并自动目标。缺 EOS、冗余目标、首键不合法、提前胜利和 EOS 用尽后仍需操作均不算完整达标。相同题及串共享计分。绑定 cap 64，冻结冷验 cap 128，预算夹线重试 512；cap 是枚举分裂数，不是种子数。
- `recheck.py`：仅对未能绑定且有预算缺口的串用 cap 512 重试；已绑定的未决或达标但仍有预算缺口的轴原样冷验至上限 8192。未知质量保留在分母。通过使用概率下界与目标比较，未全决的 AV 是达标 AV 上界。绑定不完整或不可执行不表明题目无解。
- `verify.py`：各题各臂从已证通过者按达标 AV、概率下界、长度排序，先冻结胜者及未决诊断集合，再用不参与提案/排名的 128 个自然种子逐条重建。只支持无确认绑定的单路 MoC。原生胜、无阵亡、严格消费全部键、总轮次及 AV 同时合规才计成功。每轴 AV 取第 ceil(α×128) 个达标时间，不是最快胜局。未决诊断不回填主榜。
- `report.py`：审计分组、绑定、种子与逐局结果，输出 `summary.json` 和 `winners.jsonl`。后者含入选操作、首次生成序号、冻结目标、概率上下界、达标 AV 上界与采样统计；原始证据在 `scores/`、`recheck/`（同名覆盖）、`frozen.json`、`natural/`。直接运行报告只重算上述两个汇总文件。

实验结果见本机 `target/axis-transformer-v0/current/REPORT.md`。该目录与模型文件均在忽略路径中，勿清理 target。
