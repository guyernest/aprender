//! Replay a t0 checkpoint over a set of forecast windows (and, optionally, edge cases) and write
//! the forecasts in the shape the acceptance scorers read.
//!
//! ```text
//! t0_replay <checkpoint_dir> <label> --series <series.json> --windows <rolling.json> --out <dir>
//!           [--edge <edge-cases.json>]
//! ```
//!
//! * `--series` is required: a window carries only a series id, so the series file is where its
//!   values come from. `--windows` is the reference window list (`windows[].series, h, origin`).
//! * `T0_KERNEL=dot|gemm|prepacked` (default `prepacked`), `T0_LOADER=mmap|copy` (default `mmap`).
//! * `T0_EDGE=1` also runs the edge cases of `--edge` (required when `T0_EDGE` is set).
//!
//! Writes `<out>/rust-<label>.json` (windows) and, with `T0_EDGE`, `<out>/edge-<label>.json`.

#![allow(clippy::disallowed_methods)] // serde_json::json! expands to .unwrap(), as in chronos.rs

use std::{fs, path::PathBuf, time::Instant};

use aprender_forecast::t0::{Kernel, Model, Stages};
use serde_json::{json, Value};

const USAGE: &str = "usage: t0_replay <checkpoint_dir> <label> --series <series.json> \
--windows <rolling.json> --out <dir> [--edge <edge-cases.json>]   (env: T0_KERNEL, T0_LOADER, T0_EDGE)";

struct Args {
    dir: PathBuf,
    label: String,
    series: PathBuf,
    windows: PathBuf,
    out: PathBuf,
    edge: Option<PathBuf>,
}

fn parse_args() -> Result<Args, String> {
    let mut positional = Vec::new();
    let (mut series, mut windows, mut out, mut edge) = (None, None, None, None);
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        let mut value = |flag: &str| {
            it.next()
                .map(PathBuf::from)
                .ok_or_else(|| format!("{flag} needs a value\n{USAGE}"))
        };
        match a.as_str() {
            "--help" | "-h" => return Err(USAGE.to_string()),
            "--series" => series = Some(value("--series")?),
            "--windows" => windows = Some(value("--windows")?),
            "--out" => out = Some(value("--out")?),
            "--edge" => edge = Some(value("--edge")?),
            _ if a.starts_with("--") => return Err(format!("unknown flag {a}\n{USAGE}")),
            _ => positional.push(a),
        }
    }
    let [dir, label] = <[String; 2]>::try_from(positional).map_err(|_| USAGE.to_string())?;
    Ok(Args {
        dir: PathBuf::from(dir),
        label,
        series: series.ok_or_else(|| format!("--series is required\n{USAGE}"))?,
        windows: windows.ok_or_else(|| format!("--windows is required\n{USAGE}"))?,
        out: out.ok_or_else(|| format!("--out is required\n{USAGE}"))?,
        edge,
    })
}

fn read_json(p: &PathBuf) -> Result<Value, String> {
    let bytes = fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", p.display()))
}

/// JSON `null` is a missing observation (NaN).
fn to_f32(v: &Value) -> Result<Vec<f32>, String> {
    let a = v.as_array().ok_or("expected a JSON array of numbers")?;
    // f64 -> f32 is the intended rounding of the input, exactly as the Python reference does.
    #[allow(clippy::cast_possible_truncation)]
    Ok(a.iter()
        .map(|x| x.as_f64().map_or(f32::NAN, |x| x as f32))
        .collect())
}

fn usize_of(v: &Value, what: &str) -> Result<usize, String> {
    v.as_u64()
        .and_then(|x| usize::try_from(x).ok())
        .ok_or_else(|| format!("{what}: not a non-negative integer"))
}

fn main() {
    match run() {
        Ok(()) => {}
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    }
}

