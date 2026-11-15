#![allow(unsafe_code)] // the read-only checkpoint mapping below; see the workspace lint comment on `unsafe_code`

//! Spike 042a: a hand port of The Forecasting Company's t0 forward pass (`tfc-t0` 0.6.1,
//! Apache-2.0) to plain Rust over aprender's kernels. One module, shaped to move into
//! `aprender-forecast/src/t0.rs`.
//!
//! Scope, stated: ONE target series, no covariates, horizon <= 1024 (one forward pass, no
//! autoregressive rollout). That is what Forecast Coach sends. With one variate the eight
//! group-attention layers reduce to `x + wO(v)`: a row attends only to itself.
//!
//! Upstream map (all under `t0/`):
//!   scale()          <- scaler.py   CausalScaler.scale_input / compute_causal_stats
//!   buffer in predict<- rollout.py  prepare_rollout_buffer, patcher.py
//!   embed()          <- torch/model/layers/patch_encoder.py
//!   time_attention() <- time_attention.py + rope.py (+ rotary_embedding_torch, xPos)
//!   group layer      <- group_attention.py
//!   mlp              <- transformer.py (SwiGLU)
//!   decode()         <- mlp.py ResidualBlock, head.py QuantileHead, scaler.rescale_predictions

use std::{collections::HashMap, fs, path::Path};

use trueno::blis::{gemm_blis, gemm_blis_with_prepacked_b, PrepackedB};

const VALID: u8 = 0;
const PAD: u8 = 1;
const MISSING: u8 = 2;
const WITHHELD: u8 = 4;
/// Steps one forward pass may predict; upstream continues autoregressively past it, this port refuses.
pub const MAX_HORIZON: usize = 1024;

// ------------------------------------------------------------------ config ----

/// `config.json`. Defaults are upstream's `T0Config` defaults, which is how t0-alpha's older
/// config (no scaler/xpos fields) must be read.
#[derive(Debug, Clone)]
pub struct Config {
    pub embed_dim: usize,
    pub num_layers: usize,
    pub num_heads: usize,
    pub mlp_hidden_dim: usize,
    pub patch_size: usize,
    pub group_every_n: usize,
    pub quantile_levels: Vec<f64>,
    pub use_arcsinh: bool,
    pub eps: f32,
    /// `std_clamp` (gamma) lower-bounds the std at eps; `variance_offset` (alpha) adds eps to the variance.
    pub eps_std_clamp: bool,
    /// xPos scale layout: `halves` (gamma) or `interleaved` (alpha).
    pub xpos_halves: bool,
    /// Whether cells without an observation enter the model as exactly zero after scaling.
    pub zero_no_value: bool,
}

impl Config {
    pub fn from_json(v: &serde_json::Value) -> Result<Config, String> {
        let u = |k: &str| v[k].as_u64().map(|x| x as usize).ok_or_else(|| format!("config: {k}"));
        Ok(Config {
            embed_dim: u("embed_dim")?,
            num_layers: u("num_layers")?,
            num_heads: u("num_heads")?,
            mlp_hidden_dim: u("mlp_hidden_dim")?,
            patch_size: u("patch_size")?,
            group_every_n: u("group_every_n")?,
            quantile_levels: v["quantile_levels"]
                .as_array()
                .ok_or("config: quantile_levels")?
                .iter()
                .map(|x| x.as_f64().unwrap_or(f64::NAN))
                .collect(),
            use_arcsinh: v["scaler_use_arcsinh"].as_bool().unwrap_or(true),
            eps: v["scaler_eps"].as_f64().unwrap_or(0.1) as f32,
            eps_std_clamp: v["scaler_eps_mode"].as_str() == Some("std_clamp"),
            xpos_halves: v["xpos_scale_layout"].as_str() == Some("halves"),
            zero_no_value: v["scaler_zero_no_value"].as_bool().unwrap_or(true),
        })
    }
}

