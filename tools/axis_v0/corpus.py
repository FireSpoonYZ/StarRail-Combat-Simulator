"""Fixed Axis100 SFT corpus. Neither features nor vocabulary depend on a battle trace."""
from collections import Counter, defaultdict
from functools import lru_cache
from hashlib import sha256
import json
import os
from pathlib import Path
import sys

import numpy as np

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(1, str(ROOT / 'tools/axis100'))
import encode
import records
import roster

DATA = Path(os.environ.get('HSR_AXIS_DATA', ROOT / 'target/tbg-480'))
SOURCE = ROOT / 'target/axis100-night8/learn/l7/reprobe1/axes.jsonl'
SOURCE_SHA = '8bcd6af036ffcd5057a367f1ff10462cf9adf01dfbf5ac29f69a67b6b6d339d7'
SLOTS = ('P1', 'P2', 'P3', 'P4')
SKILLS = ('B01', 'B11', 'S02', 'S21', 'U03', 'U31')
KINDS = {'Basic': 'B', 'Skill': 'S', 'Ultimate': 'U'}
AUTO = {'AllEnemy', 'AllTeamMember', 'Caster'}
VOCAB = (['PAD', 'BOS', 'EOS', 'WAIT', 'CONFIRM']
         + [f'{p}.{key}' for p in SLOTS for key in SKILLS]
         + [f'@{p}' for p in SLOTS]
         + [f'@W{w}:E{e}' for w in (1, 2) for e in (1, 2, 3)])
PAD, BOS, EOS = range(3)


def read_table(name):
    return json.loads((DATA / 'ExcelOutput' / (name + '.json')).read_bytes())


@lru_cache(maxsize=1)
def stages():
    return {r['StageID']: (r['Level'], r['MonsterList']) for r in read_table('StageConfig')
            if 'Level' in r and r.get('MonsterList')}


@lru_cache(maxsize=1)
def monsters():
    template = {m['MonsterTemplateID']: m for m in read_table('MonsterTemplateConfig')}
    return {m['MonsterID']: (m, template.get(m['MonsterTemplateID'], {}))
            for m in read_table('MonsterConfig') if 'MonsterTemplateID' in m}


@lru_cache(maxsize=None)
def targets(uid):
    path = encode._tables()[0][uid]['JsonPath']
    return {s['Name']: s.get('TargetInfo', {}).get('TargetType')
            for s in json.loads((DATA / path).read_bytes())['SkillList'] if 'Name' in s}


def team(config):
    return tuple(sorted(c['id'] for c in config['avatars']))


