"""End-to-end prototype of the Maia coaching layer, outside the Chess Coach but in its exact payload shape.

For each position: (1) the deployed spike-049 Lambda `predict_moves` via the MCP wire format, (2) Maia's candidates
(≥ 90 % of mass, ≤ 8) graded by Reckless at the coach's own Pass-1 budget (200 ms movetime per search, child
positions because Reckless ignores `searchmoves`, spike 048), (3) a BoardWidgetData payload
(`mcp-chess-core/src/widget_payload.rs`) with new `traps` and `human` layers. Timings for every stage.

  AWS_PROFILE=ze-kasher-dev uv run --python 3.12 --with chess --with boto3 python tools/coach_maia.py <reckless> results/positions.json results/payloads.json
"""
import json, math, sys, time, importlib.util
from pathlib import Path
import chess, chess.engine

probe = importlib.util.spec_from_file_location("probe", Path(__file__).resolve().parents[2] / "049-maia-mcp-default-lambda/tools/probe.py")
P = importlib.util.module_from_spec(probe); probe.loader.exec_module(P)

ENGINE, SRC, DST = sys.argv[1:4]
FN = "maia-spike-s3lazy-2g"
MOVETIME = 0.2                  # reckless-lambda PASS_1_MOVETIME_MS
WARN_MASS, TRAP_DROP, TRAP_MIN_P = 0.3, 0.3, 0.05   # spike 048: mass ≥ 0.3 → 43.5 % precision, 5.1× lift
C_BEST, C_TRAP, C_HUMAN = "#22C55E", "#F97316", "#EC4899"

def wc(cp): return 2 / (1 + math.exp(-0.00368208 * cp)) - 1
def cp_of(info, turn): return info["score"].pov(turn).score(mate_score=10000)
def bar(cp_white): return round(50 + 50 * math.tanh(max(-10000, min(10000, cp_white)) / 400), 1)
def score_str(cp_white): return ("M" if cp_white > 9000 else "-M" if cp_white < -9000 else f"{cp_white / 100:+.1f}") if abs(cp_white) > 9000 else f"{cp_white / 100:+.1f}"

eng = chess.engine.SimpleEngine.popen_uci(ENGINE)
eng.configure({"Threads": 1, "Hash": 32})
out = []
for pos in json.load(open(SRC)):
    b = chess.Board(pos["fen"]); turn = b.turn
    t0 = time.perf_counter()
    wall, maia, rep = P.call("lambda", FN, {"fen": pos["fen"], "elo_self": pos["elo_self"], "elo_oppo": pos["elo_oppo"],
                                            "time_control": pos["tc"], "top_k": 20}, "us-east-1")
    t_maia = time.perf_counter() - t0
    cands, cum = [], 0.0
    for m in maia["moves"]:
        cands.append((m["uci"], m["p"])); cum += m["p"]
        if cum >= 0.9 or len(cands) == 8: break
    t1 = time.perf_counter()
    best = eng.analyse(b, chess.engine.Limit(time=MOVETIME)); best_cp = cp_of(best, turn); best_mv = best["pv"][0]
    grades = {}
    for u, p in cands:
        c = b.copy(); c.push(chess.Move.from_uci(u))
        cp = 10000 if c.is_checkmate() else 0 if (c.is_stalemate() or c.is_insufficient_material()) else cp_of(eng.analyse(c, chess.engine.Limit(time=MOVETIME)), turn)
        grades[u] = {"p": p, "cp": cp, "drop": max(0.0, wc(best_cp) - wc(cp))}
    t_eng = time.perf_counter() - t1
    mass = sum(g["p"] for g in grades.values() if g["drop"] >= TRAP_DROP)
    traps = sorted([(u, g) for u, g in grades.items() if g["drop"] >= TRAP_DROP and g["p"] >= TRAP_MIN_P], key=lambda x: -x[1]["p"])
    san = lambda u: b.san(chess.Move.from_uci(u))
    arrow = lambda u, col: {"from": u[:2], "to": u[2:4], "color": col, "label": san(u)}
    warn = mass >= WARN_MASS and bool(traps)
    layers = []
    if warn:
        layers.append({"name": "traps", "arrows": [arrow(u, C_TRAP) for u, _ in traps[:2]],
                       "highlights": [{"square": u[2:4], "color": C_TRAP} for u, _ in traps[:2]], "default_visible": True})
    layers.append({"name": "best", "arrows": [arrow(best_mv.uci(), C_BEST)], "highlights": [], "default_visible": True})
    layers.append({"name": "human", "arrows": [arrow(u, C_HUMAN) for u, _ in cands[:3]], "highlights": [], "default_visible": False})
    who = f"{pos['elo_self']}-rated {pos['tc']} players"
    if warn:
        u, g = traps[0]
        lost = "gets mated" if g["cp"] <= -9000 else f"drops about {(best_cp - g['cp']) / 100:.1f} pawns"
        commentary = (f"Careful — this position is a trap at your level. {san(u)} looks natural: {g['p']:.0%} of {who} play it, "
                      f"but it {lost}. Altogether {mass:.0%} of players at your rating choose a move that loses here. "
                      f"The engine's move is {b.san(best_mv)}.")
    else:
        top = ", ".join(f"{san(u)} ({p:.0%})" for u, p in cands[:3])
        commentary = f"Most {who} play {top} here. None of the likely moves is a blunder; the engine prefers {b.san(best_mv)}."
    cp_white = best_cp if turn == chess.WHITE else -best_cp
    payload = {"fen": pos["fen"], "layers": layers, "commentary": commentary, "eval_display": {"score": score_str(cp_white), "bar_pct": bar(cp_white)}}
    rec = {**pos, "payload": payload, "warn": warn, "mass": round(mass, 3), "n_cands": len(cands), "grades": grades,
           "timing": {"maia_wall_s": round(t_maia, 3), "maia_server_ms": maia["forensics"]["request_ms"], "lambda_duration_ms": rep.get("duration_ms"),
                      "cold": maia["forensics"]["first_call_in_process"], "graviton": maia["forensics"]["host"]["cpu_guess"],
                      "engine_s": round(t_eng, 3), "engine_searches": len(cands) + 1}}
    out.append(rec)
    print(f"{pos['kind']:22} warn={warn!s:5} mass={mass:.2f} (048: {pos['mass_048']:.2f}) played={san(pos['played'])} traps={[san(u) for u, _ in traps]} "
          f"best={b.san(best_mv)} | maia {t_maia*1e3:.0f} ms wall / {maia['forensics']['request_ms']:.0f} ms server, engine {t_eng:.2f} s for {len(cands)+1} searches", flush=True)
eng.quit()
json.dump(out, open(DST, "w"), indent=1)
