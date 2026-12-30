"""Synthetic observations only. These checks require CPU PyTorch, no game data or CUDA."""

from pathlib import Path
import tempfile
import unittest

import numpy as np
import torch

from encode import Encoded, FEATURES, MASS
from net import Policy


def scene(tokens=6, actions=4, seed=480):
    rng = np.random.default_rng(seed)
    x = rng.normal(0, .2, (tokens, FEATURES)).astype(np.float32)
    x[:, MASS] = 1
    x[1:, MASS] = 1 / max(1, tokens - 1)
    a = rng.normal(0, .2, (actions, FEATURES)).astype(np.float32)
    a[:, MASS] = 1
    return Encoded(x, a)


class NetTests(unittest.TestCase):
    def setUp(self):
        self.model = Policy(size='small')
        self.s = scene()
        self.batch = [(self.s, [0., None, 1., None], .8, 48.)]

    def test_ragged_padding_permutation_and_independent_queries(self):
        x = self.s
        shuffled = Encoded(x.tokens[[0, 2, 4, 5, 1, 3]], x.actions[::-1])
        one = scene(1, 1)
        big = scene(14, 17)
        pi, p, av = self.model.predict_batch([x])[0]
        self.assertAlmostEqual(sum(pi), 1., places=6)
        self.assertTrue(0 <= p <= 1 and av >= 0)
        pred = self.model.predict_batch([big, one, shuffled, x])
        self.assertEqual(pred[1][0], [1.])
        for j in (2, 3):
            action, q, t = pred[j]
            np.testing.assert_allclose([*action[::(-1 if j == 2 else 1)], q, t], [*pi, p, av], rtol=2e-5)
        # Removing unvisited actions can only change the softmax denominator.
        keep = [2, 0]
        with torch.no_grad():
            original = self.model._forward([x])
            fewer = self.model._forward([x._replace(actions=x.actions[keep])])
        torch.testing.assert_close(original[0][:, keep], fewer[0])
        for a, b in zip(original[1:], fewer[1:]):
            self.assertTrue(torch.equal(a, b))

    def test_split_world_mass_not_visits(self):
        x = self.s
        split = np.vstack([x.tokens, x.tokens[-1]])
        split[-2:, MASS] *= .5
        other = x.tokens.copy()
        other[-1, MASS] = .8
        pi, p, av = self.model.predict_batch([x])[0]
        (pi2, p2, av2), different = self.model.predict_batch([Encoded(split, x.actions), Encoded(other, x.actions)])
        np.testing.assert_allclose([*pi2, p2, av2], [*pi, p, av], rtol=2e-5)
        self.assertNotAlmostEqual(p, different[1], places=6)

    def test_valid_head_denominators_and_sliced_policy_gradient(self):
        x = self.s
        batch = [*self.batch, (scene(1, 1), [1.], .2, None, 3.),
                 (scene(3, 7), None, None, None)]
        _, parts = self.model._loss(batch, .25, .25)
        _, original = self.model._loss(self.batch, .25, .25)
        _, extra = self.model._loss([batch[1]], .25, .25)
        torch.testing.assert_close(parts[0], original[0])
        torch.testing.assert_close(parts[2], original[2])
        torch.testing.assert_close(parts[1], (original[1] + 3 * extra[1]) / 4)
        weight = self.model.model.action[0].weight
        loss, _ = self.model._loss(self.batch, 0, 0)
        grad, = torch.autograd.grad(loss, weight)
        sliced = x._replace(actions=x.actions[[0, 2]])
        other, _ = self.model._loss([(sliced, [0., 1.], None, None)], 0, 0)
        ref, = torch.autograd.grad(other, weight)
        torch.testing.assert_close(loss, other)
        torch.testing.assert_close(grad, ref)

    def test_finite_difference_and_masked_head_momentum(self):
        model = self.model
        loss, _ = model._loss(self.batch, .25, .25)
        loss.backward()
        for name, param in model.model.named_parameters():
            self.assertIsNotNone(param.grad, name)
            self.assertTrue(torch.isfinite(param.grad).all(), name)
        for weight in (model.model.query.weight, model.model.blocks[0].qkv.weight,
                       model.model.p.weight, model.model.av.weight):
            with torch.no_grad():
                i = weight.grad.abs().argmax()
                before = weight.flatten()[i].item()
                def shifted(delta):
                    weight.flatten()[i] = before + delta
                    return model._loss(self.batch, .25, .25)[0].item()
                estimated = (shifted(.002) - shifted(-.002)) / .004
                weight.flatten()[i] = before
                self.assertAlmostEqual(estimated, weight.grad.flatten()[i].item(), delta=.001)
        model.update(self.batch)
        saved = [p.clone() for p in (model.model.p.weight, model.model.av.weight)]
        model.update([(self.s, [1., 0., 0., 0.], None, None)])
        for w, before in zip((model.model.p.weight, model.model.av.weight), saved):
            self.assertIsNone(w.grad)
            self.assertTrue(torch.equal(w, before))

    def test_bad_inputs(self):
        x = self.s
        for target, p, av in (([0.], None, None), ([.1] * 4, 1., None), ([np.nan] * 4, .5, None),
                              (None, None, None), (None, None, 120.), (None, .8, -2.),
                              (None, np.nan, None), (None, 1.01, None), ([1., None, None, None], None, None)):
            with self.assertRaises(ValueError):
                self.model.update([(x, target, p, av)])
        for bad in (x._replace(actions=x.actions[:0]), x._replace(tokens=np.zeros_like(x.tokens))):
            with self.assertRaises(ValueError):
                self.model.predict_batch([bad])
        self.assertEqual(self.model.steps, 0)

    def test_short_fit_and_strict_resume(self):
        model = self.model
        for _ in range(50):
            model.update(self.batch, lr=3e-4)
        pi, p, av = model.predict_batch([self.s])[0]
        self.assertGreater(pi[2] / (pi[0] + pi[2]), .95)
        self.assertAlmostEqual(p, .8, delta=.1)
        self.assertAlmostEqual(av, 48., delta=7.)
        with tempfile.TemporaryDirectory() as d:
            path = Path(d) / 'model.pt'
            model.save(path)
            with self.assertRaises(ValueError):
                Policy.load(path, resume=True)
            self.assertEqual(Policy.load(path).predict_batch([self.s]), [(pi, p, av)])
            model.save(path, optimizer=True)
            resumed = Policy.load(path, resume=True)
            self.assertEqual(model.steps, resumed.steps)
            self.assertEqual(model.update(self.batch), resumed.update(self.batch))
            self.assertEqual(model.predict_batch([self.s]), resumed.predict_batch([self.s]))
            clean = torch.load(path, map_location='cpu', weights_only=True)
            for k, value in [('schema', -1), ('steps', -1), ('moments', {}),
                             ('model', dict(clean['model'], unknown=torch.zeros(1))),
                             ('model', clean['model'] | {'p.weight': torch.full_like(clean['model']['p.weight'], np.nan)}),
                             ('model', clean['model'] | {'p.weight': clean['model']['p.weight'].double()})]:
                torch.save(clean | {k: value}, path)
                with self.assertRaises(ValueError):
                    Policy.load(path, resume=True)


if __name__ == '__main__':
    unittest.main()
