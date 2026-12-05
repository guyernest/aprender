---
spike: 048
idea: maia-chess-coach
name: maia-coaching-signal
type: standard
validates: "Given held-out Lichess games (2023-12) at every Elo band, when the spike-047 Rust Maia-2 scores each position, then move-match accuracy reproduces the paper, and a Maia-derived signal flags mistakes usefully enough to coach — measured against uniform, Elo-blind and engine-only controls"
verdict: VALIDATED
related: [047]
tags: [maia, chess, coaching, lichess, auc, reckless, engine, elo, held-out, calibration]
---

# Spike 048: Does Maia-2 give a coach a usable signal?

## What This Validates
Spike 047 proved the Rust port equals the Python model. This spike asks whether the model is
*worth* serving to the Chess Coach, on games it never saw:
1. Does it predict real human moves as well as the paper says?
2. After the move: does "how likely was this move at your rating" flag mistakes?
3. **Before** the move: can Maia + the coach's own engine warn "most players at your level go wrong
   here", and does that beat the engine alone?

## Research
- Held-out data: the first 64 MB (byte range) of `lichess_db_standard_rated_2023-12.pgn.zst`
  (31.6 GB). Maia-2 trained on 2018-05 → 2023-11, so December 2023 is out of sample.
- Filters copied from `maia2/main.py::process_per_game` (read, not assumed): ply index ≥ 10
  (`first_n_moves` counts **plies**), mover's clock after the move > 30 s, ply ≤ 300; rated Blitz /
  Rapid, Standard variant, not abandoned. 60,000 games read → 36,094 kept → 1,884,797 positions;
  4,017 games (206,169 positions) carry Lichess's server `[%eval]` comments.
- Mistake thresholds: Lichess's own, on the mover's winning-chances drop
  (`2/(1+e^(−0.00368208·cp))−1`): inaccuracy ≥ 0.1, mistake ≥ 0.2, blunder ≥ 0.3; "good" < 0.05.
- Paper reference: later work cites Maia-2's macro-averaged top-1 as 53.25 % on the paper's test set
  (the exact Table 1 was not retrieved; any ~50–53 % on fresh data counts as reproduced).
- Engine: **Reckless**, the Chess Coach's own deep engine (`test-chess/Reckless` @ `0f12e6c9`, built
  `--no-default-features`, `v58` NNUE), fixed 120,000 nodes, `Threads=1` (deterministic).

## How to Run
```bash
curl -r 0-67108863 -o data/lichess-2023-12-head.pgn.zst https://database.lichess.org/standard/lichess_db_standard_rated_2023-12.pgn.zst
uv run --python 3.12 --with chess --with zstandard python tools/prep.py data/lichess-2023-12-head.pgn.zst data/positions.jsonl 60000
python3 tools/sample.py data/positions.jsonl          # → data/sample_acc.jsonl (66,000), data/sample_eval.jsonl (27,500)
CARGO_TARGET_DIR=../../../target cargo build --release
M=../047-maia2-rust-forward-parity/models
../../../target/release/maia-score data/sample_acc.jsonl  data/scored_acc.jsonl  $M/maia2-rapid.safetensors $M/maia2-blitz.safetensors
../../../target/release/maia-score data/sample_eval.jsonl data/scored_eval.jsonl $M/maia2-rapid.safetensors $M/maia2-blitz.safetensors sweep
# 3,000 positions at the natural blunder rate, Maia's candidates graded by Reckless, then the engine-only control
python3 -c "import random;L=open('data/sample_eval.jsonl').readlines();random.Random(4848).shuffle(L);open('data/sample_trap.jsonl','w').writelines(L[:3000])"
../../../target/release/maia-score data/sample_trap.jsonl data/scored_trap.jsonl $M/maia2-rapid.safetensors $M/maia2-blitz.safetensors dist
uv run --python 3.12 --with chess python tools/engine_grade.py <reckless> data/scored_trap.jsonl data/graded_trap.jsonl 120000 12
uv run --python 3.12 --with chess python tools/engine_grade.py <reckless> data/scored_trap.jsonl data/graded_random6.jsonl 120000 12 6
python3 tools/analyze.py data/scored_acc.jsonl data/scored_eval.jsonl   # → results.json, report.html
```
`data/` (476 MB) is gitignored; `results.json` and `report.html` are committed.

