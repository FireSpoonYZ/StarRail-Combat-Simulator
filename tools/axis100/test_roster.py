"""Audit the public roster without opening a sealed task or launching a kernel."""

import json
from pathlib import Path
import unittest
from unittest.mock import patch

import bridge
from dataset import _gear
from roster import load_blind, load_course, load_split, _DATA, _ROOT


class RosterTests(unittest.TestCase):
    def test_training_opens_only_pinned_train_files(self):
        opened = []
        read_bytes = Path.read_bytes

        def track(path):
            opened.append(path)
            return read_bytes(path)

        with patch.object(Path, 'read_bytes', track):
            train = load_split('train')
        self.assertEqual(len(train), 511)
        self.assertEqual(opened, [_DATA / 'train.json', *(_ROOT / r['path'] for r in train)])
        self.assertTrue(all(p.parent == _DATA / 'train' for p in opened[1:]))
        self.assertFalse(any(r.get('unsupported') for r in train))
        self.assertEqual(len({r['team'] for r in train}), 64)

    def test_reject_other_splits_and_uncommitted_blind_before_io(self):
        with patch.object(Path, 'read_bytes', side_effect=AssertionError('opened a file')):
            for name in ('blind', 'unsupported', 'test', '../dev', 'c1'):
                with self.assertRaises(ValueError):
                    load_split(name)
            with self.assertRaises(ValueError):
                load_course('dev')
            with self.assertRaises(ValueError):
                load_blind(Path('untrusted.json'), '0' * 64)

    def test_reject_manifest_or_config_drift(self):
        manifest = (_DATA / 'dev.json').read_bytes()
        for sequence in ([b'[]'], [manifest, b'{}']):
            with patch.object(Path, 'read_bytes', side_effect=sequence):
                with self.assertRaisesRegex(ValueError, 'SHA256 mismatch'):
                    load_split('dev')

    def test_course_uses_only_train_lineups_and_stages(self):
        train = load_split('train')
        course = load_course('c1')
        self.assertEqual(len(course), 191)
        self.assertEqual({r['team'] for r in course}, {r['team'] for r in train})
        self.assertFalse({r['name'] for r in course} & {r['name'] for r in train})
        self.assertEqual(len({_gear(r['config']) for r in train + course}), len(train) + len(course))
        parties = {tuple(a['id'] for a in r['config']['avatars']) for r in train}
        stages = {r['config']['stageId'] for r in train}
        for row in course:
            self.assertEqual((row['split'], row['stratum']), ('train', 'course'))
            self.assertIn(tuple(a['id'] for a in row['config']['avatars']), parties)
            self.assertIn(row['config']['stageId'], stages)
            self.assertNotIn('preBattle', row['config'])

    def test_public_inputs_and_strata(self):
        train = load_split('train')
        dev = load_split('dev')
        old = [json.loads(f.read_bytes()) for f in (_ROOT / 'examples/axis-search').glob('*-*.json')]
        unsupported, = json.loads((_DATA / 'unsupported.json').read_bytes())
        self.assertTrue(unsupported['unsupported'])
        configs = [r['config'] for r in train + dev] + old + [json.loads((_ROOT / unsupported['path']).read_bytes())]
        self.assertEqual(len({_gear(cfg) for cfg in configs}), 511 + 24 + 20 + 1)

        def members(cfg):
            return frozenset(a['id'] for a in cfg['avatars'])

        seen = {(members(r['config']), r['config']['stageId']) for r in train}
        teams = {team for team, stage in seen}
        known = set().union(*teams)
        public = {members(cfg) for cfg in old}
        stages = {stage for team, stage in seen} | {cfg['stageId'] for cfg in old}
        self.assertEqual([r['stratum'] for r in dev], ['gear', 'combo', 'carry', 'stage'] * 6)
        carries, new_stages = set(), set()
        for row in train + dev:
            cfg = row['config']
            team, stage = members(cfg), cfg['stageId']
            self.assertEqual(len(team), 4)
            self.assertEqual(row['team'], '-'.join(map(str, sorted(team))))
            self.assertEqual(cfg['endgame']['mode'], 'MEMORY_OF_CHAOS')
            self.assertNotIn('challengeHistory', cfg)
            self.assertEqual(set(row['target']), {'alpha', 'av', 'cycles'})
            if row['stratum'] == 'gear':
                self.assertIn((team, stage), seen)
            elif row['stratum'] == 'combo':
                self.assertTrue(team <= known)
                self.assertNotIn(team, teams | public)
            elif row['stratum'] == 'carry':
                lead = cfg['avatars'][0]['id']
                self.assertNotIn(lead, known.union(*public))
                self.assertEqual(team - known, {lead})
                carries.add(lead)
            elif row['stratum'] == 'stage':
                self.assertIn(team, teams)
                self.assertNotIn(stage, stages)
                new_stages.add(stage)
        self.assertEqual((len(carries), len(new_stages)), (6, 6))


if __name__ == '__main__':
    unittest.main()
