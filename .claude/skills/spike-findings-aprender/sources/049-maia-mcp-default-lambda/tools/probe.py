"""MCP client for the Maia `predict_moves` server: sends spike-047 fixture positions through the real tool and
checks the returned probabilities against torch fp32 (the oracle's unrounded legal probabilities). One JSON line per call.

  probe.py http   http://127.0.0.1:8793/  --cases 0,40,80 --warm 3
  probe.py lambda maia-spike-zip-10g      --cases 0 --warm 5 --label cold-0     # default Lambda (API-GW v2 event)
"""
import argparse, base64, json, re, sys, time, urllib.request
from pathlib import Path

FX = json.loads((Path(__file__).resolve().parents[2] / "047-maia2-rust-forward-parity/fixtures/rapid_fixture.json").read_text())
HEADERS = {"content-type": "application/json", "accept": "application/json, text/event-stream", "mcp-protocol-version": "2025-06-18"}
def call(mode, target, args, region):
    payload = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "predict_moves", "arguments": args}}
    rep = {}
    t = time.perf_counter()
    if mode == "http":
        req = urllib.request.Request(target, data=json.dumps(payload).encode(), headers=HEADERS, method="POST")
        with urllib.request.urlopen(req, timeout=900) as r:
            body = r.read().decode()
        wall = (time.perf_counter() - t) * 1e3
    else:
        import boto3
        from botocore.config import Config
        lam = boto3.client("lambda", region_name=region, config=Config(read_timeout=900, retries={"max_attempts": 0}))
        ev = {"version": "2.0", "routeKey": "$default", "rawPath": "/", "rawQueryString": "", "headers": HEADERS,
              "isBase64Encoded": False, "body": json.dumps(payload),
              "requestContext": {"http": {"method": "POST", "path": "/", "protocol": "HTTP/1.1", "sourceIp": "127.0.0.1", "userAgent": "probe"},
                                 "routeKey": "$default", "stage": "$default", "requestId": "probe", "accountId": "x", "apiId": "x",
                                 "domainName": "x", "domainPrefix": "x", "time": "x", "timeEpoch": 0}}
        out = lam.invoke(FunctionName=target, Payload=json.dumps(ev).encode(), LogType="Tail")
        wall = (time.perf_counter() - t) * 1e3
        log = base64.b64decode(out.get("LogResult", "")).decode(errors="replace")
        for k, pat in [("init_ms", r"Init Duration: ([\d.]+) ms"), ("duration_ms", r"\tDuration: ([\d.]+) ms"),
                       ("max_mem_mb", r"Max Memory Used: (\d+) MB")]:
            m = re.search(pat, log)
            if m: rep[k] = float(m.group(1))
        po = json.loads(out["Payload"].read())
        if out.get("FunctionError"):
            return wall, {"function_error": po, "log": log[-1200:]}, rep
        body = base64.b64decode(po["body"]).decode() if po.get("isBase64Encoded") else po.get("body", "")
    msg = json.loads(body)
    if "error" in msg:
        return wall, {"mcp_error": msg["error"]}, rep
    res = msg["result"]
    if res.get("isError"):
        return wall, {"tool_error": res["content"]}, rep
    return wall, json.loads(res["content"][0]["text"]), rep


def mirror(u): return u[0] + str(9 - int(u[1])) + u[2] + str(9 - int(u[3])) + u[4:]

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("mode", choices=["http", "lambda"]); ap.add_argument("target")
    ap.add_argument("--cases", default="0"); ap.add_argument("--warm", type=int, default=0)
    ap.add_argument("--region", default="us-east-1"); ap.add_argument("--label", default=""); ap.add_argument("--sweep", action="store_true")
    a = ap.parse_args()
    for i in [int(x) for x in a.cases.split(",")]:
        c = FX["cases"][i]
        args = {"fen": c["fen"], "elo_self": c["elo_self"], "elo_oppo": c["elo_oppo"], "time_control": "rapid", "top_k": 20, "warm_rounds": a.warm}
        if a.sweep: args["elo_sweep"] = [1100, 1500, 1900]
        wall, out, rep = call(a.mode, a.target, args, a.region)
        rec = {"label": a.label, "case": i, "client_wall_ms": round(wall, 1), **rep, "server": out}
        if "moves" in out:
            black = c["fen"].split()[1] == "b"
            ref = {(mirror(m) if black else m): p for m, p in zip(c["legal_uci_mirrored"], c["legal_probs"])}
            rec["max_abs_dp"] = max(abs(m["p"] - ref[m["uci"]]) for m in out["moves"])
            rec["top_ok"] = out["moves"][0]["uci"] == max(ref, key=ref.get)
        print(json.dumps(rec), flush=True)

if __name__ == "__main__":
    main()
