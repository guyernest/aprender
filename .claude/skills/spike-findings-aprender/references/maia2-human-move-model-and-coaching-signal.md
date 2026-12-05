# Maia-2 in Rust and the coaching signal it gives

## Requirements
(idea `maia-chess-coach`)
- **Maia-2 (CSSLab, MIT for code and weights, commercial use stated), not Maia-3 (AGPL-3.0) or Maia-1 (GPL-3.0)**
  (decided 2026-12-04).
- **Reuse the existing Chess Coach** (`~/Development/mcp/pmcp/test-chess/chess`). Its engines own the objective
  evaluation; Maia supplies only the human-likelihood signal. Do not build a second chess server or board.

## How to Build It

### 1. Weights
- Download through the package's own `from_pretrained` (Google Drive via `gdown`, sha256-checked:
  `rapid_model.pt` 65aae846…, `blitz_model.pt` 5090d5d0…). Export the **eval-mode state dict** to F32
  safetensors: 93.2 MB each (`maia2-rapid` 52cdd330…, `maia2-blitz` 418b0cba…). The 280 MB .pt files carry
  more than the state dict. Recipe: `sources/047-maia2-rust-forward-parity/tools/oracle.py`.
- Keep F32 as the parity artifact. F16 halves the file (46.6 MB) and moves probabilities by up to 1.5e-3, with
  no top-1 flip in 89 cases; use it only if a size limit forces it (049 never needed it).

### 2. Encoder (FEN → 18 × 8 × 8), read from `maia2/main.py`, not assumed
- **When Black is to move, mirror the board** (`mirror_fen`); legal moves come back mirrored (`mirror_move`).
- Planes: 12 piece planes (P N B R Q K white, then black), side to move (always 1 after the mirror),
  castling K Q k q, en-passant square from FEN field 4.
- **Run `clean_castling` before parsing.** The Rust `chess` crate 3.2 (the one the coach already uses)
  returns `InvalidBoard` for stale castling rights that python-chess cleans silently. Pasted FENs carry them.
- Elo: 11 buckets: `<1100`, 100-wide bands 1100–1999, `>=2000` (`elo_bucket`). A 128-dim embedding per bucket.
- **The 1880-move vocabulary is python-chess's generation order** (queen and knight moves from every square on
  an empty board, then 88 white promotions). Ship it as data: `src/moves.txt`, `include_str!`. Do not
  re-implement python-chess move generation to reproduce the order.

### 3. Forward pass (`sources/047-…/src/lib.rs`, all f32 over `trueno::blis::gemm_blis`)
| stage | implementation |
|---|---|
| ResNet | conv3×3 18→256 + BN + ReLU; 5 BasicBlocks at 256; conv3×3 256→8 + BN (no ReLU). **Fold BN into the conv** (`w·γ/√(σ²+ε)`, `β − μ·γ/√(σ²+ε)`); conv = im2col `[cin·9 × 64]` + one GEMM |
| tokens | 8 output channels = 8 tokens of 64 → Linear(64→1024) + LayerNorm + learned position (8×1024) |
| transformer | 2 pre-LN layers, 16 heads × 64. **`elo_query(cat(emb[self], emb[oppo]))` (256→1024, no bias) is added to every query.** FFN 1024→1024→1024, GELU (erf, `libm::erff`) |
| heads | final LN → mean over tokens → `last_ln` → `fc_1` 1024→1880 logits (softmax over **legal** moves only); value `fc_3(relu(fc_3_1))`, `win = clamp(v/2 + 0.5)`, flipped for Black. `fc_2` is training-only |

- Every Linear keeps only its transposed `[in, out]` copy (the Chronos lesson).
- `predict_elos(fen, &[(self, oppo)…])` runs the ResNet **once** and the transformer per rating pair: a 4-rating
  sweep costs ~3× one prediction, not 4×.
- Invalid input returns `Err`, never panics: empty, garbage, an empty board, stalemate, mate, a bad side field, and
  an illegal position (side not to move in check). The coach must handle the error, not crash.

### 4. Parity gate (how 047 proved it)
- The oracle records, per case: non-zero plane indices, Elo buckets, the full ResNet output, the first rows of the
  patch embedding and of each layer, the pooled vector, all 1880 logits, the raw value and the **unrounded** legal
  probabilities. 89 cases per checkpoint: 30 positions from seeded random games, 15 hand-written edge positions
  (castling both sides, en passant for each colour, promotions and capture-promotions, check, a single legal move,
  K+Q v K, mate in one), 7 Elo pairs on each side of each bucket edge.
