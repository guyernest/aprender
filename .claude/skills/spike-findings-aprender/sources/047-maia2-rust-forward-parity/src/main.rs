//! Parity driver: `maia2-parity <fixture.json> <weights.safetensors>` prints a Markdown ladder table.
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::time::Instant;

fn maxabs(a: &[f32], b: &[f64]) -> f64 {
    assert_eq!(a.len(), b.len(), "length mismatch");
    a.iter().zip(b).map(|(x, y)| (*x as f64 - y).abs()).fold(0.0, f64::max)
}
fn f64s(v: &Value) -> Vec<f64> { v.as_array().expect("array").iter().map(|x| x.as_f64().expect("f64")).collect() }

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (fx_path, w_path) = (&args[1], &args[2]);
    let fx: Value = serde_json::from_slice(&std::fs::read(fx_path).expect("fixture")).expect("json");
    let t = Instant::now();
    let m = maia2::Maia2::load(w_path).expect("load");
    let load_ms = t.elapsed().as_secs_f64() * 1e3;
    // vocabulary must equal the oracle's get_all_possible_moves(), in order
    let vocab_py: Vec<&str> = fx["all_moves"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    let vocab_ok = vocab_py.len() == m.vocab.len() && vocab_py.iter().zip(&m.vocab).all(|(a, b)| a == b);

    let mut worst: HashMap<&str, f64> = HashMap::new();
    let mut bump = |k: &'static str, v: f64| { let e = worst.entry(k).or_insert(0.0); if v > *e { *e = v; } };
    let (mut planes_bad, mut legal_bad, mut top1_agree, mut n) = (0, 0, 0, 0);
    let mut fwd_ms = Vec::new();
    let mut rows = Vec::new();
    for c in fx["cases"].as_array().unwrap() {
        n += 1;
        let fen = c["fen"].as_str().unwrap();
        let (es, eo) = (c["elo_self"].as_i64().unwrap() as i32, c["elo_oppo"].as_i64().unwrap() as i32);
        let t = Instant::now();
        let (pred, tr, enc) = m.predict(fen, es, eo).unwrap_or_else(|e| panic!("{}: {e}", c["name"]));
        fwd_ms.push(t.elapsed().as_secs_f64() * 1e3);
        // rung 0: encoding and legal moves (exact)
        let nz: Vec<i64> = enc.planes.iter().enumerate().filter(|(_, v)| **v != 0.0).map(|(i, _)| i as i64).collect();
        let nz_py: Vec<i64> = c["board_tensor_nonzero"].as_array().unwrap().iter().map(|v| v.as_i64().unwrap()).collect();
        if nz != nz_py { planes_bad += 1; eprintln!("PLANES DIFFER {} {}", c["name"], fen); }
        let ls: BTreeSet<&str> = enc.legal.iter().map(String::as_str).collect();
        let lp: BTreeSet<&str> = c["legal_uci_mirrored"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
        if ls != lp { legal_bad += 1; eprintln!("LEGAL DIFFER {}: rust-only {:?} py-only {:?}", c["name"], ls.difference(&lp).collect::<Vec<_>>(), lp.difference(&ls).collect::<Vec<_>>()); }
        // ladder
        let buckets: Vec<usize> = c["elo_buckets"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap() as usize).collect();
        if buckets != vec![maia2::elo_bucket(es), maia2::elo_bucket(eo)] { eprintln!("ELO BUCKET DIFFER {}", c["name"]); }
        bump("cnn_out", maxabs(&tr.cnn, &f64s(&c["cnn_out"])));
        bump("patch_emb row0[:16]", maxabs(&tr.patch[..16], &f64s(&c["patch_emb_row0_first16"])));
        for (i, l) in c["layer_out_row0_first16"].as_array().unwrap().iter().enumerate() {
            bump(if i == 0 { "layer0 row0[:16]" } else { "layer1 row0[:16]" }, maxabs(&tr.layers[i][..16], &f64s(l)));
        }
        bump("pooled", maxabs(&tr.pooled, &f64s(&c["pooled"])));
        bump("logits_maia (1880)", maxabs(&tr.logits, &f64s(&c["logits_maia"])));
        bump("value_raw", (tr.value_raw as f64 - c["value_raw"].as_f64().unwrap()).abs());
        // legal probabilities, by move, in the caller's frame
        let py_probs: HashMap<String, f64> = c["legal_uci_mirrored"].as_array().unwrap().iter().zip(f64s(&c["legal_probs"]))
            .map(|(mv, p)| { let s = mv.as_str().unwrap(); (if enc.black { maia2::mirror_move(s) } else { s.to_string() }, p) }).collect();
        let pd = pred.moves.iter().map(|(mv, p)| (*p as f64 - py_probs[mv]).abs()).fold(0.0, f64::max);
        bump("legal move probs", pd);
        // serde_json's Map is a BTreeMap (keys sorted), so the pipeline dict's order is lost: take the
        // oracle's top move as the argmax of its unrounded legal probabilities instead.
        let py_top = py_probs.iter().max_by(|a, b| a.1.total_cmp(b.1)).map(|(k, _)| k).unwrap();
        // margin between Python's top two: a near-tie could legitimately flip under f32 noise
        let mut sorted: Vec<f64> = py_probs.values().copied().collect(); sorted.sort_by(|a, b| b.total_cmp(a));
        bump("min top1-top2 margin (py) [reported as max of -margin]", -(sorted[0] - sorted.get(1).copied().unwrap_or(0.0)));
        if &pred.moves[0].0 == py_top { top1_agree += 1; } else { eprintln!("TOP1 {}: rust {} py {}", c["name"], pred.moves[0].0, py_top); }
        bump("win_prob vs pipeline (4 dp)", (pred.win_prob as f64 - c["pipeline_win_prob"].as_f64().unwrap()).abs());
        if rows.len() < 8 { rows.push(format!("| {} | {} | {}/{} | {} {:.4} | {:.4} |", c["name"].as_str().unwrap(), if enc.black { "b" } else { "w" }, es, eo, pred.moves[0].0, pred.moves[0].1, pred.win_prob)); }
    }
    fwd_ms.sort_by(f64::total_cmp);
    println!("## {} — {} cases\n", fx["model"].as_str().unwrap(), n);
    println!("load {:.0} ms · vocabulary identical to oracle: {} · planes differ: {} · legal-move sets differ: {} · top-1 agree {}/{}\n", load_ms, vocab_ok, planes_bad, legal_bad, top1_agree, n);
    println!("| rung | max abs diff |\n|---|---|");
    for k in ["cnn_out", "patch_emb row0[:16]", "layer0 row0[:16]", "layer1 row0[:16]", "pooled", "logits_maia (1880)", "value_raw", "legal move probs", "win_prob vs pipeline (4 dp)"] {
        println!("| {k} | {:.3e} |", worst.get(k).copied().unwrap_or(f64::NAN));
    }
    println!("\nforward+encode per position: median {:.2} ms, p90 {:.2} ms, max {:.2} ms (single thread caller, release)\n", fwd_ms[n / 2], fwd_ms[n * 9 / 10], fwd_ms[n - 1]);
    println!("| case | side | elo self/oppo | top move p | win prob (White) |\n|---|---|---|---|---|");
    for r in rows { println!("{r}"); }
}
