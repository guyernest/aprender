#![allow(unsafe_code)]
// the read-only checkpoint mapping and its typed view; see the `unsafe_code` comment in the workspace lints
//! The forward pass of The Forecasting Company's t0 (`tfc-t0` 0.6.1, Apache-2.0), in plain Rust
//! over this workspace's kernels. Two checkpoints share the code: t0-alpha (512 wide, 5 quantile
//! levels) and t0-gamma (1024 wide, 21 levels).
//!
//! Scope, stated: ONE target series, no covariates, horizon <= [`MAX_HORIZON`] (one forward pass,
//! no autoregressive rollout). With one variate the group-attention layers reduce to `x + wO(v)`:
//! a row attends only to itself.
//!
//! A checkpoint is untrusted input. [`Model::load`] validates the config domain, every tensor
//! name and element count ([`Model::expected_tensors`]) and the safetensors header before any
//! forward pass runs, and answers a defect with an `Err`, never a panic. A forward pass that
//! yields a non-finite value is an `Err` too: a silent 0.0 forecast is a wrong answer shown as a
//! right one.
//!
//! Upstream map (all under `t0/`):
//!   `scale()`          <- scaler.py   `CausalScaler.scale_input` / `compute_causal_stats`
//!   buffer in predict  <- rollout.py  `prepare_rollout_buffer`, patcher.py
//!   `embed()`          <- `torch/model/layers/patch_encoder.py`
//!   `time_attention()` <- `time_attention.py` + rope.py (+ `rotary_embedding_torch`, xPos)
//!   group layer        <- `group_attention.py`
//!   mlp                <- transformer.py (`SwiGLU`)
//!   `decode()`         <- mlp.py `ResidualBlock`, head.py `QuantileHead`, `scaler.rescale_predictions`

use std::{collections::HashMap, fs, path::Path};

use trueno::blis::{gemm_blis, gemm_blis_with_prepacked_b, PrepackedB};

// The mapping reinterprets little-endian file bytes as `f32` in place.
const _: () = assert!(
    cfg!(target_endian = "little"),
    "t0 maps little-endian f32 tensors in place"
);

const VALID: u8 = 0;
const PAD: u8 = 1;
const MISSING: u8 = 2;
const WITHHELD: u8 = 4;
/// Steps one forward pass may predict; upstream continues autoregressively past it, this port refuses.
pub const MAX_HORIZON: usize = 1024;
/// The layer and quantile counts a config may name. They bound the size of the expected tensor
/// list, which is built before the checkpoint is opened.
const MAX_LAYERS: usize = 1024;
const MAX_QUANTILES: usize = 1024;

/// A small count as `f32`. Every caller passes a patch size, a head dimension or an index below
/// 2^24, so the conversion is exact.
#[allow(clippy::cast_precision_loss)]
fn count_f32(n: usize) -> f32 {
    n as f32
}

fn relu(v: &mut [f32]) {
    for x in v {
        *x = x.max(0.0);
    }
}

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

/// A key that may be absent (or null): its value, or `default`. A present value of the wrong
/// type is an error, not a silent default.
fn opt<'a, T>(
    v: &'a serde_json::Value,
    key: &str,
    default: T,
    read: impl Fn(&'a serde_json::Value) -> Option<T>,
) -> Result<T, String> {
    match &v[key] {
        serde_json::Value::Null => Ok(default),
        x => read(x).ok_or_else(|| format!("config: {key} has the wrong type")),
    }
}

impl Config {
    /// Parse `config.json`. Absent scaler and xPos keys take upstream's defaults. This reads the
    /// shape only; [`Config::validate`] (run by [`Model::expected_tensors`] and so by
    /// [`Model::load`]) judges the domain.
    pub fn from_json(v: &serde_json::Value) -> Result<Config, String> {
        let u = |k: &str| {
            v[k].as_u64()
                .and_then(|x| usize::try_from(x).ok())
                .ok_or_else(|| format!("config: {k} missing or not a non-negative integer"))
        };
        let quantile_levels = v["quantile_levels"]
            .as_array()
            .ok_or("config: quantile_levels missing or not a list")?
            .iter()
            .map(|x| x.as_f64().unwrap_or(f64::NAN))
            .collect();
        let eps_mode = opt(
            v,
            "scaler_eps_mode",
            "variance_offset",
            serde_json::Value::as_str,
        )?;
        let xpos = opt(
            v,
            "xpos_scale_layout",
            "interleaved",
            serde_json::Value::as_str,
        )?;
        if !matches!(eps_mode, "variance_offset" | "std_clamp") {
            return Err(format!(
                "config: scaler_eps_mode {eps_mode:?} is not variance_offset or std_clamp"
            ));
        }
        if !matches!(xpos, "interleaved" | "halves") {
            return Err(format!(
                "config: xpos_scale_layout {xpos:?} is not interleaved or halves"
            ));
        }
        // f64 -> f32 is the precision the checkpoint's own scaler runs at.
        #[allow(clippy::cast_possible_truncation)]
        let eps = opt(v, "scaler_eps", 0.1, serde_json::Value::as_f64)? as f32;
        Ok(Config {
            embed_dim: u("embed_dim")?,
            num_layers: u("num_layers")?,
            num_heads: u("num_heads")?,
            mlp_hidden_dim: u("mlp_hidden_dim")?,
            patch_size: u("patch_size")?,
            group_every_n: u("group_every_n")?,
            quantile_levels,
            use_arcsinh: opt(v, "scaler_use_arcsinh", true, serde_json::Value::as_bool)?,
            eps,
            eps_std_clamp: eps_mode == "std_clamp",
            xpos_halves: xpos == "halves",
            zero_no_value: opt(v, "scaler_zero_no_value", true, serde_json::Value::as_bool)?,
        })
    }

    /// The domain this port can run: every size above zero, the head dimension even (xPos rotates
    /// pairs), layers a multiple of the group period, a strictly increasing quantile list inside
    /// (0, 1), a positive finite scaler epsilon. Checked before any division or allocation.
    pub fn validate(&self) -> Result<(), String> {
        for (field, n) in [
            ("embed_dim", self.embed_dim),
            ("num_layers", self.num_layers),
            ("num_heads", self.num_heads),
            ("mlp_hidden_dim", self.mlp_hidden_dim),
            ("patch_size", self.patch_size),
            ("group_every_n", self.group_every_n),
        ] {
            if n == 0 {
                return Err(format!("config: {field} must be > 0"));
            }
        }
        if self.num_layers > MAX_LAYERS {
            return Err(format!("config: num_layers must be <= {MAX_LAYERS}"));
        }
        if self.quantile_levels.is_empty() {
            return Err("config: quantile_levels must not be empty".into());
        }
        if self.quantile_levels.len() > MAX_QUANTILES {
            return Err(format!(
                "config: quantile_levels must hold <= {MAX_QUANTILES} levels"
            ));
        }
        let mut prev = 0.0f64;
        for &l in &self.quantile_levels {
            if !(l > prev && l < 1.0) {
                return Err(
                    "config: quantile_levels must be strictly increasing inside (0, 1)".into(),
                );
            }
            prev = l;
        }
        if self.embed_dim % self.num_heads != 0 {
            return Err("config: embed_dim must be divisible by num_heads".into());
        }
        if (self.embed_dim / self.num_heads) % 2 != 0 {
            return Err("config: the head dimension (embed_dim / num_heads) must be even".into());
        }
        if self.num_layers % self.group_every_n != 0 {
            return Err("config: num_layers must be a multiple of group_every_n".into());
        }
        if !(self.eps.is_finite() && self.eps > 0.0) {
            return Err("config: scaler_eps must be a finite number > 0".into());
        }
        Ok(())
    }