#[allow(clippy::too_many_lines)]
fn run() -> Result<(), String> {
    let args = parse_args()?;
    let knob = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_string());
    let kernel = match knob("T0_KERNEL", "prepacked").as_str() {
        "dot" => Kernel::Dot,
        "gemm" => Kernel::Gemm,
        "prepacked" => Kernel::Prepacked,
        other => {
            return Err(format!(
                "T0_KERNEL={other}: expected dot, gemm or prepacked"
            ))
        }
    };
    let mmap = knob("T0_LOADER", "mmap") == "mmap";
    let series = read_json(&args.series)?;
    let rolling = read_json(&args.windows)?;
    fs::create_dir_all(&args.out).map_err(|e| format!("{}: {e}", args.out.display()))?;

    let t = Instant::now();
    let model = Model::load(&args.dir, kernel, mmap)?;
    let load_s = t.elapsed().as_secs_f64();
    let levels = &model.cfg.quantile_levels;
    let col = |q: f64| {
        levels
            .iter()
            .position(|l| (l - q).abs() < 1e-6)
            .ok_or_else(|| format!("quantile {q} is not a trained level"))
    };
    let cols = [col(0.1)?, col(0.5)?, col(0.9)?];
    let pick = |rows: &[Vec<f32>], k: usize| rows.iter().map(|r| r[cols[k]]).collect::<Vec<f32>>();

    let all_series = series
        .as_array()
        .ok_or("--series: expected a JSON array of series")?;
    let mut out = Vec::new();
    let mut stages = Stages::default();
    let windows = rolling["windows"]
        .as_array()
        .ok_or("--windows: no `windows` array")?;
    for (i, w) in windows.iter().enumerate() {
        let s = all_series
            .iter()
            .find(|s| s["id"] == w["series"])
            .ok_or_else(|| format!("window {i}: series {} is not in --series", w["series"]))?;
        let (h, origin) = (
            usize_of(&w["h"], "window h")?,
            usize_of(&w["origin"], "window origin")?,
        );
        let y = to_f32(&s["y"])?;
        let ctx = y.get(..origin).ok_or_else(|| {
            format!(
                "window {i}: origin {origin} is past the series ({} values)",
                y.len()
            )
        })?;
        let t = Instant::now();
        let (q, st) = model.predict(ctx, h)?;
        let secs = t.elapsed().as_secs_f64();
        stages.scale_embed += st.scale_embed;
        stages.attention += st.attention;
        stages.mlp += st.mlp;
        stages.decode += st.decode;
        out.push(
            json!({"series": w["series"], "h": h, "origin": origin, "secs": secs,
            "lo": pick(&q, 0), "yhat": pick(&q, 1), "hi": pick(&q, 2)}),
        );
        if i % 25 == 0 {
            println!("{i} {} {h} {secs:.3}", w["series"]);
        }
    }

    if std::env::var("T0_EDGE").is_ok() {
        let edge = args
            .edge
            .as_ref()
            .ok_or_else(|| format!("T0_EDGE is set but --edge is not\n{USAGE}"))?;
        let fx = read_json(edge)?;
        let mut cases = Vec::new();
        for c in fx["cases"].as_array().ok_or("--edge: no `cases` array")? {
            let h = usize_of(&c["h"], "case h")?;
            cases.push(match model.predict(&to_f32(&c["y"])?, h) {
                Ok((q, _)) => json!({"name": c["name"], "lo": pick(&q, 0), "yhat": pick(&q, 1), "hi": pick(&q, 2)}),
                Err(e) => json!({"name": c["name"], "error": e}),
            });
        }
        let body = serde_json::to_vec(
            &json!({"model": format!("t0-rust-{}", args.label), "cases": cases}),
        )
        .map_err(|e| e.to_string())?;
        let path = args.out.join(format!("edge-{}.json", args.label));
        fs::write(&path, body).map_err(|e| format!("{}: {e}", path.display()))?;
    }

    // Horizon 28, median of 6 after one warm-up, at five context lengths.
    let mut bench = Vec::<Value>::new();
    for ctx in [64usize, 365, 739, 1460, 4096] {
        // The index is a small integer, exactly representable in f32.
        #[allow(clippy::cast_precision_loss)]
        let y: Vec<f32> = (0..ctx)
            .map(|i| 100.0 + 20.0 * ((i % 7) as f32 - 3.0) + 0.05 * i as f32)
            .collect();
        model.predict(&y, 28)?;
        let mut ms = Vec::new();
        for _ in 0..6 {
            let t = Instant::now();
            model.predict(&y, 28)?;
            ms.push(t.elapsed().as_secs_f64() * 1e3);
        }
        ms.sort_by(f64::total_cmp);
        bench.push(json!({"context": ctx, "median_ms": f64::midpoint(ms[2], ms[3])}));
    }

    let mut secs: Vec<f64> = out.iter().filter_map(|o| o["secs"].as_f64()).collect();
    secs.sort_by(f64::total_cmp);
    let median = secs.get(secs.len() / 2).copied().unwrap_or(f64::NAN);
    #[allow(clippy::cast_precision_loss)]
    let n = out.len().max(1) as f64;
    let report = json!({
        "model": format!("t0-rust-{}", args.label), "label": args.label, "runtime": "port in aprender-forecast, trueno blis",
        "session": {"kernel": format!("{kernel:?}"), "loader": if mmap { "mmap" } else { "copy" }, "dtype": model.dtype()},
        "arch": std::env::consts::ARCH, "os": std::env::consts::OS, "threads": 1,
        "model_bytes": fs::metadata(args.dir.join("model.safetensors")).map_err(|e| e.to_string())?.len(),
        "load_s": load_s, "median_call_s": median,
        "stage_ms_mean": {"scale_embed": stages.scale_embed / n, "attention": stages.attention / n,
                          "mlp": stages.mlp / n, "decode": stages.decode / n},
        "bench": bench, "windows": out,
    });
    let path = args.out.join(format!("rust-{}.json", args.label));
    fs::write(
        &path,
        serde_json::to_vec(&report).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("{}: {e}", path.display()))?;
    println!(
        "{} [{kernel:?}, {}]: load {load_s:.2}s, median {:.1} ms/call; stages attn {:.1} mlp {:.1} ms",
        args.label,
        model.dtype(),
        median * 1e3,
        stages.attention / n,
        stages.mlp / n
    );
    Ok(())
}
