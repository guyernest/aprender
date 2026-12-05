"""Spike 048 analysis: accuracy by Elo band, and whether Maia's p(played | your Elo) flags mistakes.

Usage: python3 tools/analyze.py data/scored_acc.jsonl data/scored_eval.jsonl  → results.json, report.html
Lichess judgement thresholds on the mover's winning-chances drop (scale [-1, 1]): inaccuracy >= 0.1,
mistake >= 0.2, blunder >= 0.3. "good" = drop < 0.05.
"""
import json, math, random, sys, html, collections

acc_path, ev_path = sys.argv[1], sys.argv[2]
BANDS = ["<1100"] + [f"{b}-{b+99}" for b in range(1100, 2000, 100)] + [">=2000"]
def band(e): return 0 if e < 1100 else 10 if e >= 2000 else (e - 1100) // 100 + 1
def load(p): return [r for r in (json.loads(l) for l in open(p)) if "error" not in r and not math.isnan(r.get("p_played", float("nan")))]

def auc(pos, neg):
    """P(score_pos > score_neg) with ties 0.5 (Mann-Whitney), exact via sorting."""
    allv = sorted([(v, 1) for v in pos] + [(v, 0) for v in neg])
    rank_sum, i, n = 0.0, 0, len(allv)
    while i < n:
        j = i
        while j < n and allv[j][0] == allv[i][0]: j += 1
        avg = (i + j + 1) / 2
        rank_sum += avg * sum(1 for k in range(i, j) if allv[k][1] == 1)
        i = j
    npos, nneg = len(pos), len(neg)
    return (rank_sum - npos * (npos + 1) / 2) / (npos * nneg)

def boot_ci(pos, neg, f=auc, reps=200, seed=48):
    rng = random.Random(seed); vals = []
    for _ in range(reps):
        vals.append(f([pos[rng.randrange(len(pos))] for _ in pos], [neg[rng.randrange(len(neg))] for _ in neg]))
    vals.sort(); return [vals[int(0.025 * reps)], vals[int(0.975 * reps) - 1]]

res = {}
# ---------- 1. accuracy ----------
acc = load(acc_path)
by = collections.defaultdict(lambda: [0, 0, 0])
for r in acc:
    k = (band(r["elo_self"]), r["tc"]); by[k][0] += 1; by[k][1] += r["rank"] == 1; by[k][2] += r["rank"] <= 3
rows = []
for b in range(11):
    for tc in ("blitz", "rapid"):
        n, t1, t3 = by[(b, tc)]
        if n: rows.append({"band": BANDS[b], "tc": tc, "n": n, "top1": t1 / n, "top3": t3 / n})
macro = {tc: sum(r["top1"] for r in rows if r["tc"] == tc) / sum(1 for r in rows if r["tc"] == tc) for tc in ("blitz", "rapid")}
res["accuracy"] = {"rows": rows, "macro_top1": macro, "n": len(acc),
                   "micro_top1": sum(r["rank"] == 1 for r in acc) / len(acc)}

# ---------- 2. mistakes ----------
ev = load(ev_path)
for r in ev: r["drop"] = r["wc_before"] - r["wc_after"]
good = [r for r in ev if r["drop"] < 0.05]
cls = {"inaccuracy+": [r for r in ev if r["drop"] >= 0.1], "mistake+": [r for r in ev if r["drop"] >= 0.2], "blunder": [r for r in ev if r["drop"] >= 0.3]}
g15 = ev[0]["grid"].index(1500) if ev and "grid" in ev[0] else None
scores = {
    "maia p(played) at the players' Elo": lambda r: -r["p_played"],
    "maia p(played) at a fixed 1500/1500 (Elo-blind)": lambda r: -r["p_played_grid"][g15],
    "uniform 1/legal moves (baseline)": lambda r: 1.0 / r["nlegal"] * -1,
    "maia rank of the played move": lambda r: r["rank"],
}
res["mistakes"] = {"n_eval": len(ev), "n_good": len(good), **{f"n_{k}": len(v) for k, v in cls.items()}, "auc": {}}
for name, f in scores.items():
    res["mistakes"]["auc"][name] = {}
    for k, v in cls.items():
        pos, neg = [f(r) for r in v], [f(r) for r in good]
        res["mistakes"]["auc"][name][k] = {"auc": auc(pos, neg), "ci95": boot_ci(pos, neg) if k == "blunder" else None}