    /// Whether layer `l` is a group-attention layer (the last of every `group_every_n`).
    fn is_group(&self, l: usize) -> bool {
        l % self.group_every_n == self.group_every_n - 1
    }
}

// ----------------------------------------------------------------- weights ----

enum Slot {
    /// Byte offset into the mapping and number of f32 values. Nothing is copied.
    Mapped(usize, usize),
    Owned(Vec<f32>),
}

/// The checkpoint's tensors, either borrowed from a read-only memory mapping of
/// `model.safetensors` (F32 only, zero copies) or decoded into owned buffers by this crate's
/// safetensors reader (F32/F16/BF16).
struct Tensors {
    map: Option<memmap2::Mmap>,
    slots: HashMap<String, Slot>,
    dtype: String,
}

/// One tensor of an F32 safetensors header: name, absolute byte offset of its data, value count.
type Entry = (String, usize, usize);

/// Parse and range-check the header of an F32 safetensors file held in `bytes`. Every defect (a
/// short file, a header length past the end or overflowing, JSON that does not parse, a tensor
/// whose offsets are missing, reversed or past the end, a shape that disagrees with the data, a
/// dtype other than F32) is an `Err`.
fn parse_f32_header(bytes: &[u8]) -> Result<Vec<Entry>, String> {
    let prefix: [u8; 8] = bytes
        .get(..8)
        .and_then(|p| p.try_into().ok())
        .ok_or("safetensors: file too short")?;
    let n = usize::try_from(u64::from_le_bytes(prefix))
        .map_err(|_| "safetensors: header length overflows")?;
    let base = 8usize
        .checked_add(n)
        .ok_or("safetensors: header length overflows")?;
    let header: serde_json::Value =
        serde_json::from_slice(bytes.get(8..base).ok_or("safetensors: truncated header")?)
            .map_err(|e| format!("safetensors: header json: {e}"))?;
    let mut entries = Vec::new();
    for (name, meta) in header
        .as_object()
        .ok_or("safetensors: header is not an object")?
    {
        if name == "__metadata__" {
            continue;
        }
        match meta["dtype"].as_str() {
            Some("F32") => {}
            other => {
                return Err(format!(
                    "tensor {name}: the mapped loader needs F32, got {other:?}"
                ))
            }
        }
        let off = |i: usize| {
            meta["data_offsets"][i]
                .as_u64()
                .and_then(|v| usize::try_from(v).ok())
                .and_then(|v| base.checked_add(v))
                .ok_or_else(|| format!("tensor {name}: bad data_offsets"))
        };
        let (a, b) = (off(0)?, off(1)?);
        if a > b || b > bytes.len() {
            return Err(format!(
                "tensor {name}: data range {a}..{b} is outside the {}-byte file",
                bytes.len()
            ));
        }
        if (b - a) % 4 != 0 {
            return Err(format!(
                "tensor {name}: data length {} is not a multiple of 4",
                b - a
            ));
        }
        let count = (b - a) / 4;
        let shape = meta["shape"]
            .as_array()
            .ok_or_else(|| format!("tensor {name}: shape missing"))?;
        let mut product = 1usize;
        for d in shape {
            let d = d
                .as_u64()
                .and_then(|d| usize::try_from(d).ok())
                .ok_or_else(|| format!("tensor {name}: bad shape"))?;
            product = product
                .checked_mul(d)
                .ok_or_else(|| format!("tensor {name}: shape overflows"))?;
        }
        if product != count {
            return Err(format!(
                "tensor {name}: shape holds {product} values, the data holds {count}"
            ));
        }
        entries.push((name.clone(), a, count));
    }
    Ok(entries)
}

impl Tensors {
    fn open_mmap(path: &Path) -> Result<Tensors, String> {
        let file = fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        // The file is opened read-only and mapped as a read-only `Mmap`, so this process never
        // writes through it. The checkpoint is a content-addressed, hash-pinned file that the
        // product never rewrites while mapped; a file truncated by another process while mapped
        // would fault on access, which is the standard `mmap` contract and why the product maps
        // only files it has verified and owns.
        // SAFETY: read-only mapping of a file this process does not modify while it is mapped.
        let mapped = unsafe { memmap2::Mmap::map(&file) };
        let map = mapped.map_err(|e| format!("{}: {e}", path.display()))?;
        let mut slots = HashMap::new();
        for (name, a, n) in parse_f32_header(&map)? {
            if (map.as_ptr() as usize).wrapping_add(a) % 4 != 0 {
                return Err(format!("tensor {name}: data is not 4-byte aligned"));
            }
            slots.insert(name, Slot::Mapped(a, n));
        }
        Ok(Tensors {
            map: Some(map),
            slots,
            dtype: "F32 (mmap)".into(),
        })
    }

    fn open_copy(path: &Path) -> Result<Tensors, String> {
        let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let (w, dtype) = crate::safetensors::load_bytes(&bytes)?;
        drop(bytes);
        let slots = w
            .into_iter()
            .map(|(k, t)| (k, Slot::Owned(t.data)))
            .collect();
        Ok(Tensors {
            map: None,
            slots,
            dtype: format!("{dtype} (decoded copy)"),
        })
    }

    /// The element count of a tensor, or `None` when it is absent.
    fn len_of(&self, name: &str) -> Option<usize> {
        self.slots.get(name).map(|s| match s {
            Slot::Owned(v) => v.len(),
            Slot::Mapped(_, n) => *n,
        })
    }

