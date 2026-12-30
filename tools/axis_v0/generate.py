"""Pure offline SFT and free generation. No live simulator, menu, reward or beam."""
import argparse
import json
import math
from pathlib import Path
from time import perf_counter

import numpy as np
import torch
from torch import nn
from torch.nn import functional as F

from corpus import BOS, EOS, PAD, SOURCE_SHA, VOCAB, Problem, encode, load, splits

WIDTH = 256
DEPTH = 6
LIMIT = 48
N = 64
SEED = 480031
STEPS = 360
BATCH = 32


class AxisGPT(nn.Module):
    def __init__(self):
        super().__init__()
        self.context = nn.Linear(encode.FEATURES, WIDTH)
        self.embed = nn.Embedding(len(VOCAB), WIDTH)
        self.pos = nn.Parameter(torch.randn(1, 11 + LIMIT, WIDTH) * 0.02)
        self.blocks = nn.ModuleList([
            nn.TransformerEncoderLayer(WIDTH, 8, WIDTH * 4, dropout=0.1,
                                       activation='gelu', batch_first=True, norm_first=True)
            for _ in range(DEPTH)
        ])
        self.head = nn.Sequential(nn.LayerNorm(WIDTH), nn.Linear(WIDTH, len(VOCAB)))
        nn.init.normal_(self.embed.weight, std=0.04)
        self.register_buffer('mask', torch.ones(11 + LIMIT, 11 + LIMIT, dtype=torch.bool).triu(1),
                             persistent=False)

    def forward(self, features, words):
        x = torch.cat((self.context(features), self.embed(words)), dim=1)
        size = x.size(1)
        x = x + self.pos[:, :size]
        for layer in self.blocks:
            x = layer(x, src_mask=self.mask[:size, :size], is_causal=True)
        return self.head(x[:, features.size(1):])


def fit(tasks, labels, train, device):
    torch.manual_seed(SEED)
    model = AxisGPT().to(device)
    pairs = [(k, seq) for k in train for seq in labels[k]]
    inputs = torch.tensor(np.stack([tasks[k].features for k, _ in pairs]), device=device)
    size = max(len(s) for _, s in pairs)
    assert size <= LIMIT
    words = torch.tensor([s + [PAD] * (size - len(s)) for _, s in pairs], device=device)
    opt = torch.optim.AdamW(model.parameters(), lr=0.00035, weight_decay=0.01,
                            fused=device == 'cuda')
    curve = {}
    for step in range(1, STEPS + 1):
        lr = min(1., step / 20) * (0.55 + 0.45 * math.cos(math.pi * step / STEPS))
        opt.param_groups[0]['lr'] = 0.00035 * lr
        idx = torch.randint(len(words), (BATCH,), device=device)
        x, y = inputs[idx], words[idx]
        opt.zero_grad(set_to_none=True)
        with torch.autocast(device, dtype=torch.bfloat16, enabled=device == 'cuda'):
            logits = model(x, y[:, :-1])
            loss = F.cross_entropy(logits.transpose(1, 2), y[:, 1:], ignore_index=PAD)
        loss.backward()
        nn.utils.clip_grad_norm_(model.parameters(), 1., error_if_nonfinite=True)
        opt.step()
        if step in (1, 60, 180, STEPS):
            curve[step] = round(loss.item(), 5)
    return model.eval(), curve


@torch.inference_mode()
def generate(model, tasks, device, n=N):
    """Rank zero is greedy. All other samples use unmodified softmax at temperature 1."""
    sequences = []
    for start in range(0, len(tasks), 8):
        features = np.stack([t.features for t in tasks[start:start + 8]])
        x = torch.tensor(features, device=device).repeat_interleave(n, dim=0)
        s = torch.full((len(x), 1), BOS, device=device, dtype=torch.long)
        for _ in range(LIMIT - 1):
            with torch.autocast(device, dtype=torch.bfloat16, enabled=device == 'cuda'):
                logits = model(x, s)[:, -1].float()
            next_word = torch.multinomial(logits.softmax(-1), 1)
            next_word[::n] = logits[::n].argmax(-1, keepdim=True)
            s = torch.cat((s, next_word), dim=1)
            if (s == EOS).any(dim=1).all():
                break
        for batch in s.reshape(-1, n, s.size(1)).tolist():
            sequences.append([seq[:seq.index(EOS) + 1] if EOS in seq else seq for seq in batch])
    return sequences


