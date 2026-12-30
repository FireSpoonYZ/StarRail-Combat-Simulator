"""CPU-only, public observations of one fixed input prefix. No sampling or pricing.

Schema 1: first token = goal. World and entity rows carry the original world
mass in column 0; all other rows have mass 1. Columns 1:10 are row types,
10:16 world links, 16:40 ordered actor/target slots, 40:56 path/element,
56:72 public anchor, 72:106 command/effect/draw tags. Remaining columns
hold role-specific measurements and weak identity tie-breakers. The policy
menu is separate: training masks or sampling order cannot change the state.
"""

from functools import lru_cache
from hashlib import blake2s
import json
from math import fsum, isfinite, log, log1p
import os
from pathlib import Path
from typing import NamedTuple

import numpy as np

import bridge
import pricing


SCHEMA = 1
FEATURES = 160
MASS = 0


class Encoded(NamedTuple):
    tokens: np.ndarray
    actions: np.ndarray


class InvalidView(ValueError):
    """Quarantine this observation; it is neither a loss nor a normal menu."""


def invalid_view(frame: dict) -> bool:
    # Check every public view, including the compressed tail. Zero is not a negative cap.
    return any(u.get('max_hp', 0) < 0 for v in frame.get('views', ()) for u in v.get('units', ()))


def batch(samples):
    """Right-pad to this batch's maxima; mask True means a real row."""
    if not samples:
        raise ValueError('empty batch')
    result = {}
    for field, mask in (('tokens', 'token_mask'), ('actions', 'action_mask')):
        rows = [getattr(sample, field) for sample in samples]
        if any(x.ndim != 2 or x.shape[1] != FEATURES or not len(x) for x in rows):
            raise ValueError('invalid or empty ' + field)
        out = np.zeros((len(rows), max(map(len, rows)), FEATURES), np.float32)
        valid = np.zeros(out.shape[:2], bool)
        for i, x in enumerate(rows):
            out[i, :len(x)] = x
            valid[i, :len(x)] = True
        if not np.isfinite(out).all() or (out[:, :, MASS] < 0).any():
            raise ValueError('invalid features or negative mass in ' + field)
        result[field], result[mask] = out, valid
    return result


_GOAL, _WORLD, _UNIT, _HISTORY, _PIN, _RULE, _BUTTON, _PROPOSE, _STOP = range(1, 10)
_WINDOWS = ('Opening', 'BeforeAction', 'BetweenEnemyActions', 'Primary', 'Insert',
            'Continuous', 'Confirm', 'AfterAction', 'AfterTurn')
_SKILLS = ('Basic', 'Skill', 'Ultimate', 'Technique', 'Talent', 'FollowUp',
           'MemospriteSkill', 'ElationSkill')
_EFFECTS = ('SingleAttack', 'AoEAttack', 'Blast', 'Bounce', 'Enhance', 'Support',
            'Restore', 'Defence', 'Impair', 'Summon', 'MazeAttack')
_DRAWS = ('Crit', 'ByRandomChance', 'ModifierChance', 'RandomConfig', 'Retarget', 'Bounce',
          'TargetShuffle', 'EnemyTarget', 'SetDynamicValueByRandom', 'RandomSelectInTargetList')
_STATUSES = ('menu', 'win', 'loss', 'illegal', 'early', 'unknown', 'budget', 'off_focus')
_PATHS = ('Warlock', 'Warrior', 'Shaman', 'Rogue', 'Mage', 'Elation', 'Memory', 'Knight', 'Priest')
_ELEMENTS = ('Physical', 'Ice', 'Fire', 'Thunder', 'Wind', 'Quantum', 'Imaginary')
_ANCHOR = ('actor', 'wave', 'turn', 'spawn', 'action', 'occurrence', 'window')
_LINKS = 6


def _token(role, mass=1.):
    x = np.zeros(FEATURES, np.float32)
    x[MASS], x[role] = mass, 1
    return x


@lru_cache(maxsize=8192)
def _tag(*parts):
    # A low-amplitude tie-breaker, not an identity for execution or pricing.
    data = json.dumps(parts, ensure_ascii=False, separators=(',', ':')).encode()
    return tuple((v - 127.5) / 1024 for v in blake2s(data, digest_size=8).digest())