// ----------------------------------------------------------------- weights ----

enum Slot {
    /// Byte offset into the mapping and number of f32 values. Nothing is copied.
    Mapped(usize, usize),
    Owned(Vec<f32>),
}

/// The checkpoint's tensors, either borrowed from a memory mapping of `model.safetensors`
/// (F32 only, zero copies) or decoded into owned buffers by aprender's reader (F32/F16/BF16).
pub struct Weights {
    map: Option<memmap2::Mmap>,
    slots: HashMap<String, Slot>,
    pub dtype: String,
}

impl Weights {
    pub fn open_mmap(path: &Path) -> Result<Weights, String> {
        let file = fs::File::open(path).map_err(|e| e.to_string())?;
        // SAFETY: the file is opened read-only and the checkpoint is not rewritten while mapped.
        let map = unsafe { memmap2::Mmap::map(&file) }.map_err(|e| e.to_string())?;
        let n = u64::from_le_bytes(map.get(..8).ok_or("short file")?.try_into().unwrap()) as usize;
        let base = 8usize.checked_add(n).ok_or("header overflow")?;
        let header: serde_json::Value =
            serde_json::from_slice(map.get(8..base).ok_or("truncated header")?).map_err(|e| e.to_string())?;
        let mut slots = HashMap::new();
        for (name, meta) in header.as_object().ok_or("header")? {
            if name == "__metadata__" {
                continue;
            }
            if meta["dtype"].as_str() != Some("F32") {
                return Err(format!("{name}: mmap loader needs F32, got {}", meta["dtype"]));
            }
            let off = |i: usize| meta["data_offsets"][i].as_u64().map(|v| base + v as usize).ok_or("offsets");
            let (a, b) = (off(0)?, off(1)?);
            if b > map.len() || a > b || (map.as_ptr() as usize + a) % 4 != 0 || (b - a) % 4 != 0 {
                return Err(format!("{name}: range or alignment"));
            }
            slots.insert(name.clone(), Slot::Mapped(a, (b - a) / 4));
        }
        Ok(Weights { map: Some(map), slots, dtype: "F32 (mmap)".into() })
    }

    pub fn open_copy(path: &Path) -> Result<Weights, String> {
        let bytes = fs::read(path).map_err(|e| e.to_string())?;
        let (w, dtype) = crate::safetensors::load_bytes(&bytes)?;
        drop(bytes);
        let slots = w.into_iter().map(|(k, t)| (k, Slot::Owned(t.data))).collect();
        Ok(Weights { map: None, slots, dtype: format!("{dtype} (decoded copy)") })
    }

    pub fn get(&self, name: &str) -> &[f32] {
        match self.slots.get(name).unwrap_or_else(|| panic!("missing tensor {name}")) {
            Slot::Owned(v) => v,
            Slot::Mapped(a, n) => {
                let m = self.map.as_ref().expect("mapping");
                // SAFETY: range and 4-byte alignment were checked in `open_mmap`; f32 has no
                // invalid bit patterns; the mapping outlives `self`.
                unsafe { std::slice::from_raw_parts(m.as_ptr().add(*a).cast::<f32>(), *n) }
            }
        }
    }
}

// ------------------------------------------------------------------ linear ----

/// How `y = x W^T + b` is computed. `W` is `[out, in]` row-major, as torch stores it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kernel {
    /// One contiguous dot product per (row, output) straight off the stored weights. No copy.
    Dot,
    /// trueno's packed GEMM as `Y^T = W X^T`, so the stored weights are operand A. No copy,
    /// but A is re-packed on every call.
    Gemm,
    /// trueno's GEMM over weights packed once at load (`PrepackedB`): an owned packed copy.
    Prepacked,
}

/// One projection: rows `row0 .. row0 + out` of the tensor `weight` (and of its bias).
struct Lin {
    weight: String,
    bias: String,
    row0: usize,
    out: usize,
    inp: usize,
    packed: Option<PrepackedB>,
}

