//! Spike 047: Maia-2 (CSSLab, NeurIPS 2024, MIT) forward pass in Rust.
//!
//! Pipeline (mirrors `maia2/inference.py::preprocessing` + `MAIA2Model.forward`, eval mode):
//! FEN → (mirror if black to move) → 18×8×8 planes → ResNet (conv 18→256, 5 BasicBlocks, conv 256→8,
//! BatchNorm folded into each conv) → 8 tokens of 64 → Linear(64→1024)+LayerNorm + pos → 2 Elo-aware
//! transformer layers (16 heads × 64; the two Elo embeddings, concatenated, are projected and ADDED to
//! every query) → LayerNorm → mean over the 8 tokens → LayerNorm → policy fc_1 (1880) and value head.
pub mod safetensors;

use std::str::FromStr;

pub const VOCAB: &str = include_str!("moves.txt");
const EPS: f32 = 1e-5;
const DIM: usize = 1024;
const HEADS: usize = 16;
const DH: usize = 64;
const TOK: usize = 8;

/// `maia2.utils.map_to_category`: <1100 → 0, 100-wide bands 1100..1999 → 1..9, >=2000 → 10.
pub fn elo_bucket(elo: i32) -> usize {
    if elo < 1100 { 0 } else if elo >= 2000 { 10 } else { ((elo - 1100) / 100 + 1) as usize }
}

/// python-chess `Board.mirror()` on a FEN: flip ranks, swap piece colours, side to move, castling
/// rights and the en-passant rank. Only the first four FEN fields matter to the model.
pub fn mirror_fen(fen: &str) -> Result<String, String> {
    let f: Vec<&str> = fen.split_whitespace().collect();
    if f.len() < 4 { return Err(format!("FEN needs at least 4 fields: {fen}")); }
    let swap = |c: char| if c.is_ascii_uppercase() { c.to_ascii_lowercase() } else { c.to_ascii_uppercase() };
    let ranks: Vec<String> = f[0].split('/').rev().map(|r| r.chars().map(swap).collect()).collect();
    let side = if f[1] == "w" { "b" } else { "w" };
    let castling = if f[2] == "-" { "-".to_string() } else {
        let s: String = f[2].chars().map(swap).collect();
        let mut v: Vec<char> = s.chars().collect();
        v.sort_by_key(|c| "KQkq".find(*c).unwrap_or(9));
        v.into_iter().collect()
    };
    let ep = if f[3] == "-" { "-".to_string() } else {
        let b = f[3].as_bytes();
        format!("{}{}", b[0] as char, (b'1' + b'8' - b[1]) as char)
    };
    let tail = if f.len() >= 6 { format!(" {} {}", f[4], f[5]) } else { " 0 1".into() };
    Ok(format!("{} {} {} {}{}", ranks.join("/"), side, castling, ep, tail))
}

fn mirror_sq(s: &str) -> String { let b = s.as_bytes(); format!("{}{}", b[0] as char, (b'1' + b'8' - b[1]) as char) }
pub fn mirror_move(uci: &str) -> String { format!("{}{}{}", mirror_sq(&uci[..2]), mirror_sq(&uci[2..4]), &uci[4..]) }

/// The position as the model sees it (white to move), its planes and its legal moves (model frame).
pub struct Encoded { pub planes: Vec<f32>, pub legal: Vec<String>, pub black: bool }

