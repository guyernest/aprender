"""Add the Maia `traps` (orange, on by default) and `human` (pink, off by default) layers to the Chess Coach board
widget. Same five edits on the source (board.html) and on the built single-file bundle (dist/board.html).
  python3 tools/patch_widget.py widget/board-original.src.html widget/board-maia.src.html src
  python3 tools/patch_widget.py widget/board-original.dist.html widget/board-maia.dist.html dist
"""
import sys
src, dst, kind = sys.argv[1:4]
s = open(src).read()
q = "'" if kind == "src" else "`"
MARKERS = '''            <!-- Spike 050: Maia layers. Orange = COLOR_MISTAKE (natural move that loses), pink = human-likely move -->
            <marker id="arrowhead-trap" markerWidth="4" markerHeight="3" refX="3.5" refY="1.5" orient="auto">
              <polygon points="0 0, 4 1.5, 0 3" fill="#F97316"/>
            </marker>
            <marker id="arrowhead-human" markerWidth="4" markerHeight="3" refX="3.5" refY="1.5" orient="auto">
              <polygon points="0 0, 4 1.5, 0 3" fill="#EC4899"/>
            </marker>
'''
PILLS = '''    .layer-pill[data-active="true"][data-layer="traps"]        { background: rgba(249,115,22,0.20); color: #F97316; }
    .layer-pill[data-active="true"][data-layer="human"]        { background: rgba(236,72,153,0.20); color: #EC4899; }
'''
edits = [
    # 1. traps visible by default (the warning is the point); human-likely arrows are opt-in
    (f"Set([{q}best{q}, {q}last_move{q}, {q}motifs{q}])" if kind == "src" else "Set([`best`,`last_move`,`motifs`])",
     f"Set([{q}best{q}, {q}last_move{q}, {q}motifs{q}, {q}traps{q}])" if kind == "src" else "Set([`best`,`last_move`,`motifs`,`traps`])"),
    # 2. toggle pills
    ("{ id: 'motifs',       label: 'Tactics' }," if kind == "src" else "{id:`motifs`,label:`Tactics`}",
     "{ id: 'motifs',       label: 'Tactics' },\n        { id: 'traps',        label: 'Traps' },\n        { id: 'human',        label: 'At your level' }," if kind == "src"
     else "{id:`motifs`,label:`Tactics`},{id:`traps`,label:`Traps`},{id:`human`,label:`At your level`}"),
    # 3. arrowheads per layer
    (": layerName === 'motifs'       ? 'arrowhead-motif'" if kind == "src" else "t===`motifs`?`arrowhead-motif`:",
     ": layerName === 'motifs'       ? 'arrowhead-motif'\n                     : layerName === 'traps'        ? 'arrowhead-trap'\n                     : layerName === 'human'        ? 'arrowhead-human'" if kind == "src"
     else "t===`motifs`?`arrowhead-motif`:t===`traps`?`arrowhead-trap`:t===`human`?`arrowhead-human`:"),
    # 4. marker defs (before </defs>)
    ("          </defs>", MARKERS + "          </defs>"),
    # 5. pill colours (after the motifs pill rule)
    ('[data-layer="motifs"]       { background: rgba(6,182,212,0.20);  color: #06B6D4; }\n',
     '[data-layer="motifs"]       { background: rgba(6,182,212,0.20);  color: #06B6D4; }\n' + PILLS),
    # 6. PRE-EXISTING BUG FIX: `.layout { align-items: stretch }` stretches `.board-area` (and the 100 %-height,
    #    preserveAspectRatio="none" overlay) to the side panel's height, so every arrow and highlight is drawn too low
    #    whenever the commentary is taller than the board (measured: overlay 456 px over a 360 px board).
    ("      pointer-events: none;\n      z-index: 10;\n    }\n",
     "      pointer-events: none;\n      z-index: 10;\n    }\n    /* Spike 050: keep the overlay square with the board */\n    .board-area { align-self: flex-start; }\n"),
]
if "--no-fix" in sys.argv:
    edits = edits[:5]
for old, new in edits:
    n = s.count(old)
    assert n == 1, f"{kind}: expected 1 match, got {n}: {old[:60]}"
    s = s.replace(old, new)
open(dst, "w").write(s)
print(kind, f"patched: {len(edits)} edits")
