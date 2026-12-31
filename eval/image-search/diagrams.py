"""自作の図・画面の写し（架空の会社）。決定的に作る。"""

import sys, pathlib, random, json, hashlib, numpy as np, matplotlib

matplotlib.use("Agg")
import matplotlib.pyplot as plt
from matplotlib.patches import FancyBboxPatch as FB, Rectangle as R, Circle as C
from matplotlib import font_manager as fm

fp = next(
    f.fname
    for f in fm.fontManager.ttflist
    if "zenhei" in f.fname.lower() or "NotoSansCJK" in f.fname
)
plt.rcParams["font.family"] = fm.FontProperties(fname=fp).get_name()
plt.rcParams["axes.unicode_minus"] = False
out = pathlib.Path(sys.argv[1])
out.mkdir(exist_ok=True, parents=True)
meta = []


def new(w=9, h=6, bg="white"):
    f, a = plt.subplots(figsize=(w, h))
    f.patch.set_facecolor(bg)
    return f, a


def blank(w=9, h=6, bg="white"):
    f, a = new(w, h, bg)
    a.axis("off")
    a.set_xlim(0, 100)
    a.set_ylim(0, 100)
    return f, a


def save(f, n, d):
    p = out / f"dg_{n}.png"
    f.savefig(p, dpi=100)
    plt.close(f)
    meta.append(
        dict(
            file=p.name,
            title=d,
            kind="diagram",
            license="self-made",
            sha256=hashlib.sha256(p.read_bytes()).hexdigest(),
        )
    )


def box(a, x, y, w, h, t, c="#dbeafe", fs=13, tc="black"):
    a.add_patch(FB((x, y), w, h, boxstyle="round,pad=0.4", fc=c, ec="#334155"))
    a.text(x + w / 2, y + h / 2, t, ha="center", va="center", fontsize=fs, color=tc)


def arr(a, p, q):
    a.annotate("", q, p, arrowprops=dict(arrowstyle="->", lw=1.8, color="#334155"))


rg = np.random.default_rng(7)


def bar(n, t, l, v):
    f, a = new()
    a.bar(l, v, color="#3b82f6")
    a.set_title(t, fontsize=18)
    save(f, n, t)


bar(
    "bar1",
    "月別の売上（万円）",
    [f"{i}月" for i in range(1, 13)],
    rg.integers(80, 200, 12),
)
bar(
    "bar2",
    "店舗ごとの来客数",
    ["本店", "駅前店", "東店", "西店", "南店"],
    [820, 1240, 560, 610, 430],
)


def line(n, t, s):
    f, a = new()
    [
        a.plot(range(1, 13), np.cumsum(rg.normal(1, 3, 12)) + 50, marker="o", label=x)
        for x in s
    ]
    a.legend()
    a.grid(alpha=0.3)
    a.set_title(t, fontsize=18)
    save(f, n, t)


line("line1", "気温と電気使用量の推移", ["気温", "電気使用量"])
line("line2", "問い合わせ件数の推移", ["電話", "メール", "チャット"])


def pie(n, t, l, v):
    f, a = new(7, 6)
    a.pie(v, labels=l, autopct="%d%%")
    a.set_title(t, fontsize=18)
    save(f, n, t)


pie(
    "pie1",
    "アンケート: 満足度",
    ["満足", "やや満足", "ふつう", "不満"],
    [45, 30, 18, 7],
)
pie(
    "pie2",
    "経費の内訳",
    ["人件費", "家賃", "広告", "仕入れ", "その他"],
    [40, 20, 10, 25, 5],
)


def flow(n, t, s, v=False):
    f, a = blank()
    a.set_title(t, fontsize=18)
    k = len(s)
    for i, x in enumerate(s):
        if v:
            y = 88 - i * 90 / k
            box(a, 33, y - 6, 34, 10, x)
            i < k - 1 and arr(a, (50, y - 7), (50, y - 90 / k + 5))
        else:
            w = 90 / k
            box(a, 4 + i * w, 40, w - 6, 20, x, fs=11)
            i < k - 1 and arr(a, (4 + i * w + w - 5, 50), (4 + (i + 1) * w - 1, 50))
    save(f, n, t)