def nearest(task, tasks, train, labels):
    # Simple retrieval: same slots, same party, then distance between static features.
    def distance(k):
        other = tasks[k]
        overlap = len(set(task.team).intersection(other.team))
        slots = sum(x == y for x, y in zip(task.players, other.players))
        return -overlap, -slots, np.linalg.norm(task.features - other.features), k

    return [s for k in sorted(train, key=distance) for s in labels[k]][:N]


def run(out, device):
    out.mkdir(parents=True, exist_ok=False)
    tasks, labels, dev = load()
    model_info = dict(device=device, torch=torch.__version__, vocab=VOCAB, source=SOURCE_SHA,
                      seed=SEED, steps=STEPS, width=WIDTH, depth=DEPTH, batch=BATCH, limit=LIMIT,
                      samples=N, folds={})
    if device == 'cuda':
        model_info['gpu'] = torch.cuda.get_device_name()
    jobs = list(splits(tasks)) + [('full', sorted(tasks), [])]
    with (out / 'candidates.jsonl').open('x', encoding='utf8') as f:
        for name, train, held in jobs:
            if name == 'full':
                tests = [('train', tasks[k]) for k in train] + [('dev', t) for t in dev]
            else:
                tests = [(name[:-1], tasks[k]) for k in held]
            before = perf_counter()
            model, curve = fit(tasks, labels, train, device)
            after = perf_counter()
            if name == 'full':
                torch.save(model.state_dict(), out / 'model.pt')
                model_info['parameters'] = sum(p.numel() for p in model.parameters())
            torch.manual_seed(SEED + 1)
            start = perf_counter()
            groups = generate(model, [t for _, t in tests], device)
            end = perf_counter()
            info = dict(train=train, test=[t.id for _, t in tests], curve=curve,
                        seconds_train=after - before, seconds_generate=end - start,
                        sequences=len(tests) * N)
            model_info['folds'][name] = info
            for (group, task), samples in zip(tests, groups, strict=True):
                arms = {'gpt': samples}
                if group != 'train':
                    arms['copy'] = nearest(task, tasks, train, labels)
                for arm, sequences in arms.items():
                    assert len(sequences) == N
                    row = dict(group=group, fold=name, id=task.id, name=task.name, arm=arm,
                               candidates=[' '.join(VOCAB[i] for i in s) for s in sequences])
                    print(json.dumps(row), file=f)
            f.flush()
            print(name, len(train), 'train inputs,', len(tests), 'eval inputs,',
                  round(after - before, 2), 's train,', round(end - start, 2), 's sample,',
                  'CE', curve, flush=True)
    if device == 'cuda':
        model_info['peak_vram_mib'] = round(torch.cuda.max_memory_allocated() / 2**20, 1)
    (out / 'run.json').write_text(json.dumps(model_info, indent=2), encoding='utf8')


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('out', type=Path)
    parser.add_argument('--input', type=Path, help='sample a {config,target} JSON with an existing run')
    args = parser.parse_args()
    device = 'cuda' if torch.cuda.is_available() else 'cpu'
    torch.set_num_threads(4)
    if args.input:
        prompt = json.loads(args.input.read_bytes())
        prompt.setdefault('name', 'custom')
        net = AxisGPT()
        net.load_state_dict(torch.load(args.out / 'model.pt', map_location='cpu', weights_only=True))
        torch.manual_seed(SEED + 1)
        for seq in generate(net.to(device).eval(), [Problem(prompt)], device)[0]:
            print(' '.join(VOCAB[i] for i in seq))
    else:
        run(args.out, device)