# by Elo band, blunder AUC at true Elo
res["mistakes"]["blunder_auc_by_band"] = []
for b in range(11):
    pos = [-r["p_played"] for r in cls["blunder"] if band(r["elo_self"]) == b]
    neg = [-r["p_played"] for r in good if band(r["elo_self"]) == b]
    if len(pos) >= 20: res["mistakes"]["blunder_auc_by_band"].append({"band": BANDS[b], "n_blunder": len(pos), "n_good": len(neg), "auc": auc(pos, neg)})
# "natural" blunders: the blunder WAS Maia's top move at the player's Elo
bl = cls["blunder"]
res["mistakes"]["blunder_is_maia_top1"] = sum(r["rank"] == 1 for r in bl) / max(1, len(bl))
res["mistakes"]["good_is_maia_top1"] = sum(r["rank"] == 1 for r in good) / max(1, len(good))
# Elo sweep: mean p(played) over the grid for blunders vs good moves
if g15 is not None:
    grid = ev[0]["grid"]
    res["sweep"] = {"grid": grid,
        "blunder_mean_p": [sum(r["p_played_grid"][i] for r in bl) / len(bl) for i in range(len(grid))],
        "good_mean_p": [sum(r["p_played_grid"][i] for r in good) / len(good) for i in range(len(grid))],
        "top1_match_at_true_elo": sum(r["rank"] == 1 for r in ev) / len(ev),
        "top1_match_at_grid": [sum(r["top_grid"][i] == r["move"] for r in ev) / len(ev) for i in range(len(grid))]}
    # does the top move change with Elo? fraction of positions where 800 and 2400 disagree
    res["sweep"]["top_move_differs_800_vs_2400"] = sum(r["top_grid"][0] != r["top_grid"][-1] for r in ev) / len(ev)
# ---------- 2b. predictive: Maia's blunder mass BEFORE the move (graded by Reckless) ----------
import os
TRAP = "data/graded_trap.jsonl"
if os.path.exists(TRAP):
    tr = [json.loads(l) for l in open(TRAP)]
    for r in tr:
        g = r["engine"]["moves"]
        r["B_true"] = sum(p for m, p in r["cand_true"] if g[m]["drop"] >= 0.3)
        r["B_1500"] = sum(p for m, p in r["cand_1500"] if g[m]["drop"] >= 0.3)
        r["B_unif"] = sum(1 for m, _ in r["cand_true"] if g[m]["drop"] >= 0.3) / len(r["cand_true"])
        r["covered"] = sum(p for _, p in r["cand_true"])
        r["y"] = (r["wc_before"] - r["wc_after"]) >= 0.3           # Lichess's own judgement (server Stockfish)
        r["y_reckless"] = g[r["move"]]["drop"] >= 0.3               # the coach's engine on the played move
    pos = [r for r in tr if r["y"]]; neg = [r for r in tr if not r["y"]]
    base = len(pos) / len(tr)
    out = {"n": len(tr), "n_blunder": len(pos), "base_rate": base,
           "label_agreement_lichess_vs_reckless": sum(r["y"] == r["y_reckless"] for r in tr) / len(tr),
           "mean_mass_covered": sum(r["covered"] for r in tr) / len(tr), "auc": {}, "bins": [], "warn": {}}
    for k, name in (("B_true", "Maia blunder mass at the player's Elo"), ("B_1500", "Maia blunder mass, Elo-blind 1500/1500"), ("B_unif", "share of Maia's candidates that blunder (unweighted)")):
        a_pos, a_neg = [r[k] for r in pos], [r[k] for r in neg]
        out["auc"][name] = {"auc": auc(a_pos, a_neg), "ci95": boot_ci(a_pos, a_neg)}
        # second label: Reckless grading the played move (Lichess's own evals oscillate by ply in some games)
        rp, rn = [r[k] for r in tr if r["y_reckless"]], [r[k] for r in tr if not r["y_reckless"]]
        out["auc"][name]["auc_reckless_label"] = auc(rp, rn) if rp and rn else None
    out["n_blunder_reckless"] = sum(r["y_reckless"] for r in tr)
    RND = "data/graded_random6.jsonl"
    if os.path.exists(RND):
        rnd = {json.loads(l)["fen"] + json.loads(l)["move"]: json.loads(l) for l in open(RND)}
        for r in tr:
            q = rnd[r["fen"] + r["move"]]["engine"]["moves"]
            r["R_share"] = sum(1 for v in q.values() if v["drop"] >= 0.3) / len(q)
        name = "engine only: share of 6 random legal moves that blunder (no Maia)"
        a_pos, a_neg = [r["R_share"] for r in pos], [r["R_share"] for r in neg]
        rp, rn = [r["R_share"] for r in tr if r["y_reckless"]], [r["R_share"] for r in tr if not r["y_reckless"]]
        out["auc"][name] = {"auc": auc(a_pos, a_neg), "ci95": boot_ci(a_pos, a_neg), "auc_reckless_label": auc(rp, rn)}
        rng3 = random.Random(11); d2 = []
        for _ in range(200):
            smp = [tr[rng3.randrange(len(tr))] for _ in tr]
            P = [r for r in smp if r["y"]]; N = [r for r in smp if not r["y"]]
            d2.append(auc([r["B_true"] for r in P], [r["B_true"] for r in N]) - auc([r["R_share"] for r in P], [r["R_share"] for r in N]))
        d2.sort(); out["auc_diff_maia_minus_engine_only_ci95"] = [d2[5], d2[194]]
    # paired difference true-Elo minus Elo-blind, bootstrapped over positions
    rng2 = random.Random(9); diffs = []
    for _ in range(200):
        smp = [tr[rng2.randrange(len(tr))] for _ in tr]
        P = [r for r in smp if r["y"]]; N = [r for r in smp if not r["y"]]
        diffs.append(auc([r["B_true"] for r in P], [r["B_true"] for r in N]) - auc([r["B_1500"] for r in P], [r["B_1500"] for r in N]))
    diffs.sort(); out["auc_diff_true_minus_blind_ci95"] = [diffs[5], diffs[194]]
    for lo, hi in ((0, 0.0001), (0.0001, 0.05), (0.05, 0.15), (0.15, 0.3), (0.3, 1.01)):
        b = [r for r in tr if lo <= r["B_true"] < hi]
        if b: out["bins"].append({"B_true": f"[{lo:g}, {min(hi,1):g})", "n": len(b), "blunder_rate": sum(r["y"] for r in b) / len(b), "mean_B": sum(r["B_true"] for r in b) / len(b)})
    w = [r for r in tr if r["B_true"] >= 0.3]
    out["warn"] = {"threshold": 0.3, "n_flagged": len(w), "share_flagged": len(w) / len(tr), "precision": sum(r["y"] for r in w) / max(1, len(w)),
                   "recall": sum(r["y"] for r in w) / max(1, len(pos)), "lift": (sum(r["y"] for r in w) / max(1, len(w))) / base}
    res["trap"] = out
