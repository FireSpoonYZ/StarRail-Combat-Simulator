"""4.8.0 固定轴：独立搜索、冷验与菜单诊断。"""

import argparse
from collections import Counter
from decimal import Decimal, InvalidOperation
import json
import math
import os
from pathlib import Path


DEFAULT_TARGET = {"alpha": 0.8, "av": 180.0, "cycles": 0}


def natural(value: str) -> int:
    n = int(value)
    if n < 0:
        raise ValueError("应为非负整数")
    return n


def target_number(value: str) -> float:
    number = finite(value)
    try:
        if Decimal(value) == Decimal(str(number)):
            return number
    except InvalidOperation as exc:
        raise argparse.ArgumentTypeError("目标值超出十进制范围") from exc
    raise argparse.ArgumentTypeError("精度超出可保存范围；请明确指定可复现的十进制目标")


def parser() -> argparse.ArgumentParser:
    root = argparse.ArgumentParser(description=__doc__)
    commands = root.add_subparsers(dest="command", required=True)
    search = commands.add_parser("search", help="自主生成并冷验固定轴")
    verify = commands.add_parser("verify", help="从入场前无锁重算已给出的轴，不信任旧分数")
    probe = commands.add_parser("probe", help="检查固定前缀后的菜单和随机事件")
    search.add_argument("config", type=Path, help="BattleInput JSON")
    mode = search.add_mutually_exclusive_group(required=True)
    mode.add_argument("--model", type=Path, help="本地可信的 NumPy 策略权重（.npz）")
    mode.add_argument("--uniform", action="store_true", help="均匀先验基线，不加载模型")
    search.add_argument("--device", choices=["cpu"], default="cpu", help="NumPy 后端仅支持 CPU")
    search.add_argument("--simulations", type=natural, default=32, help="每根模拟预算；0 为无树单走")
    search.add_argument("--depth", type=natural, default=20, help="最多按钮数")
    search.add_argument("--verify-cap", type=natural, default=4096, help="每条成品的冷验分裂预算")
    search.add_argument("--top", type=int, default=3, help="最多输出的候选数")
    search.add_argument("--focus-limit", type=natural, default=2, help="每条探索路径最多主动提案数")
    search.add_argument("--seed", type=natural, default=0, help="搜索种子，不是概率样本")
    verify.add_argument("input", type=Path, help="report.json 或 Button[] JSON")
    verify.add_argument("--config", type=Path, help="仅 Button[] 输入需要的 BattleInput JSON")
    verify.add_argument("--axis", type=int, help="仅验第几条（从 1 数）；默认全部")
    probe.add_argument("config", type=Path, help="BattleInput JSON")
    probe.add_argument("--buttons", type=Path, help="report.json 或 Button[] JSON；默认空前缀")
    probe.add_argument("--axis", type=int, help="报告中的第几条（从 1 数）；默认第一条")
    probe.add_argument("--length", type=natural, help="仅使用前 N 个按钮")
    for sub in (search, verify):
        sub.add_argument("--alpha", type=target_number, help="要求的联合成功概率 (0, 1]；默认 0.8")
        sub.add_argument("--av", type=target_number, help="总 AV 上限；默认 180")
        sub.add_argument("--cycles", type=natural, help="原生总耗轮上限；默认 0")
        sub.add_argument("--condition", type=Path, help="硬条件 JSON；复核沿用原条件与目标，除非显式替换。裸网预测不编码此条件")
    for sub, cap in ((search, 32), (verify, 4096), (probe, 128)):
        budget = ("每次初始分裂预算；无菜单或胜局且预算截断时递增重试，重试最多 4 倍且不超过验收预算"
                  if sub is search else "每次冷验分裂预算")
        sub.add_argument("--cap", type=natural, default=cap, help=f"{budget}；默认 {cap}")
        sub.add_argument("--exe", type=Path, help="axis_search 可执行文件")
        sub.add_argument("--data", type=Path, help="锁版的 4.8.0 数据目录")
        sub.add_argument("--out", required=True, type=Path, help="新建结果目录（拒绝覆盖）")
    return root


def unique_object(pairs: list) -> dict:
    obj = {}
    for name, value in pairs:
        if name in obj:
            raise ValueError(f"JSON 键重复：{name!r}")
        obj[name] = value
    return obj


def finite(value: str) -> float:
    number = float(value)
    if not math.isfinite(number):
        raise ValueError(f"不是有限数：{value}")
    return number


def read_json(path: Path):
    try:
        text = path.read_text(encoding="utf-8-sig")
        obj = json.loads(text, object_pairs_hook=unique_object, parse_constant=finite, parse_float=finite)
        if isinstance(obj, dict) and isinstance(obj.get("target"), dict):
            # Retain the user's exact target tokens without imposing decimal rules on BattleInput.
            tokens = json.loads(text, parse_float=str)["target"]
            for key in ("alpha", "av"):
                if type(obj["target"].get(key)) is float:
                    target_number(tokens[key])
        return obj
    except (ValueError, argparse.ArgumentTypeError) as e:
        raise ValueError(f"{path}: {e}") from e


