"""Forced cold starts on a Maia Lambda (env nonce -> fresh environment), then warm calls; one JSON line per call.
  AWS_PROFILE=ze-kasher-dev uv run --with boto3 python tools/lambda_cold.py maia-spike-zip-10g --rounds 3 --out results/cold.jsonl
"""
import argparse, json, subprocess, sys, time
import boto3
ap = argparse.ArgumentParser(); ap.add_argument("function"); ap.add_argument("--rounds", type=int, default=3); ap.add_argument("--out", required=True)
a = ap.parse_args()
lam = boto3.client("lambda", region_name="us-east-1")
def bump():
    env = lam.get_function_configuration(FunctionName=a.function)["Environment"]["Variables"]; env["COLD_NONCE"] = str(time.time())
    lam.update_function_configuration(FunctionName=a.function, Environment={"Variables": env})
    lam.get_waiter("function_updated_v2").wait(FunctionName=a.function)
def probe(label, cases, warm, sweep=False):
    cmd = [sys.executable, "tools/probe.py", "lambda", a.function, "--cases", cases, "--warm", str(warm), "--label", label] + (["--sweep"] if sweep else [])
    out = subprocess.run(cmd, capture_output=True, text=True)
    if out.returncode: print(out.stderr[-2000:], file=sys.stderr)
    return [json.loads(l) for l in out.stdout.splitlines() if l.strip()]
with open(a.out, "a") as f:
    for r in range(a.rounds):
        bump()
        for label, cases, warm, sweep in [(f"cold-{r}", "0", 0, False), (f"warm-{r}", "40", 10, False), (f"warm-sweep-{r}", "80", 5, True), (f"warm-edges-{r}", "75,82,88", 0, False)]:
            for rec in probe(label, cases, warm, sweep):
                rec["function"] = a.function; f.write(json.dumps(rec) + "\n"); f.flush()
                s = rec["server"]; fo = s.get("forensics", {}); tl = {x["step"]: x for x in fo.get("load_timeline", [])}
                print(label, rec["case"], "wall", rec["client_wall_ms"], "init", rec.get("init_ms"), "dur", rec.get("duration_ms"), "mem", rec.get("max_mem_mb"),
                      "req", fo.get("request_ms") and round(fo["request_ms"], 1), "warm_p50", fo.get("warm_p50_ms") and round(fo["warm_p50_ms"], 1),
                      "dp", rec.get("max_abs_dp") and f'{rec["max_abs_dp"]:.1e}', "top_ok", rec.get("top_ok"), fo.get("host", {}).get("cpu_guess"),
                      "dl", (tl.get("s3 download") or {}).get("detail"), "ready_ms", (tl.get("engine ready") or {}).get("t_ms") and round(tl["engine ready"]["t_ms"]),
                      "err", s.get("function_error") or s.get("tool_error") or s.get("mcp_error"), flush=True)