impl Lin {
    fn new(w: &Weights, kernel: Kernel, prefix: &str, row0: usize, out: usize, inp: usize) -> Lin {
        let weight = format!("{prefix}.weight");
        let packed = (kernel == Kernel::Prepacked).then(|| {
            let src = &w.get(&weight)[row0 * inp..(row0 + out) * inp];
            let mut wt = vec![0.0f32; src.len()];
            for o in 0..out {
                for i in 0..inp {
                    wt[i * out + o] = src[o * inp + i];
                }
            }
            PrepackedB::pack(&wt, inp, out)
        });
        Lin { weight, bias: format!("{prefix}.bias"), row0, out, inp, packed }
    }

    fn apply(&self, w: &Weights, kernel: Kernel, x: &[f32], rows: usize) -> Vec<f32> {
        let (out, inp) = (self.out, self.inp);
        debug_assert_eq!(x.len(), rows * inp);
        let b = &w.get(&self.bias)[self.row0..self.row0 + out];
        let mut y = vec![0.0f32; rows * out];
        match kernel {
            Kernel::Prepacked => {
                gemm_blis_with_prepacked_b(rows, out, inp, x, self.packed.as_ref().expect("packed"), &mut y, None)
                    .expect("gemm prepacked");
                for r in 0..rows {
                    for o in 0..out {
                        y[r * out + o] += b[o];
                    }
                }
            }
            Kernel::Dot => {
                let wm = &w.get(&self.weight)[self.row0 * inp..(self.row0 + out) * inp];
                for o in 0..out {
                    let wr = &wm[o * inp..(o + 1) * inp];
                    for r in 0..rows {
                        y[r * out + o] = crate::bolt::dot8(&x[r * inp..(r + 1) * inp], wr) + b[o];
                    }
                }
            }
            Kernel::Gemm => {
                let wm = &w.get(&self.weight)[self.row0 * inp..(self.row0 + out) * inp];
                let mut xt = vec![0.0f32; inp * rows];
                for r in 0..rows {
                    for i in 0..inp {
                        xt[i * rows + r] = x[r * inp + i];
                    }
                }
                let mut c = vec![0.0f32; out * rows];
                gemm_blis(out, rows, inp, wm, &xt, &mut c, None).expect("gemm");
                for r in 0..rows {
                    for o in 0..out {
                        y[r * out + o] = c[o * rows + r] + b[o];
                    }
                }
            }
        }
        y
    }
}

/// `x / sqrt(mean(x^2) + 1e-8) * scale`, row by row (upstream `RMSNorm`).
fn rms_norm(x: &[f32], d: usize, scale: &[f32]) -> Vec<f32> {
    let mut y = vec![0.0f32; x.len()];
    for (xr, yr) in x.chunks_exact(d).zip(y.chunks_exact_mut(d)) {
        let ms = xr.iter().map(|v| v * v).sum::<f32>() / d as f32;
        let inv = 1.0 / (ms + 1e-8).sqrt();
        for i in 0..d {
            yr[i] = xr[i] * inv * scale[i];
        }
    }
    y
}

fn add_into(x: &mut [f32], y: &[f32]) {
    for (a, b) in x.iter_mut().zip(y) {
        *a += b;
    }
}

// ------------------------------------------------------------------- model ----

struct Layer {
    group: bool,
    attn_norm: String,
    q_norm: String,
    k_norm: String,
    /// TIME: the whole `[3E, E]` projection. GROUP: only the value rows `2E .. 3E`.
    qkv: Lin,
    w_o: Lin,
    mlp_norm: String,
    mlp0: Lin,
    mlp2: Lin,
}

pub struct Model {
    pub cfg: Config,
    pub kernel: Kernel,
    w: Weights,
    enc_hidden: Lin,
    enc_out: Lin,
    enc_res: Lin,
    layers: Vec<Layer>,
    dec_hidden: Lin,
    dec_out: Lin,
    dec_res: Lin,
}

