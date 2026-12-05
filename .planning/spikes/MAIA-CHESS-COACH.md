# Maia-2 for the Chess Coach: spikes 047–050

This branch carries only the Maia work from aprender's spike series (2026-12-04), on top of upstream `main`. It is a
hand-off for the Chess Coach MCP app team. The other spikes and planning material on the author's working branch
are not included.

## Start here

1. [Maia-2 in Rust and the coaching signal it gives](../../.claude/skills/spike-findings-aprender/references/maia2-human-move-model-and-coaching-signal.md)
   covers the model port, its parity gate, and the evidence that a pre-move trap warning is the feature worth
   building (spikes 047 and 048).
2. [Serving Maia to the Chess Coach](../../.claude/skills/spike-findings-aprender/references/maia-chess-coach-lambda-and-widget.md)
   covers the Lambda layout and costs, the trap-warning recipe, the widget payload, the widget patch and how to test
   it (spikes 049 and 050).

Both summaries cite code under `.claude/skills/spike-findings-aprender/sources/`, which holds copies of each spike's
README, code and tools.

## The spikes

| Spike | Question | Verdict |
|---|---|---|
| [047](047-maia2-rust-forward-parity/README.md) | Can aprender run Maia-2 in pure Rust, exactly? | VALIDATED: top-1 89/89 on both checkpoints, probabilities ≤ 4.3e-6 from PyTorch |
| [048](048-maia-coaching-signal/README.md) | What is Maia worth to a coach? | VALIDATED: a pre-move trap warning, AUC 0.863 / 0.897, +0.07 to +0.13 over engine-only |
| [049](049-maia-mcp-default-lambda/README.md) | Can it be a pmcp tool on default Lambda? | VALIDATED: 2 GB arm64, lazy S3 weights, warm 46–110 ms, cold 1.9–2.2 s |
| [050](050-chess-coach-mcp-app-widget/README.md) | Does it fit the Coach's board widget? | VALIDATED: two new layers (`traps`, `human`) plus a 6-edit widget patch; found the overlay-stretch bug |

## Before you reuse the code: the NEON GEMM kernel

Every latency above was measured with aprender's NEON 8×6 GEMM microkernel. **That kernel is not on upstream
`main`.** It lives in one commit, `fdd1cff503`, on the fork branch `perf/neon-gemm-8x6-microkernel`, and it conflicts
with today's upstream GEMM code, so it needs a port before it can be applied.

Measured on 2026-12-05 on the same Apple Silicon machine, under the same load, running spike 047's parity driver on
the rapid checkpoint:

| `aprender-compute` | forward + encode, median per position | parity |
|---|---|---|
| spike build (0.69, with the NEON 8×6 kernel) | **22 ms** | top-1 89/89 |
| upstream `main` (0.76, this branch) | **143 ms** (6.3× slower) | top-1 89/89 both checkpoints, probabilities ≤ 5.1e-6 |

So the code on this branch is **correct on upstream** but about 6× slower on arm64, which includes Graviton Lambda.
The spike crates' `Cargo.lock` files were refreshed for upstream `main`, and spikes 047, 048 and 049 compile.

## How to run

Each spike README has a How to Run section. Model weights, the Lichess data (476 MB) and the copies of the Coach's
widget are not committed; the READMEs regenerate them. The 049 deploy tools record the expected AWS profile and
region and refuse a mismatch. All 049 AWS resources were torn down on 2026-12-04.

## Conventions learned in these spikes

- **A port's vocabulary ships as data when its order belongs to another library** (047): Maia's 1880 moves are in
  python-chess generation order, so `src/moves.txt` is `include_str!`'d and the parity driver checks it against the
  oracle's list, instead of re-implementing that library's move generator.
- **Compare a top-1 against the oracle's argmax of unrounded probabilities, never its dict order** (047): `serde_json`'s
  `Map` is a BTreeMap and sorted the pipeline's ordered dict alphabetically, so "5/89 agree" looked like a model bug with
  every numeric rung green.
- **Normalise inputs the way the reference library does before parsing** (047): the Rust `chess` crate refuses stale
  castling rights that python-chess cleans silently; `clean_castling` mirrors `clean_castling_rights`. Probe pasted-FEN
  edge cases (4-field, dead en passant, dirty castling) as their own fixture.
- **An engine grade comes from the CHILD position** (048): Reckless ignores UCI `searchmoves`, so `root_moves` returned the
  best move's score for every candidate and the first run was vacuous (blunder mass 0 in 2,999/3,000). Play the move,
  search the child, score from the mover's side; check a grading run with one position where the answer is known.
- **A coaching signal is scored against the engine-only control on the same positions** (048): "Maia candidates" vs
  "k random legal moves graded by the same engine", paired bootstrap; plus an Elo-blind arm for the conditioning claim.
  Report AUC under two labels when the data's own evals are noisy (Lichess `[%eval]` oscillates by ply in some games).
- **Seed per-item randomness with `zlib.crc32`, never `hash()`** (048): `hash()` is salted per process, and macOS
  `multiprocessing` spawns fresh processes.
- **A Python helper must not be named after a stdlib module** (050): `tools/select.py` shadowed `select`, and
  `import chess.engine` executed it. The traceback pointed at asyncio, not at the script.
- **Measure cold starts across layouts, not just memory sizes** (049): weights in the zip (legal at ≤ 250 MB unzipped)
  gave the slowest cold start; Lambda's unbilled package fetch added ~2.5 s of client wall. Always record client wall
  as well as billed `Init + Duration`, and the Graviton generation (`CPU part`), because one function lands on both.
- **A widget layer is not done until the unpatched widget has been shown to drop it** (050): render the same payloads
  in the original and the patched bundle through a minimal MCP Apps host (`widget/host.html`: answer `ui/initialize`,
  push `ui/notifications/tool-result`), count SVG elements by colour, and check geometry (overlay box vs board box), not
  only the screenshot.
- **Don't commit another repo's source into a spike** (050): copy it into the spike at run time, gitignore the copies,
  commit only the patch and the scripts.
- **Pin Playwright to a browser already in `~/Library/Caches/ms-playwright`** (050: `playwright==1.55.0` →
  chromium-1187) instead of downloading one.
