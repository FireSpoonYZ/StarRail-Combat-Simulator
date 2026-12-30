"""One public-state transformer, independent dynamic action queries, and two masked values."""

import math
from pathlib import Path
import tempfile

import numpy as np
import torch
from torch import nn
from torch.nn import functional as F

import encode


_VERSION = 1
# width, number of residual blocks; head width is 64 in both variants.
_SIZES = {'large': (1024, 8), 'small': (128, 3)}
_AV = 100.


def _attention(q, k, v, bias):
    def heads(x):
        return x.unflatten(-1, (-1, 64)).transpose(1, 2)

    x = F.scaled_dot_product_attention(heads(q), heads(k), heads(v), attn_mask=bias)
    return x.transpose(1, 2).flatten(2)


class _Block(nn.Module):
    def __init__(self, width):
        super().__init__()
        self.pre = nn.LayerNorm(width)
        self.qkv = nn.Linear(width, 3 * width, bias=False)
        self.out = nn.Linear(width, width, bias=False)
        self.ff = nn.Sequential(nn.LayerNorm(width), nn.Linear(width, 4 * width),
                                nn.GELU(approximate='tanh'), nn.Linear(4 * width, width))

    def forward(self, x, bias):
        q, k, v = self.qkv(self.pre(x)).chunk(3, dim=-1)
        x = x + self.out(_attention(q, k, v, bias))
        return x + self.ff(x)


class _Network(nn.Module):
    def __init__(self, size):
        super().__init__()
        width, depth = _SIZES[size]
        self.token = nn.Sequential(nn.Linear(encode.FEATURES - 1, width), nn.LayerNorm(width))
        self.blocks = nn.ModuleList(_Block(width) for _ in range(depth))
        self.norm = nn.LayerNorm(width)
        self.p = nn.Linear(width, 1)
        self.av = nn.Linear(width, 1)
        self.action = nn.Sequential(nn.Linear(encode.FEATURES, width), nn.LayerNorm(width))
        self.kv = nn.Linear(width, 2 * width, bias=False)
        self.q = nn.Linear(width, width, bias=False)
        self.read = nn.Linear(width, width, bias=False)
        self.query = nn.Linear(width, width)

    def forward(self, tokens, token_mask, actions, action_mask):
        # A world's mass, not its sample count, multiplies its attention weight.
        mass = tokens[..., encode.MASS].masked_fill(~token_mask, 0)
        bias = mass.log()[:, None, None, :]
        x = self.token(tokens[..., 1:])  # Schema 1 puts mass first.
        for block in self.blocks:
            x = block(x, bias)
        x = self.norm(x)
        state = x[:, 0]
        # Neither values nor other logits can see the searched subset of a menu.
        action = self.action(actions)
        k, v = self.kv(x).chunk(2, dim=-1)
        choice = action + self.read(_attention(self.q(action), k, v, bias))
        logits = (choice.float() * self.query(state).float()[:, None]).sum(-1) / x.shape[-1] ** .5
        raw_p = self.p(state).squeeze(-1).float()
        av = F.softplus(self.av(state).squeeze(-1).float())
        return logits.masked_fill(~action_mask, -torch.inf), raw_p, av


def _labels(batch):
    if not batch:
        raise ValueError('empty batch')
    n, m = len(batch), max(len(row[0].actions) for row in batch)
    pi = np.zeros((n, m), np.float32)
    tested = np.zeros((n, m), bool)
    values = np.zeros((n, 2), np.float32)
    weights = np.zeros((n, 3), np.float32)
    for i, row in enumerate(batch):
        sample, target, p, av = row[:4]
        if len(row) not in (4, 5):
            raise ValueError('expected sample, policy, p, AV and optional weight')
        w = row[4] if len(row) == 5 else 1.
        if not 0 < w < math.inf:
            raise ValueError('invalid sample weight')
        if target is not None:
            if len(target) != len(sample.actions):
                raise ValueError('policy must match action menu')
            for j, prob in enumerate(target):
                if prob is not None:
                    if not 0 <= prob <= 1:
                        raise ValueError('invalid policy probability')
                    pi[i, j], tested[i, j] = prob, True
            if abs(float(pi[i].sum()) - 1) > 1e-5:
                raise ValueError('policy probabilities must sum to one')
            if tested[i].sum() >= 2:
                weights[i, 0] = w
        if p is not None:
            if not 0 <= p <= 1:
                raise ValueError('invalid probability label')
            values[i, 0], weights[i, 1] = p, w
        if av is not None:
            if p is None or not 0 <= av < math.inf:
                raise ValueError('AV requires an observed probability and a finite nonnegative clock')
            values[i, 1], weights[i, 2] = av / _AV, w
    if not np.isfinite(weights).all() or not np.isfinite(values).all() or not weights.any():
        raise ValueError('no finite training signal')
    return pi, tested, values, weights