def _one(x, start, keys, key):
    if key in keys:
        x[start + keys.index(key)] = 1


@lru_cache(maxsize=1)
def _tables():
    """Only static, displayed semantics. Never inspect the stage's future waves."""
    root = Path(os.environ.get('HSR_AXIS_DATA', Path(__file__).resolve().parents[2] / 'target/tbg-480'))

    def read(table):
        return json.loads((root / 'ExcelOutput' / (table + '.json')).read_bytes())

    avatars = {a['AvatarID']: a for a in read('AvatarConfig')}
    # Only level-independent UI tags, not hidden runtime effects or damage predictions.
    skills = {s['SkillID']: s for s in read('AvatarSkillConfig') if s.get('Level') == 1}
    by_key = {}
    for aid, avatar in avatars.items():
        for sid in avatar['SkillList']:
            if sid in skills:
                skill = skills[sid]
                by_key[aid, skill['SkillTriggerKey']] = skill
    relics = {r['ID']: r for r in read('RelicConfig')}
    main, sub = ({(r['GroupID'], r['AffixID']): r for r in read(table)}
                 for table in ('RelicMainAffixConfig', 'RelicSubAffixConfig'))
    weakness = {f"Monster_{m['MonsterID']}": m.get('StanceWeakList', ()) for m in read('MonsterConfig')}
    return avatars, by_key, relics, main, sub, weakness


def _v(row, field):
    return row.get(field, {}).get('Value', 0)


@lru_cache(maxsize=1024)
def _loadout(aid, items):
    avatars, _, relics, main, sub, _ = _tables()
    avatar = avatars.get(aid, {})
    stats = {}
    sets = []
    for rid, level, key, subs in items:
        relic = relics[rid]
        sets.append(relic['SetID'])
        m = main[relic['MainAffixGroup'], key]
        name = m['Property']
        stats[name] = stats.get(name, 0) + _v(m, 'BaseValue') + level * _v(m, 'LevelAdd')
        for affix, count, steps in subs:
            s = sub[relic['SubAffixGroup'], affix]
            name = s['Property']
            stats[name] = stats.get(name, 0) + count * _v(s, 'BaseValue') + steps * _v(s, 'StepValue')
    role = avatar.get('AvatarBaseType')
    element = avatar.get('DamageType')
    loadout = (stats.get('SpeedDelta', 0) / 50, stats.get('CriticalChanceBase', 0),
               stats.get('CriticalDamageBase', 0), stats.get('BreakDamageAddedRatioBase', 0),
               stats.get('AttackAddedRatio', 0), stats.get('AttackDelta', 0) / 500,
               stats.get('SPRatioBase', 0), stats.get('StatusProbabilityBase', 0),
               stats.get('StatusResistanceBase', 0), stats.get('HealRatioBase', 0),
               stats.get('HPAddedRatio', 0), stats.get('DefenceAddedRatio', 0),
               stats.get(f'{element}AddedRatio', 0), _v(avatar, 'SPNeed') / 180)
    return role, element, loadout, tuple(sorted(sets))


def _members(config):
    members = {}
    pre = config.get('preBattle') or {}
    order = pre.get('techniqueOrder', [])
    for i, a in enumerate(config.get('avatars', ())):
        items = tuple((r['id'], r['level'], r['mainAffixId'],
                       tuple((s['affixId'], s['count'], s.get('steps', 0)) for s in r.get('subs', ())))
                      for r in a.get('relics', ()))
        path, element, values, sets = _loadout(a['id'], items)
        x = np.zeros(FEATURES, np.float32)
        _one(x, 40, _PATHS, path)
        _one(x, 49, _ELEMENTS, element)
        x[106:110] = (a.get('level', 0) / 80, a.get('rank', 0) / 6,
                      a.get('lightConeRank', 0) / 5, a.get('initialEnergyRatio', 0))
        x[110:114], x[138:148] = values[:4], values[4:]
        x[148:152] = (a.get('lightConeLevel', 0) / 80, sum(a.get('skillTree', {}).values()) / 80,
                      pre.get('attackerSlot') == i, (order.index(i) + 1) / 4 if i in order else 0)
        x[152:] = _tag(a['id'], a.get('lightConeId'), sets)
        members[f"UID_{a['id']}"] = a['id'], x
    return members


