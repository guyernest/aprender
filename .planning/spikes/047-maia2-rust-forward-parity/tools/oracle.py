"""Spike 047 oracle: Maia-2 (CSSLab, MIT) forward ladder + edge probes for the Rust port.

Usage: uv run --python 3.12 --with <maia2 clone> --with safetensors tools/oracle.py <maia2 clone> <rapid|blitz> <out_dir>
Writes models/maia2-<type>.safetensors (F32, eval-mode state dict) and fixtures/<type>_fixture.json.
"""
import json, random, sys, time, hashlib
import chess, torch
from safetensors.torch import save_file
from maia2 import model as m2model, inference
from maia2.utils import board_to_tensor, get_all_possible_moves, create_elo_dict, map_to_category

clone, mtype, out = sys.argv[1], sys.argv[2], sys.argv[3]
torch.manual_seed(0)
t0 = time.time()
model = m2model.from_pretrained(type=mtype, device="cpu", save_root=f"{out}/models")
model.eval()
load_s = time.time() - t0
sd = {k: v.detach().contiguous().float() for k, v in model.state_dict().items()}
save_file(sd, f"{out}/models/maia2-{mtype}.safetensors")
nparams = sum(v.numel() for k, v in sd.items() if not k.endswith("num_batches_tracked"))

all_moves = get_all_possible_moves()
moves_dict = {mv: i for i, mv in enumerate(all_moves)}
elo_dict = create_elo_dict()
prepared = inference.prepare()

# ---------- positions: seeded self-play games + hand-picked edge cases ----------
rng = random.Random(47)
fens = []
for g in range(12):
    b = chess.Board()
    for ply in range(rng.randint(6, 70)):
        lm = list(b.legal_moves)
        if not lm: break
        b.push(rng.choice(lm))
        if ply % 9 == 4 and not b.is_game_over(): fens.append(b.fen())
    if not b.is_game_over(): fens.append(b.fen())
edges = {
    "startpos": chess.STARTING_FEN,
    "black_after_e4": "rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq e3 0 1",
    "white_ep_capture": "rnbqkbnr/ppp1p1pp/8/3pPp2/8/8/PPPP1PPP/RNBQKBNR w KQkq f6 0 3",
    "black_ep_capture": "rnbqkbnr/pppp1ppp/8/8/3Pp3/5N2/PPP1PPPP/RNBQKB1R b KQkq d3 0 3",
    "white_castle_both": "r3k2r/pppqbppp/2np1n2/4p3/4P3/2NP1N2/PPPQBPPP/R3K2R w KQkq - 4 9",
    "black_castle_both": "r3k2r/pppqbppp/2np1n2/4p3/4P3/2NP1N2/PPPQBPPP/R3K2R b KQkq - 4 9",
    "partial_castling": "r3k2r/8/8/8/8/8/8/R3K2R w Kq - 0 1",
    "white_promotion": "8/1P4k1/8/8/8/8/6K1/8 w - - 0 1",
    "white_promo_capture": "1n4k1/P7/8/8/8/8/6K1/8 w - - 0 1",
    "black_promotion": "8/6K1/8/8/8/8/1p4k1/8 b - - 0 1",
    "black_promo_capture": "8/6k1/8/8/8/8/p7/1N4K1 b - - 0 1",
    "in_check_white": "4k3/8/8/8/8/8/4r3/4K3 w - - 0 1",
    "one_legal_move": "7k/8/8/8/8/8/6q1/7K w - - 0 1",
    "endgame_kq_k": "8/8/4k3/8/8/8/3QK3/8 w - - 0 1",
    "black_mate_in_one": "3r2k1/5ppp/8/8/8/8/5PPP/6K1 b - - 0 1",
}
for _n, _f in edges.items():
    assert any(True for _ in chess.Board(_f).legal_moves) and chess.Board(_f).is_valid(), _n
positions = [(f"game_{i:02d}", f) for i, f in enumerate(fens)] + list(edges.items())
elos = [(800, 800), (1099, 1100), (1150, 1250), (1500, 1500), (1999, 2000), (1900, 1600), (2400, 2400)]

def ladder(fen, es, eo):
    board = chess.Board(fen) if fen.split()[1] == "w" else chess.Board(fen).mirror()
    x = board_to_tensor(board).unsqueeze(0)
    bs, bo = map_to_category(es, elo_dict), map_to_category(eo, elo_dict)
    with torch.no_grad():
        cnn = model.chess_cnn(x.view(1, 18, 8, 8))
        emb = model.to_patch_embedding(cnn.view(1, 8, 64)) + model.pos_embedding
        e = torch.cat((model.elo_embedding(torch.tensor([bs])), model.elo_embedding(torch.tensor([bo]))), dim=1)
        h = emb; layers = []
        for attn, ff in model.transformer.elo_layers:
            h = attn(h, e) + h; h = ff(h) + h; layers.append(h[0].clone())
        h = model.transformer.norm(h).mean(dim=1); pooled = model.last_ln(h)
        lm, _, lv = model(x, torch.tensor([bs]), torch.tensor([bo]))
    assert torch.allclose(lm, model.fc_1(pooled), atol=0, rtol=0) or (lm - model.fc_1(pooled)).abs().max() < 1e-6
    t = time.perf_counter(); mp, wp = inference.inference_each(model, prepared, fen, es, eo); dt = time.perf_counter() - t
    # unrounded probabilities over legal moves (inference_each rounds to 4 places)
    legal = [mv.uci() for mv in board.legal_moves]
    idx = [moves_dict[u] for u in legal]
    probs = torch.softmax(lm[0][idx], dim=-1).tolist()
    return {
        "board_tensor_nonzero": [int(i) for i in x.view(-1).nonzero().flatten().tolist()],
        "elo_buckets": [bs, bo],
        "cnn_out_first16": cnn.view(-1)[:16].tolist(), "cnn_out_sum": float(cnn.sum()),
        "cnn_out": cnn.view(-1).tolist(),
        "patch_emb_row0_first16": emb[0, 0, :16].tolist(),
        "layer_out_row0_first16": [l[0, :16].tolist() for l in layers],
        "pooled_first16": pooled[0, :16].tolist(), "pooled": pooled[0].tolist(),
        "logits_maia": lm[0].tolist(), "value_raw": float(lv[0]),
        "legal_uci_mirrored": legal, "legal_probs": probs,
        "pipeline_move_probs": mp, "pipeline_win_prob": wp, "pipeline_seconds": dt,
    }

cases = []
for name, fen in positions:
    for (es, eo) in (elos if name in ("startpos", "black_after_e4", "game_03") else [elos[rng.randrange(len(elos))]]):
        cases.append({"name": name, "fen": fen, "elo_self": es, "elo_oppo": eo, **ladder(fen, es, eo)})
fx = {"model": mtype, "torch": torch.__version__, "chess": chess.__version__, "load_seconds": load_s,
      "params": nparams, "tensors": {k: list(v.shape) for k, v in sd.items()},
      "all_moves": all_moves, "elo_dict": elo_dict, "cases": cases}
with open(f"{out}/fixtures/{mtype}_fixture.json", "w") as f: json.dump(fx, f)
print(f"{mtype}: {len(cases)} cases, {len(all_moves)} moves, {nparams} params, load {load_s:.1f}s")
