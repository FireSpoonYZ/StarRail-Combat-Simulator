"""CPU-only NumPy policy for a single continuation across weighted worlds. Save as NPZ."""

from functools import lru_cache
from math import isfinite, log1p
from typing import NamedTuple
from zipfile import BadZipFile
from zlib import crc32

import numpy as np


_STATUSES = ('menu', 'win', 'loss', 'illegal', 'early', 'unknown', 'budget', 'off_focus')
_WINDOWS = ('Opening', 'BeforeAction', 'BetweenEnemyActions', 'Primary', 'Insert',
            'Continuous', 'Confirm', 'AfterAction', 'AfterTurn')
_KINDS = ('Wait', 'Confirm', 'Cast', 'Basic', 'Skill', 'Ultimate', 'Technique',
          'Talent', 'FollowUp', 'MemospriteSkill', 'ElationSkill', 'focus', 'stop')
_DRAWS = ('Crit', 'ByRandomChance', 'ModifierChance', 'RandomConfig', 'Retarget',
          'Bounce', 'TargetShuffle', 'EnemyTarget', 'SetDynamicValueByRandom',
          'RandomSelectInTargetList')
_AV = 100.0


@lru_cache(maxsize=2048)
def _code(name):
    # Fingerprint collisions can tie logits; search and pricing still use exact identities.
    if not name:
        return (0.,) * 12
    bits = crc32(str(name).encode())
    return tuple(.25 if bits & (1 << i) else -.25 for i in range(12))


def _button(button):
    step = button['step']
    command = step['command']
    kind = command if isinstance(command, str) else 'Cast'
    mapping = button.get('binding') or command
    cast = mapping.get('Cast', {}) if isinstance(mapping, dict) else {}
    actor = cast.get('actor', step['anchor'].get('actor'))
    targets = tuple(cast.get('targets', ()))
    return kind, cast.get('kind'), actor, targets, cast.get('skill_key')


def _choice(action, points=()):
    if 'button' in action:
        kind, skill, actor, targets, key = _button(action['button'])
        event = action['button']['step']['anchor']
        draw, after, position = None, 0, 0
    elif 'focus' in action:
        pin = action['focus']
        event = pin['id']
        kind, skill, actor = 'focus', None, event.get('actor')
        draw, after = event['kind'], pin['after']
        # Local draw number distinguishes repeated visible events without encoding VM source.
        position = next((i for i, point in enumerate(points, 1)
                         if point['after'] == after and point['id'] == event), 0)
        key = pin['value']
        targets = (event.get('target') or key,)
    else:
        kind, skill, actor, targets, key = 'stop', None, None, (), None
        event, draw, after, position = {}, None, 0, 0
    features = [*(float(k == kind or k == skill) for k in _KINDS),
                *(float(k == draw) for k in _DRAWS), after / 24, log1p(position) / 4,
                *(float(event.get('window') == w) for w in _WINDOWS),
                event.get('wave', 0) / 3, event.get('turn', 0) / 24, event.get('occurrence', 0) / 8,
                len(targets) / 4, float(actor in targets), *_code(actor), *_code(key),
                *_code('|'.join(targets))]
    return features, actor, targets


_CHOICE = len(_choice({'stop': True})[0])


def _history(target, buttons, focus, points):
    # Keep the latest operation distinct from a decaying bag of earlier commands.
    latest = np.zeros(_CHOICE, np.float32)
    previous = np.zeros_like(latest)
    for button in buttons:
        previous *= .75
        previous += latest * .25
        latest[:] = _choice({'button': button})[0]
    pins = np.zeros_like(latest)
    for pin in focus:
        pins += _choice({'focus': pin}, points)[0]
    return np.concatenate(([target['alpha'], target['av'] / _AV, target['cycles'] / 3,
                            len(buttons) / 24, len(focus) / 2], latest, previous, pins)).astype(np.float32)


