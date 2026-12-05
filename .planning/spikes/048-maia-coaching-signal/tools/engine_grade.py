"""Grade Maia's candidate moves (and the move played) with Reckless, the Chess Coach's own engine.

Usage: uv run --python 3.12 --with chess python tools/engine_grade.py <reckless binary> data/scored_trap.jsonl data/graded_trap.jsonl [nodes] [workers]
Each position: the best line (unrestricted) and one search per candidate FROM THE POSITION AFTER IT
(Reckless ignores `searchmoves`), fixed node budget, Threads=1. Scores are from the mover's side.
"""
import json, math, sys, multiprocessing as mp
import chess, chess.engine

ENGINE, SRC, DST = sys.argv[1], sys.argv[2], sys.argv[3]
NODES = int(sys.argv[4]) if len(sys.argv) > 4 else 120_000
WORKERS = int(sys.argv[5]) if len(sys.argv) > 5 else 10
RANDOM_K = int(sys.argv[6]) if len(sys.argv) > 6 else 0  # >0: grade K random legal moves instead of Maia's candidates

def wc(cp): return 2.0 / (1.0 + math.exp(-0.00368208 * cp)) - 1.0
def cp_of(info, turn):
    s = info["score"].pov(turn)
    return s.score(mate_score=10000)

_eng = None
def init():
    global _eng
    _eng = chess.engine.SimpleEngine.popen_uci(ENGINE)
    _eng.configure({"Threads": 1, "Hash": 32})

def grade(line):
    r = json.loads(line)
    b = chess.Board(r["fen"])
    turn = b.turn
    if RANDOM_K:
        # engine-only control: K legal moves drawn uniformly (seeded per position), no Maia involved
        import random, zlib
        legal = sorted(mv.uci() for mv in b.legal_moves)
        moves = set(random.Random(zlib.crc32(r["fen"].encode())).sample(legal, min(RANDOM_K, len(legal))))
        r["random_moves"] = sorted(moves)
    else:
        moves = {m for m, _ in r["cand_true"]} | {m for m, _ in r["cand_1500"]} | {r["move"]}
    _eng.configure({"Clear Hash": None}) if "Clear Hash" in _eng.options else None
    best = _eng.analyse(b, chess.engine.Limit(nodes=NODES))
    best_cp = cp_of(best, turn)
    g = {}
    for m in sorted(moves):
        # Reckless IGNORES UCI `searchmoves` (verified: `go nodes 200000 searchmoves d1g4` after 1.e4 e5
        # still answers g1f3 with the unrestricted score), so `root_moves` cannot grade a candidate.
        # Play the move and search the child position instead; score it from the mover's side.
        child = b.copy(); child.push(chess.Move.from_uci(m))
        if child.is_checkmate(): cp = 10000
        elif child.is_stalemate() or child.is_insufficient_material(): cp = 0
        else: cp = cp_of(_eng.analyse(child, chess.engine.Limit(nodes=NODES)), turn)
        g[m] = {"cp": cp, "drop": max(0.0, wc(best_cp) - wc(cp))}
    r["engine"] = {"best": best["pv"][0].uci() if best.get("pv") else None, "best_cp": best_cp, "nodes": NODES, "moves": g}
    return json.dumps(r)

if __name__ == "__main__":
    lines = open(SRC).readlines()
    with mp.Pool(WORKERS, initializer=init) as pool, open(DST, "w") as out:
        for i, res in enumerate(pool.imap(grade, lines, chunksize=8)):
            out.write(res + "\n")
            if i % 500 == 0: print(i, flush=True)
    print("done", len(lines))