json.dump(res, open("results.json", "w"), indent=1)

# ---------- 3. report.html: what a coach would show ----------
GLYPH = {"K": "♔", "Q": "♕", "R": "♖", "B": "♗", "N": "♘", "P": "♙", "k": "♚", "q": "♛", "r": "♜", "b": "♝", "n": "♞", "p": "♟"}
def sq_xy(sq, flip):
    f, r = ord(sq[0]) - 97, int(sq[1]) - 1
    return ((7 - f) if flip else f) * 40 + 20, (r if flip else 7 - r) * 40 + 20
def board_svg(fen, arrows):
    flip = fen.split()[1] == "b"
    s = ['<svg viewBox="0 0 320 320" width="280" height="280" role="img">']
    rows = fen.split()[0].split("/")
    for ri, row in enumerate(rows):
        fi = 0
        for ch in row:
            if ch.isdigit(): fi += int(ch); continue
            sq = f"{chr(97+fi)}{8-ri}"; x, y = sq_xy(sq, flip)
            s.append(f'<text x="{x}" y="{y+13}" font-size="34" text-anchor="middle" class="pc">{GLYPH[ch]}</text>'); fi += 1
    base = []
    for r in range(8):
        for f in range(8):
            base.append(f'<rect x="{f*40}" y="{r*40}" width="40" height="40" class="{"lt" if (r+f)%2==0 else "dk"}"/>')
    for mv, color, w in arrows:
        (x1, y1), (x2, y2) = sq_xy(mv[:2], flip), sq_xy(mv[2:4], flip)
        s.append(f'<line x1="{x1}" y1="{y1}" x2="{x2}" y2="{y2}" stroke="{color}" stroke-width="{w}" stroke-linecap="round" opacity="0.8" marker-end="url(#h{color[1:]})"/>')
    defs = "".join(f'<marker id="h{c[1:]}" markerWidth="4" markerHeight="4" refX="2" refY="2" orient="auto"><path d="M0,0 L4,2 L0,4 z" fill="{c}"/></marker>' for c in ("#16a34a", "#dc2626", "#2563eb"))
    return s[0] + f"<defs>{defs}</defs>" + "".join(base) + "".join(s[1:]) + "</svg>"