class Problem:
    """Static inputs only. Slots refer to original spawn positions, not the live target list."""

    def __init__(self, row):
        self.config, self.target = row['config'], row['target']
        self.id = records.digest(self.config)
        self.name = row['name']
        self.team = team(self.config)
        if (row.get('condition') is not None or len(set(self.team)) != 4
                or self.config['endgame']['mode'] != 'MEMORY_OF_CHAOS'):
            raise ValueError('v0 supports four-member MoC tasks without random conditions')
        self.players = {f"UID_{a['id']}": p for p, a in zip(SLOTS, self.config['avatars'], strict=True)}
        self.enemies = {}
        self.features = self._features()

    def _features(self):
        cfg = self.config
        x = np.zeros((11, encode.FEATURES), dtype=np.float32)
        x[0] = encode._goal(cfg, self.target, [], [], None, {})
        skills = encode._tables()[1]
        for i, (uid, member) in enumerate(encode._members(cfg).values(), 1):
            x[i] = member
            x[i, i] = 1
            x[i, 56:64] = np.array(encode._tag(uid)) * 6
            for j, key in enumerate(('Skill01', 'Skill02', 'Skill03')):
                skill = skills.get((uid, key), {})
                encode._one(x[i], 64 + j * 11, encode._EFFECTS, skill.get('SkillEffect'))
                x[i, 98 + j] = targets(uid).get(key) in AUTO

        level, waves = stages()[cfg['stageId']]
        if len(waves) != 2 or any(not 1 <= len(w) <= 3 for w in waves):
            raise ValueError('v0 covers two waves of up to three initial enemies')
        for wave, group in enumerate(waves, 1):
            counts = Counter()
            for j in range(len(group)):
                mid = group[f'Monster{j}']
                counts[mid] += 1
                suffix = '' if counts[mid] == 1 else f'_{counts[mid]}'
                self.enemies[wave, f'Monster_{mid}{suffix}'] = f'@W{wave}:E{j + 1}'
                m, t = monsters()[mid]
                row = x[5 + (wave - 1) * 3 + j]
                row[:4] = (1, wave / 2, (j + 1) / 3, level / 80)
                row[4:12] = np.array(encode._tag(mid)) * 6
                for el in m.get('StanceWeakList', ()):
                    encode._one(row, 49, encode._ELEMENTS, el)
                for k, (stat, scale) in enumerate([('HP', 1000), ('Speed', 100), ('Stance', 100)]):
                    row[12 + k] = (t.get(stat + 'Base', {}).get('Value', 0)
                                   * m.get(stat + 'ModifyRatio', {}).get('Value', 1) / scale)
        if not np.isfinite(x).all():
            raise ValueError('invalid feature')
        return x

    def action(self, button):
        step = button['step']
        cmd = step['command']
        if isinstance(cmd, str):
            return (cmd.upper(),)
        cast = cmd['Cast']
        actor, key = cast['actor'], cast['skill_key']
        if actor not in self.players:
            return None
        part = self.players[actor] + '.' + KINDS[cast['kind']] + key.removeprefix('Skill')
        ty = targets(int(actor[4:])).get(key)
        if ty in AUTO:
            return (part,)
        if ty not in ('FriendSelect', 'EnemySelect', 'DarkSelect') or len(cast['targets']) != 1:
            return None
        name = cast['targets'][0]
        if name in self.players:
            return part, '@' + self.players[name]
        ref = self.enemies.get((step['anchor']['wave'], name))
        return (part, ref) if ref is not None else None

    def tokens(self, buttons):
        words = ['BOS']
        for b in buttons:
            command = self.action(b)
            if not command:
                raise ValueError(f'unsupported reference action in {self.name}')
            words.extend(command)
        return [VOCAB.index(s) for s in words] + [EOS]


def parse(words):
    if not words or words[0] != 'BOS' or words[-1] != 'EOS':
        raise ValueError('truncated')
    commands = []
    for s in words[1:-1]:
        if s not in VOCAB or s in ('PAD', 'BOS', 'EOS'):
            raise ValueError('syntax')
        if s.startswith('@'):
            if not commands or len(commands[-1]) > 1 or '.' not in commands[-1][0]:
                raise ValueError('syntax')
            commands[-1] += (s,)
        else:
            commands.append((s,))
    return commands


def load():
    data = SOURCE.read_bytes()
    if sha256(data).hexdigest() != SOURCE_SHA:
        raise ValueError('unexpected training corpus')
    tasks, labels = {}, defaultdict(list)
    for line in data.splitlines():
        row = json.loads(line)
        if records.record_key(row) != tuple(row['key']) or row['key'][0] != row['config_sha256']:
            raise ValueError('record hash mismatch')
        k = row['config_sha256']
        if k not in tasks:
            tasks[k] = Problem(row)
        task = tasks[k]
        assert row['target'] == task.target and row['condition'] is None
        tokens = task.tokens(row['buttons'])
        assert parse([VOCAB[i] for i in tokens]) == [task.action(b) for b in row['buttons']]
        labels[k].append(tokens)
    assert len(tasks) == 73 and sum(map(len, labels.values())) == 134
    dev = [Problem(row) for row in roster.load_split('dev')]
    assert len(dev) == 24 and not set(tasks).intersection(t.id for t in dev)
    return tasks, dict(labels), dev


def splits(tasks):
    """Three out-of-fold models per question type, then one full-data model."""
    teams = defaultdict(list)
    for k in sorted(tasks):
        teams[tasks[k].team].append(k)
    combo, gear = [[] for _ in range(3)], [[] for _ in range(3)]
    for ids in sorted(teams.values(), key=lambda ids: (-len(ids), ids[0])):
        min(combo, key=len).extend(ids)
        if len(ids) > 1:
            start = min(range(3), key=lambda j: len(gear[j]))
            for j, k in enumerate(ids):
                gear[(start + j) % 3].append(k)
    for mode, folds in [('gear', gear), ('team', combo)]:
        for i, val in enumerate(folds):
            train = sorted(set(tasks) - set(val))
            train_teams = {tasks[k].team for k in train}
            assert not set(train).intersection(val)
            assert all((tasks[k].team in train_teams) == (mode == 'gear') for k in val)
            yield f'{mode}{i}', train, val
