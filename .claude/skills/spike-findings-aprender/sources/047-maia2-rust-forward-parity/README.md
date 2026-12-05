---
spike: 047
idea: maia-chess-coach
name: maia2-rust-forward-parity
type: standard
validates: "Given the Maia-2 rapid and blitz checkpoints (MIT), when the board encoding, Elo conditioning and forward pass are ported to Rust on trueno BLIS, then legal-move probabilities and the value head match the Python package within 1e-5 on ≥50 FENs × Elo pairs"
verdict: VALIDATED
related: [025, 005, 009]
tags: [maia, chess, maia-2, parity, resnet, transformer, conv, im2col, gemm_blis, safetensors, python-chess]
---

# Spike 047: Maia-2 Rust forward parity

## What This Validates
Given the official Maia-2 checkpoints (rapid and blitz, 23,303,134 parameters each), when the encoder
(FEN → 18 planes, mirrored when Black is to move), the Elo bucketing and the whole forward pass are
written in Rust over `trueno::blis::gemm_blis`, then the legal-move distribution and the win probability
equal `maia2.inference.inference_each` to float32 noise, on every position tried.

## Research
- Model: CSSLab `maia2` @ `f2a55e6` (NeurIPS 2024). README: code **and weights** "covered by the MIT
  License… Commercial use is permitted", and shipping "the weights or a converted copy" is allowed. Maia-3
  is AGPL-3.0 with weights; Maia-1 is GPL-3.0 (lc0 nets). Maia-2 chosen at alignment (MANIFEST requirements).
- Weights come from Google Drive via `gdown`, sha256-checked by the package (`rapid_model.pt`
  65aae846…, `blitz_model.pt` 5090d5d0…). The .pt files are 280 MB (they carry more than the state
  dict); the eval-mode state dict exported to F32 safetensors is **93.2 MB** (`maia2-rapid` 52cdd330…,
  `maia2-blitz` 418b0cba…).
- Architecture, read from `maia2/main.py` and `configs/maia2-training.yaml` (not assumed):

| stage | shape |
|---|---|
| input | 18 planes × 8×8: 12 piece planes (P N B R Q K white, then black), side to move (always 1 after the mirror), castling K Q k q, en-passant square |
| ResNet | conv3×3 18→256 + BN + ReLU; 5 BasicBlocks (conv-BN-ReLU-conv-BN + skip, ReLU) at 256; conv3×3 256→8 + BN (no ReLU) |
| tokens | the 8 output channels are 8 tokens of 64 → Linear(64→1024) + LayerNorm + learned pos (8×1024) |
| transformer | 2 layers, 16 heads × 64, pre-LN; **Elo-aware attention**: `elo_query(cat(emb[self], emb[oppo]))` (256→1024, no bias) is added to every query; FFN 1024→1024→1024 GELU (erf) |
| pool + heads | final LayerNorm → mean over 8 tokens → LayerNorm → `fc_1` 1024→1880 move logits; value `fc_3(relu(fc_3_1(x)))`, `win = clamp(v/2+0.5)`, flipped for Black. `fc_2` (side info) is training-only |
| Elo | 11 buckets: `<1100`, 100-wide bands 1100–1999, `>=2000`; 128-dim embedding each |
| moves | 1880 = queen + knight moves from every square on an empty board **in python-chess generation order**, then 88 white promotions |

| Approach | Pros | Cons | Status |
|---|---|---|---|
| Port the PyTorch model directly (chosen) | MIT, one net for all Elo, FEN-only input (no history), 93 MB | Custom encoder and move vocabulary to reproduce exactly | built |
| ONNX export + `ort` | no port | not offered upstream; a C++ runtime on Lambda; not aprender | not tried |
| Maia-1 via lc0 weights | lc0 format is documented | GPL-3.0, one net per rating, needs move history | rejected (licence) |

## How to Run
```bash
C=<clone of github.com/CSSLab/maia2 @ f2a55e6>
uv run --python 3.12 --with "$C" --with safetensors python tools/oracle.py "$C" rapid .   # and blitz
uv run --python 3.12 --with "$C" python tools/probes.py rapid .
CARGO_TARGET_DIR=../../../target cargo build --release
../../../target/release/maia2-parity fixtures/rapid_fixture.json models/maia2-rapid.safetensors
../../../target/release/probes fixtures/rapid_probes.json models/maia2-rapid.safetensors fixtures/rapid_fixture.json
```
`models/` is gitignored; the oracle downloads the .pt files and writes the safetensors there.

## What to Expect
A ladder table per checkpoint (every rung ≤ 5e-5), `top-1 agree 89/89`, the edge-probe table all
`same`, then F16 drift and timing (see RUN-OUTPUT.md).