def _unit(u, avatar):
    maximum = u.get('max_hp') or 1
    markers = u.get('markers', ())
    status_codes = [_code(m['status_id']) for m in markers]
    marker_codes = [sum(values) for values in zip(*status_codes)] if status_codes else _code(None)
    return [1., float(u.get('is_enemy', False)), (u.get('hp') or 0) / maximum,
            log1p(max(0, u.get('hp') or 0)) / 15, log1p(maximum) / 15,
            (u.get('shield') or 0) / maximum,
            (u.get('energy') or 0) / (u.get('max_energy') or 1), (u.get('max_energy') or 0) / 160,
            (u.get('boost_points') or 0) / 5,
            (u.get('toughness') or 0) / (u.get('max_toughness') or 1),
            (u.get('max_toughness') or 0) / 300, (u.get('phase') or 0) / 3,
            (u.get('remaining_av') or 0) / _AV, float(u.get('remaining_av') is None),
            len(markers) / 4, sum(m['layer'] for m in markers) / 12,
            avatar.get('rank', 0) / 6, avatar.get('lightConeRank', 0) / 5,
            avatar.get('level', 0) / 80, avatar.get('initialEnergyRatio', 0),
            *_code(u.get('name')), *_code(avatar.get('lightConeId')), *marker_codes]


_EMPTY_UNIT = np.zeros(len(_unit({}, {})), np.float32)


def _world(row, view, roster, related):
    anchor = view.get('anchor', {})
    progress = next(iter((view.get('mode_progress') or {}).values()), {})
    features = [*(float(row['status'] == status) for status in _STATUSES),
                row.get('at', 0) / 24, (view.get('av') or row.get('av') or 0) / _AV,
                sum(row.get('turns', ())) / 3, anchor.get('wave', 0) / 3,
                anchor.get('turn', 0) / 24, *(float(anchor.get('window') == w) for w in _WINDOWS),
                view.get('bp', 0) / 5, view.get('max_bp', 0) / 5,
                (view.get('countdown_remaining_av') or 0) / _AV,
                (view.get('elation_remaining_av') or 0) / _AV,
                view.get('elation_points', 0) / 100, float(view.get('in_elation_time', False)),
                progress.get('rounds_left', 0) / 10, sum(progress.get('wave_turns', ())) / 3,
                len(progress.get('avatar_deaths', ())) / 4, len(view.get('legal', ())) / 10,
                *_code(anchor.get('actor'))]
    teams = np.zeros((2, len(_EMPTY_UNIT)), np.float32)
    for unit in view.get('units', ()):
        name = unit['name']
        facts = np.asarray(_unit(unit, roster.get(name, {})), np.float32)
        teams[int(unit['is_enemy'])] += facts
        if name not in related:
            related[name] = np.zeros_like(facts)
        related[name] += row['w'] * facts
    return [*features, *(teams.ravel() / 4)]


_WORLD = len(_world({'status': 'unknown'}, {}, {}, {}))


def _draw_features(frame, pin):
    # One identity can have different conditional odds on different histories.
    odds = {}
    for i, point in enumerate(frame.get('points', ())):
        if point['after'] == pin['after'] and point['id'] == pin['id']:
            odds[i] = sum(c['probability'] for c in point['candidates'] if c['value'] == pin['value'])
    mass = sum(row['w'] for row in frame['rows'] for i, j in row.get('trail', ())
               if i in odds and frame['points'][i]['candidates'][j]['value'] == pin['value'])
    return [min(odds.values(), default=0), max(odds.values(), default=0), mass]


class Encoded(NamedTuple):
    goal: np.ndarray
    worlds: np.ndarray
    mass: np.ndarray
    actions: np.ndarray


def _offered(view, button):
    # Only the visible part of the anchor can be used to recognize a menu.
    step = button['step']
    return (all(step['anchor'].get(k) == v for k, v in view['anchor'].items() if k != 'source')
            and step['command'] in view.get('legal', ())
            and button.get('binding') == view.get('confirmation'))


_ACTION = _CHOICE + 2 * len(_EMPTY_UNIT) + 4


_HIDDEN = 48
_GOAL = 5 + 3 * _CHOICE
_VERSION = 1


def _with_bias(x):
    return np.column_stack((x, np.ones(len(x), dtype=np.float32)))


def _sigmoid(x):
    return np.exp(-np.logaddexp(0, -x))


