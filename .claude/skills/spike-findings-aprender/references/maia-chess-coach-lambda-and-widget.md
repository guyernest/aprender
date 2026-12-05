# Serving Maia to the Chess Coach: Lambda tool, trap warning, widget layers

## Requirements
(idea `maia-chess-coach`)
- **Maia-2 (MIT), not Maia-3 (AGPL-3.0) or Maia-1 (GPL-3.0)** (decided 2026-12-04).
- **Reuse the existing Chess Coach**: its `AnnotationLayer` / `Arrow` / `Highlight` payload
  (`crates/mcp-chess-core/src/widget_payload.rs`) and its engines are the integration surface. Objective evaluation
  stays with its engines; Maia supplies the human-likelihood signal. No second chess server, no second board widget.

## How to Build It

### 1. Maia as a stateless pmcp tool on default arm64 Lambda (049)
- Port spike 026's loopback bootstrap unchanged: pmcp `StreamableHttpServer` with
  `StreamableHttpServerConfig::stateless()` on 127.0.0.1, each API-GW v2 event proxied to it
  (`sources/049-maia-mcp-default-lambda/src/bin/bootstrap.rs`). One tool, `predict_moves {fen, elo_self, elo_oppo,
  time_control: rapid|blitz, top_k ≤ 20, elo_sweep?}` → `{moves[{uci,p}], legal_moves, white_expected_score, sweep[]}`.
- **Layout: 2 GB, binary-only zip (9.8 MB), weights from S3, and only the requested checkpoint, loaded lazily**
  (`MAIA_S3=s3://…/weights`, `LAZY_MODELS=1`). Ranged parallel GETs (16 × 64 MB, per-part retry) into a pre-sized
  file, as in spike 021.
- Build: `cargo zigbuild --release --target aarch64-unknown-linux-gnu.2.34 --bin bootstrap`, `provided.al2023`,
  `arm64`. A standalone crate with an empty `[workspace]`; if it fails on `rustc 1.93 is not supported`, run
  `CARGO_RESOLVER_INCOMPATIBLE_RUST_VERSIONS=fallback cargo update`.
- Deploy guard (`sources/049-…/tools/env.sh`): records `ze-kasher-dev` / `us-east-1`. It allows the run when nothing
  is assumed or the assumed profile and region agree, and refuses on a mismatch naming both sides. It never requires
  an `unset`.
- Alternatively, the coach is Rust: the 047 `maia2` lib can run **in-process** in the coach's own Lambda, with no
  network hop, if its memory tier (the `chess` function runs at 512 MB today) is raised to the ~2 GB knee.

| measured (us-east-1, 3 forced cold starts each, 90 calls, all Δp ≤ 2.0e-6 and top-1 = torch) | Graviton3 | Graviton2 |
|---|---|---|
| warm prediction (server) | **46–49 ms** | 105–110 ms |
| + 3-rating sweep in one call | 117–152 ms | 295–325 ms |
| cold, lazy S3 at 2 GB (client wall) | **1.89 s** | 2.21 s |
| cold, both checkpoints from S3 at 2 GB | 2.8–3.1 s | |
| cold, weights inside the 175 MB zip | 4.5–5.4 s (billed only 2.0–2.7 s) | |
| 1 GB (lazy S3) warm | 77 ms | 167 ms |
| peak memory | 345–360 MB (lazy), 465 MB (both) | |

Cost: ≈ **$1.5–3.1 per million warm predictions** at 2 GB, plus ≈ $0.00004 per cold start. A second checkpoint's first
use in a warm environment costs one lazy load (~1.2 s Lambda duration).

### 2. The trap warning (050, the feature 048 found)
Per position, in the coach's tool handler:
1. Maia `predict_moves` at the player's rating and time control.
2. Candidates = Maia moves covering ≥ 90 % of mass, ≤ 8 (typically 4–8).
3. Grade with the coach's existing engine at **`PASS_1_MOVETIME_MS` = 200 ms per search**: one search of the root for
   the best move, then **one search per candidate on the child position** (Reckless ignores `searchmoves`).
   `drop = max(0, wc(best) − wc(candidate))`. Searches are independent: run them in parallel on the 2-thread budget.
4. `mass = Σ p(candidate) over drop ≥ 0.3`. **Warn when mass ≥ 0.3** and some candidate with p ≥ 5 % has drop ≥ 0.3.
5. Emit layers (below) and a commentary sentence that names the natural move, its share at the player's rating, and
   what it loses, and that reads as a warning, not a verdict ("players at your level often go wrong here").

Measured per position: Maia ~100 ms server; engine 0.94–1.69 s on one thread for 5–9 searches; ~1.3–2.1 s total
sequential, engine-dominated. 200 ms grades matched 120k-node grades on **33/33** trap / not-trap calls.