def _anchor(x, event):
    _one(x, 56, _WINDOWS, event.get('window'))
    x[65:70] = (event.get('wave', 0) / 3, event.get('turn', 0) / 24,
                event.get('spawn', 0) / 16, event.get('action', 0) / 32,
                event.get('occurrence', 0) / 32)


def _links(x, slots, actor, targets):
    if actor in slots:
        x[16 + slots[actor]] = 1
    for i, target in enumerate(targets):
        if target in slots:
            x[28 + slots[target]] += 1 / (1 + i)


def _anchor_key(anchor):
    return tuple(anchor.get(k) for k in _ANCHOR)


def _clock(view):
    progress = next(iter((view.get('mode_progress') or {}).values()), {})
    return sum(progress.get('wave_turns', ())), progress


def _world(view, mass, slot, slots, target):
    x = _token(_WORLD, mass)
    x[10 + slot] = 1
    anchor = view.get('anchor', {})
    _links(x, slots, anchor.get('actor'), ())
    _anchor(x, anchor)
    cycles, progress = _clock(view)
    av = view.get('av', 0)
    units = view.get('units', ())
    enemies = [u for u in units if u['is_enemy']]
    x[106:127] = (av / 100, (target['av'] - av) / 100, cycles / 3, (target['cycles'] - cycles) / 3,
                  view.get('bp', 0) / 5, view.get('max_bp', 0) / 5,
                  (view.get('countdown_remaining_av') or 0) / 100,
                  (view.get('elation_remaining_av') or 0) / 100,
                  view.get('elation_points', 0) / 100, view.get('in_elation_time', False),
                  progress.get('rounds_left', 0) / 30, len(progress.get('avatar_deaths', ())) / 4,
                  (progress.get('target_turns') or 0) / 5, len(view.get('legal', ())) / 10,
                  len(enemies) / 5, (len(units) - len(enemies)) / 4,
                  log1p(sum(max(0, u.get('hp', 0)) for u in enemies)) / 15,
                  sum((u.get('toughness') or 0) == 0 for u in enemies) / 5,
                  view.get('confirmation') is not None, mass - target['alpha'], _surprise(mass))
    return x


def _surprise(p):
    return min(1., -log(max(1e-30, p)) / 20)


def _ratio(u, key):
    return (u.get(key) or 0) / (u.get('max_' + key) or 1)


def _unit(view, unit, mass, slot, members, slots):
    name = unit['name']
    if name in members:
        aid, base = members[name]
        x = base.copy()
        x[_UNIT], x[MASS] = 1, mass
    else:
        aid = None
        x = _token(_UNIT, mass)
        x[152:] = _tag(name)
        if name.startswith('Monster_'):
            for element in _tables()[-1].get('_'.join(name.split('_')[:2]), ()):
                _one(x, 49, _ELEMENTS, element)
    x[10 + slot] = 1
    _links(x, slots, name, (name,))
    anchor = view.get('anchor', {})
    _anchor(x, anchor)
    x[70], x[71] = name == anchor.get('actor'), unit['is_enemy']
    for cmd in view.get('legal', ()):
        if cmd == 'Confirm':
            cmd = view.get('confirmation')
        cast = cmd.get('Cast') if isinstance(cmd, dict) else None
        if cast and cast['actor'] == name:
            _one(x, 75, _SKILLS, cast['kind'])
            if aid:
                skill = _tables()[1].get((aid, cast['skill_key']), {})
                _one(x, 85, _EFFECTS, skill.get('SkillEffect'))
    markers = unit.get('markers', ())
    if markers:
        x[152:] += _tag(tuple((m['status_id'], m.get('layer'), m.get('life_time')) for m in markers))
    for m in markers:
        # Public 4.8 StatusIDs projected by PlayerView: counters, targeted, aura,
        # game phases, control, vulnerability, peak effects. No hidden modifiers.
        for i, group in enumerate(((10015018,), (10015031, 10015111), (10015032, 250350102, 250350108),
                                   (10015061, 10015063), (10015119,), (250350101, 250350107),
                                   (30020010, 30020029), (40230552,), (66000084, 66000108))):
            if m['status_id'] in group:
                x[96 + i] += 1 + m.get('layer', 0) / 10
                break
        else:
            x[105] += 1
    hp = unit.get('hp', 0)
    cap = unit.get('max_hp') or 1
    life = [m['life_time'] for m in markers if m.get('life_time') is not None]
    x[114:138] = (_ratio(unit, 'hp'), log1p(max(0, hp)) / 15, log1p(cap) / 15,
                  (unit.get('shield') or 0) / cap, _ratio(unit, 'energy'),
                  (unit.get('max_energy') or 0) / 160, (unit.get('boost_points') or 0) / 5,
                  _ratio(unit, 'toughness'), (unit.get('max_toughness') or 0) / 300,
                  (unit.get('phase') or 0) / 3, (unit.get('remaining_av') or 0) / 100,
                  unit.get('remaining_av') is None, unit.get('energy') is not None,
                  unit.get('toughness') is not None, unit.get('boost_points') is not None,
                  unit.get('toughness') == 0, hp <= 0, len(markers) / 4,
                  sum(m.get('layer', 0) for m in markers) / 12, len(life) / 4,
                  min(life, default=0) / 5, max(life, default=0) / 5,
                  view.get('bp', 0) / 5, view.get('av', 0) / 100)
    return x