- Result: planes and legal sets identical; logits ≤ 4.8e-5; **probabilities ≤ 4.3e-6**; top-1 89/89 on both
  checkpoints. Fixtures at 9 significant digits (4 MB each).
- Load: 85–125 ms. Forward on the Mac 26–43 ms; on Lambda 46–49 ms Graviton3 / 105–110 ms Graviton2 (049).

### 5. What it is worth to a coach (048, held-out Lichess 2023-12; Maia-2 trained on 2018-05 → 2023-11)
- Accuracy reproduces the paper: macro top-1 **52.2 % blitz, 52.7 % rapid** (48.7 % under 1100 → 55.5 % at
  1900–1999); top-3 76–83 %.
- **After the move: nothing new.** Low p(played) flags blunders with AUC 0.792, but Elo-blind scores 0.796 and the
  engine already labels a played move exactly. Do not build "grade my move" on Maia.
- **Before the move: the product feature.** Take Maia's candidates at the player's rating (moves covering ≥ 90 % of
  its mass, ≤ 8), grade each with the coach's engine, and sum Maia's probability on candidates that lose ≥ 0.3
  winning chances (*blunder mass*):

| pre-move score | AUC, Lichess label [95 % CI] | AUC, Reckless label |
|---|---|---|
| **Maia blunder mass at the player's rating** | **0.863** [0.838, 0.889] | **0.897** |
| Maia, Elo-blind 1500/1500 | 0.841 | 0.881 |
| unweighted share of Maia candidates that blunder | 0.859 | 0.886 |
| engine only: share of 6 random legal moves that blunder | 0.765 | 0.769 |

  Paired bootstrap: Maia minus engine-only **+0.067 to +0.131**; real rating minus Elo-blind +0.011 to +0.036.
- Operating point: **warn at blunder mass ≥ 0.3** → fires on 10 % of positions, **43.5 % precision** (5.1× the 8.5 %
  base rate), catches 51 % of blunders. Calibration by mass bin: 0 → 1.4 %, (0, 0.05) → 9.9 %, [0.05, 0.15) →
  10.6 %, [0.15, 0.3) → 20.1 %, ≥ 0.3 → 43.5 %.
- Winning chances and thresholds are Lichess's own: `wc(cp) = 2/(1+e^(−0.00368208·cp)) − 1`; inaccuracy 0.1, mistake
  0.2, blunder 0.3.

## What to Avoid
- **Comparing top-1 via the oracle's dict order.** `serde_json::Map` is a BTreeMap and sorted the pipeline's
  ordered dict alphabetically, which gave "top-1 5/89" with every numeric rung green. Take the argmax of the unrounded
  probabilities.
- **Grading candidates with UCI `searchmoves` on Reckless.** It ignores the restriction and returns the best move's
  score for every candidate (verified on a raw UCI session: `go nodes 200000 searchmoves d1g4` after 1.e4 e5 still
  answers g1f3). The first grading run was vacuous (blunder mass 0 in 2,999/3,000). **Play the move and search the
  child position**, scoring from the mover's side; handle mate and stalemate directly.
- **Trusting Lichess `[%eval]` drops alone.** Some games oscillate by ply (≈ −2.5 / −5.5 alternating). Report under both
  the Lichess label and an engine regrade (they agree on 97.2 % of moves).
- **Seeding per-position randomness with `hash()`** (salted per process; macOS multiprocessing spawns). Use
  `zlib.crc32`.
- **Promising rating resolution the model does not have:** everything ≥ 2000 is one bucket and everything < 1100 is
  another (2100 and 2400 give identical rows).
- **Hand-written edge FENs without a legality assert:** two were mate or stalemate, and the package raises on a
  position with no legal moves.

## Constraints
- 23,303,134 parameters per checkpoint; two checkpoints (rapid, blitz), chosen by the game's time control.
- Input is a FEN only (no move history), so any position the coach shows can be scored.
- 048's evidence covers one month (2023-12), one 64 MB slice (36,094 games, 1.88 M positions), and the analysed-game
  subset for labels (self-selected). Its grades used 120k nodes, `Threads=1`; 050 showed 200 ms movetime gives the same
  trap/not-trap call on 33/33 moves.
- Reckless is AGPL; the coach already isolates it in its own Lambda. Maia-2's MIT licence adds no constraint.

## Origin
Synthesized from spikes: 047, 048
Source files available in: sources/047-maia2-rust-forward-parity/, sources/048-maia-coaching-signal/
(fixtures, models and the 476 MB `data/` are not copied; regenerate with each README's How to Run).