flow("flow1", "経費精算の流れ", ["申請", "上長の承認", "経理の確認", "振り込み"])
flow(
    "flow2",
    "新入社員研修の手順",
    ["受付", "オリエンテーション", "座学", "実習", "振り返り"],
    True,
)
flow("flow3", "商品の返品の手順", ["受付", "検品", "返金", "在庫へ戻す"])


def org(n, t, top, m, b):
    f, a = blank()
    a.set_title(t, fontsize=18)
    box(a, 38, 78, 24, 12, top, "#fde68a")
    for i, x in enumerate(m):
        cx = 100 / len(m) * (i + 0.5)
        box(a, cx - 11, 48, 22, 11, x)
        a.plot([50, 50, cx, cx], [77, 68, 68, 60], c="#334155")
        for j, y in enumerate(b):
            box(a, cx - 10, 30 - j * 14, 20, 9, y, "#f1f5f9", 10)
    save(f, n, t)


org("org1", "組織図", ["社長"][0], ["営業部", "製造部", "総務部"], ["1課", "2課"])
org(
    "org2",
    "防災の役割分担",
    ["本部長"][0],
    ["通報係", "消火係", "避難誘導係", "救護係"],
    ["班長", "班員"],
)


def net(n, t, c, ns):
    f, a = blank(8, 7)
    a.set_title(t, fontsize=18)
    for i, x in enumerate(ns):
        th = 2 * np.pi * i / len(ns)
        px, py = 50 + 36 * np.cos(th), 47 + 36 * np.sin(th)
        a.plot([50, px], [47, py], c="#64748b", lw=2)
        box(a, px - 9, py - 5, 18, 10, x, fs=11)
    box(a, 40, 41, 20, 12, c, "#bbf7d0")
    save(f, n, t)


net(
    "net1",
    "社内ネットワーク構成図",
    "ルーター",
    ["サーバー", "PC", "プリンター", "無線AP", "電話機"],
)
net(
    "net2", "サービスの連携図", "本体", ["決済", "在庫", "配送", "会員", "分析", "通知"]
)


def gantt(n, t, s):
    f, a = new()
    x = 0
    for i, k in enumerate(s):
        d = int(rg.integers(2, 6))
        a.barh(len(s) - i, d, left=x, color=plt.cm.tab10(i))
        x += d - 1
    a.set_yticks(range(len(s), 0, -1), s)
    a.set_xlabel("週")
    a.set_title(t, fontsize=18)
    a.grid(axis="x", alpha=0.4)
    save(f, n, t)


gantt(
    "gantt1",
    "新店オープンの工程表",
    ["企画", "設計", "内装工事", "採用", "研修", "開店"],
)
gantt("gantt2", "システム更新のスケジュール", ["調査", "開発", "試験", "移行"])
f, a = blank(8, 7)
[
    a.add_patch(C(p, 25, fc=c, alpha=0.45))
    for p, c in [((37, 58), "#ef4444"), ((63, 58), "#3b82f6"), ((50, 36), "#22c55e")]
]
a.set_aspect("equal")
[
    a.text(x, y, s, fontsize=16, ha="center")
    for x, y, s in [(28, 66, "品質"), (72, 66, "価格"), (50, 22, "納期")]
]
a.set_title("3つの円の重なり", fontsize=18)
save(f, "venn", "品質・価格・納期のベン図")
f, a = blank(8, 7)
for i, (s, c) in enumerate(
    zip(
        ["理念", "方針", "計画", "日々の行動"],
        ["#7c3aed", "#2563eb", "#0891b2", "#16a34a"],
    )
):
    y = 80 - i * 20
    w = 8 + i * 11
    a.fill([50 - w - 0, 50 + w, 50 + w + 11, 50 - w - 11], [y, y, y - 19, y - 19], c=c)
    a.text(50, y - 10, s, color="w", ha="center", fontsize=15)
save(f, "pyramid", "理念のピラミッド図")
f, a = blank(8, 7)
a.plot([50, 50], [5, 95], c="k")
a.plot([5, 95], [50, 50], c="k")
[
    a.text(x, y, s, fontsize=15, ha="center")
    for x, y, s in [
        (27, 75, "重要・急がない"),
        (73, 75, "重要・急ぐ"),
        (27, 25, "どちらでもない"),
        (73, 25, "急ぐだけ"),
    ]
]
save(f, "matrix", "優先順位の4象限の表")