def _command_key(command):
    if not isinstance(command, dict):
        return command
    cast = command['Cast']
    return cast['actor'], cast['kind'], cast['skill_key'], tuple(cast['targets'])


def _view_key(view):
    # The host may intern identical observations separately for distinct source anchors.
    fields = ('name', 'is_enemy', 'hp', 'max_hp', 'shield', 'energy', 'max_energy', 'boost_points',
              'toughness', 'max_toughness', 'phase', 'remaining_av')
    units = tuple((tuple(u.get(k) for k in fields),
                   tuple((m['status_id'], m.get('layer'), m.get('life_time'))
                         for m in u.get('markers', ()))) for u in view.get('units', ()))
    _, progress = _clock(view)
    return (_anchor_key(view.get('anchor', {})), tuple(map(_command_key, view.get('legal', ()))),
            _command_key(view.get('confirmation')), units, view.get('av'), view.get('bp'),
            view.get('max_bp'), view.get('countdown_remaining_av'), view.get('elation_remaining_av'),
            view.get('elation_points'), view.get('in_elation_time'), progress.get('rounds_left'),
            progress.get('target_turns'), tuple(progress.get('wave_turns', ())),
            tuple(progress.get('avatar_deaths', ())))


def _goal(config, target, buttons, focus, condition, budget):
    x = _token(_GOAL)
    budget = {k: v for k, v in (budget or {}).items()
              if k in ('depth', 'cap', 'verify_cap', 'simulations', 'focus_limit')}
    x[16:31] = (target['alpha'], target['av'] / 100, target['cycles'] / 3, len(buttons) / 24,
                len(focus) / 2, condition is not None, bool(budget), budget.get('depth', 0) / 32,
                max(0, budget.get('depth', 0) - len(buttons)) / 32,
                max(0, budget.get('focus_limit', 0) - len(focus)) / 4,
                log1p(budget.get('cap', 0)) / 5, log1p(budget.get('verify_cap', 0)) / 8,
                log1p(budget.get('simulations', 0)) / 5, config.get('initialBP', 0) / 5,
                config.get('maxTurns', 0) / 140)
    x[31:35] = (config.get('training') == 'maxAvailable', config.get('elationDamage', False),
                config.get('endgame', {}).get('mode') == 'ANOMALY_ARBITRATION',
                len(config.get('avatars', ())) / 4)
    mode = config.get('endgame', {})
    x[35:40] = (mode.get('cycleLimit', 0) / 5, mode.get('rageWindowCycles', 0) / 5,
                mode.get('resetCycleGaugeOnWaveSwitch', False), mode.get('tierce', False),
                mode.get('selectedBuffId') is not None)
    x[152:] = _tag(config.get('stageId'), mode.get('groupId'), mode.get('tier'),
                   mode.get('selectedBuffId'), tuple(mode.get('tagBuffIds', ())))
    return x