class Policy:
    """From-scratch FP32 parameters. CUDA mixed precision is BF16; loss is always FP32."""

    def __init__(self, size='large', device='cpu', seed=480, amp=True):
        if size not in _SIZES or device not in ('cpu', 'cuda'):
            raise ValueError('expected large/small on cpu/cuda')
        self.size, self.device, self.seed = size, device, seed
        self.amp = bool(amp and device == 'cuda')
        with torch.random.fork_rng(devices=[]):
            torch.random.default_generator.manual_seed(seed)
            self.model = _Network(size).to(device)
        self.n_params = sum(p.numel() for p in self.model.parameters() if p.requires_grad)
        self.steps = 0
        self.optimizer = None

    @staticmethod
    def encode(*args, **kwargs):
        return encode.encode(*args, **kwargs)

    def _forward(self, samples):
        data = encode.batch(samples)
        if (data['tokens'][:, 0, encode.MASS] <= 0).any():
            raise ValueError('missing goal token')
        inputs = {name: torch.as_tensor(array, device=self.device) for name, array in data.items()}
        with torch.autocast(device_type=self.device, dtype=torch.bfloat16, enabled=self.amp):
            return self.model(**inputs)

    def predict(self, *args, **kwargs):
        return self.predict_batch([self.encode(*args, **kwargs)])[0]

    @torch.inference_mode()
    def predict_batch(self, samples):
        if not samples:
            return []
        self.model.eval()
        logits, raw_p, av = self._forward(samples)
        result = torch.cat((raw_p.sigmoid()[:, None], av[:, None] * _AV,
                            logits.softmax(-1)), dim=1).cpu().numpy()
        if not np.isfinite(result).all():
            raise FloatingPointError('non-finite prediction')
        return [(row[2:2 + len(s.actions)].tolist(), float(row[0]), float(row[1]))
                for row, s in zip(result, samples)]

    def _optimizer(self):
        if self.optimizer is None:
            self.optimizer = torch.optim.AdamW(self.model.parameters(), lr=1e-4, betas=(.9, .95),
                                               weight_decay=.01, fused=self.device == 'cuda')
        return self.optimizer

    def _loss(self, batch, p_weight, av_weight):
        labels = _labels(batch)
        active = labels[-1].any(axis=0)
        pi, tested, values, weights = [torch.as_tensor(a, device=self.device) for a in labels]
        logits, raw_p, av = self._forward([row[0] for row in batch])
        # A finite sentinel also handles value-only rows with no tested actions.
        policy = -(pi * logits.masked_fill(~tested, -1e9).log_softmax(-1)).sum(-1)
        probability = F.binary_cross_entropy_with_logits(raw_p, values[:, 0], reduction='none')
        clock = F.smooth_l1_loss(av, values[:, 1], beta=.2, reduction='none')
        parts = []
        total = None
        for i, (part, factor) in enumerate(zip((policy, probability, clock), (1., p_weight, av_weight))):
            if active[i]:
                part = (part * weights[:, i]).sum() / weights[:, i].sum()
                if factor:
                    term = part * factor
                    total = term if total is None else total + term
            else:
                part = logits.new_zeros(())
            parts.append(part.detach())
        if total is None:
            raise ValueError('all supplied heads disabled')
        return total, parts

    def update(self, batch, *, lr=None, p_weight=.25, av_weight=.25):
        if lr is None:
            lr = 1e-4 if self.size == 'large' else 8e-4
        if not (0 < lr < math.inf and 0 <= p_weight < math.inf and 0 <= av_weight < math.inf):
            raise ValueError('invalid learning rate or loss weight')
        self.model.train()
        optimizer = self._optimizer()
        optimizer.param_groups[0]['lr'] = lr
        optimizer.zero_grad(set_to_none=True)
        loss, parts = self._loss(batch, p_weight, av_weight)
        loss.backward()
        norm = nn.utils.clip_grad_norm_(self.model.parameters(), 1.)
        stats = torch.stack([loss.detach(), *parts, norm]).tolist()
        if not all(map(math.isfinite, stats)):
            raise FloatingPointError('non-finite loss or gradient')
        optimizer.step()
        self.steps += 1
        return dict(zip(('loss', 'policy', 'p', 'av', 'grad_norm'), stats))

    def save(self, path, *, optimizer=False):
        state = dict(version=_VERSION, schema=encode.SCHEMA, size=self.size, seed=self.seed,
                     steps=self.steps, model=self.model.state_dict())
        if optimizer:
            # Use names, not parameter indices or pickled optimizer objects.
            moments = self._optimizer().state
            state['moments'] = {k: moments.get(p) for k, p in self.model.named_parameters()}
        path = Path(path)
        with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as file:
            tmp = Path(file.name)
        try:
            torch.save(state, tmp)
            tmp.replace(path)
        finally:
            tmp.unlink(missing_ok=True)

    @classmethod
    def load(cls, path, device='cpu', *, resume=False, amp=True):
        checkpoint = torch.load(path, map_location='cpu', weights_only=True, mmap=True)
        keys = {'version', 'schema', 'size', 'seed', 'steps', 'model'}
        if (not isinstance(checkpoint, dict) or set(checkpoint) not in (keys, keys | {'moments'})
                or checkpoint['version'] != _VERSION or checkpoint['schema'] != encode.SCHEMA
                or type(checkpoint['steps']) is not int or checkpoint['steps'] < 0
                or type(checkpoint['seed']) is not int):
            raise ValueError('invalid axis100 checkpoint')
        policy = cls(checkpoint['size'], device, checkpoint['seed'], amp)
        policy.steps = checkpoint['steps']
        params = dict(policy.model.named_parameters())

        def check(t, param):
            if (not isinstance(t, torch.Tensor) or t.shape != param.shape or t.dtype != torch.float32
                    or t.layout != torch.strided or not torch.isfinite(t).all()):
                raise ValueError('invalid axis100 tensor')

        weights = checkpoint['model']
        if not isinstance(weights, dict) or weights.keys() != params.keys():
            raise ValueError('checkpoint parameters do not match architecture')
        for k, param in params.items():
            check(weights[k], param)
        policy.model.load_state_dict(weights, strict=True)
        if resume:
            moments = checkpoint.get('moments')
            if not isinstance(moments, dict) or moments.keys() != params.keys():
                raise ValueError('missing or invalid optimizer state')
            optimizer = policy._optimizer()
            counts = {}
            for k, state in moments.items():
                head = k.partition('.')[0]
                if head in ('token', 'blocks', 'norm'):
                    head = 'shared'
                elif head not in ('p', 'av'):
                    head = 'policy'
                if state is None:  # The whole head may have been masked since initialization.
                    counts.setdefault(head, set()).add(0)
                    continue
                if not isinstance(state, dict) or set(state) != {'exp_avg', 'exp_avg_sq', 'step'}:
                    raise ValueError('invalid AdamW state')
                for name in ('exp_avg', 'exp_avg_sq'):
                    check(state[name], params[k])
                step = state['step']
                if (not isinstance(step, torch.Tensor) or step.shape or step.dtype != torch.float32
                        or not 1 <= step.item() <= policy.steps or not step.item().is_integer()
                        or (state['exp_avg_sq'] < 0).any()):
                    raise ValueError('invalid AdamW counters or second moments')
                counts.setdefault(head, set()).add(int(step.item()))
                optimizer.state[params[k]] = {name: tensor.to(device, copy=True) for name, tensor in state.items()}
            if any(len(group) != 1 for group in counts.values()) or counts['shared'] != {policy.steps}:
                raise ValueError('incomplete optimizer state')
        return policy
