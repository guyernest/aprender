//! `maia-score <in.jsonl> <out.jsonl> <rapid.safetensors> <blitz.safetensors> [sweep]`
//! For each position: probability, rank and top move at the players' true Elo (the checkpoint matching the
//! game's time control). With `sweep`, also p(played) and the top move at a grid of equal Elo pairs.
use rayon::prelude::*;
use serde_json::{json, Value};
use std::io::Write;

const GRID: [i32; 8] = [800, 1100, 1300, 1500, 1700, 1900, 2100, 2400];

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let sweep = a.get(5).map(|s| s == "sweep").unwrap_or(false);
    let rapid = maia2::Maia2::load(&a[3]).expect("rapid");
    let blitz = maia2::Maia2::load(&a[4]).expect("blitz");
    let rows: Vec<Value> = std::fs::read_to_string(&a[1]).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let t = std::time::Instant::now();
    let out: Vec<String> = rows.par_iter().map(|r| {
        let m = if r["tc"] == "blitz" { &blitz } else { &rapid };
        let fen = r["fen"].as_str().unwrap();
        let played = r["move"].as_str().unwrap();
        let (es, eo) = (r["elo_self"].as_i64().unwrap() as i32, r["elo_oppo"].as_i64().unwrap() as i32);
        let mut elos = vec![(es, eo)];
        let dist = a.get(5).map(|s| s == "dist").unwrap_or(false);
        if sweep { elos.extend(GRID.iter().map(|&e| (e, e))); }
        if dist { elos.push((1500, 1500)); }
        let res = match m.predict_elos(fen, &elos) { Ok(x) => x, Err(e) => return json!({"error": e, "fen": fen}).to_string() };
        let (_, preds) = res;
        let p0 = &preds[0];
        let rank = p0.moves.iter().position(|(mv, _)| mv == played);
        let p_played = rank.map(|i| p0.moves[i].1).unwrap_or(f32::NAN);
        let entropy: f32 = -p0.moves.iter().map(|(_, p)| if *p > 0.0 { p * p.ln() } else { 0.0 }).sum::<f32>();
        let mut o = r.clone();
        let om = o.as_object_mut().unwrap();
        om.insert("p_played".into(), json!(p_played));
        om.insert("rank".into(), json!(rank.map(|x| x + 1)));
        om.insert("top".into(), json!(p0.moves[0].0));
        om.insert("p_top".into(), json!(p0.moves[0].1));
        om.insert("top3".into(), json!(p0.moves.iter().take(3).map(|(m, p)| (m.clone(), *p)).collect::<Vec<_>>()));
        om.insert("entropy".into(), json!(entropy));
        om.insert("win".into(), json!(p0.win_prob));
        if sweep {
            om.insert("grid".into(), json!(GRID));
            om.insert("p_played_grid".into(), json!(preds[1..].iter().map(|p| p.moves.iter().find(|(mv, _)| mv == played).map(|x| x.1).unwrap_or(f32::NAN)).collect::<Vec<_>>()));
            om.insert("top_grid".into(), json!(preds[1..].iter().map(|p| p.moves[0].0.clone()).collect::<Vec<_>>()));
        }
        if dist {
            // candidate moves covering >= 90 % of the mass (at most 8), at the true Elo and Elo-blind 1500/1500
            let cover = |p: &maia2::Prediction| { let mut acc = 0.0; p.moves.iter().take_while(|(_, q)| { let keep = acc < 0.9; acc += q; keep }).take(8).map(|(m, q)| (m.clone(), *q)).collect::<Vec<_>>() };
            om.insert("cand_true".into(), json!(cover(&preds[0])));
            om.insert("cand_1500".into(), json!(cover(&preds[1])));
        }
        o.to_string()
    }).collect();
    let mut f = std::io::BufWriter::new(std::fs::File::create(&a[2]).unwrap());
    for l in &out { writeln!(f, "{l}").unwrap(); }
    eprintln!("{} positions in {:.1} s ({} threads)", out.len(), t.elapsed().as_secs_f64(), rayon::current_num_threads());
}
