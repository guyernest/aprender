"""Spike 048 data prep: held-out Lichess positions (2023-12, after Maia-2's 2018-05..2023-11 training window).

Reads a byte-range prefix of lichess_db_standard_rated_2023-12.pgn.zst (truncated stream is expected),
keeps rated Blitz/Rapid games, and emits one JSON line per position with the move actually played.
Filters follow maia2's process_per_game exactly: ply index >= first_n_moves (10, counted in PLIES),
the mover's clock after the move > clock_threshold (30 s), ply <= max_ply (300).
Engine labels come from Lichess's embedded [%eval] comments (only analysed games carry them).

Usage: uv run --python 3.12 --with chess --with zstandard python tools/prep.py data/<file>.pgn.zst data/positions.jsonl
"""
import io, json, math, re, sys
import chess, chess.pgn, zstandard

src, dst = sys.argv[1], sys.argv[2]
MAX_GAMES = int(sys.argv[3]) if len(sys.argv) > 3 else 60000

def win_chances(cp):  # Lichess "winning chances" in [-1, 1] from White's view
    return 2.0 / (1.0 + math.exp(-0.00368208 * cp)) - 1.0

def eval_cp(node):
    e = node.eval()
    if e is None: return None
    w = e.white()
    if w.is_mate():
        return 10000 if w.mate() > 0 else -10000
    return w.score()

def clock(node):
    return node.clock()

raw = open(src, "rb")
reader = zstandard.ZstdDecompressor().stream_reader(raw, read_across_frames=True)
text = io.TextIOWrapper(reader, encoding="utf-8", errors="replace")
out = open(dst, "w")
stats = {"games_read": 0, "games_kept": 0, "games_with_eval": 0, "positions": 0, "positions_with_eval": 0}
try:
    while stats["games_read"] < MAX_GAMES:
        try:
            g = chess.pgn.read_game(text)
        except (zstandard.ZstdError, EOFError, ValueError):
            break  # truncated prefix: the last game is cut mid-stream
        if g is None: break
        stats["games_read"] += 1
        h = g.headers
        ev = h.get("Event", "")
        tc = "blitz" if "Blitz" in ev else "rapid" if "Rapid" in ev else None
        if tc is None or not ev.startswith("Rated") or h.get("Variant", "Standard") != "Standard": continue
        try: we, be = int(h["WhiteElo"]), int(h["BlackElo"])
        except (KeyError, ValueError): continue
        if h.get("Termination") == "Abandoned": continue
        stats["games_kept"] += 1
        nodes = list(g.mainline())
        has_eval = any(n.eval() is not None for n in nodes)
        stats["games_with_eval"] += has_eval
        board = g.board()
        prev_cp = 20 if has_eval else None  # start position ~ +0.2 (Lichess convention for the first move)
        for ply, node in enumerate(nodes):
            mv = node.move
            fen = board.fen()
            mover_white = board.turn == chess.WHITE
            cp_after = eval_cp(node) if has_eval else None
            clk = clock(node)  # mover's clock after the move
            if 10 <= ply <= 300 and clk is not None and clk > 30:
                rec = {"fen": fen, "move": mv.uci(), "elo_self": we if mover_white else be, "elo_oppo": be if mover_white else we,
                       "tc": tc, "ply": ply, "game": stats["games_kept"], "nlegal": board.legal_moves.count()}
                if prev_cp is not None and cp_after is not None:
                    sgn = 1 if mover_white else -1
                    rec["wc_before"] = sgn * win_chances(prev_cp)
                    rec["wc_after"] = sgn * win_chances(cp_after)
                    rec["cp_before"], rec["cp_after"] = sgn * prev_cp, sgn * cp_after
                    stats["positions_with_eval"] += 1
                out.write(json.dumps(rec) + "\n"); stats["positions"] += 1
            board.push(mv)
            prev_cp = cp_after if cp_after is not None else (None if has_eval else prev_cp)
finally:
    out.close()
print(json.dumps(stats))