/// python-chess `clean_castling_rights` for standard chess: a right survives only if its king is on
/// e1/e8 and its rook on the corner. The `chess` crate refuses such FENs outright (`InvalidBoard`),
/// and pasted game FENs can carry stale rights.
pub fn clean_castling(fen: &str) -> String {
    let f: Vec<&str> = fen.split_whitespace().collect();
    if f.len() < 3 || f[2] == "-" { return fen.to_string(); }
    let mut grid = [[' '; 8]; 8]; // grid[rank 0..8 from rank 8][file]
    for (r, row) in f[0].split('/').enumerate().take(8) {
        let mut c = 0;
        for ch in row.chars() { if let Some(d) = ch.to_digit(10) { c += d as usize; } else if c < 8 { grid[r][c] = ch; c += 1; } }
    }
    let at = |sq: &str| { let b = sq.as_bytes(); grid[(b'8' - b[1]) as usize][(b[0] - b'a') as usize] };
    let keep = |r: char| match r {
        'K' => at("e1") == 'K' && at("h1") == 'R', 'Q' => at("e1") == 'K' && at("a1") == 'R',
        'k' => at("e8") == 'k' && at("h8") == 'r', 'q' => at("e8") == 'k' && at("a8") == 'r', _ => false };
    let rights: String = f[2].chars().filter(|c| keep(*c)).collect();
    let mut out: Vec<String> = f.iter().map(|s| s.to_string()).collect();
    out[2] = if rights.is_empty() { "-".into() } else { rights };
    out.join(" ")
}

pub fn encode(fen: &str) -> Result<Encoded, String> {
    let fen = &clean_castling(fen);
    let side = fen.split_whitespace().nth(1).ok_or("FEN has no side to move")?;
    let black = match side { "w" => false, "b" => true, s => return Err(format!("bad side to move {s}")) };
    let f = if black { mirror_fen(fen)? } else { fen.to_string() };
    let board = chess::Board::from_str(&f).map_err(|e| format!("FEN {f}: {e:?}"))?;
    let mut planes = vec![0f32; 18 * 64];
    use chess::{Color, Piece};
    let kinds = [Piece::Pawn, Piece::Knight, Piece::Bishop, Piece::Rook, Piece::Queen, Piece::King];
    for (i, p) in kinds.iter().enumerate() {
        for (c, off) in [(Color::White, 0), (Color::Black, 6)] {
            for sq in *board.pieces(*p) & *board.color_combined(c) { planes[(i + off) * 64 + sq.to_index()] = 1.0; }
        }
    }
    if board.side_to_move() == Color::White { planes[12 * 64..13 * 64].fill(1.0); }
    let (wr, br) = (board.castle_rights(Color::White), board.castle_rights(Color::Black));
    let rights = [wr.has_kingside(), wr.has_queenside(), br.has_kingside(), br.has_queenside()];
    for (i, r) in rights.iter().enumerate() { if *r { planes[(13 + i) * 64..(14 + i) * 64].fill(1.0); } }
    // python-chess keeps the FEN's en-passant square as given; the `chess` crate drops it unless a
    // capture is legal, so read field 4 of the (mirrored) FEN directly.
    if let Some(ep) = f.split_whitespace().nth(3).filter(|s| *s != "-") {
        let b = ep.as_bytes();
        let sq = (b[1] - b'1') as usize * 8 + (b[0] - b'a') as usize;
        planes[17 * 64 + sq] = 1.0;
    }
    let legal = chess::MoveGen::new_legal(&board).map(|m| m.to_string()).collect();
    Ok(Encoded { planes, legal, black })
}

struct Lin { wt: Vec<f32>, b: Option<Vec<f32>>, inp: usize, out: usize }
struct Ln { g: Vec<f32>, b: Vec<f32> }
struct Conv { w: Vec<f32>, b: Vec<f32>, cin: usize, cout: usize }
struct Layer { ln_a: Ln, qkv: Lin, elo_q: Lin, out: Lin, ln_f: Ln, ff1: Lin, ff2: Lin }

pub struct Maia2 {
    conv_in: Conv, blocks: Vec<(Conv, Conv)>, conv_last: Conv,
    patch: Lin, patch_ln: Ln, pos: Vec<f32>, layers: Vec<Layer>, tnorm: Ln, last_ln: Ln,
    fc1: Lin, fc31: Lin, fc3: Lin, elo_emb: Vec<f32>,
    pub vocab: Vec<String>, index: std::collections::HashMap<String, usize>,
}

/// Every ladder rung the parity driver compares.
pub struct Trace { pub cnn: Vec<f32>, pub patch: Vec<f32>, pub layers: Vec<Vec<f32>>, pub pooled: Vec<f32>, pub logits: Vec<f32>, pub value_raw: f32 }

