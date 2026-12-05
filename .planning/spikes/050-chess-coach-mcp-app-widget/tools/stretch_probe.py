"""Pre-existing overlay stretch: overlay height vs board height in the side-by-side layout, by commentary length.
  uv run --python 3.12 --with playwright==1.55.0 python tools/stretch_probe.py board-original.dist.html
"""
import json, sys
from playwright.sync_api import sync_playwright
L = json.load(open("results/commentary-lengths.json"))
with sync_playwright() as p:
    br = p.chromium.launch(); pg = br.new_page(viewport={"width": 780, "height": 900})
    for i, rec in enumerate(L):
        pg.goto(f"http://127.0.0.1:8750/widget/host.html?w={sys.argv[1]}&i={i}&p=../results/commentary-lengths.json")
        fr = pg.frame_locator("#w"); fr.locator(".layer-pill").first.wait_for(); pg.wait_for_timeout(200)
        b, s = fr.locator("#board").bounding_box(), fr.locator("svg.board-svg-overlay").bounding_box()
        print(f"{sys.argv[1]:26} commentary {len(rec['payload']['commentary']):4} chars: board {b['height']:.0f} px, overlay {s['height']:.0f} px, stretch {s['height']/b['height']:.2f}")
    br.close()
