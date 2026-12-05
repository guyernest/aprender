"""Spike 047 edge probes: odd-but-legal FENs where python-chess and the Rust `chess` crate may disagree.
Usage: uv run --python 3.12 --with <maia2 clone> python tools/probes.py <rapid|blitz> <out_dir>"""
import json, sys, chess, torch
from maia2 import model as m2model, inference
from maia2.utils import board_to_tensor, get_all_possible_moves
mtype, out = sys.argv[1], sys.argv[2]
model = m2model.from_pretrained(type=mtype, device="cpu", save_root=f"{out}/models").eval()
prepared = inference.prepare(); idx = {m: i for i, m in enumerate(get_all_possible_moves())}
probes = {
  # castling rights claimed but a rook/king has moved: python-chess cleans them on parse
  "dirty_castling_rook_missing": "r3k3/8/8/8/8/8/8/R3K3 w KQkq - 0 1",
  "dirty_castling_king_moved": "r3k2r/8/8/8/8/8/8/R4K1R w KQkq - 0 1",
  # en-passant square present but no pawn can capture
  "ep_no_capture_possible": "rnbqkbnr/pppp1ppp/8/4p3/8/8/PPPPPPPP/RNBQKBNR w KQkq e6 0 2",
  # abbreviated 4-field FEN (the Chess Coach accepts these)
  "four_field_fen": "rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq -",
  # black to move with castling and ep together
  "black_castle_and_ep": "r3k2r/pppppppp/8/8/3Pp3/8/PPP2PPP/R3K2R b KQkq d3 0 1",
  # many legal moves (queens everywhere)
  "many_moves": "3k4/8/8/2Q1Q3/8/2Q1Q3/8/3K4 w - - 0 1",
  # underpromotion-only best (knight fork promotion)
  "underpromotion": "7k/4P3/8/8/8/8/8/4K3 w - - 0 1",
  "illegal_side_not_to_move_in_check": "5k2/4P3/8/8/8/8/8/4K3 w - - 0 1",
}
res = {}
for name, fen in probes.items():
    try:
        b = chess.Board(fen) if fen.split()[1] == "w" else chess.Board(fen).mirror()
        x = board_to_tensor(b)
        mp, wp = inference.inference_each(model, prepared, fen, 1500, 1500)
        with torch.no_grad():
            lm, _, lv = model(x.unsqueeze(0), torch.tensor([5]), torch.tensor([5]))
        legal = [m.uci() for m in b.legal_moves]
        p = torch.softmax(lm[0][[idx[u] for u in legal]], -1).tolist()
        res[name] = {"fen": fen, "py_fen_after_parse": chess.Board(fen).fen(), "nonzero": x.view(-1).nonzero().flatten().tolist(),
                     "legal": legal, "probs": p, "win": float((lv[0] / 2 + 0.5).clamp(0, 1)) if fen.split()[1] == "w" else 1 - float((lv[0] / 2 + 0.5).clamp(0, 1)),
                     "top": max(zip(legal, p), key=lambda t: t[1])[0]}
    except Exception as e:
        res[name] = {"fen": fen, "error": repr(e)}
json.dump(res, open(f"{out}/fixtures/{mtype}_probes.json", "w"), indent=1)
for k, v in res.items(): print(k, v.get("error") or (v["py_fen_after_parse"], v["top"]))
