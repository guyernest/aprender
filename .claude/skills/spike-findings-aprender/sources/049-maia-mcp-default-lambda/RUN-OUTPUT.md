# Spike 049 run output (us-east-1, arm64, 2026-12-04)

| function | calls | all dp ≤ | top-1 ok | cold wall ms (each) | cold billed ms (init+dur) | warm req ms by Graviton | 3-Elo sweep req ms | peak mem MB |
|---|---|---|---|---|---|---|---|---|
| maia-spike-zip-10g | 18 | 2.0e-06 | 18/18 | 5436, 4857, 5124 | 2703, 2410, 2626 | Graviton2 109; Graviton3 46 | Graviton2 325; Graviton3 117 | 466 |
| maia-spike-zip-2g | 18 | 2.0e-06 | 18/18 | 4452, 4862, 4853 | 2000, 2386, 2343 | Graviton2 105; Graviton3 49 | Graviton2 305; Graviton3 127 | 464 |
| maia-spike-s3-2g | 18 | 2.0e-06 | 18/18 | 3145, 3017, 2829 | 2478, 2392, 2131 | Graviton2 105; Graviton3 47 | Graviton2 310; Graviton3 138 | 533 |
| maia-spike-s3lazy-2g | 18 | 2.0e-06 | 18/18 | 1896, 1889, 2210 | 1241, 1256, 1458 | Graviton2 105; Graviton3 47 | Graviton2 295; Graviton3 137 | 360 |
| maia-spike-s3lazy-1g | 18 | 2.0e-06 | 18/18 | 2206, 2654, 2438 | 1557, 1954, 1802 | Graviton2 167; Graviton3 77 | Graviton2 509; Graviton3 198 | 357 |