def _observations(frame, goal, target, length, condition):
    """Original mass by public view and observed draws, never a chargeable price."""
    histories, groups, keys, status = [], {}, {}, {s: [] for s in _STATUSES}
    points = frame.get('points', ())
    events = [pricing._event(p) for p in points]
    odds = {}
    for key, point in zip(events, points):
        if key[0] > length:
            raise ValueError('draw beyond the current prefix')
        candidates = point['candidates']
        total = fsum(c['probability'] for c in candidates)
        if not isfinite(total) or total <= 0 or any(c['probability'] < 0 for c in candidates):
            raise ValueError('invalid draw weights')
        odds.setdefault(key, []).append({c['value']: c['probability'] / total for c in candidates})
    rule = pricing._compile(condition) if condition is not None else None
    clock_bins = [[] for _ in range(12)]
    for row in frame['rows']:
        w, state, at = row['w'], row['status'], row.get('at', length)
        if not 0 <= w <= 1 or state not in status or not 0 <= at <= length:
            raise ValueError('invalid mass, status or prefix position')
        status[state].append(w)
        cutoff = at if state in ('unknown', 'off_focus', 'budget') else None
        owner = None
        if state == 'menu':
            cutoff = at + 1  # future actions are not evidence of absence
            i = row['view']
            view = frame['views'][i]
            if i not in keys:
                keys[i] = _view_key(view)
            owner = keys[i]
            groups.setdefault(owner, (view, []))[1].append(w)
        trail = {events[i]: points[i]['candidates'][j]['value'] for i, j in row.get('trail', ())}
        holds = pricing._holds(rule, trail, cutoff) if rule is not None else True
        histories.append((w, owner, cutoff, trail, holds))
        if state == 'win':
            clock, cycles = row['av'], sum(row['turns'])
            clock_bins[2 * int(clock > target['av']) + int(cycles > target['cycles'])].append(w)
            clock_bins[4 + min(7, int(clock / 25))].append(w)
    goal[88:100] = list(map(fsum, clock_bins))
    goal[40:48] = [fsum(weights) for weights in status.values()]
    goal[48:56] = list(map(bool, status.values()))
    if abs(fsum(map(fsum, status.values())) - 1) > 1e-6:
        raise ValueError('incomplete history partition')
    goal[56:59] = [fsum(w for w, _, _, _, holds in histories if holds is v) for v in (True, False, None)]
    worlds = [(fsum(ws), key, view) for key, (view, ws) in groups.items()]
    if len(worlds) > 1:
        worlds.sort(key=lambda w: (-w[0], repr(w[1])))
    # Keep actual joint worlds intact. The tail contributes mass histograms and offer
    # probabilities, never an averaged unit whose resources are jointly impossible.
    tail = worlds[_LINKS:]
    goal[59:63] = (fsum(w for w, _, _ in tail), bool(tail), log1p(len(worlds)) / 4, log1p(len(odds)) / 4)
    goal[63] = fsum(status['menu']) - target['alpha']
    for w, _, view in tail:
        enemies = [u for u in view.get('units', ()) if u['is_enemy']]
        health = sum(u.get('hp', 0) for u in enemies) / (sum(u.get('max_hp', 0) for u in enemies) or 1)
        goal[64 + min(7, max(0, int(8 * health)))] += w
        goal[72 + min(7, max(0, int(view.get('av', 0) / 25)))] += w
        goal[80 + min(7, max(0, int(view.get('bp', 0))))] += w
    return worlds, histories, odds


