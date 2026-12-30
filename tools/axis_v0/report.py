"""Read-only score audit; write a compact per-arm report and the verified winners."""
import argparse
from collections import Counter, defaultdict
from hashlib import sha256
import json
from pathlib import Path
from statistics import median

from corpus import VOCAB, load, parse, records, splits
from verify import REPLAY, SEEDS, load_results, summarize, winner


def run(out):
    meta = json.loads((out / 'run.json').read_bytes())
    candidates, scores = load_results(out)
    tasks, labels, dev = load()
    jobs = list(splits(tasks)) + [('full', sorted(tasks), [])]
    tasks.update({t.id: t for t in dev})
    truths = {k: {' '.join(VOCAB[i] for i in x) for x in seqs} for k, seqs in labels.items()}
    library = {}
    expected = set()
    for name, train, test in jobs:
        fold = meta['folds'][name]
        assert train == fold['train']
        assert fold['test'] == (test if name != 'full' else train + [t.id for t in dev])
        library[name] = set.union(*(truths[k] for k in train))
        for k in fold['test']:
            group = name[:-1] if name != 'full' else ('train' if k in labels else 'dev')
            expected.add((group, 'gpt', k))
            if group != 'train':
                expected.add((group, 'copy', k))

    freeze = json.loads((out / 'frozen.json').read_bytes())
    assert freeze['seeds'] == SEEDS and sha256(REPLAY.read_bytes()).hexdigest() == freeze['exe_sha256']
    natural = {}
    diagnostic = Counter()
    for k, plans in freeze['plans'].items():
        results = json.loads((out / 'natural' / (k + '.json')).read_bytes())
        for plan in plans:
            text = plan['tokens']
            assert records.digest(plan['steps']) == plan['sha256']
            assert plan['steps'] == [b['step'] for b in scores[k][text]['buttons']]
            value = results[text]
            stats = summarize(value['rows'], tasks[k].target)
            assert value['summary'] == stats
            natural[k, text] = stats
            if 'diagnostic' in plan['groups']:
                diagnostic[stats['status']] += 1

    tally, distinct, winners = defaultdict(Counter), defaultdict(list), []
    for row in candidates:
        k, group, arm, fold = (row[s] for s in ('id', 'group', 'arm', 'fold'))
        expected.remove((group, arm, k))
        assert k in meta['folds'][fold]['test'] and (fold == 'full' or group == fold[:-1])
        texts = row['candidates']
        if arm == 'copy':
            assert set(texts) <= library[fold]
        tag = group + ':' + arm
        c = tally[tag]
        c['tasks'] += 1
        c['samples'] += len(texts)
        distinct[tag].append(len(set(texts)))
        c['unique'] += len(set(texts))
        c['top1_train_match'] += texts[0] in library[fold]
        if k in truths:
            c['top1_reference_match'] += texts[0] in truths[k]
            c['any_reference_match'] += bool(set(texts) & truths[k])
        vs = scores[k]
        for text in texts:
            v = vs[text]
            c[v['status']] += 1
            if 'buttons' in v:
                assert parse(text.split()) == [tasks[k].action(b) for b in v['buttons']]
                c['bound'] += 1
                c['any_win_mass'] += v['mass'].get('win', 0) > 0
            if v['status'] == 'invalid':
                if v['reason'] in ('syntax', 'truncated', 'empty'):
                    c['bad_syntax'] += 1
                elif v['at'] < 2:
                    c['invalid_within_two'] += 1
        for n in (1, 4, 8, 16, 32, 64):
            c[f'pass@{n}'] += winner(texts[:n], vs) is not None
        best = winner(texts, vs)
        if best is None:
            c['pending_tasks'] += any(vs[s]['status'] in ('unbound', 'unknown') for s in texts)
            c['diagnostic_extra'] += any(vs[s]['status'] == 'unknown'
                                         and natural[k, s]['status'] == 'pass' for s in texts)
            continue
        v = vs[best]
        sampled = natural[k, best]
        c['natural_pass'] += sampled['status'] == 'pass'
        c['novel_tasks'] += any(vs[s]['status'] == 'pass' and s not in library[fold]
                                and s not in truths.get(k, set()) for s in texts)
        winners.append(dict(group=group, arm=arm, name=row['name'], id=k, rank=texts.index(best) + 1,
                            tokens=best, steps=[b['step'] for b in v['buttons']], target=tasks[k].target,
                            low=v['low'], high=v['high'], av_upper=v['av'], sampled=sampled))
    assert not expected
    for tag, c in tally.items():
        c['median_unique'] = median(distinct[tag])
        assert c['samples'] == sum(c[x] for x in ('pass', 'fail', 'invalid', 'unknown', 'unbound'))
    summary = dict(arms=tally, diagnostic=diagnostic, selected=len(natural) - sum(diagnostic.values()))
    (out / 'summary.json').write_text(json.dumps(summary, indent=2), encoding='utf8')
    with (out / 'winners.jsonl').open('w', encoding='utf8') as f:
        for row in winners:
            print(json.dumps(row), file=f)
    for tag, c in tally.items():
        print(tag, 'N', c['tasks'], 'pass@1/64', c['pass@1'], c['pass@64'],
              'pending', c['pending_tasks'], 'natural', c['natural_pass'],
              'median_unique', c['median_unique'])
    print('Unique winners', summary['selected'], 'diagnostics', diagnostic)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('out', type=Path)
    run(parser.parse_args().out)
