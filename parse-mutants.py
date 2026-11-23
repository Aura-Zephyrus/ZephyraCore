import json, os

root = os.path.dirname(os.path.abspath(__file__))
hdr = ('crate', 'total', 'caught', 'missed', 'timeout', 'unviable', 'viable', 'score')
print('{:<26}{:>8}{:>8}{:>8}{:>9}{:>10}{:>8}{:>8}'.format(*hdr))
for name in sorted(os.listdir(root)):
    if not (name.startswith('mut-') and name.endswith('.log')):
        continue
    crate = name[4:-4]
    out = os.path.join(root, 'mutants.out', crate, 'mutants.out', 'outcomes.json')
    if not os.path.exists(out):
        out = os.path.join(root, 'mutants.out', crate, 'outcomes.json')
    if not os.path.exists(out):
        continue
    d = json.load(open(out, encoding='utf-8'))
    total = d.get('total_mutants', 0)
    caught = d.get('caught', 0)
    missed = d.get('missed', 0)
    timeout = d.get('timeout', 0)
    unviable = d.get('unviable', 0)
    viable = total - unviable
    score = (caught / viable * 100) if viable else 0.0
    print('{:<26}{:>8}{:>8}{:>8}{:>9}{:>10}{:>8}{:>7.1f}%'.format(
        crate, total, caught, missed, timeout, unviable, viable, score))