def _button(x, button, members, slots, worlds):
    step = button['step']
    anchor, command = step['anchor'], step['command']
    binding = button.get('binding')
    mapped = binding or command
    cast = mapped['Cast'] if isinstance(mapped, dict) else {}
    actor, targets = cast.get('actor', anchor.get('actor')), tuple(cast.get('targets', ()))
    key = cast.get('skill_key')
    _links(x, slots, actor, targets)
    _anchor(x, anchor)
    x[70:75] = (actor == anchor.get('actor'), binding is not None,
                command == 'Wait', command == 'Confirm', isinstance(command, dict))
    _one(x, 75, _SKILLS, cast.get('kind'))
    x[83:85] = (actor in targets, len(targets) / 5)
    element = None
    if actor in members:
        aid, base = members[actor]
        x[40:56], x[106:114] = base[40:56], base[106:114]
        skill = _tables()[1].get((aid, key), {})
        _one(x, 85, _EFFECTS, skill.get('SkillEffect'))
        element = skill.get('StanceDamageType')
        x[96:101] = (bool(skill), max(0, _v(skill, 'BPNeed')) / 3, _v(skill, 'BPAdd') / 3,
                     _v(skill, 'SPBase') / 50, _v(skill, 'DelayRatio'))
        for i, stance in enumerate(skill.get('ShowStanceList', ())[:3]):
            x[101 + i] = stance['Value'] / 90
    x[104:106] = (len(targets) > 1, bool(targets) and targets[0] in members)
    first = targets[0] if targets else None
    recipient = members.get(first)
    if recipient:
        x[134:143], x[143:147] = recipient[1][40:49], recipient[1][110:114]
    offered = []
    for i, (mass, observed, view) in enumerate(worlds):
        if (observed[0] == _anchor_key(anchor) and command in view.get('legal', ())
                and binding == view.get('confirmation')):
            if i < _LINKS:
                x[10 + i] = 1
            if not offered:
                units = {u['name']: u for u in view.get('units', ())}
                u, t = units.get(actor, {}), units.get(first, {})
                weak = element in _tables()[-1].get('_'.join(first.split('_')[:2]), ()) if first and element else False
                x[114:130] = (_ratio(u, 'hp'), _ratio(u, 'energy'), (u.get('boost_points') or 0) / 5,
                              (u.get('remaining_av') or 0) / 100, _ratio(t, 'hp'), _ratio(t, 'toughness'),
                              (t.get('max_toughness') or 0) / 300, (t.get('phase') or 0) / 3,
                              log1p(max(0, t.get('hp', 0))) / 15, log1p(max(0, t.get('max_hp', 0))) / 15,
                              (t.get('remaining_av') or 0) / 100, t.get('is_enemy', False), weak,
                              len(t.get('markers', ())) / 4, view.get('bp', 0) / 5, view.get('av', 0) / 100)
            offered.append(mass)
    x[130:133] = (fsum(offered), bool(offered), _surprise(fsum(offered)))
    x[133] = (slots[anchor['actor']] + 1) / 12 if anchor.get('actor') in slots else 0
    x[152:] = _tag(_anchor_key(anchor), _command_key(command), _command_key(binding))


def _draw(x, pin, members, slots, histories, odds, order, owners):
    event = pin['id']
    actor = event.get('actor')
    key = pricing._event(pin)
    value = pin['value']
    # In a repeated target pool the candidate is a slot, e.g. "2:UID_1001".
    candidate = value.partition(':')[2] if value.partition(':')[0].isdigit() and ':' in value else value
    target = candidate if candidate in slots else event.get('target')
    _links(x, slots, actor, (target,))
    _anchor(x, event)
    if actor in members:
        x[40:56] = members[actor][1][40:56]
    _one(x, 96, _DRAWS, event.get('kind'))
    support = odds.get(key, ())
    probs = [dist.get(value, 0) for dist in support]
    selected, absent, pending, compatible = [], [], [], []
    selected_by_world = [[] for _ in owners]
    for w, owner, cutoff, trail, holds in histories:
        if key not in trail:
            (pending if cutoff is not None and key[0] >= cutoff else absent).append(w)
        elif trail[key] == value:
            selected.append(w)
            if owner in owners:
                selected_by_world[owners[owner]].append(w)
            if holds is not False:
                compatible.append(w)
    x[10:10 + len(owners)] = list(map(fsum, selected_by_world))
    chosen_mass = fsum(selected)
    x[106:128] = (pin['after'] / 24, event.get('attack', 0) / 100, event.get('target_spawn', 0) / 16,
                  log1p(order.get(key, 0)) / 5, bool(support), log1p(len(support)) / 4,
                  min(probs, default=0), max(probs, default=0), chosen_mass,
                  fsum(absent), fsum(pending), fsum(compatible), bool(selected),
                  _surprise(chosen_mass), _surprise(min(probs, default=0)),
                  value == 'true', value == 'false', value == actor,
                  candidate in members, candidate in slots, bool(absent), bool(pending))
    x[152:] = _tag(value)