/// Wall-clock per stage of one `predict`, in milliseconds.
#[derive(Debug, Default, Clone)]
pub struct Stages {
    pub scale_embed: f64,
    pub attention: f64,
    pub mlp: f64,
    pub decode: f64,
}

impl Model {
    pub fn load(dir: &Path, kernel: Kernel, mmap: bool) -> Result<Model, String> {
        let cfg_bytes = fs::read(dir.join("config.json")).map_err(|e| e.to_string())?;
        let cfg = Config::from_json(&serde_json::from_slice(&cfg_bytes).map_err(|e| e.to_string())?)?;
        let st = dir.join("model.safetensors");
        let w = if mmap { Weights::open_mmap(&st)? } else { Weights::open_copy(&st)? };
        let (e, m, ps, q) = (cfg.embed_dim, cfg.mlp_hidden_dim, cfg.patch_size, cfg.quantile_levels.len());
        if cfg.group_every_n == 0 || cfg.num_layers % cfg.group_every_n != 0 || e % cfg.num_heads != 0 {
            return Err("config: layer/head layout".into());
        }
        let lin = |p: &str, row0, out, inp| Lin::new(&w, kernel, p, row0, out, inp);
        let layers = (0..cfg.num_layers)
            .map(|l| {
                let p = format!("transformer.layers.{l}");
                let a = format!("{p}.attention_block.attention");
                let group = l % cfg.group_every_n == cfg.group_every_n - 1;
                Layer {
                    group,
                    attn_norm: format!("{p}.attention_block.norm.scale"),
                    q_norm: format!("{a}.q_norm.scale"),
                    k_norm: format!("{a}.k_norm.scale"),
                    qkv: if group { lin(&format!("{a}.wQKV"), 2 * e, e, e) } else { lin(&format!("{a}.wQKV"), 0, 3 * e, e) },
                    w_o: lin(&format!("{a}.wO"), 0, e, e),
                    mlp_norm: format!("{p}.norm.scale"),
                    mlp0: lin(&format!("{p}.mlp.0"), 0, 2 * m, e),
                    mlp2: lin(&format!("{p}.mlp.2"), 0, e, m),
                }
            })
            .collect();
        let model = Model {
            enc_hidden: lin("patch_encoder.projection.mlp.hidden_layer", 0, e, 3 * ps),
            enc_out: lin("patch_encoder.projection.mlp.output_layer", 0, e, e),
            enc_res: lin("patch_encoder.projection.residual_layer", 0, e, 3 * ps),
            dec_hidden: lin("decoder.mlp.hidden_layer", 0, e, e),
            dec_out: lin("decoder.mlp.output_layer", 0, ps * q, e),
            dec_res: lin("decoder.residual_layer", 0, ps * q, e),
            layers,
            kernel,
            cfg,
            w,
        };
        Ok(model)
    }

    pub fn dtype(&self) -> &str {
        &self.w.dtype
    }

    /// Bytes held by the packed weight copies (`Kernel::Prepacked` only).
    pub fn packed_bytes(&self) -> usize {
        let one = |l: &Lin| l.packed.as_ref().map_or(0, PrepackedB::memory_bytes);
        let fixed = [&self.enc_hidden, &self.enc_out, &self.enc_res, &self.dec_hidden, &self.dec_out, &self.dec_res];
        fixed.iter().map(|l| one(l)).sum::<usize>()
            + self.layers.iter().map(|l| one(&l.qkv) + one(&l.w_o) + one(&l.mlp0) + one(&l.mlp2)).sum::<usize>()
    }

    fn lin(&self, l: &Lin, x: &[f32], rows: usize) -> Vec<f32> {
        l.apply(&self.w, self.kernel, x, rows)
    }

