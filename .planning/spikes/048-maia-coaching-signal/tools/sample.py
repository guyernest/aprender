"""Seeded, Elo-band-stratified samples from positions.jsonl. Bands follow maia2's 11 buckets.
acc: <=3000 positions per (band, tc) from all games; eval: <=2500 per band from analysed games,
at most 40 positions per game so a few long analysed games cannot dominate."""
import json, random, sys, collections
src = sys.argv[1]; rng = random.Random(48)
def band(e): return 0 if e < 1100 else 10 if e >= 2000 else (e - 1100) // 100 + 1
acc, ev = collections.defaultdict(list), collections.defaultdict(list)
per_game = collections.Counter(); seen = collections.Counter()
for line in open(src):
    r = json.loads(line); b = band(r["elo_self"])
    k = (b, r["tc"]); bucket = acc[k]; seen[k] += 1
    if len(bucket) < 3000: bucket.append(r)          # reservoir sampling (Algorithm R) per stratum
    else:
        j = rng.randrange(seen[k])
        if j < 3000: bucket[j] = r
    if "wc_before" in r and per_game[r["game"]] < 40:
        per_game[r["game"]] += 1; ev[b].append(r)
with open("data/sample_acc.jsonl", "w") as f:
    for k in sorted(acc): [f.write(json.dumps(r) + "\n") for r in acc[k]]
with open("data/sample_eval.jsonl", "w") as f:
    for b in sorted(ev):
        rows = ev[b]; rng.shuffle(rows)
        [f.write(json.dumps(r) + "\n") for r in rows[:2500]]
print({"acc": {f"{k[0]}/{k[1]}": len(v) for k, v in sorted(acc.items())}, "eval": {b: min(len(v), 2500) for b, v in sorted(ev.items())}})
