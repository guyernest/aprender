//! Spike 049: Maia-2 (spike-047 Rust port) behind ONE stateless pmcp `predict_moves` tool.
//! Weights: `MAIA_DIR=/path` (deployment package or local) or `MAIA_S3=s3://bucket/prefix` (downloaded to
//! `MAIA_LOCAL_DIR`, default /tmp/maia). Both checkpoints (rapid, blitz) load; the request picks one.
//! Every response carries the cold-start forensics of the process that answered it (spike-021/026 pattern).
#![allow(clippy::disallowed_methods)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use once_cell::sync::OnceCell;
use pmcp::types::capabilities::ServerCapabilities;
use pmcp::Server;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

static PROCESS_START: OnceCell<Instant> = OnceCell::new();
static ENGINE: OnceCell<Engine> = OnceCell::new();
static LOAD_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static TIMELINE: Mutex<Vec<Step>> = Mutex::new(Vec::new());
static FIRST_CALL: AtomicBool = AtomicBool::new(true);
const FILES: [&str; 2] = ["maia2-rapid.safetensors", "maia2-blitz.safetensors"];
pub fn mark_process_start() {
    let _ = PROCESS_START.set(Instant::now());
}
fn since_start_ms() -> f64 {
    PROCESS_START.get_or_init(Instant::now).elapsed().as_secs_f64() * 1e3
}

#[derive(Clone, Serialize)]
pub struct Step {
    step: String,
    t_ms: f64,
    rss_mb: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}
fn proc_status_mb(field: &str) -> f64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| s.lines().find(|l| l.starts_with(field)).and_then(|l| l.split_whitespace().nth(1)?.parse::<f64>().ok()))
        .map_or(0.0, |kb| kb / 1024.0)
}
fn record(step: &str, detail: Option<String>) {
    let s = Step { step: step.into(), t_ms: since_start_ms(), rss_mb: proc_status_mb("VmRSS"), detail };
    tracing::info!(step = %s.step, t_ms = s.t_ms, rss_mb = s.rss_mb, detail = ?s.detail, "timeline");
    if let Ok(mut t) = TIMELINE.lock() {
        t.push(s);
    }
}
fn host_info() -> Value {
    let cpuinfo = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let part = cpuinfo.lines().find(|l| l.starts_with("CPU part")).and_then(|l| l.split(':').nth(1)).map(|s| s.trim().to_string());
    let guess = match part.as_deref() {
        Some("0xd0c") => "Neoverse-N1 (Graviton2)",
        Some("0xd40") => "Neoverse-V1 (Graviton3)",
        Some("0xd4f") => "Neoverse-V2 (Graviton4)",
        Some("0xd84") => "Neoverse-V3",
        _ => "unknown",
    };
    json!({"platform": std::env::var("PLATFORM").unwrap_or_else(|_| "local".into()), "cpu_part": part, "cpu_guess": guess,
           "available_parallelism": std::thread::available_parallelism().map_or(0, std::num::NonZero::get),
           "aws_lambda_memory_mb": std::env::var("AWS_LAMBDA_FUNCTION_MEMORY_SIZE").ok()})
}

pub struct Engine {
    rapid: maia2::Maia2,
    blitz: maia2::Maia2,
}

/// `MAIA_DIR=/path` (local snapshot) or `MAIA_S3=s3://bucket/prefix` (downloaded to `MAIA_LOCAL_DIR`, default /tmp/maia).
async fn resolve_dir() -> Result<std::path::PathBuf, String> { resolve(&FILES).await }

async fn resolve(files: &[&str]) -> Result<std::path::PathBuf, String> {
    if let Ok(uri) = std::env::var("MAIA_S3") {
        let local = std::path::PathBuf::from(std::env::var("MAIA_LOCAL_DIR").unwrap_or_else(|_| "/tmp/maia".into()));
        let rest = uri.strip_prefix("s3://").ok_or("MAIA_S3 must be s3://")?;
        let (bucket, prefix) = rest.split_once('/').ok_or("s3://bucket/prefix")?;
        let cfg = aws_config::load_from_env().await;
        let s3 = aws_sdk_s3::Client::new(&cfg);
        let t0 = Instant::now();
        let mut total = 0u64;
        for f in files {
            let dest = local.join(f);
            std::fs::create_dir_all(dest.parent().ok_or("parent")?).map_err(|e| e.to_string())?;
            total += s3_download(&s3, bucket, &format!("{prefix}/{f}"), &dest).await?;
        }
        let secs = t0.elapsed().as_secs_f64();
        record("s3 download", Some(format!("{:.0} MB in {secs:.2} s = {:.0} MB/s", total as f64 / 1e6, total as f64 / 1e6 / secs)));
        return Ok(local);
    }
    std::env::var("MAIA_DIR").map(Into::into).map_err(|_| "set MAIA_DIR or MAIA_S3".into())
}

