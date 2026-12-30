"""Train an action ranker on successful strict trajectories (one JSON line per seed)."""
import argparse
import json
from pathlib import Path

import numpy as np
import torch
from torch import nn
from torch.nn import functional as F


def read_examples(paths, max_av):
    games = []
    for path in paths:
        with path.open(encoding="utf-8") as file:
            for line in file:
                outcome, menus = json.loads(line)
                if outcome["status"] != "win" or len(menus) != outcome["choices"]:
                    raise ValueError(f"{path}: not a complete winning trajectory")
                if outcome["av"] <= max_av:
                    games.append((outcome["seed"], menus))
    games.sort(key=lambda g: g[0])
    if not games or len({seed for seed, _ in games}) != len(games):
        raise ValueError("need successful examples with unique battle seeds")
    rows = [r for _, game in games for r in game]
    n = len(rows)
    if not n:
        raise ValueError("no decisions with alternatives")
    width = max(len(row["actions"]) for row in rows)
    state = np.array([r["state"] for r in rows], dtype=np.float32)
    actions = np.zeros((n, width, 36), dtype=np.float32)
    mask = np.zeros((n, width), dtype=bool)
    labels = np.array([r["label"] for r in rows], dtype=np.int64)
    for i, row in enumerate(rows):
        k = len(row["actions"])
        if not 0 <= labels[i] < k or k < 2:
            raise ValueError("invalid action or menu size")
        mask[i, :k] = True
        actions[i, :k] = row["actions"]
    if state.shape != (n, 104) or not np.isfinite(state).all() or not np.isfinite(actions).all():
        raise ValueError("invalid or non-finite decision features")
    print(f"{len(games)} wins, {n} choices, {mask.sum()} candidates, widest menu {width}")
    return state, actions, mask, labels


def export(model, path):
    layers = [
        {"weight": m.weight.detach().cpu().tolist(), "bias": m.bias.detach().cpu().tolist()}
        for m in model if isinstance(m, nn.Linear)
    ]
    path.write_text(json.dumps({"version": 1, "layers": layers}, allow_nan=False, separators=(",", ":")),
                    encoding="utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("data", type=Path, nargs="+")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--epochs", type=int, default=120)
    parser.add_argument("--batch", type=int, default=512)
    parser.add_argument("--seed", type=int, default=480)
    parser.add_argument("--lr", type=float, default=0.005)
    parser.add_argument("--max-av", type=float, default=float("inf"))
    parser.add_argument("--stateless", action="store_true", help="drop state, keep candidate features including target stats")
    parser.add_argument("--linear", action="store_true", help="learn a fixed ranking of buttons and targets only")
    args = parser.parse_args()
    if args.epochs < 1 or args.batch < 1 or not 0 < args.lr < float("inf"):
        parser.error("epochs, batch and learning rate must be positive and finite")
    if any(path.resolve() == args.out.resolve() for path in args.data):
        parser.error("output weights must not overwrite training examples")

    torch.manual_seed(args.seed)
    torch.set_num_threads(4)
    device = torch.device("cuda" if torch.cuda.is_available() else "cpu")
    print(torch.__version__, torch.cuda.get_device_name(0) if device.type == "cuda" else "CPU")
    states, actions, mask, labels = [torch.as_tensor(a, device=device)
                                     for a in read_examples(args.data, args.max_av)]
    if args.linear:
        # Without interactions, common state cancels in softmax. Also drop target HP/energy/toughness.
        actions[:, :, 33:] = 0
        model = nn.Sequential(nn.Linear(140, 1)).to(device)
        nn.init.zeros_(model[0].weight)
        nn.init.zeros_(model[0].bias)
        model[0].bias.requires_grad_(False)
    else:
        model = nn.Sequential(nn.Linear(140, 64), nn.ReLU(), nn.Linear(64, 32), nn.ReLU(),
                              nn.Linear(32, 1)).to(device)
    print(sum(p.numel() for p in model.parameters()), "parameters")
    opt = torch.optim.AdamW(model.parameters(), lr=args.lr, weight_decay=.001 if args.linear else .01)
    if args.stateless or args.linear:
        states.zero_()
        # Keep state columns zero at export as the runtime always supplies the real state.
        with torch.no_grad():
            model[0].weight[:, :states.shape[1]].zero_()

    def scores(i):
        s = states[i, None, :].expand(-1, actions.shape[1], -1)
        logits = model(torch.cat([s, actions[i]], dim=-1)).squeeze(-1)
        return logits.masked_fill(~mask[i], -torch.inf)

    for epoch in range(args.epochs):
        for idx in torch.randperm(len(labels), device=device).split(args.batch):
            loss = F.cross_entropy(scores(idx), labels[idx])
            opt.zero_grad(set_to_none=True)
            loss.backward()
            opt.step()
        if epoch in {0, 9, 29, args.epochs - 1}:
            with torch.no_grad():
                logits = scores(slice(None))
                acc = (logits.argmax(dim=-1) == labels).float().mean()
                print(f"epoch {epoch + 1}: train CE={F.cross_entropy(logits, labels):.5f}, top1={acc:.4f}")
    export(model, args.out)


if __name__ == "__main__":
    main()
