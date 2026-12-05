---
spike: 049
idea: maia-chess-coach
name: maia-mcp-default-lambda
type: standard
validates: "Given the spike-047 Rust Maia-2 behind one stateless pmcp `predict_moves` tool on default arm64 Lambda, when forced cold starts and warm calls run from the real MCP wire format, then answers equal torch fp32 (Δp ≤ 1e-5, top-1 identical) and a cold call completes in a few seconds and a warm one in well under a second, at a per-call cost a coaching app can ignore"
verdict: VALIDATED
related: [047, 048, 026, 021]
tags: [maia, chess, lambda, arm64, graviton, cold-start, pmcp, mcp, s3, zip, lazy-load, cost]
---

# Spike 049: Maia-2 on default Lambda behind a pmcp tool

## What This Validates
Spike 047 proved the Rust port, 048 proved the signal is worth serving. This one asks whether it can be
served the way the Chess Coach already runs: a stateless pmcp server on default arm64 Lambda, scale to
zero, no container. Where should the 93 MB-per-checkpoint weights live, and what does a cold call cost?

## Research
- Pattern reused, not rewritten: spike 026's loopback bootstrap (pmcp `StreamableHttpServer` stateless on
  127.0.0.1, each API-GW v2 event proxied to it), its forensics (`load_timeline`, `/proc/self/status`
  VmRSS/VmHWM, `CPU part` → Graviton generation), its S3 ranged-GET loader, its cold-forcing driver
  (env nonce → fresh environment).
- Lambda limits that decide the layout: 50 MB direct zip upload, **250 MB unzipped** for a zip loaded
  from S3, 512 MB–10 GB `/tmp`. Two F32 checkpoints (186 MB) + a 25 MB binary fit unzipped, so
  "weights in the package" is a legal option here, unlike every LLM spike before it.
- Environment: `ze-kasher-dev`, us-east-1 (the dev account). `tools/env.sh` records that target and
  refuses only when an assumed `AWS_PROFILE` / `AWS_REGION` disagrees, per the user's deploy-guard rule;
  nothing has to be unset.

| Layout | Pros | Cons | Status |
|---|---|---|---|
| Weights in the zip (`MAIA_DIR=/var/task/models`) | no S3, no IAM read | 175 MB package; package fetch on cold | measured |
| Both checkpoints from S3 on first call | small 9.8 MB package, weights updatable without a deploy | S3 read role | measured |
| **Only the requested checkpoint from S3, lazily** (`LAZY_MODELS=1`) | half the bytes on the cold path | a blitz call after a rapid cold start pays a second ~1 s load | **chosen** |

## How to Run
```bash
CARGO_TARGET_DIR=../../../target cargo build --release              # local server + probe
MAIA_DIR=../047-maia2-rust-forward-parity/models PORT=8793 ../../../target/release/server &
python3 tools/probe.py http http://127.0.0.1:8793/ --cases 0,40,80,88 --warm 5 --sweep
CARGO_TARGET_DIR=../../../target cargo zigbuild --release --target aarch64-unknown-linux-gnu.2.34 --bin bootstrap
# package: <scratch>/pkg/{bootstrap,models/maia2-{rapid,blitz}.safetensors} → with-models.zip, code-only.zip
tools/deploy.sh <scratch>                    # bucket, role, functions (tag spike=049)
AWS_PROFILE=ze-kasher-dev uv run --with boto3 python tools/lambda_cold.py maia-spike-s3lazy-2g --rounds 3 --out results/cold.jsonl
tools/teardown.sh
```

## What to Expect
Per call one JSON line (`results/cold.jsonl`): client wall, Lambda `Init Duration` / `Duration` / `Max
Memory Used` from the tail log, the server's `request_ms`, in-process `warm_p50_ms`, the Graviton
generation, the load timeline, and `max_abs_dp` / `top_ok` against the spike-047 torch fixture.
`RUN-OUTPUT.md` is the summary table.

## Investigation Trail
1. **Local first.** `server` (MAIA_DIR) answered four fixture positions through the real MCP wire format
   with Δp ≤ 1.5e-6 and the fixture's top move every time; a 3-Elo sweep in the same call worked
   (case 0: 1100 → `g4g3`, 1500/1900 → `d7d5`).