/// Parallel ranged GETs (16 x 64 MB) with per-part retry, straight into a pre-sized file (spike 021).
async fn s3_download(s3: &aws_sdk_s3::Client, bucket: &str, key: &str, dest: &std::path::Path) -> Result<u64, String> {
    use std::os::unix::fs::FileExt;
    let head = s3.head_object().bucket(bucket).key(key).send().await.map_err(|e| format!("head {key}: {}", aws_sdk_s3::error::DisplayErrorContext(&e)))?;
    let len = head.content_length().unwrap_or(0) as u64;
    let file = std::sync::Arc::new(std::fs::File::create(dest).map_err(|e| format!("create {dest:?}: {e}"))?);
    file.set_len(len).map_err(|e| e.to_string())?;
    let part = 64 * 1024 * 1024u64;
    let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(16));
    let mut tasks = Vec::new();
    for s in (0..len).step_by(part as usize) {
        let e = (s + part).min(len) - 1;
        let (s3, file, sem, bucket, key) = (s3.clone(), file.clone(), sem.clone(), bucket.to_string(), key.to_string());
        tasks.push(tokio::spawn(async move {
            let _p = sem.acquire_owned().await.map_err(|e| e.to_string())?;
            let mut attempt = 0;
            let bytes = loop {
                attempt += 1;
                let r = match s3.get_object().bucket(&bucket).key(&key).range(format!("bytes={s}-{e}")).send().await {
                    Ok(o) => o.body.collect().await.map(|b| b.into_bytes()).map_err(|e| format!("body: {e}")),
                    Err(e) => Err(format!("get: {}", aws_sdk_s3::error::DisplayErrorContext(&e))),
                };
                match r {
                    Ok(b) => break b,
                    Err(m) if attempt < 5 => tracing::warn!(part = s, attempt, %m, "retrying part"),
                    Err(m) => return Err(format!("{key} part {s}: {m}")),
                }
            };
            tokio::task::spawn_blocking(move || file.write_all_at(&bytes, s)).await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())
        }));
    }
    for t in tasks {
        t.await.map_err(|e| e.to_string())??;
    }
    Ok(len)
}

static LAZY: [OnceCell<maia2::Maia2>; 2] = [OnceCell::new(), OnceCell::new()];
static LAZY_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// `LAZY_MODELS=1`: fetch and load only the checkpoint a request asks for, on its first use.
/// Otherwise both load on the first call (or in INIT with `EAGER_LOAD=1`).
async fn model_for(tc: &str) -> Result<&'static maia2::Maia2, String> {
    let i = match tc { "rapid" => 0, "blitz" => 1, o => return Err(format!("time_control must be rapid or blitz, got {o}")) };
    if std::env::var("LAZY_MODELS").as_deref() != Ok("1") {
        let e = load_engine().await?;
        return Ok(if i == 0 { &e.rapid } else { &e.blitz });
    }
    if let Some(m) = LAZY[i].get() { return Ok(m); }
    let _g = LAZY_LOCK.lock().await;
    if let Some(m) = LAZY[i].get() { return Ok(m); }
    record(&format!("lazy load {tc} start"), None);
    let dir = resolve(&[FILES[i]]).await?;
    let m = tokio::task::spawn_blocking(move || maia2::Maia2::load(dir.join(FILES[i]).to_str().ok_or("path")?)).await.map_err(|e| e.to_string())??;
    let _ = LAZY[i].set(m);
    record(&format!("{tc} ready"), None);
    LAZY[i].get().ok_or_else(|| "model".into())
}

