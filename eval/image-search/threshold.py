import json, numpy as np, sys

man = json.load(open("data/manifest.json"))
qs = json.load(open("data/queries.json"))
ix = {m["file"]: i for i, m in enumerate(man)}
rg = np.random.default_rng(0)
for tag in sys.argv[1:]:
    z = np.load(f"set/emb_{tag}.npz")
    s = z["T"] @ z["I"].T
    A = np.array([bool(q["relevant"]) for q in qs])
    # 正解の画像を抜いて「無い」状態にした問い（答えなしを 82 件増やす）
    top = s.max(1)
    s2 = s.copy()
    for i, q in enumerate(qs):
        for f in q["relevant"]:
            s2[i, ix[f]] = -1
    wo = s2[A].max(1)
    print(
        tag,
        "正解を抜いたときの最高点 四分位",
        np.round(np.quantile(wo, [0, 0.25, 0.5, 0.75, 0.95, 1]), 3),
    )
    for t in (0.66, 0.67, 0.68, 0.69, 0.70):
        print(
            f"  線{t}: 答えあり残る {100 * np.mean(top[A] >= t):.0f}%  答えなし15問を断る {100 * np.mean(top[~A] < t):.0f}%  正解を抜いた82問を断る {100 * np.mean(wo < t):.0f}%"
        )
    # 交差検証
    a, n = top[A], top[~A]
    ka = []
    kn = []
    for _ in range(500):
        pa, pn = rg.permutation(len(a)), rg.permutation(len(n))
        th = np.quantile(a[pa[:41]], 0.05)
        ka.append(np.mean(a[pa[41:]] >= th))
        kn.append(np.mean(n[pn[7:]] < th))
    print(
        "  半分で線を決め残り半分で見る: 残る",
        round(100 * np.mean(ka)),
        "% 断る",
        round(100 * np.mean(kn)),
        "%",
    )
    for k in (50, 100, 200, 366):
        print(
            "  枚数",
            k,
            "答えなしの最高点の平均",
            round(
                float(
                    np.mean(
                        [
                            s[~A][:, rg.choice(366, k, False)].max(1).mean()
                            for _ in range(50)
                        ]
                    )
                ),
                3,
            ),
        )
