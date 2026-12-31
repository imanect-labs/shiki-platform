import json, sys, os, numpy as np

S = "set/"
man = json.load(open("data/manifest.json"))
qs = json.load(open("data/queries.json"))
ix = {m["file"]: i for i, m in enumerate(man)}
nz = lambda a: a / np.linalg.norm(a, axis=1, keepdims=True)
out = {}
print(
    "| 設定 | 全体 hit@5 | 写真 | イラスト | 図・画面 | hit@1 | MRR | 答えなしAUC | 線で断れる割合(答えあり95%残す) |\n|---|---|---|---|---|---|---|---|---|"
)
for tag, dims in (
    ("eg2_70", (768, 256)),
    ("eg2_140", (768, 256)),
    ("eg2_280", (768, 256)),
    ("clip", (512,)),
):
    if not os.path.exists(f"set/emb_{tag}.npz"):
        continue
    z = np.load(f"set/emb_{tag}.npz")
    for d in dims:
        I, T = nz(z["I"][:, :d]), nz(z["T"][:, :d])
        s = T @ I.T
        rows = []
        for q, v in zip(qs, s):
            o = np.argsort(-v)
            rk = min(
                (int(np.where(o == ix[f])[0][0]) + 1 for f in q["relevant"]),
                default=None,
            )
            rows.append(
                dict(
                    id=q["id"],
                    q=q["query"],
                    t=q["target"],
                    c=q["category"],
                    rank=rk,
                    top=float(v[o[0]]),
                    z=float((v[o[0]] - v.mean()) / v.std()),
                    gap=float(v[o[0]] - v[o[5]]),
                    top5=[man[i]["file"] for i in o[:5]],
                )
            )
        A = [r for r in rows if r["rank"]]
        N = [r for r in rows if not r["rank"]]
        h = lambda L, k=5: 100 * np.mean([r["rank"] <= k for r in L])
        out[f"{tag}/{d}"] = rows

        def sep(key):
            a = np.array([r[key] for r in A])
            n = np.array([r[key] for r in N])
            return np.mean(a[:, None] > n[None]), np.mean(n < np.quantile(a, 0.05))

        u, rj = sep("top")
        print(
            f"| {tag} / {d}次元 | {h(A):.1f} | "
            + " | ".join(
                f"{h([r for r in A if r['t'] == t]):.1f}"
                for t in ("photo", "illustration", "diagram")
            )
            + f" | {h(A, 1):.1f} | {np.mean([1 / r['rank'] for r in A]):.3f} | {u:.2f} | {100 * rj:.0f}% |"
        )
        if d != 256:
            print(
                "   分類別:",
                {
                    c: f"{h([r for r in A if r['c'] == c]):.0f} (n={sum(r['c'] == c for r in A)})"
                    for c in ("物", "場面", "雰囲気", "用途")
                },
                "z/gap AUC",
                [round(float(sep(k)[0]), 2) for k in ("z", "gap")],
            )
            print(
                "   外れ:", [(r["id"], r["q"], r["rank"]) for r in A if r["rank"] > 5]
            )
            print(
                "   答えあり top 四分位",
                np.round(
                    np.quantile([r["top"] for r in A], [0, 0.05, 0.25, 0.5, 0.75, 1]), 3
                ),
                "答えなし",
                np.round(
                    np.quantile([r["top"] for r in N], [0, 0.25, 0.5, 0.75, 1]), 3
                ),
            )
json.dump(out, open("results/scores.json", "w"), ensure_ascii=False)