def plan(n, t, rs):
    f, a = blank(9, 7)
    a.set_title(t, fontsize=18)
    for x, y, w, h, s in rs:
        a.add_patch(R((x, y), w, h, fc="#f8fafc", ec="k", lw=3))
        a.text(x + w / 2, y + h / 2, s, ha="center", va="center", fontsize=14)
    save(f, n, t)


plan(
    "plan1",
    "事務所の間取り図",
    [
        (5, 50, 40, 40, "執務室"),
        (45, 65, 25, 25, "会議室"),
        (70, 65, 25, 25, "応接室"),
        (45, 50, 50, 15, "廊下"),
        (5, 10, 25, 40, "倉庫"),
        (30, 10, 30, 40, "休憩室"),
        (60, 10, 35, 40, "受付"),
    ],
)
plan(
    "plan2",
    "売り場の配置図",
    [
        (5, 75, 90, 15, "冷蔵ケース"),
        (10, 45, 15, 22, "野菜"),
        (32, 45, 15, 22, "菓子"),
        (54, 45, 15, 22, "飲料"),
        (76, 45, 15, 22, "日用品"),
        (10, 12, 40, 14, "レジ"),
        (70, 8, 20, 14, "入口"),
    ],
)
f, a = blank(9, 6)
a.set_title("避難経路図", fontsize=18)
[
    a.add_patch(R(p, 25, 30, fc="#fff7ed", ec="k", lw=2))
    for p in [(5, 55), (35, 55), (65, 55), (5, 8), (35, 8)]
]
[
    a.annotate(
        "", (q, 46), (p, 46), arrowprops=dict(arrowstyle="-|>", lw=5, color="#16a34a")
    )
    for p, q in [(8, 35), (38, 65), (68, 90)]
]
box(a, 80, 15, 15, 12, "非常口", "#16a34a", 15, "w")
a.text(20, 70, "会議室", ha="center")
a.text(47, 70, "事務室", ha="center")
save(f, "evac", "避難経路図")


# 画面の写し
def scr(bg="#f8fafc", bar="#1e3a8a", t="社内ポータル"):
    f, a = blank(10, 6.2, bg)
    a.add_patch(R((0, 92), 100, 8, fc=bar))
    a.text(2, 96, t, color="w", va="center", fontsize=13)
    return f, a