pub async fn load_engine() -> Result<&'static Engine, String> {
    if let Some(e) = ENGINE.get() {
        return Ok(e);
    }
    let _g = LOAD_LOCK.lock().await; // concurrent first calls load once
    if let Some(e) = ENGINE.get() {
        return Ok(e);
    }
    record("load start", None);
    let dir = resolve_dir().await?;
    let engine = tokio::task::spawn_blocking(move || -> Result<Engine, String> {
        let load = |f: &str| maia2::Maia2::load(dir.join(f).to_str().ok_or("path")?);
        let rapid = load(FILES[0])?;
        record("rapid loaded (read + BN fold + transpose)", None);
        let blitz = load(FILES[1])?;
        record("blitz loaded", None);
        Ok(Engine { rapid, blitz })
    })
    .await
    .map_err(|e| e.to_string())??;
    let _ = ENGINE.set(engine);
    record("engine ready", None);
    ENGINE.get().ok_or_else(|| "engine".into())
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PredictArgs {
    /// Position in FEN (4-field FENs are accepted). The side to move is the player being modelled.
    pub fen: String,
    /// Rating of the player to move (Lichess scale; the model buckets <1100, 100-wide bands, >=2000).
    pub elo_self: i32,
    /// Rating of the opponent.
    pub elo_oppo: i32,
    /// "rapid" (default) or "blitz": which Maia-2 checkpoint.
    #[serde(default)]
    pub time_control: Option<String>,
    /// How many moves to return, most likely first (default 5, max 20).
    #[serde(default)]
    pub top_k: Option<usize>,
    /// Optional extra ratings (both players) to compare, e.g. [1100, 1500, 1900]: the ResNet runs once.
    #[serde(default)]
    pub elo_sweep: Option<Vec<i32>>,
    /// Spike forensics only: repeat the prediction N times in-process and report the median (max 20).
    #[serde(default)]
    pub warm_rounds: Option<usize>,
}

#[derive(Serialize)]
struct MoveP {
    uci: String,
    p: f32,
}

fn run_predict(m: &maia2::Maia2, a: &PredictArgs) -> Result<Value, String> {
    let tc = a.time_control.as_deref().unwrap_or("rapid");
    let k = a.top_k.unwrap_or(5).clamp(1, 20);
    let first = FIRST_CALL.swap(false, Ordering::SeqCst);
    let mut elos = vec![(a.elo_self, a.elo_oppo)];
    let sweep: Vec<i32> = a.elo_sweep.clone().unwrap_or_default().into_iter().take(12).collect();
    elos.extend(sweep.iter().map(|&x| (x, x)));
    let once = || -> Result<(Vec<maia2::Prediction>, f64), String> {
        let t = Instant::now();
        let (_, preds) = m.predict_elos(&a.fen, &elos)?;
        Ok((preds, t.elapsed().as_secs_f64() * 1e3))
    };
    let (preds, request_ms) = once()?;
    let mut warm: Vec<f64> = (0..a.warm_rounds.unwrap_or(0).min(20)).map(|_| once().map(|x| x.1).unwrap_or(f64::NAN)).collect();
    warm.sort_by(f64::total_cmp);
    let top = |p: &maia2::Prediction| p.moves.iter().take(k).map(|(u, q)| MoveP { uci: u.clone(), p: *q }).collect::<Vec<_>>();
    let main = &preds[0];
    Ok(json!({
        "fen": a.fen, "time_control": tc, "elo_self": a.elo_self, "elo_oppo": a.elo_oppo,
        "moves": top(main), "legal_moves": main.moves.len(), "white_expected_score": main.win_prob,
        "sweep": sweep.iter().zip(&preds[1..]).map(|(e, p)| json!({"elo": e, "moves": top(p), "white_expected_score": p.win_prob})).collect::<Vec<_>>(),
        "model": "maia-2 (CSSLab, MIT)",
        "forensics": {"request_ms": request_ms, "warm_p50_ms": warm.get(warm.len() / 2), "first_call_in_process": first,
            "process_uptime_ms": since_start_ms(), "peak_rss_mb": proc_status_mb("VmHWM"), "host": host_info(),
            "load_timeline": TIMELINE.lock().map(|t| t.clone()).unwrap_or_default()}
    }))
}

pub fn build_server(name: &str) -> pmcp::Result<Server> {
    Server::builder()
        .name(name)
        .version(env!("CARGO_PKG_VERSION"))
        .capabilities(ServerCapabilities::tools_only())
        .tool_typed_with_description::<PredictArgs, _, _>(
            "predict_moves",
            "Human move prediction (Maia-2): the moves a player of the given rating is most likely to play in a position, with probabilities, and the expected score.",
            move |args, _extra| async move {
                let tc = args.time_control.clone().unwrap_or_else(|| "rapid".into());
                let m = model_for(&tc).await.map_err(pmcp::Error::validation)?;
                tokio::task::spawn_blocking(move || run_predict(m, &args))
                    .await
                    .map_err(|e| pmcp::Error::internal(format!("join: {e}")))?
                    .map_err(pmcp::Error::validation)
            },
        )
        .build()
}

pub fn init_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_ansi(false)
        .try_init();
}