class Policy:
    def __init__(self, device='cpu', seed=0):
        if device != 'cpu':
            raise ValueError('NumPy policy requires CPU')
        rng = np.random.default_rng(seed)
        self.params = {}
        self.moments = {}
        for name, rows, columns in (('world', _WORLD, _HIDDEN), ('context', _GOAL + _HIDDEN, _HIDDEN),
                                    ('action', _ACTION, _HIDDEN), ('p', _HIDDEN, 1), ('av', _HIDDEN, 1)):
            w = rng.standard_normal((rows + 1, columns), dtype=np.float32) / np.float32(rows ** .5)
            w[-1] = 0
            self.params[name] = w

    def encode(self, config, target, buttons, frame, actions, focus):
        roster = {f"UID_{a['id']}": a for a in config.get('avatars', ())}
        related = {}
        # The engine interns player views. Sum identical observations, not sampled counts.
        groups = {}
        for row in frame['rows']:
            key = (row['status'], row.get('view'), row.get('at'), row.get('av'), tuple(row.get('turns', ())))
            if key in groups:
                groups[key]['w'] += row['w']
            else:
                groups[key] = row.copy()
        rows = groups.values()
        points = frame.get('points', ())
        worlds = np.empty((len(rows), _WORLD), np.float32)
        menus = []
        for i, row in enumerate(rows):
            index = row.get('view')
            view = frame['views'][index] if index is not None else {}
            if row['status'] == 'menu' and 'anchor' in view:
                menus.append((row['w'], view))
            worlds[i] = _world(row, view, roster, related)
        features = np.empty((len(actions), _ACTION), np.float32)
        for i, action in enumerate(actions):
            choice, actor, targets = _choice(action, points)
            recipients = sum((related.get(t, _EMPTY_UNIT) for t in targets), _EMPTY_UNIT)
            draw = _draw_features(frame, action['focus']) if 'focus' in action else (0., 0., 0.)
            offered = (sum(w for w, view in menus if _offered(view, action['button']))
                       if 'button' in action else 0.)
            features[i] = [*choice, *related.get(actor, _EMPTY_UNIT),
                           *(recipients / max(1, len(targets))), *draw, offered]
        return Encoded(_history(target, buttons, focus, points), worlds,
                       np.asarray([row['w'] for row in rows], np.float32), features)

    def _forward(self, samples):
        def segments(lengths):
            if not all(lengths):
                raise ValueError('each sample needs worlds and actions')
            starts = np.cumsum([0, *lengths[:-1]])
            return starts, np.repeat(np.arange(len(lengths)), lengths)

        w_start, w_owner = segments([len(s.worlds) for s in samples])
        a_start, a_owner = segments([len(s.actions) for s in samples])
        worlds = _with_bias(np.concatenate([s.worlds for s in samples]))
        mass = np.concatenate([s.mass for s in samples])[:, None]
        actions = _with_bias(np.concatenate([s.actions for s in samples]))
        net = self.params
        hidden = np.tanh(worlds @ net['world'])
        pooled = np.add.reduceat(mass * hidden, w_start, axis=0)
        goals = _with_bias(np.column_stack((np.stack([s.goal for s in samples]), pooled)))
        state = np.tanh(goals @ net['context'])
        choices = np.tanh(actions @ net['action'])
        # Segment softmax: independent action menus, without padded actions or worlds.
        logits = np.einsum('ij,ij->i', choices, state[a_owner])
        logits -= np.maximum.reduceat(logits, a_start)[a_owner]
        log_probs = logits - np.log(np.add.reduceat(np.exp(logits), a_start))[a_owner]
        features = _with_bias(state)
        p = (features @ net['p']).ravel()
        av = (features @ net['av']).ravel()
        return (log_probs, p, av), (worlds, mass, w_owner, hidden, goals, state, features,
                                    actions, choices, a_start, a_owner)

    def predict(self, config, target, buttons, frame, actions, focus):
        sample = self.encode(config, target, buttons, frame, actions, focus)
        (log_pi, p, av), _ = self._forward([sample])
        return np.exp(log_pi).tolist(), float(_sigmoid(p)[0]), float(np.logaddexp(0, av)[0]) * _AV

    def _loss_and_grad(self, batch):
        if not batch:
            raise ValueError('empty batch')
        samples, policies, probabilities, clocks = zip(*batch)
        if any(y is not None and not 0 <= y <= 1 for y in probabilities):
            raise ValueError('invalid probability label')
        if any(y is not None and not (isfinite(y) and y >= 0) for y in clocks):
            raise ValueError('invalid AV label')
        if any(len(pi) != len(s.actions) for pi, s in zip(policies, samples)):
            raise ValueError('policy label must match action menu')
        (log_pi, p, av), saved = self._forward(samples)
        worlds, mass, w_owner, hidden, goals, state, features, actions, choices, a_start, a_owner = saved
        pi = np.concatenate(policies, dtype=np.float32)
        if (pi.ndim != 1 or not np.isfinite(pi).all() or (pi < 0).any()
                or not np.allclose(np.add.reduceat(pi, a_start), 1, atol=1e-5)):
            raise ValueError('invalid policy target')
        loss = {'policy': -float(pi @ log_pi) / len(batch), 'p': 0., 'av': 0.}
        dlogit = ((np.exp(log_pi) - pi) / len(batch))[:, None]
        dstate = np.add.reduceat(dlogit * choices, a_start, axis=0)
        grads = {'action': actions.T @ (dlogit * state[a_owner] * (1 - choices ** 2))}
        for name, raw, labels in (('p', p, probabilities), ('av', av, clocks)):
            known = [i for i, y in enumerate(labels) if y is not None]
            if not known:
                continue  # no head update or momentum step when entirely masked
            y = np.asarray([labels[i] for i in known], dtype=np.float32)
            x = raw[known]
            if name == 'p':
                loss[name] = float(np.mean(np.logaddexp(0, x) - y * x))
                delta = _sigmoid(x) - y
            else:
                err = np.logaddexp(0, x) - y / _AV
                loss[name] = float(np.mean(np.where(abs(err) < 1, .5 * err ** 2, abs(err) - .5)))
                delta = np.clip(err, -1, 1) * _sigmoid(x)
            delta = delta[:, None] / len(known)
            grads[name] = features[known].T @ delta
            dstate[known] += delta @ self.params[name][:-1].T
        dz = dstate * (1 - state ** 2)
        grads['context'] = goals.T @ dz
        dpool = dz @ self.params['context'][_GOAL:-1].T
        grads['world'] = worlds.T @ (dpool[w_owner] * mass * (1 - hidden ** 2))
        loss['loss'] = sum(loss.values())
        return loss, grads

    def update(self, batch):
        loss, grads = self._loss_and_grad(batch)
        norm = sum(float(np.sum(g * g)) for g in grads.values()) ** .5
        if not isfinite(norm) or not isfinite(loss['loss']):
            raise ValueError('non-finite update')
        scale = 2 / max(2, norm)
        for name, g in grads.items():
            if name not in self.moments:
                self.moments[name] = (0, np.zeros_like(g), np.zeros_like(g))
            t, m, v = self.moments[name]
            t += 1
            g *= scale
            m *= .9
            m += .1 * g
            v *= .999
            v += .001 * g * g
            self.params[name] -= .003 * (m / (1 - .9 ** t)) / (np.sqrt(v / (1 - .999 ** t)) + 1e-8)
            self.moments[name] = t, m, v
        return loss

    def save(self, path, *, optimizer=True):
        state = dict(self.params, version=_VERSION)
        if optimizer:
            for name, (t, m, v) in self.moments.items():
                state['step_' + name], state['m_' + name], state['v_' + name] = t, m, v
        # train.py renames a temporary checkpoint. Don't let savez add a suffix.
        if hasattr(path, 'write'):
            np.savez(path, **state)
        else:
            with open(path, 'wb') as f:
                np.savez(f, **state)

    @classmethod
    def load(cls, path, device='cpu', *, resume=False):
        policy = cls(device=device)
        try:
            archive = np.load(path, allow_pickle=False)
            if not isinstance(archive, np.lib.npyio.NpzFile):
                raise ValueError('expected a NumPy .npz checkpoint')
            with archive as state:
                def integer(key):
                    value = state[key]
                    if value.shape != () or value.dtype.kind not in 'iu':
                        raise ValueError('invalid checkpoint counter ' + key)
                    return int(value)

                def checked(key, shape):
                    value = state[key]
                    if value.dtype != np.float32 or value.shape != shape or not np.isfinite(value).all():
                        raise ValueError('invalid checkpoint entry ' + key)
                    return value

                if integer('version') != _VERSION:
                    raise ValueError('unsupported axis checkpoint version')
                for name, param in policy.params.items():
                    policy.params[name] = checked(name, param.shape)
                    if resume and 'step_' + name in state:
                        t = integer('step_' + name)
                        m, v = checked('m_' + name, param.shape), checked('v_' + name, param.shape)
                        if t < 1 or (v < 0).any():
                            raise ValueError('invalid optimizer state')
                        policy.moments[name] = (t, m, v)
        except (BadZipFile, EOFError, KeyError) as exc:
            raise ValueError('invalid axis .npz checkpoint') from exc
        return policy