f, a = scr()
box(a, 32, 22, 36, 58, "", "white")
a.text(50, 72, "ログイン", ha="center", fontsize=20)
box(a, 36, 55, 28, 6, "ユーザーID", "#f1f5f9", 10, "gray")
box(a, 36, 43, 28, 6, "パスワード", "#f1f5f9", 10, "gray")
box(a, 36, 29, 28, 7, "ログイン", "#2563eb", 13, "w")
save(f, "scr_login", "ログイン画面")
f, a = scr(t="カレンダー 6月")
for d in range(35):
    x, y = 2 + (d % 7) * 13.8, 74 - (d // 7) * 17
    a.add_patch(R((x, y), 13.4, 16, fc="w", ec="#cbd5e1"))
    a.text(x + 1, y + 12, str(d % 30 + 1), fontsize=9)
    d in (3, 9, 17, 24) and box(a, x + 1, y + 3, 11, 4, "会議", "#bfdbfe", 8)
save(f, "scr_cal", "カレンダーの画面")
f, a = scr(t="メール")
a.add_patch(R((0, 0), 20, 92, fc="#e2e8f0"))
[
    a.text(3, 84 - i * 8, s, fontsize=11)
    for i, s in enumerate(["受信箱", "送信済み", "下書き", "ごみ箱"])
]
[
    (
        a.plot([21, 99], [82 - i * 9] * 2, c="#cbd5e1"),
        a.text(23, 85 - i * 9, s, fontsize=11),
    )
    for i, s in enumerate(
        [
            "山田: 明日の打ち合わせ",
            "佐藤: 見積書を送ります",
            "総務: 健康診断のお知らせ",
            "鈴木: 資料の確認",
            "田中: 休暇の連絡",
            "経理: 締め日の変更",
            "広報: 社内報",
        ]
    )
]
save(f, "scr_mail", "メールの受信箱の画面")
f, a = scr(t="チャット")
[
    box(
        a,
        8 if i % 2 else 50,
        78 - i * 13,
        40,
        8,
        s,
        "#e2e8f0" if i % 2 else "#86efac",
        11,
    )
    for i, s in enumerate(
        [
            "おはようございます",
            "資料できました",
            "ありがとう！",
            "会議は3時からです",
            "了解です",
        ]
    )
]
save(f, "scr_chat", "チャットの画面")
f, a = scr("#0f172a", "#1e293b", "監視ダッシュボード")
for i in range(4):
    box(
        a,
        3 + i * 24,
        72,
        20,
        14,
        ["CPU 42%", "メモリ 68%", "応答 120ms", "エラー 0"][i],
        "#1e293b",
        13,
        "#4ade80",
    )
a.plot(np.linspace(4, 95, 60), 30 + np.cumsum(rg.normal(0, 2, 60)), c="#38bdf8", lw=2)
a.plot(np.linspace(4, 95, 60), 45 + np.cumsum(rg.normal(0, 1.5, 60)), c="#f472b6", lw=2)
save(f, "scr_dash", "監視ダッシュボードの暗い画面")
f, a = scr("#94a3b8")
box(a, 25, 35, 50, 35, "", "white")
a.text(50, 60, "！ エラーが発生しました", ha="center", fontsize=18, color="#dc2626")
a.text(50, 51, "通信できません。もう一度お試しください。", ha="center", fontsize=11)
box(a, 42, 38, 16, 7, "OK", "#2563eb", 12, "w")
save(f, "scr_err", "エラーのダイアログ")
f, a = scr(t="在庫一覧")
rows = [["品番", "品名", "在庫", "棚"]] + [
    [f"A-{100 + i}", s, str(int(rg.integers(0, 90))), f"{i % 3 + 1}番"]
    for i, s in enumerate(
        ["ノート", "ボールペン", "封筒", "付箋", "はさみ", "テープ", "ファイル"]
    )
]
[
    [
        (
            a.add_patch(
                R(
                    (4 + c * 23, 80 - r * 10),
                    23,
                    10,
                    fc="#dbeafe" if r == 0 else "w",
                    ec="#94a3b8",
                )
            ),
            a.text(6 + c * 23, 85 - r * 10, v, va="center"),
        )
        for c, v in enumerate(x)
    ]
    for r, x in enumerate(rows)
]
save(f, "scr_table", "在庫一覧の表の画面")
f, a = scr("#d9f99d", t="地図")
[
    a.plot(x, y, c="w", lw=12)
    for x, y in [
        ([0, 100], [30, 50]),
        ([30, 45], [0, 92]),
        ([75, 65], [0, 92]),
        ([0, 100], [75, 68]),
    ]
]
a.fill([0, 100, 100, 0], [8, 22, 14, 0], c="#7dd3fc")
a.plot(52, 57, "v", ms=26, c="#dc2626")
a.text(55, 60, "目的地", fontsize=14)
save(f, "scr_map", "目的地に印を付けた地図の画面")
f, a = scr(t="休暇の申請フォーム")
[
    (
        a.text(8, 82 - i * 14, s, fontsize=12),
        box(a, 30, 79 - i * 14, 55, 7, "", "white"),
    )
    for i, s in enumerate(["氏名", "種類", "開始日", "終了日", "理由"])
]
box(a, 42, 8, 18, 7, "送信", "#16a34a", 13, "w")
save(f, "scr_form", "休暇の申請フォームの画面")
f, a = scr(t="ファイル一覧")
[
    (
        box(a, 6 + (i % 5) * 18.5, 60 - (i // 5) * 28, 10, 14, "", "#fcd34d"),
        a.text(11 + (i % 5) * 18.5, 55 - (i // 5) * 28, s, ha="center", fontsize=10),
    )
    for i, s in enumerate(
        [
            "総務",
            "営業",
            "経理",
            "写真",
            "議事録",
            "研修",
            "契約",
            "広報",
            "共有",
            "旧資料",
        ]
    )
]
save(f, "scr_files", "フォルダが並んだ画面")
# 社内研修の図
f, a = blank(9, 6, "#fefce8")
a.set_title("正しい持ち上げ方", fontsize=20)
for x, ok in ((25, 0), (72, 1)):
    a.add_patch(C((x, 75), 5, fc="#fcd34d", ec="k"))
    a.plot([x, x - 12 if not ok else x - 2], [70, 48], c="k", lw=5)
    a.plot(
        [
            x - 12 if not ok else x - 2,
            x - 12 if not ok else x + 6,
            x - 12 if not ok else x - 3,
        ],
        [48, 32, 18],
        c="k",
        lw=5,
    )
    a.add_patch(R((x + 4, 24 if not ok else 45), 16, 14, fc="#d97706", ec="k"))
    a.plot([x, x + 8], [66, 38 if not ok else 58], c="k", lw=4)
    a.text(
        x,
        5,
        "○ ひざを曲げる" if ok else "× 腰を曲げる",
        ha="center",
        fontsize=16,
        color="#16a34a" if ok else "#dc2626",
    )
save(f, "tr_lift", "荷物の正しい持ち上げ方の研修の図")
f, a = blank(9, 6)
a.set_title("手洗いの手順", fontsize=20)
[
    (
        a.add_patch(
            C((18 + (i % 3) * 32, 68 - (i // 3) * 42), 13, fc="#bae6fd", ec="#0284c7")
        ),
        a.text(
            18 + (i % 3) * 32,
            68 - (i // 3) * 42,
            f"{i + 1}\n{s}",
            ha="center",
            va="center",
            fontsize=12,
        ),
    )
    for i, s in enumerate(
        ["水でぬらす", "石けんをつける", "手のひら", "指の間", "すすぐ", "ふく"]
    )
]
save(f, "tr_wash", "手洗いの手順の図")
f, a = blank(8, 7)
a.set_title("PDCAサイクル", fontsize=20)
a.set_aspect("equal")
for i, (s, c) in enumerate(
    zip(["計画", "実行", "確認", "改善"], ["#60a5fa", "#34d399", "#fbbf24", "#f87171"])
):
    th = np.pi / 2 - i * np.pi / 2
    box(a, 50 + 30 * np.cos(th) - 11, 47 + 30 * np.sin(th) - 7, 22, 14, s, c, 17)
    t2 = th - np.pi / 4
    a.text(
        50 + 30 * np.cos(t2),
        47 + 30 * np.sin(t2),
        "→",
        rotation=np.degrees(t2) - 90,
        fontsize=26,
        ha="center",
        va="center",
    )
save(f, "tr_pdca", "PDCAの循環の図")
f, a = blank(9, 6, "#fffbeb")
a.set_title("火の三角形", fontsize=20)
a.fill([50, 15, 85], [88, 20, 20], fc="#fb923c", ec="#b91c1c", lw=4)
a.text(50, 42, "燃焼", fontsize=28, ha="center", color="w")
[
    a.text(x, y, s, fontsize=16, ha="center")
    for x, y, s in [(22, 55, "熱"), (78, 55, "酸素"), (50, 10, "燃えるもの")]
]
save(f, "tr_fire", "燃焼の三要素の図")
f, a = new()
a.barh(["営業", "開発", "総務", "経理"], [42, 65, 18, 12], color="#f97316")
a.set_title("部署ごとの人数", fontsize=18)
save(f, "hbar", "部署ごとの人数の横棒グラフ")
f, a = new()
x = rg.normal(50, 15, 60)
a.scatter(x, x * 0.8 + rg.normal(0, 8, 60))
a.set_title("広告費と売上の関係", fontsize=18)
save(f, "scatter", "広告費と売上の散布図")
f, a = new()
a.imshow(rg.random((5, 12)), cmap="YlOrRd")
a.set_yticks(range(5), ["月", "火", "水", "木", "金"])
a.set_title("曜日と時間ごとの混み具合", fontsize=18)
save(f, "heat", "混み具合のヒートマップ")
f = plt.figure(figsize=(7, 6))
a = f.add_subplot(polar=True)
th = np.linspace(0, 2 * np.pi, 6)
v = [4, 3, 5, 2, 4, 4]
a.plot(th, v, c="#7c3aed")
a.fill(th, v, alpha=0.3, color="#7c3aed")
a.set_xticks(th[:-1], ["速さ", "正確さ", "協調", "知識", "発想"])
a.set_title("スキルの評価", fontsize=18)
save(f, "radar", "スキルのレーダーチャート")
f, a = blank(8, 7)
a.set_title("購入までの流れ（人数の減り方）", fontsize=18)
[
    (
        a.fill(
            [10 + i * 9, 90 - i * 9, 81 - i * 9, 19 + i * 9],
            [88 - i * 20] * 2 + [70 - i * 20] * 2,
            c=plt.cm.Blues(0.4 + 0.15 * i),
        ),
        a.text(50, 79 - i * 20, s, ha="center", va="center", fontsize=14),
    )
    for i, s in enumerate(["見た人", "クリック", "かごに入れた", "買った"])
]
save(f, "funnel", "購入までのじょうご型の図")
f, a = blank(10, 5)
a.set_title("会社の歩み", fontsize=18)
a.plot([5, 95], [50, 50], lw=5, c="#0ea5e9")
[
    (
        a.plot(10 + i * 20, 50, "o", ms=18, c="#0369a1"),
        a.text(10 + i * 20, 62 if i % 2 else 34, s, ha="center", fontsize=12),
    )
    for i, s in enumerate(
        ["2005 創業", "2010 移転", "2015 新工場", "2020 海外", "2025 20周年"]
    )
]
save(f, "history", "会社の歩みの年表")
f, a = blank(9, 6.5)
a.set_title("座席表", fontsize=18)
[
    box(a, 8 + (i % 4) * 23, 70 - (i // 4) * 22, 16, 12, s, "#e0e7ff", 12)
    for i, s in enumerate(
        "佐藤 鈴木 高橋 田中 伊藤 渡辺 山本 中村 小林 加藤 吉田 山田".split()
    )
]
save(f, "seat", "事務所の座席表")
f, a = scr("#1e1e1e", "#333", "main.py")
[
    a.text(6, 84 - i * 9, s, color=c, fontsize=13, family="monospace")
    for i, (s, c) in enumerate(
        [
            ("def total(items):", "#c586c0"),
            ("    s = 0", "#d4d4d4"),
            ("    for x in items:", "#c586c0"),
            ("        s += x.price", "#d4d4d4"),
            ("    return s", "#c586c0"),
            ("# test", "#6a9955"),
            ("print(total(cart))", "#dcdcaa"),
        ]
    )
]
save(f, "scr_code", "プログラムのコードの画面")
f, a = scr("#111827", "#111827", "オンライン会議")
[
    (
        a.add_patch(R((4 + (i % 3) * 32, 50 - (i // 3) * 38), 29, 34, fc=c)),
        a.add_patch(C((18 + (i % 3) * 32, 70 - (i // 3) * 38), 5, fc="#fde68a")),
        a.fill(
            [
                10 + (i % 3) * 32,
                27 + (i % 3) * 32,
                23 + (i % 3) * 32,
                14 + (i % 3) * 32,
            ],
            [51 - (i // 3) * 38] * 2 + [63 - (i // 3) * 38] * 2,
            c="#64748b",
        ),
    )
    for i, c in enumerate(
        ["#1d4ed8", "#047857", "#b45309", "#7e22ce", "#be123c", "#0f766e"]
    )
]
a.plot(50, 5, "o", ms=18, c="red")
save(f, "scr_vc", "オンライン会議の画面")
f, a = scr(t="作業ボード")
[
    (
        a.add_patch(R((3 + i * 32, 5), 29, 84, fc="#e2e8f0")),
        a.text(17 + i * 32, 83, s, ha="center", fontsize=14),
        [
            box(a, 6 + i * 32, 68 - j * 16, 23, 9, w, "white", 10)
            for j, w in enumerate(ws)
        ],
    )
    for i, (s, ws) in enumerate(
        [
            ("これから", ["看板の注文", "名札づくり", "案内の印刷"]),
            ("作業中", ["会場の下見", "予算の確認"]),
            ("完了", ["日程の決定", "講師の依頼", "告知"]),
        ]
    )
]
save(f, "scr_kanban", "付箋を並べた作業ボードの画面")
f, a = blank(9, 6)
a.set_title("水の循環", fontsize=20)
a.fill([0, 40, 40, 0], [10, 10, 28, 28], c="#38bdf8")
a.fill([40, 70, 100, 100], [10, 65, 30, 10], c="#65a30d")
a.add_patch(FB((58, 78), 24, 9, boxstyle="round,pad=2", fc="#cbd5e1"))
a.text(70, 82, "雲", ha="center", fontsize=15)
arr(a, (18, 32), (55, 76))
[a.plot([62 + i * 4, 60 + i * 4], [74, 67], c="#0284c7", lw=3) for i in range(5)]
a.text(20, 56, "蒸発", fontsize=15)
a.text(18, 17, "海", fontsize=16)
save(f, "tr_water", "水の循環の図")
f, a = blank(9, 6, "#eff6ff")
a.set_title("お辞儀の角度", fontsize=20)
[
    (
        a.plot([20 + i * 30, 20 + i * 30], [15, 50], c="k", lw=6),
        a.plot(
            [20 + i * 30, 20 + i * 30 + 28 * np.sin(np.radians(d))],
            [50, 50 + 28 * np.cos(np.radians(d))],
            c="k",
            lw=6,
        ),
        a.add_patch(
            C(
                (
                    20 + i * 30 + 34 * np.sin(np.radians(d)),
                    50 + 34 * np.cos(np.radians(d)),
                ),
                4,
                fc="#fcd34d",
                ec="k",
            )
        ),
        a.text(20 + i * 30, 5, f"{s} {d}度", ha="center", fontsize=15),
    )
    for i, (s, d) in enumerate([("会釈", 15), ("敬礼", 30), ("最敬礼", 45)])
]
save(f, "tr_bow", "お辞儀の角度の研修の図")
f, a = blank(9, 6)
a.set_title("ごみの分け方", fontsize=20)
[
    (
        a.add_patch(R((6 + i * 24, 20), 18, 40, fc=c, ec="k", lw=2)),
        a.add_patch(R((4 + i * 24, 60), 22, 6, fc=c, ec="k", lw=2)),
        a.text(15 + i * 24, 40, s, ha="center", fontsize=14, color="w"),
    )
    for i, (s, c) in enumerate(
        [
            ("燃える", "#dc2626"),
            ("プラ", "#2563eb"),
            ("びん・缶", "#16a34a"),
            ("紙", "#a16207"),
        ]
    )
]
save(f, "tr_trash", "ごみの分け方の図")
f, a = scr(t="表計算")
[a.plot([0, 100], [90 - i * 8] * 2, c="#cbd5e1") for i in range(12)]
[a.plot([10 + i * 15] * 2, [0, 92], c="#cbd5e1") for i in range(7)]
[
    a.text(12 + c * 15, 83.5 - r * 8, str(int(rg.integers(100, 999))), fontsize=11)
    for r in range(1, 9)
    for c in range(5)
]
[a.text(16 + c * 15, 84, "ABCDE"[c]) for c in range(5)]
save(f, "scr_sheet", "数字が並んだ表計算の画面")
f, a = blank(9, 6)
a.set_title("商品の部品の名前", fontsize=18)
a.add_patch(R((35, 25), 30, 40, fc="#93c5fd", ec="k", lw=2))
a.add_patch(R((42, 65), 16, 8, fc="#64748b", ec="k", lw=2))
a.plot([65, 75, 75, 65], [55, 55, 35, 35], c="k", lw=5)
[
    (a.annotate(s, p, q, fontsize=14, arrowprops=dict(arrowstyle="-")))
    for s, p, q in [
        ("ふた", (50, 70), (15, 78)),
        ("本体", (40, 45), (8, 45)),
        ("取っ手", (75, 45), (86, 55)),
    ]
]
save(f, "parts", "水筒の部品の名前の図")
json.dump(meta, open(out.parent / "diagram.json", "w"), ensure_ascii=False, indent=0)
print(len(meta))