2. **Three layouts, five functions, 90 calls**, each function 3 forced cold starts + warm, sweep and edge
   (promotion, castling, mate-in-one) calls. **Every call: Δp ≤ 2.0e-6, top-1 = torch, 90/90.**
3. **The fleet is mixed and decides warm latency.** Same function, same code: Graviton2 (Neoverse-N1)
   ≈ 105–110 ms per prediction, Graviton3 (Neoverse-V1) ≈ 46–49 ms. Which one a fresh environment lands
   on is not ours to choose (both appeared in every function).
4. **10 GB buys nothing.** `zip-10g` and `zip-2g` are within noise per Graviton generation (109 vs 105
   ms on G2, 46 vs 49 on G3); peak memory is 465 MB. Maia is a 0.8 GFLOP ResNet + a 2-layer transformer
   on 8 tokens; it does not use the vCPUs that 10 GB buys. At **1 GB** it does slow down (G2 167 ms, G3
   77 ms; sweep 509 ms on G2), so **2 GB is the knee**.
5. **Weights in the zip were the slowest cold start.** Billed init+duration 2.0–2.7 s, client wall
   **4.5–5.4 s**: the ~2.5 s gap is Lambda fetching and unpacking a 175 MB package before `Init` starts,
   which is not billed but the user waits for it. Reading the models from `/var/task` was itself slow
   (engine ready at 1.9–2.5 s).
6. **S3 beat the package.** Both checkpoints from S3: 186 MB at 93–113 MB/s (1.65–1.99 s), client wall
   **2.8–3.1 s**. Pulling only the checkpoint the request names (`LAZY_MODELS=1`): 93 MB in 0.84–0.91 s,
   billed 1.24–1.46 s, client wall **1.89–2.21 s** at 2 GB, the best cold start measured, with peak
   memory 345–360 MB.
7. **Elo sweep cost.** The ResNet runs once and the transformer per Elo pair (047's `predict_elos`), so 4
   ratings in one call take 117–138 ms on G3 and 295–325 ms on G2, ~3× one prediction, not 4×.

## Results
**VALIDATED.** Maia-2 serves from default arm64 Lambda behind a stateless pmcp tool, exact to torch on
every call:

| (2 GB, lazy S3, chosen) | Graviton3 | Graviton2 |
|---|---|---|
| warm `predict_moves` (server time) | **46–49 ms** | 105–110 ms |
| + 3-rating sweep in the same call | 125–152 ms | 295–297 ms |
| cold call, client wall (3 forced) | **1.89, 1.89 s** | 2.21 s |
| peak memory | 345–360 MB | |

**Cost** (us-east-1 arm64, $0.0000133334 per GB-s + $0.20 per M requests): a warm prediction is 2 GB ×
~0.05–0.11 s ≈ **$1.5–3.1 per million calls**; a cold start adds ≈ $0.00004. Hosting the model costs
nothing worth tracking at coaching volumes; the engine work around it (below) is the real cost.

**Surprises:**
- Shipping the weights inside the package (legal at 186 MB) gave the **slowest** cold start; a 9.8 MB
  package plus a ranged S3 pull is ~2.5× faster for the user.
- 10 GB is wasted on this model; 2 GB is the knee, and the Graviton generation the environment lands on
  moves warm latency 2.2× with nothing to configure.

**Signal for the build:**
- Deploy at **2 GB**, `MAIA_S3` + `LAZY_MODELS=1`, package with the binary only. The same pattern as
  026 (loopback pmcp bootstrap) works unchanged for a non-text model.
- Not measured here: the engine side of 048's trap warning, k ≈ 3–8 child searches per position
  (≈ 0.3 s per position per core at 120k nodes on the Mac). That runs in the Chess Coach's existing
  engine path, and placing it is 050's question.
- All resources were torn down on 2026-12-04 after spike 050 used `maia-spike-s3lazy-2g` (verified: no
  `maia-spike*` functions, bucket 404, role gone). `tools/deploy.sh` recreates them.