pub struct Prediction { pub moves: Vec<(String, f32)>, pub win_prob: f32 }

fn gemm(m: usize, n: usize, k: usize, a: &[f32], b: &[f32]) -> Vec<f32> {
    let mut c = vec![0f32; m * n];
    trueno::blis::gemm_blis(m, n, k, a, b, &mut c, None).expect("gemm_blis");
    c
}

impl Lin {
    fn new(w: &safetensors::Weights, name: &str, bias: bool) -> Result<Self, String> {
        let t = w.get(&format!("{name}.weight")).ok_or_else(|| format!("missing {name}.weight"))?;
        let (out, inp) = (t.shape[0], t.shape[1]);
        let mut wt = vec![0f32; inp * out];
        for o in 0..out { for i in 0..inp { wt[i * out + o] = t.data[o * inp + i]; } }
        let b = if bias { Some(w.get(&format!("{name}.bias")).ok_or_else(|| format!("missing {name}.bias"))?.data.clone()) } else { None };
        Ok(Self { wt, b, inp, out })
    }
    fn fwd(&self, x: &[f32], rows: usize) -> Vec<f32> {
        let mut y = gemm(rows, self.out, self.inp, x, &self.wt);
        if let Some(b) = &self.b { for r in 0..rows { for (o, bb) in b.iter().enumerate() { y[r * self.out + o] += bb; } } }
        y
    }
}

impl Ln {
    fn new(w: &safetensors::Weights, name: &str) -> Result<Self, String> {
        let g = w.get(&format!("{name}.weight")).ok_or_else(|| format!("missing {name}.weight"))?.data.clone();
        let b = w.get(&format!("{name}.bias")).ok_or_else(|| format!("missing {name}.bias"))?.data.clone();
        Ok(Self { g, b })
    }
    fn fwd(&self, x: &[f32]) -> Vec<f32> {
        let d = self.g.len();
        let mut y = vec![0f32; x.len()];
        for (row, out) in x.chunks_exact(d).zip(y.chunks_exact_mut(d)) {
            let mean = row.iter().sum::<f32>() / d as f32;
            let var = row.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / d as f32;
            let inv = 1.0 / (var + EPS).sqrt();
            for i in 0..d { out[i] = (row[i] - mean) * inv * self.g[i] + self.b[i]; }
        }
        y
    }
}

impl Conv {
    /// 3×3 conv (no bias) followed by BatchNorm in eval mode, folded: w' = w·γ/√(σ²+ε), b' = β − μ·γ/√(σ²+ε).
    fn new(w: &safetensors::Weights, conv: &str, bn: &str) -> Result<Self, String> {
        let t = w.get(&format!("{conv}.weight")).ok_or_else(|| format!("missing {conv}.weight"))?;
        let (cout, cin) = (t.shape[0], t.shape[1]);
        let get = |s: &str| w.get(&format!("{bn}.{s}")).map(|t| t.data.clone()).ok_or_else(|| format!("missing {bn}.{s}"));
        let (g, beta, mu, var) = (get("weight")?, get("bias")?, get("running_mean")?, get("running_var")?);
        let k = cin * 9;
        let mut wf = t.data.clone();
        let mut b = vec![0f32; cout];
        for o in 0..cout {
            let s = g[o] / (var[o] + EPS).sqrt();
            for v in &mut wf[o * k..(o + 1) * k] { *v *= s; }
            b[o] = beta[o] - mu[o] * s;
        }
        Ok(Self { w: wf, b, cin, cout })
    }
    /// x: [cin × 64] → [cout × 64], via im2col ([cin·9 × 64]) and one GEMM.
    fn fwd(&self, x: &[f32]) -> Vec<f32> {
        let k = self.cin * 9;
        let mut col = vec![0f32; k * 64];
        for c in 0..self.cin { for ky in 0..3 { for kx in 0..3 {
            let row = (c * 9 + ky * 3 + kx) * 64;
            for y in 0..8 { for xx in 0..8 {
                let (sy, sx) = (y as isize + ky as isize - 1, xx as isize + kx as isize - 1);
                if (0..8).contains(&sy) && (0..8).contains(&sx) { col[row + y * 8 + xx] = x[c * 64 + sy as usize * 8 + sx as usize]; }
            }}
        }}}
        let mut y = gemm(self.cout, 64, k, &self.w, &col);
        for o in 0..self.cout { for v in &mut y[o * 64..(o + 1) * 64] { *v += self.b[o]; } }
        y
    }
}

