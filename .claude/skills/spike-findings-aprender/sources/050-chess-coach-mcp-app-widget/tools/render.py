"""Render every payload in the original and the Maia-patched widget through widget/host.html; count arrows per
colour, list the toggle pills, screenshot the patched widget (and once with the `human` pill switched on).
  python3 -m http.server 8750 -d .  &     # serve the spike dir
  uv run --python 3.12 --with playwright==1.55.0 python tools/render.py
"""
import json
from pathlib import Path
from playwright.sync_api import sync_playwright

ROOT = Path(__file__).resolve().parents[1]
N = len(json.load(open(ROOT / "results/payloads.json")))
COLORS = {"#F97316": "trap", "#22C55E": "best", "#EC4899": "human"}
rows, errs = [], []
with sync_playwright() as p:
    br = p.chromium.launch()
    pg = br.new_page(viewport={"width": 780, "height": 580})
    pg.on("console", lambda m: errs.append(m.text) if m.type == "error" else None)
    for widget in ["board-original.dist.html", "board-maia.dist.html"]:
        for i in range(N):
            pg.goto(f"http://127.0.0.1:8750/widget/host.html?w={widget}&i={i}")
            fr = pg.frame_locator("#w")
            fr.locator(".layer-pill").first.wait_for(timeout=15000)

            def state():
                lines = fr.locator("svg line").evaluate_all("ls => ls.map(l => l.getAttribute('stroke'))")
                counts = {}
                for c in lines:
                    counts[COLORS.get(c, c)] = counts.get(COLORS.get(c, c), 0) + 1
                pills = fr.locator(".layer-pill").evaluate_all(
                    "ps => ps.map(p => p.dataset.layer + (p.dataset.active === 'true' ? '+' : '-'))")
                return counts, pills

            counts, pills = state()
            rec = {"widget": widget, "i": i, "arrows": counts, "pills": pills, "host_log": pg.evaluate("window.hostLog")}
            if widget.startswith("board-maia"):
                pg.screenshot(path=str(ROOT / f"results/board-{i}.png"))
                if fr.locator(".layer-pill[data-layer=human]").count():
                    fr.locator(".layer-pill[data-layer=human]").click()
                    rec["arrows_with_human_on"], _ = state()
                    if i == 0:
                        pg.screenshot(path=str(ROOT / f"results/board-{i}-human.png"))
            rows.append(rec)
            print(json.dumps(rec), flush=True)
    br.close()
print("console errors:", errs[:5])
json.dump(rows, open(ROOT / "results/render.json", "w"), indent=1)