def _rules(condition, rules, draw, parent=0, depth=0):
    op, body = next(iter(condition.items()))
    children = body if op in ('and', 'or') else [body] if op == 'not' else []
    values = [None] if children else sorted(set(body['values']))
    number = len(rules) + 1
    for value in values:
        x = _token(_RULE)
        _one(x, 72, ('and', 'or', 'not', 'if', 'must'), op)
        x[130:135] = (number / 16, parent / 16, depth / 4, len(children) / 4, len(values) / 4)
        if value is not None:
            draw(x, dict(body, value=value))
        rules.append(x)
    for child in children:
        _rules(child, rules, draw, number, depth + 1)


def encode(config, target, buttons, frame, actions, focus=(), *, condition=None, budget=None):
    """One shared state and one independent row per offered action, in caller order."""
    if invalid_view(frame):
        raise InvalidView('negative max_hp in public PlayerView')
    if not actions:
        raise ValueError('empty action menu')
    goal = _goal(config, target, buttons, focus, condition, budget)
    worlds, histories, odds = _observations(frame, goal, target, len(buttons), condition)
    members = _members(config)
    slots = {name: i for i, name in enumerate(members)}
    others = {u['name'] for _, _, view in worlds for u in view.get('units', ())} - members.keys()
    slots.update({name: i for i, name in enumerate(sorted(others), 4) if i < 12})
    rows = [goal]
    owners = {}
    for i, (mass, key, view) in enumerate(worlds[:_LINKS]):
        owners[key] = i
        rows.append(_world(view, mass, i, slots, target))
        rows.extend(_unit(view, u, mass, i, members, slots) for u in view.get('units', ()))
    if not worlds:  # an opening cutoff may precede every PlayerView
        for name, (_, base) in members.items():
            x = base.copy()
            x[MASS], x[_UNIT] = 1, 1
            _links(x, slots, name, (name,))
            rows.append(x)
    for i, button in enumerate(buttons):
        x = _token(_HISTORY)
        _button(x, button, members, slots, ())
        age = len(buttons) - i
        x[147:152] = ((i + 1) / 24, age / 24, 1 / age, age == 1, age == 2)
        rows.append(x)
    order = {event: i for i, event in enumerate(odds, 1)}

    def draw(x, pin):
        _draw(x, pin, members, slots, histories, odds, order, owners)

    for pin in focus:
        x = _token(_PIN)
        draw(x, pin)
        rows.append(x)
    if condition is not None:
        rules = []
        _rules(condition, rules, draw)
        rows.extend(rules)
    for key, distributions in odds.items():
        kind = json.loads(key[1])['kind']
        if kind in _DRAWS:
            i = _DRAWS.index(kind)
            goal[100 + i] += 1 / 8
            for dist in distributions:
                positive = [p for p in dist.values() if p > 0]
                goal[110 + i] = max(goal[110 + i], _surprise(min(positive)))
                goal[120 + i] = max(goal[120 + i], max(positive))
                goal[130 + i] = max(goal[130 + i], len(positive) / 5)
                goal[140 + i] = max(goal[140 + i], dist.get('true', 0))
    choices = []
    for action in actions:
        if 'button' in action:
            x = _token(_BUTTON)
            _button(x, action['button'], members, slots, worlds)
        elif 'focus' in action:
            x = _token(_PROPOSE)
            draw(x, action['focus'])
        elif action == {'stop': True}:
            x = _token(_STOP)
        else:
            raise ValueError('invalid action')
        choices.append(x)
    tokens, menu = np.asarray(rows, np.float32), np.asarray(choices, np.float32)
    if not np.isfinite(tokens).all() or not np.isfinite(menu).all():
        raise ValueError('non-finite observation')
    return Encoded(tokens, menu)