fn relu(v: &mut [f32]) { for x in v { if *x < 0.0 { *x = 0.0; } } }
fn gelu(v: &mut [f32]) { for x in v { *x = 0.5 * *x * (1.0 + libm::erff(*x / std::f32::consts::SQRT_2)); } }

impl Maia2 {
    pub fn load(path: &str) -> Result<Self, String> {
        let (w, dtype) = safetensors::load(path)?;
        if dtype != "F32" && dtype != "F16" && dtype != "BF16" { return Err(format!("unexpected dtype {dtype}")); }
        let c = "chess_cnn";
        let mut blocks = Vec::new();
        for i in 0..5 {
            blocks.push((Conv::new(&w, &format!("{c}.layers.{i}.conv1"), &format!("{c}.layers.{i}.bn1"))?,
                         Conv::new(&w, &format!("{c}.layers.{i}.conv2"), &format!("{c}.layers.{i}.bn2"))?));
        }
        let mut layers = Vec::new();
        for i in 0..2 {
            let p = format!("transformer.elo_layers.{i}");
            layers.push(Layer {
                ln_a: Ln::new(&w, &format!("{p}.0.norm"))?, qkv: Lin::new(&w, &format!("{p}.0.to_qkv"), false)?,
                elo_q: Lin::new(&w, &format!("{p}.0.elo_query"), false)?, out: Lin::new(&w, &format!("{p}.0.to_out.0"), true)?,
                ln_f: Ln::new(&w, &format!("{p}.1.net.0"))?, ff1: Lin::new(&w, &format!("{p}.1.net.1"), true)?,
                ff2: Lin::new(&w, &format!("{p}.1.net.4"), true)?,
            });
        }
        let vocab: Vec<String> = VOCAB.lines().map(str::to_string).collect();
        let index = vocab.iter().enumerate().map(|(i, m)| (m.clone(), i)).collect();
        let fc1 = Lin::new(&w, "fc_1", true)?;
        if fc1.out != vocab.len() { return Err(format!("fc_1 has {} outputs, vocabulary {}", fc1.out, vocab.len())); }
        Ok(Self {
            conv_in: Conv::new(&w, &format!("{c}.conv1"), &format!("{c}.bn1"))?, blocks,
            conv_last: Conv::new(&w, &format!("{c}.conv_last"), &format!("{c}.bn_last"))?,
            patch: Lin::new(&w, "to_patch_embedding.0", true)?, patch_ln: Ln::new(&w, "to_patch_embedding.1")?,
            pos: w.get("pos_embedding").ok_or("missing pos_embedding")?.data.clone(), layers,
            tnorm: Ln::new(&w, "transformer.norm")?, last_ln: Ln::new(&w, "last_ln")?,
            fc1, fc31: Lin::new(&w, "fc_3_1", true)?, fc3: Lin::new(&w, "fc_3", true)?,
            elo_emb: w.get("elo_embedding.weight").ok_or("missing elo_embedding")?.data.clone(), vocab, index,
        })
    }

    fn resnet(&self, planes: &[f32]) -> Vec<f32> {
        let mut h = self.conv_in.fwd(planes); relu(&mut h);
        for (c1, c2) in &self.blocks {
            let mut o = c1.fwd(&h); relu(&mut o);
            let mut o2 = c2.fwd(&o);
            for (a, b) in o2.iter_mut().zip(&h) { *a += b; }
            relu(&mut o2); h = o2;
        }
        self.conv_last.fwd(&h) // [8 × 64] = 8 tokens of 64
    }

