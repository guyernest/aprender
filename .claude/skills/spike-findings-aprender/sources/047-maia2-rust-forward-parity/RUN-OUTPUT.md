# Spike 047 run output (2026-12-04, Apple M4 Pro)

## rapid — 89 cases

load 85 ms · vocabulary identical to oracle: true · planes differ: 0 · legal-move sets differ: 0 · top-1 agree 89/89

| rung | max abs diff |
|---|---|
| cnn_out | 4.765e-6 |
| patch_emb row0[:16] | 7.153e-6 |
| layer0 row0[:16] | 1.866e-5 |
| layer1 row0[:16] | 2.671e-5 |
| pooled | 3.102e-6 |
| logits_maia (1880) | 3.337e-5 |
| value_raw | 1.453e-6 |
| legal move probs | 4.292e-6 |
| win_prob vs pipeline (4 dp) | 4.925e-5 |

forward+encode per position: median 27.56 ms, p90 63.73 ms, max 211.69 ms (single thread caller, release)

| case | side | elo self/oppo | top move p | win prob (White) |
|---|---|---|---|---|
| game_00 | b | 1999/2000 | d7d5 0.2124 | 0.6477 |
| game_01 | w | 1500/1500 | d2e1 0.1611 | 0.3222 |
| game_02 | b | 2400/2400 | b4b5 0.4424 | 0.2837 |
| game_03 | w | 800/800 | f2g3 0.3765 | 0.3847 |
| game_03 | w | 1099/1100 | f2g3 0.4157 | 0.3374 |
| game_03 | w | 1150/1250 | f2g3 0.4329 | 0.3394 |
| game_03 | w | 1500/1500 | f2g3 0.4038 | 0.3413 |
| game_03 | w | 1999/2000 | e3d4 0.3664 | 0.2224 |

## blitz — 89 cases

load 87 ms · vocabulary identical to oracle: true · planes differ: 0 · legal-move sets differ: 0 · top-1 agree 89/89

| rung | max abs diff |
|---|---|
| cnn_out | 4.293e-6 |
| patch_emb row0[:16] | 1.145e-5 |
| layer0 row0[:16] | 2.480e-5 |
| layer1 row0[:16] | 3.049e-5 |
| pooled | 4.057e-6 |
| logits_maia (1880) | 4.765e-5 |
| value_raw | 1.334e-6 |
| legal move probs | 3.755e-6 |
| win_prob vs pipeline (4 dp) | 4.991e-5 |

forward+encode per position: median 28.35 ms, p90 36.18 ms, max 38.69 ms (single thread caller, release)

| case | side | elo self/oppo | top move p | win prob (White) |
|---|---|---|---|---|
| game_00 | b | 1999/2000 | f8g7 0.5465 | 0.5371 |
| game_01 | w | 1500/1500 | e2e3 0.1773 | 0.4787 |
| game_02 | b | 2400/2400 | b4b5 0.4662 | 0.3035 |
| game_03 | w | 800/800 | f2g3 0.3760 | 0.4034 |
| game_03 | w | 1099/1100 | f2g3 0.3755 | 0.3758 |
| game_03 | w | 1150/1250 | f2g3 0.3611 | 0.3136 |
| game_03 | w | 1500/1500 | f2g3 0.3755 | 0.3509 |
| game_03 | w | 1999/2000 | f2g3 0.4560 | 0.2916 |

## Edge FENs (rapid, Elo 1500/1500)

| probe | planes | legal set | max Δp | top (rust / py) | Δwin |
|---|---|---|---|---|---|
| black_castle_and_ep | same | same (27) | 5.4e-7 | e4d3 / e4d3 | 4.2e-7 |
| dirty_castling_king_moved | same | same (24) | 3.0e-7 | a1a8 / a1a8 | 1.2e-7 |
| dirty_castling_rook_missing | same | same (16) | 3.0e-7 | a1a8 / a1a8 | 5.4e-7 |
| ep_no_capture_possible | same | same (20) | 3.3e-6 | g1f3 / g1f3 | 6.0e-8 |
| four_field_fen | same | same (20) | 7.2e-7 | g8f6 / g8f6 | 0.0e0 |
| illegal_side_not_to_move_in_check | RUST ERROR: FEN 5k2/4P3/8/8/8/8/8/4K3 w - - 0 1: InvalidBoard | | | | |
| many_moves | same | same (66) | 1.2e-6 | e5d5 / e5d5 | 1.8e-7 |
| underpromotion | same | same (9) | 1.3e-6 | e7e8q / e7e8q | 1.1e-16 |

## Invalid input

| input | result |
|---|---|
| `` | Err: FEN has no side to move |
| `not a fen` | Err: bad side to move a |
| `8/8/8/8/8/8/8/8 w - - 0 1` | Err: FEN 8/8/8/8/8/8/8/8 w - - 0 1: InvalidBoard |
| `7k/8/8/8/8/8/5q2/7K w - - 0 1` | Err: no legal moves in 7k/8/8/8/8/8/5q2/7K w - - 0 1 |
| `rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR x KQkq - 0 1` | Err: bad side to move x |
| `3r2k1/5ppp/8/8/8/8/5PPP/3r2K1 w - - 0 1` | Err: no legal moves in 3r2k1/5ppp/8/8/8/8/5PPP/3r2K1 w - - 0 1 |

## F16 weights (46617492 bytes on disk vs 93223840 F32)

over 89 fixture cases: max |Δp| 1.52e-3, max |Δwin| 6.72e-4, top-1 flips 0

## Timing (this Mac, release, warm)

forward: median 43.21 ms, p90 140.33 ms over 200 · stage split (one run): ResNet 33.99 ms, transformer 9.57 ms, heads 17.36 ms · threads available 14