### 3. Widget payload: two new layer names, the existing structs
```json
{"fen": "...", "commentary": "Careful — this position is a trap at your level. Qb5+ looks natural: 33% of 1559-rated blitz players play it, but it drops about 4.4 pawns. ...",
 "eval_display": {"score": "+0.8", "bar_pct": 59.9},
 "layers": [
  {"name": "traps", "arrows": [{"from":"b6","to":"b5","color":"#F97316","label":"Qb5+"}], "highlights": [{"square":"b5","color":"#F97316"}], "default_visible": true},
  {"name": "best",  "arrows": [{"from":"b6","to":"d4","color":"#22C55E","label":"Qd4"}], "highlights": [], "default_visible": true},
  {"name": "human", "arrows": [{"from":"b6","to":"b5","color":"#EC4899","label":"Qb5+"}], "highlights": [], "default_visible": false}]}
```
- `traps`: orange `#F97316` (the coach's `COLOR_MISTAKE`), at most 2 arrows plus destination highlights, on by
  default, present only when the warning fires.
- `human`: pink `#EC4899`, Maia's top moves at the player's rating, off by default ("At your level" pill).
- `bar_pct = 50 + 50·tanh(cp/400)` (the coach's `eval_to_bar_pct`).
- Put **`traps` first** (the 5-arrow cap is applied in payload order), cap `human` at 2, and leave out of `human` any
  move already drawn as a trap. Percentages go in the commentary because `Arrow.label` is never drawn.

### 4. Widget change (`sources/050-chess-coach-mcp-app-widget/widget/board.html.patch`, 61 lines)
1. `DEFAULT_LAYERS_VISIBLE` += `traps`.
2. `KNOWN_LAYERS` += `{traps, "Traps"}`, `{human, "At your level"}`.
3. `buildArrowLine` marker selection += `arrowhead-trap`, `arrowhead-human`.
4. Two `<marker>` defs (orange, pink).
5. Two `.layer-pill[data-layer=…]` colour rules.
6. **Bug fix independent of Maia:** `.board-area { align-self: flex-start; }`.
Better still: discover layer names from the payload, as the comment at the coach's `widgets/board.html:771` already
suggests. `tools/patch_widget.py` applies the same edits to `board.html` and to the built `dist/board.html`
and asserts that each matches exactly once.

### 5. Verifying a widget layer
Render the same payloads in the **original and the patched** bundle through a minimal MCP Apps host
(`sources/050-…/widget/host.html`: answer `ui/initialize` with `{protocolVersion, hostInfo, hostCapabilities,
hostContext}`, then on `ui/notifications/initialized` push `ui/notifications/tool-result` with
`structuredContent`). With Playwright (`playwright==1.55.0` uses the cached chromium-1187), count `svg line` by
stroke colour, read the pills, and **compare the overlay's bounding box to the board's**, not only the screenshot
(`tools/render.py`, `tools/stretch_probe.py`).

## What to Avoid
- **A server-only rollout.** The current widget drops an unknown layer name silently (only `best` rendered, no pill, no
  console error): an invisible feature with every test green.
- **Trusting arrow positions on the current widget.** In the side-by-side layout, `.layout { align-items: stretch }`
  stretches `.board-area` and the 100 %-height, `preserveAspectRatio="none"` overlay to the side panel. Measured on the
  unmodified widget: overlay/board 1.00 at 48 chars of commentary, **1.09 at 146, 1.38 at 293, 1.78 at 587**. Any
  multi-sentence commentary puts arrows a rank or more too low today. The stacked layout (< 480 px) is fine.
- **Weights inside the deployment zip.** Legal (≤ 250 MB unzipped) but the slowest cold start: Lambda's unbilled
  package fetch added ~2.5 s of client wall.
- **10 GB.** No faster than 2 GB per Graviton generation (the model uses few vCPUs); 1 GB is clearly slower.
- **Reading billed duration as user latency.** Record client wall, `Init + Duration`, and the Graviton generation
  (`CPU part` 0xd0c = Graviton2, 0xd40 = Graviton3); one function lands on both, and warm latency differs 2.2×.
- **Committing the coach's widget source into aprender.** Copy it at run time, gitignore the copies, commit the patch.
- **A Python helper named after a stdlib module** (`tools/select.py` broke `import chess.engine`).

## Constraints
- Lambda: 50 MB direct upload, 250 MB unzipped package from S3; S3 pull 93–113 MB/s.
- Widget: `MAX_ARROWS = 5` shared across all visible layers, in payload order; `Arrow.label` not drawn.
- Engine: Reckless `PASS_1_MOVETIME_MS = 200`, `THREADS_DEFAULT = 2`, `HASH_MB_DEFAULT = 256` (reckless-lambda);
  no `searchmoves`.
- Precision of the warning is 43.5 % (048); 1 of 5 demo warnings in 050 was a false alarm.
- All spike-049 AWS resources were torn down on 2026-12-04; `sources/049-…/tools/deploy.sh` recreates them.

## Origin
Synthesized from spikes: 049, 050 (on 047's model and 048's operating point)
Source files available in: sources/049-maia-mcp-default-lambda/, sources/050-chess-coach-mcp-app-widget/