    pub fn forward(&self, planes: &[f32], elo_self: i32, elo_oppo: i32) -> Trace {
        let cnn = self.resnet(planes);
        let (patch, layer_out, x) = self.transformer(&cnn, elo_self, elo_oppo);
        let (pooled, logits, value_raw) = self.heads(&x);
        Trace { cnn, patch, layers: layer_out, pooled, logits, value_raw }
    }

    fn transformer(&self, cnn: &[f32], elo_self: i32, elo_oppo: i32) -> (Vec<f32>, Vec<Vec<f32>>, Vec<f32>) {
        let mut x = self.patch_ln.fwd(&self.patch.fwd(&cnn, TOK));
        for (a, p) in x.iter_mut().zip(&self.pos) { *a += p; }
        let patch = x.clone();
        let mut e = Vec::with_capacity(256);
        e.extend_from_slice(&self.elo_emb[elo_bucket(elo_self) * 128..elo_bucket(elo_self) * 128 + 128]);
        e.extend_from_slice(&self.elo_emb[elo_bucket(elo_oppo) * 128..elo_bucket(elo_oppo) * 128 + 128]);
        let mut layer_out = Vec::new();
        let scale = (DH as f32).powf(-0.5);
        for l in &self.layers {
            let n = l.ln_a.fwd(&x);
            let qkv = l.qkv.fwd(&n, TOK); // [8 × 3072]
            let eq = l.elo_q.fwd(&e, 1); // [1024], added to every query row, head-wise
            let mut ctx = vec![0f32; TOK * DIM];
            for hd in 0..HEADS {
                let mut q = vec![0f32; TOK * DH]; let mut kt = vec![0f32; DH * TOK]; let mut v = vec![0f32; TOK * DH];
                for t in 0..TOK { for d in 0..DH {
                    q[t * DH + d] = qkv[t * 3 * DIM + hd * DH + d] + eq[hd * DH + d];
                    kt[d * TOK + t] = qkv[t * 3 * DIM + DIM + hd * DH + d];
                    v[t * DH + d] = qkv[t * 3 * DIM + 2 * DIM + hd * DH + d];
                }}
                let mut s = gemm(TOK, TOK, DH, &q, &kt);
                for row in s.chunks_exact_mut(TOK) {
                    let mx = row.iter().map(|z| z * scale).fold(f32::NEG_INFINITY, f32::max);
                    let mut sum = 0.0; for z in row.iter_mut() { *z = (*z * scale - mx).exp(); sum += *z; }
                    for z in row.iter_mut() { *z /= sum; }
                }
                let o = gemm(TOK, DH, TOK, &s, &v);
                for t in 0..TOK { ctx[t * DIM + hd * DH..t * DIM + hd * DH + DH].copy_from_slice(&o[t * DH..t * DH + DH]); }
            }
            let a = l.out.fwd(&ctx, TOK);
            for (xi, ai) in x.iter_mut().zip(&a) { *xi += ai; }
            let mut f = l.ff1.fwd(&l.ln_f.fwd(&x), TOK); gelu(&mut f);
            let f2 = l.ff2.fwd(&f, TOK);
            for (xi, fi) in x.iter_mut().zip(&f2) { *xi += fi; }
            layer_out.push(x.clone());
        }
        (patch, layer_out, x)
    }

    fn heads(&self, x: &[f32]) -> (Vec<f32>, Vec<f32>, f32) {
        let n = self.tnorm.fwd(x);
        let mut mean = vec![0f32; DIM];
        for t in 0..TOK { for d in 0..DIM { mean[d] += n[t * DIM + d]; } }
        for m in &mut mean { *m /= TOK as f32; }
        let pooled = self.last_ln.fwd(&mean);
        let logits = self.fc1.fwd(&pooled, 1);
        let mut v = self.fc31.fwd(&pooled, 1); relu(&mut v);
        let value_raw = self.fc3.fwd(&v, 1)[0];
        (pooled, logits, value_raw)
    }