    /// Forecast `h` steps after `y` (NaN = missing). Returns `[h][trained quantile levels]`.
    pub fn predict(&self, y: &[f32], h: usize) -> Result<(Vec<Vec<f32>>, Stages), String> {
        let c = &self.cfg;
        let (ps, e, q) = (c.patch_size, c.embed_dim, c.quantile_levels.len());
        if y.is_empty() || h == 0 || h > MAX_HORIZON {
            return Err(format!("context must be non-empty and horizon in 1..={MAX_HORIZON}"));
        }
        let mut st = Stages::default();
        let t0 = std::time::Instant::now();

        // The rollout buffer: left pad to the patch grid, the context, the forecast region.
        let left = (ps - y.len() % ps) % ps;
        let fw = h.div_ceil(ps) * ps;
        let total = left + y.len() + fw;
        let (patches, cp) = (total / ps, (left + y.len()) / ps);
        let mut values = vec![0.0f32; total];
        let mut mask = vec![PAD; total];
        for (i, v) in y.iter().enumerate() {
            values[left + i] = if v.is_nan() { 0.0 } else { *v };
            mask[left + i] = if v.is_nan() { MISSING } else { VALID };
        }
        mask[left + y.len()..].fill(WITHHELD);

        // Causal (Welford) statistics, float32 running sums in time order as torch.cumsum does.
        let (mut loc, mut scale) = (vec![0.0f32; total], vec![1.0f32; total]);
        let (mut count, mut sum, mut m2, mut prev_mean) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
        for t in 0..total {
            let valid = mask[t] == VALID;
            let x = if valid { values[t] } else { 0.0 };
            if valid {
                count += 1.0;
            }
            sum += x;
            let n = count.max(1.0);
            let mean = sum / n;
            if valid {
                m2 += (x - prev_mean) * (x - mean);
            }
            let var = m2.max(0.0) / (n - 1.0).max(1.0);
            let sd = if c.eps_std_clamp { var.sqrt().max(c.eps) } else { (var + c.eps).sqrt() };
            prev_mean = mean;
            if t >= left {
                loc[t] = mean;
                scale[t] = sd;
            }
        }

        // Patch encoder input: [scaled values | within-patch time index | validity].
        let mut x0 = vec![0.0f32; patches * 3 * ps];
        for t in 0..total {
            let no_value = mask[t] != VALID;
            let mut s = (values[t] - loc[t]) / scale[t];
            if c.use_arcsinh {
                s = s.asinh();
            }
            if c.zero_no_value && no_value {
                s = 0.0;
            }
            let (p, i) = (t / ps, t % ps);
            x0[p * 3 * ps + i] = s;
            x0[p * 3 * ps + ps + i] = i as f32 / ps as f32;
            x0[p * 3 * ps + 2 * ps + i] = if no_value { 0.0 } else { 1.0 };
        }
        // A patch takes part in attention unless every step in it is padding.
        let live: Vec<bool> = (0..patches).map(|p| mask[p * ps..(p + 1) * ps].iter().any(|m| *m != PAD)).collect();

        let mut hid = self.lin(&self.enc_hidden, &x0, patches);
        hid.iter_mut().for_each(|v| *v = v.max(0.0));
        let mut x = self.lin(&self.enc_out, &hid, patches);
        add_into(&mut x, &self.lin(&self.enc_res, &x0, patches));
        // Type embedding: every row is the target (type 0); a fully padded patch clamps to 0 too.
        let type0 = &self.w.get("patch_encoder.type_embeddings.weight")[..e];
        for row in x.chunks_exact_mut(e) {
            add_into(row, type0);
        }
        st.scale_embed = t0.elapsed().as_secs_f64() * 1e3;

        let rope = Rope::new(patches, e / c.num_heads, c.xpos_halves);
        for layer in &self.layers {
            let t = std::time::Instant::now();
            let normed = rms_norm(&x, e, self.w.get(&layer.attn_norm));
            let mixed = if layer.group {
                // One variate per group: softmax over a single key is 1, so the output is `v`.
                let mut v = self.lin(&layer.qkv, &normed, patches);
                for (p, row) in v.chunks_exact_mut(e).enumerate() {
                    if !live[p] {
                        row.fill(0.0);
                    }
                }
                v
            } else {
                let qkv = self.lin(&layer.qkv, &normed, patches);
                self.time_attention(&qkv, patches, &live, &rope, self.w.get(&layer.q_norm), self.w.get(&layer.k_norm))
            };
            add_into(&mut x, &self.lin(&layer.w_o, &mixed, patches));
            st.attention += t.elapsed().as_secs_f64() * 1e3;

            let t = std::time::Instant::now();
            let normed = rms_norm(&x, e, self.w.get(&layer.mlp_norm));
            let wide = self.lin(&layer.mlp0, &normed, patches);
            // SwiGLU, upstream's ordering: the FIRST half is the gate.
            let m = c.mlp_hidden_dim;
            let mut gated = vec![0.0f32; patches * m];
            for p in 0..patches {
                let (gate, val) = wide[p * 2 * m..(p + 1) * 2 * m].split_at(m);
                for i in 0..m {
                    gated[p * m + i] = gate[i] / (1.0 + (-gate[i]).exp()) * val[i];
                }
            }
            add_into(&mut x, &self.lin(&layer.mlp2, &gated, patches));
            st.mlp += t.elapsed().as_secs_f64() * 1e3;
        }

        // Decode only the patch positions the forecast reads: position i predicts patch i + 1.
        let t = std::time::Instant::now();
        let (first, n_out) = (cp - 1, fw / ps);
        let tail = rms_norm(&x[first * e..(first + n_out) * e], e, self.w.get("transformer.out_norm.scale"));
        let mut hid = self.lin(&self.dec_hidden, &tail, n_out);
        hid.iter_mut().for_each(|v| *v = v.max(0.0));
        let mut raw = self.lin(&self.dec_out, &hid, n_out);
        add_into(&mut raw, &self.lin(&self.dec_res, &tail, n_out));
        let mut out = Vec::with_capacity(h);
        for step in 0..h {
            let (p, i) = (step / ps, step % ps);
            let cell = &raw[(p * ps + i) * q..(p * ps + i + 1) * q];
            // Stats at the last step of the patch that produced this prediction.
            let at = (first + p + 1) * ps - 1;
            let mut acc = cell[0];
            let row = (0..q)
                .map(|k| {
                    if k > 0 {
                        // softplus, torch's threshold of 20
                        acc += if cell[k] > 20.0 { cell[k] } else { cell[k].exp().ln_1p() };
                    }
                    let v = if c.use_arcsinh { acc.sinh() } else { acc } * scale[at] + loc[at];
                    if v.is_finite() { v } else { 0.0 }
                })
                .collect();
            out.push(row);
        }
        st.decode = t.elapsed().as_secs_f64() * 1e3;
        Ok((out, st))
    }

