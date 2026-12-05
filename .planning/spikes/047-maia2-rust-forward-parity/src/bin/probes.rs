//! `probes <probes.json> <weights.safetensors> <fixture.json>`: edge FENs, invalid input, F16 weight
//! drift and a per-stage timing split. Prints Markdown.
use serde_json::Value;
use std::collections::BTreeSet;
use std::time::Instant;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let probes: Value = serde_json::from_slice(&std::fs::read(&a[1]).unwrap()).unwrap();
    let m = maia2::Maia2::load(&a[2]).unwrap();
    println!("## Edge FENs (rapid, Elo 1500/1500)\n\n| probe | planes | legal set | max Δp | top (rust / py) | Δwin |\n|---|---|---|---|---|---|");
    for (name, p) in probes.as_object().unwrap() {
        let fen = p["fen"].as_str().unwrap();
        if let Some(e) = p.get("error") { println!("| {name} | python error {e} | | | | |"); continue; }
        match m.predict(fen, 1500, 1500) {
            Err(e) => println!("| {name} | RUST ERROR: {e} | | | | |"),
            Ok((pred, _, enc)) => {
                let nz: Vec<u64> = enc.planes.iter().enumerate().filter(|(_, v)| **v != 0.0).map(|(i, _)| i as u64).collect();
                let nzp: Vec<u64> = p["nonzero"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
                let pl = if nz == nzp { "same".to_string() } else {
                    let (r, q): (BTreeSet<_>, BTreeSet<_>) = (nz.iter().collect(), nzp.iter().collect());
                    format!("DIFF rust-only {:?} py-only {:?}", r.difference(&q).map(|i| (**i / 64, **i % 64)).collect::<Vec<_>>(), q.difference(&r).map(|i| (**i / 64, **i % 64)).collect::<Vec<_>>())
                };
                let ls: BTreeSet<String> = enc.legal.iter().cloned().collect();
                let lp: BTreeSet<String> = p["legal"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
                let lg = if ls == lp { format!("same ({})", ls.len()) } else { format!("DIFF r{} p{}", ls.len(), lp.len()) };
                let pyp: std::collections::HashMap<String, f64> = p["legal"].as_array().unwrap().iter().zip(p["probs"].as_array().unwrap())
                    .map(|(l, q)| { let s = l.as_str().unwrap(); (if enc.black { maia2::mirror_move(s) } else { s.to_string() }, q.as_f64().unwrap()) }).collect();
                let dp = pred.moves.iter().filter_map(|(mv, q)| pyp.get(mv).map(|x| (*q as f64 - x).abs())).fold(0.0, f64::max);
                let pytop = p["top"].as_str().unwrap();
                let pytop = if enc.black { maia2::mirror_move(pytop) } else { pytop.to_string() };
                println!("| {name} | {pl} | {lg} | {dp:.1e} | {} / {} | {:.1e} |", pred.moves[0].0, pytop, (pred.win_prob as f64 - p["win"].as_f64().unwrap()).abs());
            }
        }
    }
    println!("\n## Invalid input\n\n| input | result |\n|---|---|");
    for bad in ["", "not a fen", "8/8/8/8/8/8/8/8 w - - 0 1", "7k/8/8/8/8/8/5q2/7K w - - 0 1", "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR x KQkq - 0 1", "3r2k1/5ppp/8/8/8/8/5PPP/3r2K1 w - - 0 1"] {
        let r = std::panic::catch_unwind(|| m.predict(bad, 1500, 1500).map(|(p, _, _)| p.moves.len()));
        let s = match r { Ok(Ok(n)) => format!("Ok, {n} moves"), Ok(Err(e)) => format!("Err: {e}"), Err(_) => "PANIC".into() };
        println!("| `{bad}` | {} |", s.replace('|', "/"));
    }
    // F16 weight drift: round every weight through f16 and compare probabilities on the main fixture
    let fx: Value = serde_json::from_slice(&std::fs::read(&a[3]).unwrap()).unwrap();
    let f16path = std::env::temp_dir().join("maia2-f16-probe.safetensors");
    maia2::safetensors::write_f16(&a[2], f16path.to_str().unwrap()).unwrap();
    let m16 = maia2::Maia2::load(f16path.to_str().unwrap()).unwrap();
    let (mut dp, mut dw, mut flips, mut n) = (0f64, 0f64, 0, 0);
    for c in fx["cases"].as_array().unwrap() {
        let fen = c["fen"].as_str().unwrap(); let (es, eo) = (c["elo_self"].as_i64().unwrap() as i32, c["elo_oppo"].as_i64().unwrap() as i32);
        let (p32, _, _) = m.predict(fen, es, eo).unwrap(); let (p16, _, _) = m16.predict(fen, es, eo).unwrap();
        let mp: std::collections::HashMap<_, _> = p32.moves.iter().cloned().collect();
        for (mv, q) in &p16.moves { dp = dp.max((*q - mp[mv]).abs() as f64); }
        dw = dw.max((p16.win_prob - p32.win_prob).abs() as f64);
        if p16.moves[0].0 != p32.moves[0].0 { flips += 1; }
        n += 1;
    }
    println!("\n## F16 weights ({} bytes on disk vs {} F32)\n\nover {n} fixture cases: max |Δp| {dp:.2e}, max |Δwin| {dw:.2e}, top-1 flips {flips}\n",
        std::fs::metadata(&f16path).unwrap().len(), std::fs::metadata(&a[2]).unwrap().len());
    // timing split, startpos, 200 reps after 20 warm-up
    let enc = maia2::encode("rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq e3 0 1").unwrap();
    for _ in 0..20 { m.forward(&enc.planes, 1500, 1500); }
    let mut v = Vec::new();
    for _ in 0..200 { let t = Instant::now(); std::hint::black_box(m.forward(&enc.planes, 1500, 1500)); v.push(t.elapsed().as_secs_f64() * 1e3); }
    v.sort_by(f64::total_cmp);
    let (st, tm) = maia2::stage_times(&m, &enc.planes);
    println!("## Timing (this Mac, release, warm)\n\nforward: median {:.2} ms, p90 {:.2} ms over 200 · stage split (one run): ResNet {:.2} ms, transformer {:.2} ms, heads {:.2} ms · threads available {}\n",
        v[100], v[180], st[0], st[1], st[2], std::thread::available_parallelism().map(|n| n.get()).unwrap_or(0));
    let _ = tm;
}