    /// Several (elo_self, elo_oppo) pairs for one position: the ResNet does not see Elo, so it runs once
    /// and only the transformer and heads repeat (added for spike 048's Elo sweeps).
    pub fn predict_elos(&self, fen: &str, elos: &[(i32, i32)]) -> Result<(Encoded, Vec<Prediction>), String> {
        let enc = encode(fen)?;
        if enc.legal.is_empty() { return Err(format!("no legal moves in {fen}")); }
        let idx: Vec<usize> = enc.legal.iter().map(|m| self.index.get(m).copied().ok_or_else(|| format!("move {m} not in vocabulary"))).collect::<Result<_, _>>()?;
        let cnn = self.resnet(&enc.planes);
        let mut out = Vec::with_capacity(elos.len());
        for &(es, eo) in elos {
            let (_, _, x) = self.transformer(&cnn, es, eo);
            let (_, logits, value_raw) = self.heads(&x);
            out.push(self.distribution(&enc, &idx, &logits, value_raw));
        }
        Ok((enc, out))
    }

    fn distribution(&self, enc: &Encoded, idx: &[usize], logits: &[f32], value_raw: f32) -> Prediction {
        let mx = idx.iter().map(|&i| logits[i]).fold(f32::NEG_INFINITY, f32::max);
        let ex: Vec<f32> = idx.iter().map(|&i| (logits[i] - mx).exp()).collect();
        let sum: f32 = ex.iter().sum();
        let mut moves: Vec<(String, f32)> = enc.legal.iter().zip(&ex)
            .map(|(m, e)| (if enc.black { mirror_move(m) } else { m.clone() }, e / sum)).collect();
        moves.sort_by(|a, b| b.1.total_cmp(&a.1));
        let mut wp = (value_raw / 2.0 + 0.5).clamp(0.0, 1.0);
        if enc.black { wp = 1.0 - wp; }
        Prediction { moves, win_prob: wp }
    }

    /// `maia2.inference.inference_each`, unrounded: legal-move probabilities (in the caller's frame,
    /// sorted descending) and the side-to-move's expected score from White's point of view.
    pub fn predict(&self, fen: &str, elo_self: i32, elo_oppo: i32) -> Result<(Prediction, Trace, Encoded), String> {
        let enc = encode(fen)?;
        if enc.legal.is_empty() { return Err(format!("no legal moves in {fen}")); }
        let tr = self.forward(&enc.planes, elo_self, elo_oppo);
        let idx: Vec<usize> = enc.legal.iter().map(|m| self.index.get(m).copied().ok_or_else(|| format!("move {m} not in vocabulary"))).collect::<Result<_, _>>()?;
        let mx = idx.iter().map(|&i| tr.logits[i]).fold(f32::NEG_INFINITY, f32::max);
        let ex: Vec<f32> = idx.iter().map(|&i| (tr.logits[i] - mx).exp()).collect();
        let sum: f32 = ex.iter().sum();
        let mut moves: Vec<(String, f32)> = enc.legal.iter().zip(&ex)
            .map(|(m, e)| (if enc.black { mirror_move(m) } else { m.clone() }, e / sum)).collect();
        moves.sort_by(|a, b| b.1.total_cmp(&a.1));
        let mut wp = (tr.value_raw / 2.0 + 0.5).clamp(0.0, 1.0);
        if enc.black { wp = 1.0 - wp; }
        Ok((Prediction { moves, win_prob: wp }, tr, enc))
    }
}

/// One timed run split by stage: [ResNet, transformer, heads] in ms.
pub fn stage_times(m: &Maia2, planes: &[f32]) -> ([f64; 3], ()) {
    let t = std::time::Instant::now(); let cnn = m.resnet(planes); let a = t.elapsed().as_secs_f64() * 1e3;
    let t = std::time::Instant::now(); let (_, _, x) = m.transformer(&cnn, 1500, 1500); let b = t.elapsed().as_secs_f64() * 1e3;
    let t = std::time::Instant::now(); std::hint::black_box(m.heads(&x)); let c = t.elapsed().as_secs_f64() * 1e3;
    ([a, b, c], ())
}