## What to Expect
`report.html`: accuracy by band, the mistake AUC table, the Elo sweep, the pre-move warning table with
its controls, and six "natural blunder" boards (red = the move played, Maia's top choice at that
rating and an engine blunder; blue = Maia's next choice).

## Investigation Trail
1. **Accuracy** (66,000 positions, 3,000 per band × time control, reservoir-sampled): Rust Maia-2 on
   14 threads, 250 s. Macro top-1 **52.2 % blitz, 52.7 % rapid**, rising with rating (48.7 % under 1100
   → 55.5 % at 1900–1999 rapid); top-3 76–83 %. Reproduces the paper's level.
2. **After-the-move flag.** Low p(played | your Elo) separates blunders from good moves with
   **AUC 0.792** [0.783, 0.801] (uniform 1/legal baseline 0.575). But the **Elo-blind** version
   (fixed 1500/1500) scores the same, 0.796. Rating conditioning adds nothing here, and the coach's
   engine already labels a played move perfectly. A real but not a new signal: this alone would not
   justify serving Maia.
3. **Elo does change the answer**: Maia's top move at 800 differs from its top move at 2400 in **32.7 %**
   of positions; p(good move) rises 42.5 % → 50.6 % from 800 to 2100. Above 2000 and below 1100 the model
   cannot distinguish ratings at all: 2100 and 2400 give identical rows because both fall in the
   `>=2000` bucket.
4. **Predictive test, first attempt: vacuous.** Maia's candidates (moves covering ≥ 90 % of its mass, ≤ 8)
   were graded with python-chess `analyse(root_moves=[m])`. Blunder mass came out **0 in 2,999 of 3,000
   positions**, impossible given that 21 % of blunders are Maia's top choice. Root cause, verified with a raw
   UCI session: **Reckless ignores `searchmoves`**. `go nodes 200000 searchmoves d1g4` after 1.e4 e5 still
   answers `bestmove g1f3` with the unrestricted score, so every candidate got the best move's eval. Fix:
   play each candidate and search the **child** position (mate / stalemate handled), scored from the mover's
   side. The Chess Coach does not use `searchmoves` today (checked `reckless-lambda/src`,
   `mcp-chess-core/src`), so it is a constraint for a future "grade this move" tool, not a live defect.
5. **Lichess's embedded evals oscillate by ply in some games.** One game read raw alternates ≈ −2.5 / −5.5
   from move to move, so consecutive-eval drops mislabel some moves. The predictive AUCs are therefore
   reported under both the Lichess label and Reckless's own grade of the played move. The two labels agree
   on 97.2 % of moves; the Reckless label gives the higher AUCs.
6. **Predictive result** (3,000 positions, natural blunder rate 8.5 %; candidates cover 91.8 % of Maia's
   mass). *Blunder mass* = Maia's probability on candidates losing ≥ 0.3:

| pre-move score | AUC (Lichess label) [95 % CI] | AUC (Reckless label) |
|---|---|---|
| **Maia blunder mass at the player's Elo** | **0.863** [0.838, 0.889] | **0.897** |
| Maia blunder mass, Elo-blind 1500/1500 | 0.841 [0.815, 0.869] | 0.881 |
| share of Maia's candidates that blunder (unweighted) | 0.859 [0.833, 0.887] | 0.886 |
| **engine only**: share of 6 random legal moves that blunder | 0.765 [0.740, 0.789] | 0.769 |

   Paired bootstrap (200 resamples): Maia-at-your-Elo minus engine-only **+0.067 to +0.131**; real Elo minus
   Elo-blind **+0.011 to +0.036**. Both intervals exclude 0.
7. **Calibrated enough to show a number**:

| blunder mass | positions | then blundered |
|---|---|---|
| 0 | 1,965 | 1.4 % |
| (0, 0.05) | 171 | 9.9 % |
| [0.05, 0.15) | 341 | 10.6 % |
| [0.15, 0.3) | 224 | 20.1 % |
| ≥ 0.3 (mean 0.53) | 299 | 43.5 % |

   A warning at mass ≥ 0.3 fires on **10 %** of positions with **43.5 % precision** (5.1× the 8.5 % base
   rate) and catches **51 %** of all blunders.

## Results
**VALIDATED.** The coaching value of Maia is **before** the move, not after it:
- It predicts human moves at the paper's level on held-out games (52–53 % macro top-1).
- After the move, it adds nothing the engine doesn't already give, and its rating conditioning doesn't
  help there.
- **Before the move**, Maia's human-plausible candidates, graded by the coach's own engine, give a warning
  ("players at your level often go wrong here: X looks natural and loses") with AUC 0.86–0.90. That
  beats the engine alone by 0.07–0.13 AUC, and rating conditioning adds a further 0.01–0.04.

**Surprises:** Reckless silently ignores `searchmoves` (a green-looking first run that was vacuous);
Lichess evals oscillate by ply in some games; the Elo-blind model is as good after the move; ratings
above 2000 and below 1100 are each a single bucket.

**Signal for the build:** the product feature is a *pre-move trap warning* plus "what a player at your
level would play" arrows, both needing Maia's top-k at the player's rating **and** engine grades of
those few candidates. The cost is k child searches per position (k ≈ 3–8; at 120k nodes each,
≈ 0.3 s per position per core here). That cost belongs in 049's latency budget and 050's tool design.
Limits: one month, one 64 MB slice; analysed games are self-selected (a player asked for analysis);
120k-node grades are approximate.