    /// Causal self-attention over patches with per-head RMSNorm on q and k, then xPos rotary.
    fn time_attention(&self, qkv: &[f32], patches: usize, live: &[bool], rope: &Rope, qs: &[f32], ks: &[f32]) -> Vec<f32> {
        let (e, heads) = (self.cfg.embed_dim, self.cfg.num_heads);
        let d = e / heads;
        let inv_sqrt_d = 1.0 / (d as f32).sqrt();
        let mut out = vec![0.0f32; patches * e];
        let (mut q, mut k) = (vec![0.0f32; patches * d], vec![0.0f32; patches * d]);
        let mut probs = vec![0.0f32; patches];
        for hd in 0..heads {
            for p in 0..patches {
                let row = &qkv[p * 3 * e..(p + 1) * 3 * e];
                rope.rotate(&rms_norm(&row[hd * d..(hd + 1) * d], d, qs), p, false, &mut q[p * d..(p + 1) * d]);
                rope.rotate(&rms_norm(&row[e + hd * d..e + (hd + 1) * d], d, ks), p, true, &mut k[p * d..(p + 1) * d]);
            }
            for i in 0..patches {
                if !live[i] {
                    continue;
                }
                let qi = &q[i * d..(i + 1) * d];
                let mut peak = f32::NEG_INFINITY;
                for j in 0..=i {
                    probs[j] = if live[j] {
                        qi.iter().zip(&k[j * d..(j + 1) * d]).map(|(a, b)| a * b).sum::<f32>() * inv_sqrt_d
                    } else {
                        f32::NEG_INFINITY
                    };
                    peak = peak.max(probs[j]);
                }
                let mut z = 0.0f32;
                for p in &mut probs[..=i] {
                    *p = (*p - peak).exp();
                    z += *p;
                }
                let dst = &mut out[i * e + hd * d..i * e + (hd + 1) * d];
                for j in 0..=i {
                    let a = probs[j] / z;
                    if a == 0.0 {
                        continue;
                    }
                    let v = &qkv[j * 3 * e + 2 * e + hd * d..j * 3 * e + 2 * e + (hd + 1) * d];
                    for (o, vv) in dst.iter_mut().zip(v) {
                        *o += a * vv;
                    }
                }
            }
        }
        out
    }
}