rng = random.Random(7)
natural = [r for r in bl if r["rank"] == 1 and r["p_played"] > 0.35 and 1100 <= r["elo_self"] < 1900]
rng.shuffle(natural)
cards = []
for r in natural[:6]:
    t3 = r["top3"]
    arrows = [(r["move"], "#dc2626", 7)] + [(m, "#2563eb", 4) for m, _ in t3[1:2]]
    sweep = " · ".join(f'{e}: {p:.0%}' for e, p in zip(r["grid"], r["p_played_grid"]))
    cards.append(f'''<article class="card">{board_svg(r["fen"], arrows)}
<div><h3>{r["tc"]} · {r["elo_self"]} vs {r["elo_oppo"]}</h3>
<p>Played <b class="bad">{r["move"]}</b> — the engine judges it a blunder (winning chances {r["wc_before"]:+.2f} → {r["wc_after"]:+.2f}).</p>
<p>Maia at this rating expected it: <b>{r["p_played"]:.0%}</b>, its top choice. Next: {html.escape(", ".join(f"{m} {p:.0%}" for m, p in t3[1:]))}.</p>
<p class="small">How likely each rating is to play it — {sweep}</p></div></article>''')

A = res["accuracy"]; M = res["mistakes"]; S = res.get("sweep", {})
def pct(x): return f"{x:.1%}"
acc_rows = "".join(f'<tr><td>{r["band"]}</td><td>{r["tc"]}</td><td>{r["n"]}</td><td>{pct(r["top1"])}</td><td>{pct(r["top3"])}</td></tr>' for r in A["rows"])
auc_rows = "".join(f'<tr><td>{html.escape(n)}</td>' + "".join(f'<td>{v[k]["auc"]:.3f}{" [" + ", ".join(f"{c:.3f}" for c in v[k]["ci95"]) + "]" if v[k]["ci95"] else ""}</td>' for k in ("inaccuracy+", "mistake+", "blunder")) + "</tr>" for n, v in M["auc"].items())
sweep_rows = "".join(f'<tr><td>{e}</td><td>{pct(b)}</td><td>{pct(g)}</td><td>{pct(t)}</td></tr>' for e, b, g, t in zip(S.get("grid", []), S.get("blunder_mean_p", []), S.get("good_mean_p", []), S.get("top1_match_at_grid", [])))
T = res.get("trap")
trap_html = ""
if T:
    arows = "".join(f'<tr><td>{html.escape(n)}</td><td>{v["auc"]:.3f} [{v["ci95"][0]:.3f}, {v["ci95"][1]:.3f}]</td><td>{v["auc_reckless_label"]:.3f}</td></tr>' for n, v in T["auc"].items())
    brows = "".join(f'<tr><td>{b["B_true"]}</td><td>{b["n"]}</td><td>{pct(b["blunder_rate"])}</td></tr>' for b in T["bins"])
    W = T["warn"]
    trap_html = f'''<h2>4. A warning before the move: "most players at your level go wrong here"</h2>
<p>{T["n"]:,} positions sampled at the natural blunder rate ({pct(T["base_rate"])}). Reckless, the Chess Coach's own engine, graded Maia's candidate moves at {tr[0]["engine"]["nodes"]:,} nodes per move. Those candidates cover {pct(T["mean_mass_covered"])} of Maia's probability on average. <b>Blunder mass</b> is Maia's probability on candidates that lose 0.3 or more in winning chances. It is known before the player moves.</p>
<div class="wrap"><table><tr><th>pre-move score</th><th>AUC, Lichess label [95% CI]</th><th>AUC, Reckless label</th></tr>{arows}</table></div>
<p>AUC of real rating minus Elo-blind, 95% CI: [{T["auc_diff_true_minus_blind_ci95"][0]:+.3f}, {T["auc_diff_true_minus_blind_ci95"][1]:+.3f}]. Maia at the real rating minus engine only (six random legal moves graded by the same engine), 95% CI: [{T.get("auc_diff_maia_minus_engine_only_ci95", [float("nan")]*2)[0]:+.3f}, {T.get("auc_diff_maia_minus_engine_only_ci95", [float("nan")]*2)[1]:+.3f}].</p>
<div class="wrap"><table><tr><th>blunder mass</th><th>positions</th><th>players who then blundered</th></tr>{brows}</table></div>
<p>A warning at blunder mass ≥ 0.3 fires on {pct(W["share_flagged"])} of positions. Its precision is {pct(W["precision"])} against a base rate of {pct(T["base_rate"])}, a lift of {W["lift"]:.1f}×, and it catches {pct(W["recall"])} of all blunders. The two engines' blunder labels agree on {pct(T["label_agreement_lichess_vs_reckless"])} of played moves.</p>'''
page = f'''<!DOCTYPE html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Maia-2 Coaching Signal</title><style>
:root{{--bg:#fbfaf7;--fg:#1f2328;--muted:#5b6370;--line:#d9d6cf;--lt:#efe6d2;--dk:#b58863;--bad:#dc2626}}
@media (prefers-color-scheme:dark){{:root{{--bg:#16181c;--fg:#e8e6e1;--muted:#a3a8b0;--line:#33373e;--lt:#c9bfa8;--dk:#8b6a4b}}}}
body{{background:var(--bg);color:var(--fg);font:15px/1.5 system-ui,sans-serif;max-width:980px;margin:0 auto;padding:16px}}
h1{{font-size:24px;margin:8px 0}} h2{{font-size:18px;margin-top:28px}} h3{{font-size:15px;margin:0 0 6px}}
table{{border-collapse:collapse;width:100%;font-size:13px;margin:8px 0}} td,th{{border-bottom:1px solid var(--line);padding:4px 6px;text-align:left}}
.card{{display:flex;gap:16px;flex-wrap:wrap;border:1px solid var(--line);border-radius:8px;padding:12px;margin:12px 0}}
.card>div{{flex:1;min-width:240px}} .lt{{fill:var(--lt)}} .dk{{fill:var(--dk)}} .pc{{fill:#111}} .bad{{color:var(--bad)}}
.small,.muted{{color:var(--muted);font-size:13px}} .wrap{{overflow-x:auto}}</style></head><body>
<h1>Does Maia-2 give a coach a usable signal?</h1>
<p class="muted">Spike 048. Held-out Lichess games from December 2023, after Maia-2's training window ended in November 2023. Rust port from spike 047; every number comes from <code>results.json</code>.</p>
<h2>1. It predicts the move people actually play</h2>
<p>Top-1 accuracy on {A["n"]:,} positions, averaged equally over the 11 rating bands: <b>blitz {pct(A["macro_top1"]["blitz"])}</b>, <b>rapid {pct(A["macro_top1"]["rapid"])}</b>. The paper's figure, as later work cites it, is 53.25% on its own test set.</p>
<div class="wrap"><table><tr><th>band</th><th>tc</th><th>n</th><th>top-1</th><th>top-3</th></tr>{acc_rows}</table></div>
<h2>2. A low "probability at your rating" flags mistakes</h2>
<p>{M["n_eval"]:,} positions from Lichess games that carry engine evaluations: {M["n_good"]:,} good moves (winning-chance drop under 0.05), {M["n_blunder"]:,} blunders (a drop of 0.3 or more, Lichess's own threshold). AUC is the probability that a mistake scores as less likely than a good move, so 0.5 is chance. The bracket is a 95% bootstrap interval.</p>
<div class="wrap"><table><tr><th>score</th><th>inaccuracy or worse</th><th>mistake or worse</th><th>blunder</th></tr>{auc_rows}</table></div>
<p><b>{pct(M["blunder_is_maia_top1"])}</b> of blunders were Maia's own top choice at the player's rating. Those are the "natural" mistakes most players at that level would make, and a coach can call them out by name. For comparison, {pct(M["good_is_maia_top1"])} of good moves were Maia's top choice.</p>
<h2>3. Rating conditioning changes the answer</h2>
<p>Maia's top move at 800 differs from its top move at 2400 in <b>{pct(S.get("top_move_differs_800_vs_2400", 0))}</b> of positions. Mean probability of the played move across the rating grid:</p>
<div class="wrap"><table><tr><th>Elo (both players)</th><th>blunders</th><th>good moves</th><th>top-1 match</th></tr>{sweep_rows}</table></div>
{trap_html}
<h2>5. What a coach would show: six natural blunders</h2>
<p class="muted">Red is the move played, which was Maia's top choice at that rating and an engine blunder. Blue is Maia's next choice. The board is drawn from the mover's side.</p>
{"".join(cards)}
</body></html>'''
open("report.html", "w").write(page)
print(json.dumps({"accuracy_macro": macro, "micro": A["micro_top1"], "auc_true_elo": M["auc"]["maia p(played) at the players' Elo"], "blunder_top1": M["blunder_is_maia_top1"]}, indent=1))