## Investigation Trail
1. **Oracle first.** `tools/oracle.py` loads through the package's own `from_pretrained`, exports the
   eval-mode state dict, and records for each case: non-zero plane indices, Elo buckets, the full ResNet
   output, the first rows of the patch embedding and of each transformer layer, the pooled vector, all
   1880 logits, the raw value, unrounded legal probabilities, and `inference_each`'s own output and time.
   Positions: 30 from 12 seeded random games plus 15 hand-written edges (both castling sides, en passant
   for each colour, promotions and capture-promotions for each colour, check, one legal move, K+Q v K,
   mate in one). Elo: 7 pairs across every bucket edge (1099/1100, 1999/2000) on three positions, one
   random pair on the rest: **89 cases per checkpoint**.
2. **Two of my hand-written FENs were wrong** (a checkmate and a stalemate): the package raises on a
   position with no legal moves. Replaced, and the oracle now asserts each edge has legal moves.
3. **The move vocabulary is order-dependent** (`a1h8, a1a8, a1g7…`, python-chess's generation order
   from an empty board). Rather than reproduce python-chess move generation, the 1880 moves ship as
   data (`src/moves.txt`, `include_str!`) and the driver checks it against the oracle's list.
4. **BatchNorm folded into the convolutions** (`w·γ/√(σ²+ε)`, `β − μ·γ/√(σ²+ε)`), conv3×3 as im2col
   (`[cin·9 × 64]`) + one `gemm_blis`. Every Linear keeps only its transposed `[in, out]` copy (the
   Chronos lesson).
5. **First parity run: every rung ≤ 4.8e-5 but "top-1 agree 5/89".** Not the model: `serde_json`'s
   `Map` is a BTreeMap, so the pipeline's ordered dict came back sorted alphabetically and "Python's top
   move" was `a7a5` every time. The driver now takes the oracle's argmax of its unrounded
   probabilities: **89/89 on both checkpoints**.
6. **Edge probes** (`tools/probes.py`, `src/bin/probes.rs`): the Rust `chess` crate (the one the Chess
   Coach already uses, 3.2) **refuses FENs with stale castling rights** (`KQkq` with a rook or king
   moved) with `InvalidBoard`, where python-chess silently cleans them. Pasted game-site FENs can carry
   this, so `clean_castling` now mirrors python-chess's `clean_castling_rights`; both dirty-castling
   probes then match. The crate also refuses an illegal position (side not to move in check) that
   python-chess accepted, which is the right behaviour for a server. Abbreviated 4-field FENs, an
   en-passant square with no capture possible, Black castling + en passant, 66-move positions and
   promotions all match (planes, legal set, Δp ≤ 3.3e-6).
7. **Invalid input** never panics: empty string, garbage, an empty board, stalemate, mate and a bad side
   field each return an `Err` with a message.
8. **F16 storage**: rounding every weight through f16 halves the file (46.6 MB) and moves probabilities by
   up to **1.5e-3** (win prob 6.7e-4) with **no top-1 flip in 89 cases**. That is outside the 1e-5 parity
   bar, so F32 is the parity artifact; F16 is an option only if the deployment needs the size (049).
9. Fixtures were rewritten at 9 significant digits (float32 round-trips exactly) to bring them from
   6.7 MB to 4.0 MB each; parity unchanged.

## Results
**VALIDATED.** Both checkpoints, 89 cases each, planes and legal-move sets identical in every case,
top-1 move identical in 89/89:

| rung | rapid | blitz |
|---|---|---|
| ResNet output (8×64) | 4.8e-6 | 4.3e-6 |
| transformer layer 1, row 0 | 2.7e-5 | 3.1e-5 |
| pooled (1024) | 3.1e-6 | 4.1e-6 |
| logits (1880) | 3.3e-5 | 4.8e-5 |
| value (raw) | 1.5e-6 | 1.3e-6 |
| **legal-move probabilities** | **4.3e-6** | **3.8e-6** |
| win prob vs the pipeline's 4-dp rounding | 4.9e-5 | 5.0e-5 |

The logit drift (≤ 4.8e-5 on values of order 10) washes out in the softmax: the probabilities a coach
would show are within 4.3e-6, two orders under the 1e-5 bar's scale of interest (percentages).

Load (93 MB safetensors → folded weights) 85–125 ms. One forward pass on this Mac (Apple Silicon, 14
threads, release, the machine also busy): **median 26–43 ms** across runs, ResNet ~15 ms of it when quiet
(~0.8 GFLOP). These are laptop numbers only; the host that matters is measured in 049.

**Surprises:** the move order is a property of python-chess, not of the model; the Rust `chess` crate is
stricter than python-chess on castling rights; serde_json loses dict order (a driver bug that looked
like a model bug, caught because every numeric rung was already green).

**Signal for the build:** ship the vocabulary as data, clean castling rights before parsing, keep F32
for parity, and route the ResNet through one GEMM per conv. Coaching value (does the Elo-conditioned
distribution actually help?) is 048's question, not this one's.