    fn get(&self, name: &str) -> Result<&[f32], String> {
        match self.slots.get(name) {
            None => Err(format!("tensor {name}: missing")),
            Some(Slot::Owned(v)) => Ok(v),
            Some(Slot::Mapped(a, n)) => {
                let map = self
                    .map
                    .as_ref()
                    .ok_or_else(|| format!("tensor {name}: the mapping is gone"))?;
                let end = n
                    .checked_mul(4)
                    .and_then(|len| a.checked_add(len))
                    .ok_or_else(|| format!("tensor {name}: range overflows"))?;
                let bytes = map
                    .get(*a..end)
                    .ok_or_else(|| format!("tensor {name}: range is outside the mapping"))?;
                // `align_to::<f32>` only requires that every bit pattern of the source bytes be a
                // valid `f32`, which holds (NaN and infinity are values, not invalid states). The
                // prefix and suffix are checked empty below, so the view is exactly the tensor's
                // `n` values; its lifetime is that of the mapping, which `self` owns.
                // SAFETY: every bit pattern is a valid `f32`; alignment is checked just below.
                let (head, mid, tail) = unsafe { bytes.align_to::<f32>() };
                if !head.is_empty() || !tail.is_empty() {
                    return Err(format!("tensor {name}: data is not 4-byte aligned"));
                }
                Ok(mid)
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
    /// The packed GEMM as `Y^T = W X^T`, so the stored weights are operand A. No copy,
    /// but A is re-packed on every call.
    Gemm,
    /// The GEMM over weights packed once at load (`PrepackedB`): an owned packed copy.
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
    fn new(
        w: &Tensors,
        kernel: Kernel,
        prefix: &str,
        row0: usize,
        out: usize,
        inp: usize,
    ) -> Result<Lin, String> {
        let mut lin = Lin {
            weight: format!("{prefix}.weight"),
            bias: format!("{prefix}.bias"),
            row0,
            out,
            inp,
            packed: None,
        };
        if kernel == Kernel::Prepacked {
            let (weights, _) = lin.rows(w)?;
            let mut wt = vec![0.0f32; weights.len()];
            for o in 0..out {
                for i in 0..inp {
                    wt[i * out + o] = weights[o * inp + i];
                }
            }
            lin.packed = Some(PrepackedB::pack(&wt, inp, out));
        } else {
            lin.rows(w)?;
        }
        Ok(lin)
    }

    /// This projection's rows of the weight matrix and of the bias, range-checked.
    fn rows<'a>(&self, w: &'a Tensors) -> Result<(&'a [f32], &'a [f32]), String> {
        let span = |t: &str, width: usize| -> Option<&'a [f32]> {
            let lo = self.row0.checked_mul(width)?;
            let hi = self.row0.checked_add(self.out)?.checked_mul(width)?;
            w.get(t).ok()?.get(lo..hi)
        };
        let weights = span(&self.weight, self.inp).ok_or_else(|| {
            format!(
                "tensor {}: rows {}..{} are out of range",
                self.weight,
                self.row0,
                self.row0 + self.out
            )
        })?;
        let bias = span(&self.bias, 1).ok_or_else(|| {
            format!(
                "tensor {}: rows {}..{} are out of range",
                self.bias,
                self.row0,
                self.row0 + self.out
            )
        })?;
        Ok((weights, bias))
    }

    fn apply(
        &self,
        w: &Tensors,
        kernel: Kernel,
        x: &[f32],
        rows: usize,
    ) -> Result<Vec<f32>, String> {
        let (out, inp) = (self.out, self.inp);
        if rows.checked_mul(inp) != Some(x.len()) {
            return Err(format!(
                "{}: input holds {} values, expected {rows} x {inp}",
                self.weight,
                x.len()
            ));
        }
        let (wm, b) = self.rows(w)?;
        let mut y = vec![0.0f32; rows * out];
        match kernel {
            Kernel::Prepacked => {
                let packed = self.packed.as_ref().ok_or_else(|| {
                    format!("{}: not packed for the prepacked kernel", self.weight)
                })?;
                gemm_blis_with_prepacked_b(rows, out, inp, x, packed, &mut y, None)
                    .map_err(|e| format!("{}: gemm: {e}", self.weight))?;
                for r in 0..rows {
                    for o in 0..out {
                        y[r * out + o] += b[o];
                    }
                }
            }
            Kernel::Dot => {
                for o in 0..out {
                    let wr = &wm[o * inp..(o + 1) * inp];
                    for r in 0..rows {
                        y[r * out + o] = crate::bolt::dot8(&x[r * inp..(r + 1) * inp], wr) + b[o];
                    }
                }
            }
            Kernel::Gemm => {
                let mut xt = vec![0.0f32; inp * rows];
                for r in 0..rows {
                    for i in 0..inp {
                        xt[i * rows + r] = x[r * inp + i];
                    }
                }
                let mut c = vec![0.0f32; out * rows];
                gemm_blis(out, rows, inp, wm, &xt, &mut c, None)
                    .map_err(|e| format!("{}: gemm: {e}", self.weight))?;
                for r in 0..rows {
                    for o in 0..out {
                        y[r * out + o] = c[o * rows + r] + b[o];
                    }
                }
            }
        }
        Ok(y)
    }
}

/// `x / sqrt(mean(x^2) + 1e-8) * scale`, row by row (upstream `RMSNorm`).
fn rms_norm(x: &[f32], d: usize, scale: &[f32]) -> Vec<f32> {
    let mut y = vec![0.0f32; x.len()];
    for (xr, yr) in x.chunks_exact(d).zip(y.chunks_exact_mut(d)) {
        let ms = xr.iter().map(|v| v * v).sum::<f32>() / count_f32(d);
        let inv = 1.0 / (ms + 1e-8).sqrt();
        for ((yv, xv), s) in yr.iter_mut().zip(xr).zip(scale) {
            *yv = xv * inv * s;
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
    w: Tensors,
    enc_hidden: Lin,
    enc_out: Lin,
    enc_res: Lin,
    layers: Vec<Layer>,
    dec_hidden: Lin,
    dec_out: Lin,
    dec_res: Lin,
}

// `Model` crosses threads in the product (one model behind a shared handle). Its parts are an
// `Mmap`, a `HashMap`, `Vec`s and `PrepackedB` (a `Vec<f32>` and sizes), all `Send + Sync`, so the
// auto traits hold and no manual implementation is needed. This line fails to compile if a future
// field breaks that.
const fn assert_send_sync<T: Send + Sync>() {}
const _: () = assert_send_sync::<Model>();

/// Wall-clock per stage of one `predict`, in milliseconds.
#[derive(Debug, Default, Clone)]
pub struct Stages {
    pub scale_embed: f64,
    pub attention: f64,
    pub mlp: f64,
    pub decode: f64,
}

impl Model {
    /// Every tensor this port reads, with its exact element count, for `cfg`. [`Model::load`]
    /// validates a checkpoint against this one list, and a test that needs a loadable checkpoint
    /// writes its tensors from it. The config domain and every product are checked first, so an
    /// out-of-domain config or dimensions that overflow `usize` are an `Err`, never a wrapped count.
    pub fn expected_tensors(cfg: &Config) -> Result<Vec<(String, usize)>, String> {
        cfg.validate()?;
        let mul = |a: usize, b: usize| {
            a.checked_mul(b)
                .ok_or_else(|| String::from("config: dimensions overflow"))
        };
        let (e, m, ps, q) = (
            cfg.embed_dim,
            cfg.mlp_hidden_dim,
            cfg.patch_size,
            cfg.quantile_levels.len(),
        );
        let d = e / cfg.num_heads;
        let (e2, e3) = (mul(e, e)?, mul(e, 3)?);
        let (ps3, psq) = (mul(ps, 3)?, mul(ps, q)?);
        let (m2, e_ps3, e_psq) = (mul(m, 2)?, mul(e, ps3)?, mul(e, psq)?);
        let mut t: Vec<(String, usize)> = Vec::new();
        let mut add = |name: &str, n: usize| t.push((name.to_string(), n));
        for (p, weight_n) in [
            ("patch_encoder.projection.mlp.hidden_layer", e_ps3),
            ("patch_encoder.projection.mlp.output_layer", e2),
            ("patch_encoder.projection.residual_layer", e_ps3),
        ] {
            add(&format!("{p}.weight"), weight_n);
            add(&format!("{p}.bias"), e);
        }
        add("patch_encoder.type_embeddings.weight", e3);
        for l in 0..cfg.num_layers {
            let p = format!("transformer.layers.{l}");
            let a = format!("{p}.attention_block.attention");
            add(&format!("{p}.attention_block.norm.scale"), e);
            if !cfg.is_group(l) {
                add(&format!("{a}.q_norm.scale"), d);
                add(&format!("{a}.k_norm.scale"), d);
            }
            add(&format!("{a}.wQKV.weight"), mul(e3, e)?);
            add(&format!("{a}.wQKV.bias"), e3);
            add(&format!("{a}.wO.weight"), e2);
            add(&format!("{a}.wO.bias"), e);
            add(&format!("{p}.norm.scale"), e);
            add(&format!("{p}.mlp.0.weight"), mul(m2, e)?);
            add(&format!("{p}.mlp.0.bias"), m2);
            add(&format!("{p}.mlp.2.weight"), mul(e, m)?);
            add(&format!("{p}.mlp.2.bias"), e);
        }
        add("transformer.out_norm.scale", e);
        add("decoder.mlp.hidden_layer.weight", e2);
        add("decoder.mlp.hidden_layer.bias", e);
        add("decoder.mlp.output_layer.weight", e_psq);
        add("decoder.mlp.output_layer.bias", psq);
        add("decoder.residual_layer.weight", e_psq);
        add("decoder.residual_layer.bias", psq);
        Ok(t)
    }

    /// Load `config.json` and `model.safetensors` from `dir`. `mmap` maps the (F32) checkpoint
    /// read-only; otherwise it is decoded into owned buffers (F32, F16 or BF16).
    ///
    /// Everything that can be wrong with the files is judged here, before any forward pass:
    /// the config domain, the safetensors header, and every tensor's name and element count.
    pub fn load(dir: &Path, kernel: Kernel, mmap: bool) -> Result<Model, String> {
        let cfg_path = dir.join("config.json");
        let cfg_bytes = fs::read(&cfg_path).map_err(|e| format!("{}: {e}", cfg_path.display()))?;
        let cfg = Config::from_json(
            &serde_json::from_slice(&cfg_bytes)
                .map_err(|e| format!("{}: {e}", cfg_path.display()))?,
        )?;
        let expected = Model::expected_tensors(&cfg)?;
        let st = dir.join("model.safetensors");
        let w = if mmap {
            Tensors::open_mmap(&st)?
        } else {
            Tensors::open_copy(&st)?
        };
        for (name, n) in &expected {
            match w.len_of(name) {
                None => return Err(format!("tensor {name}: missing")),
                Some(found) if found != *n => {
                    return Err(format!(
                        "tensor {name}: expected {n} elements, found {found}"
                    ))
                }
                Some(_) => {}
            }
        }
        let (e, m, ps, q) = (
            cfg.embed_dim,
            cfg.mlp_hidden_dim,
            cfg.patch_size,
            cfg.quantile_levels.len(),
        );
        let lin = |p: &str, row0, out, inp| Lin::new(&w, kernel, p, row0, out, inp);
        let mut layers = Vec::with_capacity(cfg.num_layers);
        for l in 0..cfg.num_layers {
            let p = format!("transformer.layers.{l}");
            let a = format!("{p}.attention_block.attention");
            let group = cfg.is_group(l);
            layers.push(Layer {
                group,
                attn_norm: format!("{p}.attention_block.norm.scale"),
                q_norm: format!("{a}.q_norm.scale"),
                k_norm: format!("{a}.k_norm.scale"),
                qkv: if group {
                    lin(&format!("{a}.wQKV"), 2 * e, e, e)?
                } else {
                    lin(&format!("{a}.wQKV"), 0, 3 * e, e)?
                },
                w_o: lin(&format!("{a}.wO"), 0, e, e)?,
                mlp_norm: format!("{p}.norm.scale"),
                mlp0: lin(&format!("{p}.mlp.0"), 0, 2 * m, e)?,
                mlp2: lin(&format!("{p}.mlp.2"), 0, e, m)?,
            });
        }
        let model = Model {
            enc_hidden: lin("patch_encoder.projection.mlp.hidden_layer", 0, e, 3 * ps)?,
            enc_out: lin("patch_encoder.projection.mlp.output_layer", 0, e, e)?,
            enc_res: lin("patch_encoder.projection.residual_layer", 0, e, 3 * ps)?,
            dec_hidden: lin("decoder.mlp.hidden_layer", 0, e, e)?,
            dec_out: lin("decoder.mlp.output_layer", 0, ps * q, e)?,
            dec_res: lin("decoder.residual_layer", 0, ps * q, e)?,
            layers,
            kernel,
            cfg,
            w,
        };
        Ok(model)
    }

    #[must_use]
    pub fn dtype(&self) -> &str {
        &self.w.dtype
    }

    /// Bytes held by the packed weight copies (`Kernel::Prepacked` only).
    #[must_use]
    pub fn packed_bytes(&self) -> usize {
        let one = |l: &Lin| l.packed.as_ref().map_or(0, PrepackedB::memory_bytes);
        let fixed = [
            &self.enc_hidden,
            &self.enc_out,
            &self.enc_res,
            &self.dec_hidden,
            &self.dec_out,
            &self.dec_res,
        ];
        fixed.iter().map(|l| one(l)).sum::<usize>()
            + self
                .layers
                .iter()
                .map(|l| one(&l.qkv) + one(&l.w_o) + one(&l.mlp0) + one(&l.mlp2))
                .sum::<usize>()
    }

    fn lin(&self, l: &Lin, x: &[f32], rows: usize) -> Result<Vec<f32>, String> {
        l.apply(&self.w, self.kernel, x, rows)
    }

    /// Forecast `h` steps after `y` (NaN = missing). Returns `[h][trained quantile levels]`.
    ///
    /// An infinite context value, a horizon outside `1..=MAX_HORIZON` and a forward pass that
    /// produces a non-finite forecast are errors.
    pub fn predict(&self, y: &[f32], h: usize) -> Result<(Vec<Vec<f32>>, Stages), String> {
        let c = &self.cfg;
        let (ps, e, q) = (c.patch_size, c.embed_dim, c.quantile_levels.len());
        if y.is_empty() || h == 0 || h > MAX_HORIZON {
            return Err(format!(
                "context must be non-empty and horizon in 1..={MAX_HORIZON}"
            ));
        }
        if let Some(i) = y.iter().position(|v| v.is_infinite()) {
            return Err(format!("context value {i} is infinite"));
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
            let x = if valid { values[t] } else { 0.0_f32 }; // a missing, padded or withheld cell adds nothing to the sums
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
            let sd = if c.eps_std_clamp {
                var.sqrt().max(c.eps)
            } else {
                (var + c.eps).sqrt()
            };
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
            x0[p * 3 * ps + ps + i] = count_f32(i) / count_f32(ps);
            x0[p * 3 * ps + 2 * ps + i] = if no_value { 0.0 } else { 1.0 };
        }
        // A patch takes part in attention unless every step in it is padding.
        let live: Vec<bool> = (0..patches)
            .map(|p| mask[p * ps..(p + 1) * ps].iter().any(|m| *m != PAD))
            .collect();

        let mut hid = self.lin(&self.enc_hidden, &x0, patches)?;
        relu(&mut hid);
        let mut x = self.lin(&self.enc_out, &hid, patches)?;
        add_into(&mut x, &self.lin(&self.enc_res, &x0, patches)?);
        // Type embedding: every row is the target (type 0); a fully padded patch clamps to 0 too.
        let type0 = self
            .w
            .get("patch_encoder.type_embeddings.weight")?
            .get(..e)
            .ok_or("patch_encoder.type_embeddings.weight: shorter than embed_dim")?;
        for row in x.chunks_exact_mut(e) {
            add_into(row, type0);
        }
        st.scale_embed = t0.elapsed().as_secs_f64() * 1e3;

        let rope = Rope::new(patches, e / c.num_heads, c.xpos_halves);
        for layer in &self.layers {
            let t = std::time::Instant::now();
            let normed = rms_norm(&x, e, self.w.get(&layer.attn_norm)?);
            let mixed = if layer.group {
                // One variate per group: softmax over a single key is 1, so the output is `v`.
                let mut v = self.lin(&layer.qkv, &normed, patches)?;
                for (p, row) in v.chunks_exact_mut(e).enumerate() {
                    if !live[p] {
                        row.fill(0.0);
                    }
                }
                v
            } else {
                let qkv = self.lin(&layer.qkv, &normed, patches)?;
                self.time_attention(
                    &qkv,
                    patches,
                    &live,
                    &rope,
                    self.w.get(&layer.q_norm)?,
                    self.w.get(&layer.k_norm)?,
                )
            };
            add_into(&mut x, &self.lin(&layer.w_o, &mixed, patches)?);
            st.attention += t.elapsed().as_secs_f64() * 1e3;

            let t = std::time::Instant::now();
            let normed = rms_norm(&x, e, self.w.get(&layer.mlp_norm)?);
            let wide = self.lin(&layer.mlp0, &normed, patches)?;
            // SwiGLU, upstream's ordering: the FIRST half is the gate.
            let m = c.mlp_hidden_dim;
            let mut gated = vec![0.0f32; patches * m];
            for p in 0..patches {
                let (gate, val) = wide[p * 2 * m..(p + 1) * 2 * m].split_at(m);
                for i in 0..m {
                    gated[p * m + i] = gate[i] / (1.0 + (-gate[i]).exp()) * val[i];
                }
            }
            add_into(&mut x, &self.lin(&layer.mlp2, &gated, patches)?);
            st.mlp += t.elapsed().as_secs_f64() * 1e3;
        }

        // Decode only the patch positions the forecast reads: position i predicts patch i + 1.
        let t = std::time::Instant::now();
        let (first, n_out) = (cp - 1, fw / ps);
        let rows = x
            .get(first * e..(first + n_out) * e)
            .ok_or("decode window is outside the sequence")?;
        let tail = rms_norm(rows, e, self.w.get("transformer.out_norm.scale")?);
        let mut hid = self.lin(&self.dec_hidden, &tail, n_out)?;
        relu(&mut hid);
        let mut raw = self.lin(&self.dec_out, &hid, n_out)?;
        add_into(&mut raw, &self.lin(&self.dec_res, &tail, n_out)?);
        let mut out = Vec::with_capacity(h);
        for step in 0..h {
            let (p, i) = (step / ps, step % ps);
            let cell = &raw[(p * ps + i) * q..(p * ps + i + 1) * q];
            // Stats at the last step of the patch that produced this prediction.
            let at = (first + p + 1) * ps - 1;
            let mut acc = cell[0];
            let mut row = Vec::with_capacity(q);
            for (k, &raw_k) in cell.iter().enumerate() {
                if k > 0 {
                    // softplus, torch's threshold of 20
                    acc += if raw_k > 20.0 {
                        raw_k
                    } else {
                        raw_k.exp().ln_1p()
                    };
                }
                let v = if c.use_arcsinh { acc.sinh() } else { acc } * scale[at] + loc[at];
                if !v.is_finite() {
                    return Err(format!("non-finite output at step {step}, quantile index {k}: the forward pass produced {v}"));
                }
                row.push(v);
            }
            out.push(row);
        }
        st.decode = t.elapsed().as_secs_f64() * 1e3;
        Ok((out, st))
    }

    /// Causal self-attention over patches with per-head RMSNorm on q and k, then xPos rotary.
    fn time_attention(
        &self,
        qkv: &[f32],
        patches: usize,
        live: &[bool],
        rope: &Rope,
        qs: &[f32],
        ks: &[f32],
    ) -> Vec<f32> {
        let (e, heads) = (self.cfg.embed_dim, self.cfg.num_heads);
        let d = e / heads;
        let inv_sqrt_d = 1.0 / count_f32(d).sqrt();
        let mut out = vec![0.0f32; patches * e];
        let (mut q, mut k) = (vec![0.0f32; patches * d], vec![0.0f32; patches * d]);
        let mut probs = vec![0.0f32; patches];
        for hd in 0..heads {
            for p in 0..patches {
                let row = &qkv[p * 3 * e..(p + 1) * 3 * e];
                rope.rotate(
                    &rms_norm(&row[hd * d..(hd + 1) * d], d, qs),
                    p,
                    false,
                    &mut q[p * d..(p + 1) * d],
                );
                rope.rotate(
                    &rms_norm(&row[e + hd * d..e + (hd + 1) * d], d, ks),
                    p,
                    true,
                    &mut k[p * d..(p + 1) * d],
                );
            }
            for i in 0..patches {
                if !live[i] {
                    continue;
                }
                let qi = &q[i * d..(i + 1) * d];
                let mut peak = f32::NEG_INFINITY;
                for j in 0..=i {
                    probs[j] = if live[j] {
                        qi.iter()
                            .zip(&k[j * d..(j + 1) * d])
                            .map(|(a, b)| a * b)
                            .sum::<f32>()
                            * inv_sqrt_d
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
                    // Exactly zero: a masked or fully underflowed key adds nothing.
                    if a.classify() == std::num::FpCategory::Zero {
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
        let (mut cos, mut sin, mut scale) = (
            vec![0.0; patches * d],
            vec![0.0; patches * d],
            vec![0.0; patches * d],
        );
        // `power = (t - t.max() // 2) / scale_base`
        let centre = count_f32((patches - 1) / 2);
        for p in 0..patches {
            let power = (count_f32(p) - centre) / 512.0;
            for i in 0..half {
                let freq = 1.0 / 10000f32.powf(count_f32(2 * i) / count_f32(d));
                let (s, c) = (count_f32(p) * freq).sin_cos();
                cos[p * d + 2 * i] = c;
                cos[p * d + 2 * i + 1] = c;
                sin[p * d + 2 * i] = s;
                sin[p * d + 2 * i + 1] = s;
                let sc =
                    ((count_f32(2 * i) + 0.4 * count_f32(d)) / (1.4 * count_f32(d))).powf(power);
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
        let (cos, sin, scale) = (
            &self.cos[pos * d..],
            &self.sin[pos * d..],
            &self.scale[pos * d..],
        );
        for i in 0..d / 2 {
            let (a, b) = (t[2 * i], t[2 * i + 1]);
            let (s0, s1) = if key {
                (1.0 / scale[2 * i], 1.0 / scale[2 * i + 1])
            } else {
                (scale[2 * i], scale[2 * i + 1])
            };
            out[2 * i] = a * cos[2 * i] * s0 - b * sin[2 * i] * s0;
            out[2 * i + 1] = b * cos[2 * i + 1] * s1 + a * sin[2 * i + 1] * s1;
        }
    }
}

#[cfg(test)]
mod tests {
    // Test-only numerics and helpers: index casts and a seeded generator.
    #![allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    #![allow(clippy::disallowed_methods)] // serde_json::json! expands to .unwrap(), as in chronos.rs

    use std::path::PathBuf;

    use serde_json::{json, Value};

    use super::*;

    // ---- helpers ----

    /// A scratch directory removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(label: &str) -> Scratch {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static N: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "t0-test-{}-{}-{label}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&dir).expect("create scratch dir");
            Scratch(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// 3 layers with `group_every_n = 3` (two time layers, then one group layer), 5 quantile levels.
    fn tiny_json() -> Value {
        json!({"embed_dim": 8, "num_layers": 3, "num_heads": 2, "mlp_hidden_dim": 8, "patch_size": 4,
               "group_every_n": 3, "quantile_levels": [0.1, 0.25, 0.5, 0.75, 0.9]})
    }

    fn tiny_cfg() -> Config {
        Config::from_json(&tiny_json()).expect("tiny config")
    }

    /// Deterministic tensors for `cfg`: norm scales 1, everything else small and seeded.
    fn tiny_tensors(cfg: &Config) -> Vec<(String, Vec<f32>)> {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((state >> 40) as f32 / 16_777_216.0 - 0.5) * 0.4
        };
        Model::expected_tensors(cfg)
            .expect("expected tensors")
            .into_iter()
            .map(|(name, n)| {
                let data = if name.ends_with(".scale") {
                    vec![1.0; n]
                } else {
                    (0..n).map(|_| next()).collect()
                };
                (name, data)
            })
            .collect()
    }

    fn write_safetensors(path: &Path, tensors: &[(String, Vec<f32>)]) {
        let mut header = serde_json::Map::new();
        let mut at = 0usize;
        for (name, data) in tensors {
            let end = at + data.len() * 4;
            header.insert(
                name.clone(),
                json!({"dtype": "F32", "shape": [data.len()], "data_offsets": [at, end]}),
            );
            at = end;
        }
        let mut h = serde_json::to_vec(&Value::Object(header)).expect("header json");
        while (8 + h.len()) % 8 != 0 {
            h.push(b' ');
        }
        let mut bytes = (h.len() as u64).to_le_bytes().to_vec();
        bytes.extend_from_slice(&h);
        for (_, data) in tensors {
            for v in data {
                bytes.extend_from_slice(&v.to_le_bytes());
            }
        }
        fs::write(path, bytes).expect("write safetensors");
    }

    fn write_dir(dir: &Path, cfg: &Value, tensors: &[(String, Vec<f32>)]) {
        fs::write(
            dir.join("config.json"),
            serde_json::to_vec(cfg).expect("config json"),
        )
        .expect("write config");
        write_safetensors(&dir.join("model.safetensors"), tensors);
    }

    fn load_err(dir: &Path) -> String {
        match Model::load(dir, Kernel::Dot, true) {
            Ok(_) => String::from("<loaded>"),
            Err(e) => e,
        }
    }

    fn tiny_model(kernel: Kernel, mmap: bool) -> (Scratch, Model) {
        let s = Scratch::new("tiny");
        write_dir(&s.0, &tiny_json(), &tiny_tensors(&tiny_cfg()));
        let m = Model::load(&s.0, kernel, mmap).expect("tiny checkpoint loads");
        (s, m)
    }

    fn series(n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| 50.0 + 10.0 * ((i % 7) as f32 - 3.0) + 0.1 * i as f32)
            .collect()
    }

    // ---- configs ----

    #[test]
    fn config_alpha_older_file_takes_upstream_defaults() {
        let alpha = json!({"dropout": 0.1, "embed_dim": 512, "group_every_n": 3, "mlp_hidden_dim": 2048, "num_heads": 8,
                           "num_layers": 24, "patch_size": 32, "quantile_levels": [0.1, 0.25, 0.5, 0.75, 0.9],
                           "scaler_use_arcsinh": true});
        let c = Config::from_json(&alpha).expect("alpha config");
        assert!((c.eps - 0.1).abs() < f32::EPSILON);
        assert!(!c.eps_std_clamp, "variance offset");
        assert!(!c.xpos_halves, "interleaved");
        assert!(c.zero_no_value);
        assert_eq!(c.quantile_levels.len(), 5);
        c.validate().expect("alpha is inside the domain");
    }

    #[test]
    fn config_gamma_explicit_values() {
        let levels: Vec<f64> = (1..=21).map(|i| f64::from(i) / 22.0).collect();
        let gamma = json!({"dtype": null, "embed_dim": 1024, "group_every_n": 3, "mlp_hidden_dim": 2048, "num_heads": 8,
                           "num_layers": 24, "patch_size": 32, "quantile_levels": levels, "scaler_eps": 0.01,
                           "scaler_eps_mode": "std_clamp", "scaler_use_arcsinh": true, "scaler_zero_no_value": false,
                           "xpos_scale_layout": "halves"});
        let c = Config::from_json(&gamma).expect("gamma config");
        assert!((c.eps - 0.01).abs() < f32::EPSILON);
        assert!(c.eps_std_clamp);
        assert!(c.xpos_halves);
        assert!(!c.zero_no_value);
        assert_eq!(c.quantile_levels.len(), 21);
        c.validate().expect("gamma is inside the domain");
    }

    #[test]
    fn config_unknown_scaler_mode_and_layout_are_errors() {
        let mut j = tiny_json();
        j["scaler_eps_mode"] = json!("clip");
        assert!(Config::from_json(&j)
            .expect_err("mode")
            .contains("scaler_eps_mode"));
        let mut j = tiny_json();
        j["xpos_scale_layout"] = json!("blocks");
        assert!(Config::from_json(&j)
            .expect_err("layout")
            .contains("xpos_scale_layout"));
        let mut j = tiny_json();
        j["scaler_eps"] = json!("tiny");
        assert!(Config::from_json(&j)
            .expect_err("eps")
            .contains("scaler_eps has the wrong type"));
    }

    macro_rules! zero_field_is_an_error {
        ($($test:ident: $field:literal,)*) => {$(
            #[test]
            fn $test() {
                let mut j = tiny_json();
                j[$field] = json!(0);
                let s = Scratch::new($field);
                fs::write(s.0.join("config.json"), serde_json::to_vec(&j).expect("json")).expect("write");
                assert_eq!(load_err(&s.0), concat!("config: ", $field, " must be > 0"));
            }
        )*};
    }

    zero_field_is_an_error! {
        config_num_heads_zero_is_an_error: "num_heads",
        config_patch_size_zero_is_an_error: "patch_size",
        config_embed_dim_zero_is_an_error: "embed_dim",
        config_mlp_hidden_dim_zero_is_an_error: "mlp_hidden_dim",
        config_num_layers_zero_is_an_error: "num_layers",
        config_group_every_n_zero_is_an_error: "group_every_n",
    }

    #[test]
    fn config_empty_quantile_list_is_an_error() {
        let mut c = tiny_cfg();
        c.quantile_levels.clear();
        assert_eq!(
            Model::expected_tensors(&c).expect_err("empty"),
            "config: quantile_levels must not be empty"
        );
    }

    #[test]
    fn config_unordered_or_out_of_range_quantiles_are_errors() {
        for levels in [
            vec![0.5, 0.1],
            vec![0.1, 0.1],
            vec![0.0, 0.5],
            vec![0.5, 1.0],
            vec![0.5, f64::NAN],
            vec![-0.1, 0.5],
        ] {
            let mut c = tiny_cfg();
            c.quantile_levels = levels.clone();
            let e = Model::expected_tensors(&c).expect_err("levels");
            assert!(
                e.contains("strictly increasing inside (0, 1)"),
                "{levels:?}: {e}"
            );
        }
    }

    #[test]
    fn config_embed_dim_not_divisible_by_heads_is_an_error() {
        let mut c = tiny_cfg();
        c.embed_dim = 9;
        assert_eq!(
            Model::expected_tensors(&c).expect_err("divisible"),
            "config: embed_dim must be divisible by num_heads"
        );
        let mut c = tiny_cfg();
        c.embed_dim = 6; // 6 / 2 heads = head dimension 3, which xPos cannot rotate in pairs
        assert!(Model::expected_tensors(&c)
            .expect_err("even")
            .contains("head dimension"));
        let mut c = tiny_cfg();
        c.num_layers = 4; // not a multiple of group_every_n = 3
        assert!(Model::expected_tensors(&c)
            .expect_err("layers")
            .contains("multiple of group_every_n"));
    }

    #[test]
    fn config_dimension_product_overflow_is_an_error() {
        let mut c = tiny_cfg();
        c.embed_dim = usize::MAX / 2 + 2; // divisible by 2 heads once rounded down to a multiple of 4, and e * e overflows
        c.embed_dim -= c.embed_dim % 4;
        assert_eq!(
            Model::expected_tensors(&c).expect_err("overflow"),
            "config: dimensions overflow"
        );
        let mut c = tiny_cfg();
        c.patch_size = usize::MAX / 2;
        assert_eq!(
            Model::expected_tensors(&c).expect_err("overflow"),
            "config: dimensions overflow"
        );
        let mut c = tiny_cfg();
        c.num_layers = 3 * 1_000_000;
        assert!(Model::expected_tensors(&c)
            .expect_err("layers")
            .contains("num_layers must be <="));
    }

    // ---- tensors ----

    #[test]
    fn expected_tensors_names_every_tensor_once_and_load_checks_it() {
        let cfg = tiny_cfg();
        let list = Model::expected_tensors(&cfg).expect("list");
        let names: std::collections::HashSet<_> = list.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names.len(), list.len(), "no tensor is listed twice");
        // 3 encoder projections x2, type embedding, 3 layers x (norm, wQKV x2, wO x2, mlp norm, mlp x4)
        // plus q/k norms on the two time layers, out_norm, 3 decoder projections x2.
        assert_eq!(list.len(), 6 + 1 + 3 * 10 + 2 * 2 + 1 + 6);
        assert!(names.contains("transformer.layers.0.attention_block.attention.q_norm.scale"));
        assert!(
            !names.contains("transformer.layers.2.attention_block.attention.q_norm.scale"),
            "group layers read no q_norm"
        );
        let (_s, m) = tiny_model(Kernel::Dot, true);
        for (name, n) in &list {
            assert_eq!(m.w.len_of(name), Some(*n), "{name}");
        }
    }

    #[test]
    fn load_missing_tensor_is_an_error() {
        let cfg = tiny_cfg();
        let mut tensors = tiny_tensors(&cfg);
        tensors.retain(|(n, _)| n != "transformer.layers.1.mlp.2.weight");
        let s = Scratch::new("missing");
        write_dir(&s.0, &tiny_json(), &tensors);
        assert_eq!(
            load_err(&s.0),
            "tensor transformer.layers.1.mlp.2.weight: missing"
        );
    }

    #[test]
    fn load_wrong_length_tensor_is_an_error() {
        let cfg = tiny_cfg();
        let mut tensors = tiny_tensors(&cfg);
        let t = tensors
            .iter_mut()
            .find(|(n, _)| n == "decoder.residual_layer.bias")
            .expect("bias");
        t.1.push(0.0);
        let s = Scratch::new("length");
        write_dir(&s.0, &tiny_json(), &tensors);
        assert_eq!(
            load_err(&s.0),
            "tensor decoder.residual_layer.bias: expected 20 elements, found 21"
        );
    }

    #[test]
    fn load_missing_files_are_errors() {
        let s = Scratch::new("nofiles");
        assert!(load_err(&s.0).contains("config.json"));
        fs::write(
            s.0.join("config.json"),
            serde_json::to_vec(&tiny_json()).expect("json"),
        )
        .expect("write");
        assert!(load_err(&s.0).contains("model.safetensors"));
    }

    // ---- malformed safetensors ----

    fn load_malformed(label: &str, bytes: &[u8], mmap: bool) -> String {
        let s = Scratch::new(label);
        fs::write(
            s.0.join("config.json"),
            serde_json::to_vec(&tiny_json()).expect("json"),
        )
        .expect("write");
        fs::write(s.0.join("model.safetensors"), bytes).expect("write");
        match Model::load(&s.0, Kernel::Dot, mmap) {
            Ok(_) => String::from("<loaded>"),
            Err(e) => e,
        }
    }

    fn with_header(header: &str, data: &[u8]) -> Vec<u8> {
        let mut b = (header.len() as u64).to_le_bytes().to_vec();
        b.extend_from_slice(header.as_bytes());
        b.extend_from_slice(data);
        b
    }

    #[test]
    fn malformed_zero_length_file_is_an_error() {
        for mmap in [true, false] {
            assert_ne!(load_malformed("zero", b"", mmap), "<loaded>");
        }
        assert_ne!(load_malformed("seven", &[0u8; 7], true), "<loaded>");
    }

    #[test]
    fn malformed_header_length_beyond_the_file_is_an_error() {
        let mut bytes = 1000u64.to_le_bytes().to_vec();
        bytes.extend_from_slice(b"{}");
        assert!(load_malformed("beyond", &bytes, true).contains("truncated header"));
        assert!(load_malformed("beyond-copy", &bytes, false).contains("truncated header"));
    }

    #[test]
    fn malformed_header_length_overflow_is_an_error() {
        let bytes = u64::MAX.to_le_bytes().to_vec();
        for mmap in [true, false] {
            let e = load_malformed("overflow", &bytes, mmap);
            assert!(e.contains("overflows") || e.contains("truncated"), "{e}");
        }
    }

    #[test]
    fn malformed_header_that_is_not_json_is_an_error() {
        for mmap in [true, false] {
            let e = load_malformed("notjson", &with_header("not json", b""), mmap);
            assert!(e.contains("json"), "{e}");
        }
    }

    #[test]
    fn malformed_tensor_offset_past_the_end_is_an_error() {
        let h =
            r#"{"transformer.out_norm.scale":{"dtype":"F32","shape":[8],"data_offsets":[0,32]}}"#;
        let e = load_malformed("offset", &with_header(h, &[0u8; 4]), true);
        assert!(e.contains("outside"), "{e}");
        let h = r#"{"a":{"dtype":"F32","shape":[1],"data_offsets":[8,4]}}"#;
        assert!(load_malformed("reversed", &with_header(h, &[0u8; 16]), true).contains("outside"));
        let h = r#"{"a":{"dtype":"F32","shape":[1],"data_offsets":[0,18446744073709551615]}}"#;
        assert!(
            load_malformed("huge", &with_header(h, &[0u8; 16]), true).contains("bad data_offsets")
        );
        let h = r#"{"a":{"dtype":"F32","shape":[1]}}"#;
        assert!(
            load_malformed("nooffsets", &with_header(h, &[0u8; 16]), true)
                .contains("bad data_offsets")
        );
    }

    #[test]
    fn malformed_unsupported_dtype_is_an_error() {
        let h = r#"{"a":{"dtype":"I64","shape":[1],"data_offsets":[0,8]}}"#;
        let e = load_malformed("dtype", &with_header(h, &[0u8; 8]), true);
        assert!(e.contains("needs F32"), "{e}");
        assert_ne!(
            load_malformed("dtype-copy", &with_header(h, &[0u8; 8]), false),
            "<loaded>"
        );
    }

    #[test]
    fn malformed_shape_that_disagrees_with_the_data_is_an_error() {
        let h = r#"{"a":{"dtype":"F32","shape":[3],"data_offsets":[0,8]}}"#;
        assert!(load_malformed("shape", &with_header(h, &[0u8; 8]), true)
            .contains("shape holds 3 values"));
        let h = r#"{"a":{"dtype":"F32","shape":[18446744073709551615,2],"data_offsets":[0,8]}}"#;
        assert!(
            load_malformed("shape-overflow", &with_header(h, &[0u8; 8]), true)
                .contains("overflows")
        );
    }

    // ---- the model ----

    #[test]
    fn tiny_checkpoint_loads_and_predicts_finite_ordered_rows() {
        let (_s, m) = tiny_model(Kernel::Prepacked, true);
        let (rows, _) = m.predict(&series(10), 6).expect("predict");
        assert_eq!(rows.len(), 6);
        for r in &rows {
            assert_eq!(r.len(), 5);
            assert!(r.iter().all(|v| v.is_finite()), "{r:?}");
            assert!(
                r.windows(2).all(|w| w[0] <= w[1]),
                "quantiles must not decrease: {r:?}"
            );
        }
        // missing values and a horizon past one patch
        let mut y = series(40);
        y[5] = f32::NAN;
        y[39] = f32::NAN;
        let (rows, _) = m.predict(&y, 9).expect("predict with gaps");
        assert_eq!(rows.len(), 9);
        assert!(rows.iter().flatten().all(|v| v.is_finite()));
    }

    #[test]
    fn kernels_and_loaders_agree_on_the_tiny_checkpoint() {
        let y = series(37);
        let (_a, base) = tiny_model(Kernel::Dot, true);
        let want = base.predict(&y, 7).expect("dot").0;
        for (kernel, mmap) in [
            (Kernel::Gemm, true),
            (Kernel::Prepacked, true),
            (Kernel::Dot, false),
            (Kernel::Prepacked, false),
        ] {
            let (_s, m) = tiny_model(kernel, mmap);
            let got = m.predict(&y, 7).expect("predict").0;
            for (g, w) in got.iter().flatten().zip(want.iter().flatten()) {
                assert!(
                    (g - w).abs() <= 1e-3 * w.abs().max(1.0),
                    "{kernel:?} mmap={mmap}: {g} vs {w}"
                );
            }
        }
    }

    #[test]
    fn predict_refuses_bad_horizons_and_infinite_context() {
        let (_s, m) = tiny_model(Kernel::Dot, true);
        assert!(m.predict(&[], 4).is_err());
        assert!(m.predict(&series(10), 0).is_err());
        assert!(m.predict(&series(10), MAX_HORIZON + 1).is_err());
        let mut y = series(10);
        y[3] = f32::INFINITY;
        assert!(m.predict(&y, 4).expect_err("infinite").contains("infinite"));
    }

    #[test]
    fn non_finite_output_is_an_error_not_a_zero() {
        let cfg = tiny_cfg();
        let mut tensors = tiny_tensors(&cfg);
        let t = tensors
            .iter_mut()
            .find(|(n, _)| n == "decoder.residual_layer.bias")
            .expect("bias");
        t.1.fill(1e30); // sinh(1e30) is infinite
        let s = Scratch::new("nonfinite");
        write_dir(&s.0, &tiny_json(), &tensors);
        let m = Model::load(&s.0, Kernel::Dot, true).expect("loads: the weights are valid f32");
        let e = m
            .predict(&series(10), 6)
            .expect_err("a non-finite forecast must be an error");
        assert!(e.starts_with("non-finite output"), "{e}");
    }

    #[test]
    fn model_is_send_and_sync() {
        assert_send_sync::<Model>();
        let (_s, m) = tiny_model(Kernel::Prepacked, true);
        let m = std::sync::Arc::new(m);
        let y = series(20);
        let want = m.predict(&y, 5).expect("predict").0;
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let (m, y) = (std::sync::Arc::clone(&m), y.clone());
                std::thread::spawn(move || m.predict(&y, 5).expect("predict").0)
            })
            .collect();
        for h in handles {
            assert_eq!(
                h.join().expect("thread"),
                want,
                "the same call from another thread gives the same answer"
            );
        }
    }
}
