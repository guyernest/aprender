"""Pick demo positions from spike 048's graded trap set (held-out Lichess 2023-12, Reckless 120k-node grades).
4 warnings that came true, 1 false alarm, 1 quiet position. Seeded, so the set is reproducible.
  python3 tools/pick_positions.py ../048-maia-coaching-signal/data/graded_trap.jsonl results/positions.json
"""
import json, random, sys
rows = [json.loads(l) for l in open(sys.argv[1])]
def mass(r): return sum(p for m, p in r["cand_true"] if r["engine"]["moves"].get(m, {}).get("drop", 0) >= 0.3)
def blundered(r): return r["engine"]["moves"].get(r["move"], {}).get("drop", 0) >= 0.3
rng = random.Random(5050)
hit = [r for r in rows if mass(r) >= 0.3 and blundered(r)]
fa = [r for r in rows if mass(r) >= 0.3 and not blundered(r)]
quiet = [r for r in rows if mass(r) == 0 and not blundered(r)]
pick = [("warning, came true", r) for r in rng.sample(hit, 4)] + [("warning, false alarm", rng.choice(fa)), ("quiet", rng.choice(quiet))]
out = [{"kind": k, "fen": r["fen"], "elo_self": r["elo_self"], "elo_oppo": r["elo_oppo"], "tc": r["tc"], "played": r["move"],
        "mass_048": round(mass(r), 3), "grades_048": r["engine"]} for k, r in pick]
json.dump(out, open(sys.argv[2], "w"), indent=1)
print(len(hit), "hits", len(fa), "false alarms", len(quiet), "quiet;", [(o["kind"], o["mass_048"], o["played"]) for o in out])
