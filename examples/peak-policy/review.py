"""Cold replay a peak_policy --save recording and print a compact, ordered Chinese move sheet."""
import argparse
import json
import math
import subprocess
import sys
import tempfile
from pathlib import Path

NAMES = {
    "UID_1506": "银狼", "UID_1501": "火花", "UID_1511": "虚照", "UID_1503": "真珠",
    "Monster_503501202": "王棋", "BattleEvent_20053": "选杯", "BattleEvent_20042": "射击",
    "BattleEvent_70002": "欢愉事件", "BattleEvent_20043": "关卡事件 20043", "__LEVEL__": "",
    "Monster_503202301_1": "左杯", "Monster_503203301_1": "右杯",
    "Monster_503202301_2": "左内杯", "Monster_503203301_2": "右内杯",
    "Monster_503202301_3": "左外杯", "Monster_503203301_3": "右外杯",
}
WINDOWS = {
    "Opening": "开场", "Primary": "主行动", "Insert": "插入", "Continuous": "连续行动中",
    "AfterAction": "行动后", "AfterTurn": "回合后", "BeforeAction": "行动前",
    "BetweenEnemyActions": "两动之间", "Confirm": "确认",
}


def describe(command):
    if command == "Wait":
        return "等待，不插大"
    if command == "Confirm":
        return "确认"
    cast = command["Cast"]
    actor, skill, targets = cast["actor"], cast["skill_key"], cast["targets"]
    if len(targets) > 1:
        target = f"群体（{len(targets)} 个）"
    else:
        target = NAMES.get(targets[0], targets[0]) if targets else "自动"
    if actor.startswith("BattleEvent_"):
        return f"{NAMES.get(actor, actor)} → {target}"
    button = {"Skill": "战技", "Basic": "普攻", "Ultimate": "终结技"}[cast["kind"]]
    if actor == "UID_1501":
        button = {"Skill21": "追加战技", "Skill11": "普攻收尾"}.get(skill, button)
    return f"{NAMES.get(actor, actor)}{button} → {target}"


def moves(steps, timing):
    # Only collapse identical adjacent repeats, never across an interrupt or changed target.
    i = 0
    while i < len(steps):
        step = steps[i]
        a, c = step["anchor"], step["command"]
        j = i + 1
        if a["window"] in ("Confirm", "Continuous"):
            while j < len(steps):
                b = steps[j]["anchor"]
                if (steps[j]["command"] != c or timing[i] != timing[j]
                        or any(a[k] != b[k] for k in ("window", "actor", "turn", "wave"))):
                    break
                j += 1
        title = NAMES.get(a["actor"], a["actor"]) + WINDOWS[a["window"]]
        action = describe(c)
        if j != i + 1:
            action += f" × {j - i}"
        span = str(i + 1) if j == i + 1 else f"{i + 1}–{j}"
        yield f"| {span} | {timing[i]:.2f} | {a['turn']} · {title} | {action} |"
        i = j


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("recording", type=Path)
    parser.add_argument("--binary", default="target/release/examples/axis_replay")
    parser.add_argument("--out", type=Path, help="optional Markdown output instead of stdout")
    parser.add_argument("--axis", type=Path, help="also export a strict axis_replay review file")
    args = parser.parse_args()
    paths = [p.resolve() for p in (args.recording, args.out, args.axis) if p]
    if len(set(paths)) != len(paths):
        parser.error("use separate recording, Markdown and axis files")
    data = json.loads(args.recording.read_bytes())
    row, steps, timing = data["row"], data["steps"], data["timing"]
    if row["status"] != "win" or len(steps) != len(timing) or len(steps) != row["inputs"]:
        raise ValueError("not a complete winning recording")
    seed = row["seed"]
    review = {"steps": steps, "searchSeeds": [], "verificationSeeds": [seed], "traceSeed": seed}
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "axis.json"
        path.write_text(json.dumps(review), encoding="utf-8")
        result = json.loads(subprocess.check_output([args.binary, str(path)], timeout=60))
    summary, trace = result["summary"], result["trace"]
    outcome = summary["outcome"]
    if not isinstance(outcome, dict) or "Victory" not in outcome:
        raise ValueError(f"replay stopped after {summary['consumed']} inputs without a strict victory")
    score = outcome["Victory"]["Peak"]
    if (score != data["score"] or summary["consumed"] != len(steps) or summary["seed"] != seed
            or trace["prefix"] != steps or trace.get("controls")
            or any(e["source"] != "Natural" for e in trace["random"])
            or not math.isclose(result["snapshot"]["av"], row["av"], abs_tol=1e-8)):
        raise ValueError("uncontrolled replay does not match the recorded victory")
    # BeforeAction waits still carry the previous action number, but the new turn's AV.
    turn_av = {}
    for turn in trace["turns"]:
        av = turn_av.setdefault(turn["turn_id"], turn["av"])
        if not math.isclose(av, turn["av"], abs_tol=1e-8):
            raise ValueError("ambiguous replay time within a turn")
    if any(not math.isclose(t, turn_av[step["anchor"]["turn"]], abs_tol=1e-8)
           for t, step in zip(timing, steps, strict=True)):
        raise ValueError("recorded input time differs from replay")
    lines = [
        f"# 绝境王棋 · {score['cycles']} 轮 · {row['av']:.2f} AV",
        "",
        f"种子 {seed}，trial {row['trial']}（从 0 开始），{len(steps)} 步，"
        f"{len(trace['random'])} 次自然抽取，阵亡 {len(score['avatar_deaths'])} 人。"
        "已在原种子从头严格回放。这是单局候选，不是跨随机结果的固定轴成功率。",
        "",
        "按步号执行；AV 是发现局的参考读数，同 AV 也不能换序。时机列是回合编号和当前窗口，"
        "操作列才是按键者。×N 表示这一行共按 N 次。等待和确认也计步。若战技点不足或窗口不同，请停止，不能自动补招。",
        "",
        "| 步号 | AV | 时机 | 操作与目标 |",
        "|---:|---:|:---|:---|",
        *moves(steps, timing),
    ]
    text = "\n".join(lines) + "\n"
    if args.axis:
        del review["traceSeed"]
        args.axis.write_text(json.dumps(review, separators=(",", ":")) + "\n",
                             encoding="utf-8", newline="\n")
    if args.out:
        args.out.write_text(text, encoding="utf-8", newline="\n")
    else:
        sys.stdout.buffer.write(text.encode("utf-8"))


if __name__ == "__main__":
    main()
