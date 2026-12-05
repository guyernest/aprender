---
spike: 050
idea: maia-chess-coach
name: chess-coach-mcp-app-widget
type: standard
validates: "Given the existing Chess Coach board widget and the spike-049 Maia Lambda, when a position goes through Maia (player's rating) → the coach's engine at its own Pass-1 budget → the coach's BoardWidgetData payload with new `traps` and `human` layers, then the widget, driven through the real MCP Apps handshake, shows the trap warning on the right squares, the toggles work, and the whole round trip fits an interactive tool call"
verdict: VALIDATED
related: [049, 048, 047]
tags: [maia, chess, mcp-apps, widget, annotation-layer, reckless, playwright, ui, latency]
---

# Spike 050: A Maia layer in the Chess Coach widget

## What This Validates
048 found the product feature (a **pre-move trap warning**: Maia's human-likely moves at the player's
rating, graded by the coach's engine) and 049 put Maia on Lambda. This spike wires the two into the
Chess Coach's own widget contract and shows it on the coach's own board, without touching the coach repo:
does the payload fit, does the widget render it, and what does a whole warning cost in time?

## Research
- **Payload contract** (`test-chess/chess/crates/mcp-chess-core/src/widget_payload.rs`): `BoardWidgetData
  {fen, layers: [AnnotationLayer{name, arrows[{from,to,color,label?}], highlights[{square,color}],
  default_visible}], commentary, eval_display{score, bar_pct}}`; `bar_pct = 50 + 50·tanh(cp/400)`.
- **The widget hard-codes its layers** (`widgets/board.html`): `DEFAULT_LAYERS_VISIBLE = {best, last_move,
  motifs}`, a `KNOWN_LAYERS` list for toggle pills, and one arrowhead marker per known name. A layer with
  another name is **dropped silently** (the widget's own pending todo
  `2026-04-07-widget-js-auto-discover-layer-names.md`). `MAX_ARROWS = 5` is shared by all layers, in
  payload order. `Arrow.label` is never drawn.
- **Engine budget:** `reckless-lambda/src/protocol.rs` `PASS_1_MOVETIME_MS = 200` (quick scan), `THREADS_DEFAULT
  = 2`. The coach's `chess` Lambda itself runs at 512 MB arm64.
- **Host handshake** read from the bundled ext-apps SDK: the widget sends `ui/initialize`, expects
  `{protocolVersion, hostInfo, hostCapabilities, hostContext}`, then `ui/notifications/initialized`; the host
  pushes `ui/notifications/tool-result` with `structuredContent`. `widget/host.html` does exactly that.

| Choice | Picked | Why |
|---|---|---|
| layer names | `traps` (orange `#F97316` = the coach's `COLOR_MISTAKE`, **on** by default) and `human` (pink `#EC4899`, **off**) | the warning is the feature; the "what your level plays" arrows are opt-in |
| when `traps` appears | blunder mass ≥ 0.3 (048: 43.5 % precision, 5.1× lift) and a candidate with p ≥ 5 % losing ≥ 0.3 winning chances | 048's measured operating point |
| candidates | Maia moves covering ≥ 90 % of mass, ≤ 8 | 048's set |
| where it is built | a Python prototype emitting the exact Rust payload shape | the contract is the deliverable; the Rust port is the build |

## How to Run
```bash
python3 tools/pick_positions.py ../048-maia-coaching-signal/data/graded_trap.jsonl results/positions.json
AWS_PROFILE=ze-kasher-dev uv run --python 3.12 --with chess --with boto3 python tools/coach_maia.py <reckless> results/positions.json results/payloads.json
W=<test-chess>/chess/widgets; cp $W/dist/board.html widget/board-original.dist.html; cp $W/board.html widget/board-original.src.html
python3 tools/patch_widget.py widget/board-original.src.html  widget/board-maia.src.html  src     # 6 edits
python3 tools/patch_widget.py widget/board-original.dist.html widget/board-maia.dist.html dist
python3 -m http.server 8750 -d . --bind 127.0.0.1 &
uv run --python 3.12 --with playwright==1.55.0 python tools/render.py                    # results/render.json, board-*.png
uv run --python 3.12 --with playwright==1.55.0 python tools/stretch_probe.py board-original.dist.html
```
`widget/board.html.patch` is the proposed change to the coach's source widget (61 lines). The widget copies
(`board-original.*`, `board-maia.*`) belong to the Chess Coach repo and are gitignored here.

## What to Expect
`render.json`: per payload and widget, arrows counted by colour and the toggle pills; `board-N.png` the
patched widget, `board-0-human.png` with "At your level" switched on.

## Investigation Trail
1. **Six positions** from 048's held-out graded set, seeded: four warnings that came true, one false alarm,
   one quiet position. End to end through the deployed `maia-spike-s3lazy-2g` (MCP `tools/call`) and Reckless.
2. **The coach's 200 ms budget is enough.** Grades at 200 ms movetime agree with 048's 120k-node grades on
   **33/33** trap / not-trap calls (largest drop difference 0.09); every warning mass matches 048 to 0.01.
3. **Original widget: the Maia layer vanishes silently.** Same payloads, unpatched bundle: only the `best`
   arrow, no `Traps` pill, no console error. So the feature is a widget change as well as a server change.
4. **Patched widget (5 edits: default-visible set, two pills, two arrowheads, pill colours):** `traps`
   arrows and destination highlights on by default for the 5 warnings, absent for the quiet position;
   `At your level` toggles the pink arrows. No console errors; the handshake log is
   `ui/initialize → initialized → size-changed`.
5. **A pre-existing defect surfaced: arrows drawn on the wrong squares.** The first screenshots put Qb5+ on
   b4. Measured: in the side-by-side layout `.layout { align-items: stretch }` stretches `.board-area` to the
   side panel's height, and the overlay (`height: 100%`, `preserveAspectRatio="none"`) stretches with it. In
   the **unmodified** widget the overlay is 360 px over a 360 px board for a 48-character commentary, then
   393 px (1.09×) at 146 characters, 498 px (1.38×) at 293 and 640 px (1.78×) at 587; the stacked layout
   (< 480 px) is fine. Any coach commentary beyond about two lines therefore misplaces every arrow today.
   Edit 6 (`.board-area { align-self: flex-start; }`) holds the overlay at 1.00× at every length and
   width.
6. **The shared 5-arrow cap bites.** With `human` on: 2 trap arrows + best + 3 human = 6, so the third
   human arrow is dropped (4 of 6 positions). A trap move that is also a top human move gets two arrows,
   the pink one drawn over the orange.

## Results
**VALIDATED.** The trap warning fits the coach's existing payload contract unchanged (new layer *names*,
same structs) and renders on the coach's own board through the real MCP Apps handshake, once the widget
learns the two names.

| stage (per position) | measured |
|---|---|
| Maia `predict_moves` (Lambda, warm, Graviton2) | 101–104 ms server, ~370 ms client wall from the Mac |
| first blitz call in a rapid-warmed environment (lazy checkpoint load) | 1.2 s Lambda duration |
| engine grades: best + 4–8 candidates × 200 ms, **one thread** | **0.94–1.69 s** |
| total, sequential | ~1.3–2.1 s |

The engine dominates, not Maia. The candidate searches are independent, so on the coach's 2-thread budget
they halve; the warning then costs about as much as one existing Pass-1 scan of 3–4 moves.

**Surprises:**
- The widget silently drops an unknown layer name, so a server-only rollout would ship an invisible
  feature with every test green.
- The coach's board misplaces every arrow whenever its commentary is longer than ~2 lines (a live bug,
  independent of Maia; fix in `widget/board.html.patch`, edit 6).
- 200 ms per search is as good as 120k nodes for this decision.

**Signal for the build:**
- Server: a `traps` + `human` layer builder in `mcp-chess-core` next to `build_best_and_alt_layers`, fed by
  a Maia client (049's Lambda, or Maia in-process, since the coach is Rust too) and the existing engine at
  `PASS_1_MOVETIME_MS`, candidates searched in parallel.
- Widget: the 6 edits; better, close the auto-discover-layer-names todo so the next layer is not invisible.
  Put `traps` first in `layers` (the cap is applied in payload order), cap `human` at 2 and leave out moves
  already drawn as traps. Percentages belong in the commentary because `Arrow.label` is not drawn.
- Commentary must say it is a warning, not a verdict: 1 in 5 demo warnings was a false alarm (048: 43.5 %
  precision).