def _cast(command) -> bool:
    if not isinstance(command, dict) or command.keys() != {"Cast"}:
        return False
    cast = command["Cast"]
    return (isinstance(cast, dict) and cast.keys() == {"actor", "kind", "skill_key", "targets"}
            and all(isinstance(cast[k], str) for k in ("actor", "kind", "skill_key"))
            and isinstance(cast["targets"], list) and all(isinstance(t, str) for t in cast["targets"]))


def _anchor(anchor) -> bool:
    coords = {"wave", "turn", "spawn", "action", "occurrence"}
    if (not isinstance(anchor, dict) or anchor.keys() != coords | {"actor", "window", "source"}
            or not all(type(anchor[k]) is int for k in coords)
            or not all(isinstance(anchor[k], str) for k in ("actor", "window"))):
        return False
    source = anchor["source"]
    if source == "Turn":
        return True
    if not isinstance(source, dict) or len(source) != 1:
        return False
    kind, fields = next(iter(source.items()))
    required = {"Insert": {"site", "ordinal"}, "Continuous": {"insert", "step"},
                "Confirm": {"insert", "step", "press"}}
    if not isinstance(fields, dict) or fields.keys() != required.get(kind):
        return False
    insert = fields if kind == "Insert" else fields["insert"]
    if insert is None:
        return True
    # Serde otherwise accepts omitted Option fields as null, losing the recorded shape.
    site_keys = {"wave", "turn", "caster", "recipient", "ability", "modifier", "owner", "callback",
                 "path", "tags", "kind", "category"}
    return (isinstance(insert, dict) and insert.keys() == {"site", "ordinal"}
            and isinstance(insert["site"], dict) and insert["site"].keys() == site_keys)


def check_buttons(buttons: list) -> list:
    if not isinstance(buttons, list):
        raise ValueError("期待 Button[]")
    for i, button in enumerate(buttons, 1):
        if not isinstance(button, dict) or button.keys() != {"step", "binding"}:
            raise ValueError(f"按钮 {i} 需要 step 和 binding")
        step, binding = button["step"], button["binding"]
        if not isinstance(step, dict) or step.keys() != {"anchor", "command"} or not _anchor(step["anchor"]):
            raise ValueError(f"按钮 {i} 缺失完整 step 或 anchor.source，不能从复核局补齐")
        command = step["command"]
        if command == "Confirm":
            if not _cast(binding):
                raise ValueError(f"按钮 {i} 的 Confirm 缺少绑定技能与目标")
        elif binding is not None or (command != "Wait" and not _cast(command)):
            raise ValueError(f"按钮 {i} 需要 Wait 或 Cast，binding 应为 null")
    return buttons


def selected(source, number: int | None) -> list[list]:
    if isinstance(source, list):
        axes = [{"buttons": source}]
    elif isinstance(source, dict) and isinstance(source.get("axes"), list):
        axes = source["axes"]
    else:
        raise ValueError("请输入 report.json 或 Button[]")
    if not axes:
        raise ValueError("报告中没有可复核的候选，不能据此推断无解")
    if number is not None:
        if not 1 <= number <= len(axes):
            raise ValueError(f"--axis 应在 1 到 {len(axes)} 之间")
        axes = [axes[number - 1]]
    if any(not isinstance(a, dict) for a in axes):
        raise ValueError("报告中的候选格式错误")
    return [check_buttons(a.get("buttons")) for a in axes]


def requirements(args, original: dict | None) -> tuple[dict, dict | None]:
    from pricing import validate_condition

    target, condition = DEFAULT_TARGET, None
    if original is not None:
        target = original.get("target")
        if not isinstance(target, dict) or target.keys() != DEFAULT_TARGET.keys() or "condition" not in original:
            raise ValueError("报告需要完整 target 和 condition（无条件为 null）")
        condition = original["condition"]
    target = {key: value if getattr(args, key) is None else getattr(args, key) for key, value in target.items()}
    for key in ("alpha", "av"):
        if type(target[key]) not in (int, float) or not math.isfinite(target[key]):
            raise ValueError(f"{key} 应为有限数")
    if not 0 < target["alpha"] <= 1 or target["av"] < 0 or type(target["cycles"]) is not int or target["cycles"] < 0:
        raise ValueError("需要 0 < alpha ≤ 1、AV ≥ 0、cycles 为非负整数")
    if args.condition is not None:
        condition = read_json(args.condition)
        if condition is None:
            raise ValueError("--condition 需要显式条件，不能是 null")
    validate_condition(condition)
    return target, condition