/// Rotary position tables with xPos scaling (`rotary_embedding_torch`, `use_xpos=True`, theta
/// 10000, scale base 512), positions `0..patches`.
struct Rope {
    d: usize,
    cos: Vec<f32>,
    sin: Vec<f32>,
    scale: Vec<f32>,
}

impl Rope {
    fn new(patches: usize, d: usize, halves: bool) -> Rope {
        let half = d / 2;
        let (mut cos, mut sin, mut scale) = (vec![0.0; patches * d], vec![0.0; patches * d], vec![0.0; patches * d]);
        // `power = (t - t.max() // 2) / scale_base`
        let centre = ((patches - 1) / 2) as f32;
        for p in 0..patches {
            let power = (p as f32 - centre) / 512.0;
            for i in 0..half {
                let freq = 1.0 / 10000f32.powf((2 * i) as f32 / d as f32);
                let (s, c) = (p as f32 * freq).sin_cos();
                cos[p * d + 2 * i] = c;
                cos[p * d + 2 * i + 1] = c;
                sin[p * d + 2 * i] = s;
                sin[p * d + 2 * i + 1] = s;
                let sc = (((2 * i) as f32 + 0.4 * d as f32) / (1.4 * d as f32)).powf(power);
                if halves {
                    scale[p * d + i] = sc;
                    scale[p * d + half + i] = sc;
                } else {
                    scale[p * d + 2 * i] = sc;
                    scale[p * d + 2 * i + 1] = sc;
                }
            }
        }
        Rope { d, cos, sin, scale }
    }

    /// `t*cos*s + rotate_half(t)*sin*s`; keys use `1/s`.
    fn rotate(&self, t: &[f32], pos: usize, key: bool, out: &mut [f32]) {
        let d = self.d;
        let (cos, sin, scale) = (&self.cos[pos * d..], &self.sin[pos * d..], &self.scale[pos * d..]);
        for i in 0..d / 2 {
            let (a, b) = (t[2 * i], t[2 * i + 1]);
            let (s0, s1) = if key { (1.0 / scale[2 * i], 1.0 / scale[2 * i + 1]) } else { (scale[2 * i], scale[2 * i + 1]) };
            out[2 * i] = a * cos[2 * i] * s0 - b * sin[2 * i] * s0;
            out[2 * i + 1] = b * cos[2 * i + 1] * s1 + a * sin[2 * i + 1] * s1;
        }
    }
}