def probe_markdown(frame: dict) -> str:
    counts = Counter(row["status"] for row in frame["rows"])
    lines = ["# 固定前缀诊断", "", f"历史条数（不是概率）：{dict(counts)}。",
             "原始权重和事件轨迹见 probe.json 的 rows；view 对应下方菜单编号。未知和预算截断不是失败。", ""]
    for i, (view, menu) in enumerate(zip(frame["views"], frame["menus"], strict=True)):
        lines.extend([f"## 菜单 {i} · AV {view['av']} · 战技点 {view['bp']}", ""])
        for j, button in enumerate(menu):
            lines.append(f"    [{j}] {json.dumps(button, ensure_ascii=False)}")
        lines.append("")
    lines.extend(["## 动态随机点", "", "每项 probability 是当前历史上的条件权重，不是联合成功率；编号对应本次 trail。", ""])
    for i, point in enumerate(frame["points"]):
        lines.append(f"    [{i}] {json.dumps(point, ensure_ascii=False)}")
    return "\n".join(lines) + "\n"


def probe(args, kernel, config: dict) -> dict:
    buttons = []
    if args.buttons is not None:
        source = read_json(args.buttons)
        if isinstance(source, dict) and source.get("config") != config:
            raise ValueError("前缀报告与本次配置不一致")
        buttons = selected(source, 1 if args.axis is None else args.axis)[0]
    elif args.axis is not None:
        raise ValueError("--axis 需要 --buttons")
    if args.length is not None and args.length > len(buttons):
        raise ValueError("--length 超出按钮数")
    kernel.load(config)
    return kernel.probe(buttons[:args.length], cap=args.cap, detail=True, cold=True)


def verify(args, kernel) -> dict:
    from pricing import price

    source = read_json(args.input)
    sequences = selected(source, args.axis)
    if isinstance(source, list):
        if args.config is None:
            raise ValueError("复核 Button[] 需要 --config")
        config, original = read_json(args.config), None
    else:
        if args.config is not None:
            raise ValueError("报告自带配置；要更换配置请单独提供 Button[]")
        config, original = source.get("config"), source
    target, condition = requirements(args, original)
    kernel.load(config)
    axes = []
    for buttons in sequences:
        frame = kernel.probe(buttons, cap=args.cap, detail=True, cold=True)
        axes.append({"buttons": buttons, "price": price(frame, target, condition),
                     "windows": frame["windows"], "stats": frame["stats"]})
    return {"config": config, "target": target, "condition": condition, "axes": axes,
            "stats": {"verified": len(axes), "cap": args.cap}}


def search(args, kernel, config: dict) -> dict:
    from search import solve

    target, condition = requirements(args, None)
    if args.top <= 0:
        raise ValueError("--top 应为正整数")
    policy = None
    if args.model is not None:
        if args.model.suffix.lower() != ".npz":
            raise ValueError("--model 需要本工具生成的 NumPy .npz 权重")
        from model import Policy
        policy = Policy.load(args.model, device=args.device)
    report = solve(kernel, config, target, policy, condition=condition, simulations=args.simulations,
                   depth=args.depth, cap=args.cap, top=args.top, verify_cap=args.verify_cap,
                   seed=args.seed, focus_limit=args.focus_limit)
    report["stats"]["model"] = str(args.model) if args.model is not None else "uniform"
    return report


def run(args) -> None:
    if args.out.exists():
        raise FileExistsError(f"拒绝覆盖已有路径：{args.out}")
    from engine import Kernel

    with Kernel(exe=args.exe, data=args.data) as kernel:
        if args.command == "probe":
            report = probe(args, kernel, read_json(args.config))
        elif args.command == "verify":
            report = verify(args, kernel)
        else:
            report = search(args, kernel, read_json(args.config))
    if args.command == "probe":
        stem, markdown = "probe", probe_markdown(report)
    else:
        from display import render
        stem, markdown = "report", render(report)
    payload = json.dumps(report, ensure_ascii=False, allow_nan=False, indent=2)
    args.out.mkdir(parents=True, exist_ok=False)
    for suffix, text in (("json", payload + "\n"), ("md", markdown)):
        path = args.out / f"{stem}.{suffix}"
        with path.open("x", encoding="utf-8", newline="\n") as file:
            file.write(text)
        print(path)


def main(argv=None) -> None:
    for key in ("OMP_NUM_THREADS", "MKL_NUM_THREADS", "OPENBLAS_NUM_THREADS"):
        os.environ[key] = "1"
    cli = parser()
    args = cli.parse_args(argv)
    try:
        run(args)
    except (OSError, ValueError, OverflowError, RuntimeError, ImportError) as e:
        cli.error(str(e))


if __name__ == "__main__":
    main()
