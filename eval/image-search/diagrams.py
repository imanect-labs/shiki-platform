"""評価に使う図と画面の写し 50 枚を描く（架空の会社・自作）。

使い方: python diagrams.py <出力先のフォルダ>

`data/manifest.json` のハッシュと合うように、同じ入力から同じ画像を作る。乱数は 1 本を順に使い回すので、
描く順（main の並び）を変えると中身が変わる。
"""

import pathlib
import sys

import matplotlib
import numpy as np

matplotlib.use("Agg")
import matplotlib.pyplot as plt  # noqa: E402
from matplotlib import font_manager  # noqa: E402
from matplotlib.patches import Circle, FancyBboxPatch, Rectangle  # noqa: E402

rng = np.random.default_rng(7)
out_dir = pathlib.Path("set/images")


def fix_style():
    """描き方の設定を固定する。機械ごとの matplotlibrc が混ざると、同じ版でもハッシュが合わなくなる。"""
    matplotlib.rcdefaults()
    plt.rcParams["text.hinting"] = "no_hinting"


def use_japanese_font():
    # ほかの日本語フォントでも描けるが、文字の形が変わって manifest のハッシュと合わなくなる。
    for font in font_manager.fontManager.ttflist:
        if "zenhei" in font.fname.lower():
            plt.rcParams["font.family"] = font_manager.FontProperties(fname=font.fname).get_name()
            plt.rcParams["axes.unicode_minus"] = False
            return
    sys.exit("WenQuanYi Zen Hei が無い（Debian / Ubuntu なら apt install fonts-wqy-zenhei）")


def new(w=9, h=6, bg="white"):
    fig, ax = plt.subplots(figsize=(w, h))
    fig.patch.set_facecolor(bg)
    return fig, ax


def blank(w=9, h=6, bg="white"):
    fig, ax = new(w, h, bg)
    ax.axis("off")
    ax.set_xlim(0, 100)
    ax.set_ylim(0, 100)
    return fig, ax


def save(fig, name):
    fig.savefig(out_dir / f"dg_{name}.png", dpi=100)
    plt.close(fig)


def box(ax, x, y, w, h, text, c="#dbeafe", fs=13, tc="black"):
    ax.add_patch(FancyBboxPatch((x, y), w, h, boxstyle="round,pad=0.4", fc=c, ec="#334155"))
    ax.text(x + w / 2, y + h / 2, text, ha="center", va="center", fontsize=fs, color=tc)


def arrow(ax, p, q):
    ax.annotate("", q, p, arrowprops=dict(arrowstyle="->", lw=1.8, color="#334155"))


def bar(name, title, labels, values):
    fig, ax = new()
    ax.bar(labels, values, color="#3b82f6")
    ax.set_title(title, fontsize=18)
    save(fig, name)


def line(name, title, s):
    fig, ax = new()
    for x in s:
        ax.plot(range(1, 13), np.cumsum(rng.normal(1, 3, 12)) + 50, marker="o", label=x)
    ax.legend()
    ax.grid(alpha=0.3)
    ax.set_title(title, fontsize=18)
    save(fig, name)


def pie(name, title, labels, values):
    fig, ax = new(7, 6)
    ax.pie(values, labels=labels, autopct="%d%%")
    ax.set_title(title, fontsize=18)
    save(fig, name)


def flow(name, title, s, v=False):
    fig, ax = blank()
    ax.set_title(title, fontsize=18)
    k = len(s)
    for i, x in enumerate(s):
        if v:
            y = 88 - i * 90 / k
            box(ax, 33, y - 6, 34, 10, x)
            if i < k - 1:
                arrow(ax, (50, y - 7), (50, y - 90 / k + 5))
        else:
            w = 90 / k
            box(ax, 4 + i * w, 40, w - 6, 20, x, fs=11)
            if i < k - 1:
                arrow(ax, (4 + i * w + w - 5, 50), (4 + (i + 1) * w - 1, 50))
    save(fig, name)


def org(name, title, top, m, b):
    fig, ax = blank()
    ax.set_title(title, fontsize=18)
    box(ax, 38, 78, 24, 12, top, "#fde68a")
    for i, x in enumerate(m):
        cx = 100 / len(m) * (i + 0.5)
        box(ax, cx - 11, 48, 22, 11, x)
        ax.plot([50, 50, cx, cx], [77, 68, 68, 60], c="#334155")
        for j, y in enumerate(b):
            box(ax, cx - 10, 30 - j * 14, 20, 9, y, "#f1f5f9", 10)
    save(fig, name)


def net(name, title, c, ns):
    fig, ax = blank(8, 7)
    ax.set_title(title, fontsize=18)
    for i, x in enumerate(ns):
        th = 2 * np.pi * i / len(ns)
        px, py = (50 + 36 * np.cos(th), 47 + 36 * np.sin(th))
        ax.plot([50, px], [47, py], c="#64748b", lw=2)
        box(ax, px - 9, py - 5, 18, 10, x, fs=11)
    box(ax, 40, 41, 20, 12, c, "#bbf7d0")
    save(fig, name)


def gantt(name, title, s):
    fig, ax = new()
    x = 0
    for i in range(len(s)):
        d = int(rng.integers(2, 6))
        ax.barh(len(s) - i, d, left=x, color=plt.cm.tab10(i))
        x += d - 1
    ax.set_yticks(range(len(s), 0, -1), s)
    ax.set_xlabel("週")
    ax.set_title(title, fontsize=18)
    ax.grid(axis="x", alpha=0.4)
    save(fig, name)


def draw_venn():
    """品質・価格・納期のベン図"""
    fig, ax = blank(8, 7)
    for p, c in [((37, 58), "#ef4444"), ((63, 58), "#3b82f6"), ((50, 36), "#22c55e")]:
        ax.add_patch(Circle(p, 25, fc=c, alpha=0.45))
    ax.set_aspect("equal")
    for x, y, s in [(28, 66, "品質"), (72, 66, "価格"), (50, 22, "納期")]:
        ax.text(x, y, s, fontsize=16, ha="center")
    ax.set_title("3つの円の重なり", fontsize=18)
    save(fig, "venn")


def draw_pyramid():
    """理念のピラミッド図"""
    fig, ax = blank(8, 7)
    for i, (s, c) in enumerate(
        zip(
            ["理念", "方針", "計画", "日々の行動"],
            ["#7c3aed", "#2563eb", "#0891b2", "#16a34a"],
            strict=True,
        )
    ):
        y = 80 - i * 20
        w = 8 + i * 11
        ax.fill([50 - w - 0, 50 + w, 50 + w + 11, 50 - w - 11], [y, y, y - 19, y - 19], c=c)
        ax.text(50, y - 10, s, color="w", ha="center", fontsize=15)
    save(fig, "pyramid")


def draw_matrix():
    """優先順位の4象限の表"""
    fig, ax = blank(8, 7)
    ax.plot([50, 50], [5, 95], c="k")
    ax.plot([5, 95], [50, 50], c="k")
    for x, y, s in [
        (27, 75, "重要・急がない"),
        (73, 75, "重要・急ぐ"),
        (27, 25, "どちらでもない"),
        (73, 25, "急ぐだけ"),
    ]:
        ax.text(x, y, s, fontsize=15, ha="center")
    save(fig, "matrix")


def plan(name, title, rs):
    fig, ax = blank(9, 7)
    ax.set_title(title, fontsize=18)
    for x, y, w, h, s in rs:
        ax.add_patch(Rectangle((x, y), w, h, fc="#f8fafc", ec="k", lw=3))
        ax.text(x + w / 2, y + h / 2, s, ha="center", va="center", fontsize=14)
    save(fig, name)


def draw_evac():
    """避難経路図"""
    fig, ax = blank(9, 6)
    ax.set_title("避難経路図", fontsize=18)
    for p in [(5, 55), (35, 55), (65, 55), (5, 8), (35, 8)]:
        ax.add_patch(Rectangle(p, 25, 30, fc="#fff7ed", ec="k", lw=2))
    for p, q in [(8, 35), (38, 65), (68, 90)]:
        ax.annotate("", (q, 46), (p, 46), arrowprops=dict(arrowstyle="-|>", lw=5, color="#16a34a"))
    box(ax, 80, 15, 15, 12, "非常口", "#16a34a", 15, "w")
    ax.text(20, 70, "会議室", ha="center")
    ax.text(47, 70, "事務室", ha="center")
    save(fig, "evac")


def screen(bg="#f8fafc", bar="#1e3a8a", title="社内ポータル"):
    """画面の写しの下地（上の帯と題）。"""
    fig, ax = blank(10, 6.2, bg)
    ax.add_patch(Rectangle((0, 92), 100, 8, fc=bar))
    ax.text(2, 96, title, color="w", va="center", fontsize=13)
    return fig, ax


def draw_scr_login():
    """ログイン画面"""
    fig, ax = screen()
    box(ax, 32, 22, 36, 58, "", "white")
    ax.text(50, 72, "ログイン", ha="center", fontsize=20)
    box(ax, 36, 55, 28, 6, "ユーザーID", "#f1f5f9", 10, "gray")
    box(ax, 36, 43, 28, 6, "パスワード", "#f1f5f9", 10, "gray")
    box(ax, 36, 29, 28, 7, "ログイン", "#2563eb", 13, "w")
    save(fig, "scr_login")


def draw_scr_cal():
    """カレンダーの画面"""
    fig, ax = screen(title="カレンダー 6月")
    for d in range(35):
        x, y = (2 + d % 7 * 13.8, 74 - d // 7 * 17)
        ax.add_patch(Rectangle((x, y), 13.4, 16, fc="w", ec="#cbd5e1"))
        ax.text(x + 1, y + 12, str(d % 30 + 1), fontsize=9)
        if d in (3, 9, 17, 24):
            box(ax, x + 1, y + 3, 11, 4, "会議", "#bfdbfe", 8)
    save(fig, "scr_cal")


def draw_scr_mail():
    """メールの受信箱の画面"""
    fig, ax = screen(title="メール")
    ax.add_patch(Rectangle((0, 0), 20, 92, fc="#e2e8f0"))
    for i, s in enumerate(["受信箱", "送信済み", "下書き", "ごみ箱"]):
        ax.text(3, 84 - i * 8, s, fontsize=11)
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
    ):
        ax.plot([21, 99], [82 - i * 9] * 2, c="#cbd5e1")
        ax.text(23, 85 - i * 9, s, fontsize=11)
    save(fig, "scr_mail")


def draw_scr_chat():
    """チャットの画面"""
    fig, ax = screen(title="チャット")
    for i, s in enumerate(
        ["おはようございます", "資料できました", "ありがとう！", "会議は3時からです", "了解です"]
    ):
        box(ax, 8 if i % 2 else 50, 78 - i * 13, 40, 8, s, "#e2e8f0" if i % 2 else "#86efac", 11)
    save(fig, "scr_chat")


def draw_scr_dash():
    """監視ダッシュボードの暗い画面"""
    fig, ax = screen("#0f172a", "#1e293b", "監視ダッシュボード")
    for i in range(4):
        box(
            ax,
            3 + i * 24,
            72,
            20,
            14,
            ["CPU 42%", "メモリ 68%", "応答 120ms", "エラー 0"][i],
            "#1e293b",
            13,
            "#4ade80",
        )
    ax.plot(np.linspace(4, 95, 60), 30 + np.cumsum(rng.normal(0, 2, 60)), c="#38bdf8", lw=2)
    ax.plot(np.linspace(4, 95, 60), 45 + np.cumsum(rng.normal(0, 1.5, 60)), c="#f472b6", lw=2)
    save(fig, "scr_dash")


def draw_scr_err():
    """エラーのダイアログ"""
    fig, ax = screen("#94a3b8")
    box(ax, 25, 35, 50, 35, "", "white")
    ax.text(50, 60, "！ エラーが発生しました", ha="center", fontsize=18, color="#dc2626")
    ax.text(50, 51, "通信できません。もう一度お試しください。", ha="center", fontsize=11)
    box(ax, 42, 38, 16, 7, "OK", "#2563eb", 12, "w")
    save(fig, "scr_err")


def draw_scr_table():
    """在庫一覧の表の画面"""
    fig, ax = screen(title="在庫一覧")
    rows = [["品番", "品名", "在庫", "棚"]] + [
        [f"A-{100 + i}", s, str(int(rng.integers(0, 90))), f"{i % 3 + 1}番"]
        for i, s in enumerate(
            ["ノート", "ボールペン", "封筒", "付箋", "はさみ", "テープ", "ファイル"]
        )
    ]
    for r, x in enumerate(rows):
        for c, v in enumerate(x):
            ax.add_patch(
                Rectangle(
                    (4 + c * 23, 80 - r * 10), 23, 10, fc="#dbeafe" if r == 0 else "w", ec="#94a3b8"
                )
            )
            ax.text(6 + c * 23, 85 - r * 10, v, va="center")
    save(fig, "scr_table")


def draw_scr_map():
    """目的地に印を付けた地図の画面"""
    fig, ax = screen("#d9f99d", title="地図")
    for x, y in [
        ([0, 100], [30, 50]),
        ([30, 45], [0, 92]),
        ([75, 65], [0, 92]),
        ([0, 100], [75, 68]),
    ]:
        ax.plot(x, y, c="w", lw=12)
    ax.fill([0, 100, 100, 0], [8, 22, 14, 0], c="#7dd3fc")
    ax.plot(52, 57, "v", ms=26, c="#dc2626")
    ax.text(55, 60, "目的地", fontsize=14)
    save(fig, "scr_map")


def draw_scr_form():
    """休暇の申請フォームの画面"""
    fig, ax = screen(title="休暇の申請フォーム")
    for i, s in enumerate(["氏名", "種類", "開始日", "終了日", "理由"]):
        ax.text(8, 82 - i * 14, s, fontsize=12)
        box(ax, 30, 79 - i * 14, 55, 7, "", "white")
    box(ax, 42, 8, 18, 7, "送信", "#16a34a", 13, "w")
    save(fig, "scr_form")


def draw_scr_files():
    """フォルダが並んだ画面"""
    fig, ax = screen(title="ファイル一覧")
    for i, s in enumerate(
        ["総務", "営業", "経理", "写真", "議事録", "研修", "契約", "広報", "共有", "旧資料"]
    ):
        box(ax, 6 + i % 5 * 18.5, 60 - i // 5 * 28, 10, 14, "", "#fcd34d")
        ax.text(11 + i % 5 * 18.5, 55 - i // 5 * 28, s, ha="center", fontsize=10)
    save(fig, "scr_files")


def draw_tr_lift():
    """荷物の正しい持ち上げ方の研修の図"""
    fig, ax = blank(9, 6, "#fefce8")
    ax.set_title("正しい持ち上げ方", fontsize=20)
    for x, ok in ((25, 0), (72, 1)):
        ax.add_patch(Circle((x, 75), 5, fc="#fcd34d", ec="k"))
        ax.plot([x, x - 12 if not ok else x - 2], [70, 48], c="k", lw=5)
        ax.plot(
            [x - 12 if not ok else x - 2, x - 12 if not ok else x + 6, x - 12 if not ok else x - 3],
            [48, 32, 18],
            c="k",
            lw=5,
        )
        ax.add_patch(Rectangle((x + 4, 24 if not ok else 45), 16, 14, fc="#d97706", ec="k"))
        ax.plot([x, x + 8], [66, 38 if not ok else 58], c="k", lw=4)
        ax.text(
            x,
            5,
            "○ ひざを曲げる" if ok else "× 腰を曲げる",
            ha="center",
            fontsize=16,
            color="#16a34a" if ok else "#dc2626",
        )
    save(fig, "tr_lift")


def draw_tr_wash():
    """手洗いの手順の図"""
    fig, ax = blank(9, 6)
    ax.set_title("手洗いの手順", fontsize=20)
    for i, s in enumerate(["水でぬらす", "石けんをつける", "手のひら", "指の間", "すすぐ", "ふく"]):
        ax.add_patch(Circle((18 + i % 3 * 32, 68 - i // 3 * 42), 13, fc="#bae6fd", ec="#0284c7"))
        ax.text(
            18 + i % 3 * 32,
            68 - i // 3 * 42,
            f"{i + 1}\n{s}",
            ha="center",
            va="center",
            fontsize=12,
        )
    save(fig, "tr_wash")


def draw_tr_pdca():
    """PDCAの循環の図"""
    fig, ax = blank(8, 7)
    ax.set_title("PDCAサイクル", fontsize=20)
    ax.set_aspect("equal")
    for i, (s, c) in enumerate(
        zip(
            ["計画", "実行", "確認", "改善"],
            ["#60a5fa", "#34d399", "#fbbf24", "#f87171"],
            strict=True,
        )
    ):
        th = np.pi / 2 - i * np.pi / 2
        box(ax, 50 + 30 * np.cos(th) - 11, 47 + 30 * np.sin(th) - 7, 22, 14, s, c, 17)
        t2 = th - np.pi / 4
        ax.text(
            50 + 30 * np.cos(t2),
            47 + 30 * np.sin(t2),
            "→",
            rotation=np.degrees(t2) - 90,
            fontsize=26,
            ha="center",
            va="center",
        )
    save(fig, "tr_pdca")


def draw_tr_fire():
    """燃焼の三要素の図"""
    fig, ax = blank(9, 6, "#fffbeb")
    ax.set_title("火の三角形", fontsize=20)
    ax.fill([50, 15, 85], [88, 20, 20], fc="#fb923c", ec="#b91c1c", lw=4)
    ax.text(50, 42, "燃焼", fontsize=28, ha="center", color="w")
    for x, y, s in [(22, 55, "熱"), (78, 55, "酸素"), (50, 10, "燃えるもの")]:
        ax.text(x, y, s, fontsize=16, ha="center")
    save(fig, "tr_fire")


def draw_hbar():
    """部署ごとの人数の横棒グラフ"""
    fig, ax = new()
    ax.barh(["営業", "開発", "総務", "経理"], [42, 65, 18, 12], color="#f97316")
    ax.set_title("部署ごとの人数", fontsize=18)
    save(fig, "hbar")


def draw_scatter():
    """広告費と売上の散布図"""
    fig, ax = new()
    x = rng.normal(50, 15, 60)
    ax.scatter(x, x * 0.8 + rng.normal(0, 8, 60))
    ax.set_title("広告費と売上の関係", fontsize=18)
    save(fig, "scatter")


def draw_heat():
    """混み具合のヒートマップ"""
    fig, ax = new()
    ax.imshow(rng.random((5, 12)), cmap="YlOrRd")
    ax.set_yticks(range(5), ["月", "火", "水", "木", "金"])
    ax.set_title("曜日と時間ごとの混み具合", fontsize=18)
    save(fig, "heat")


def draw_radar():
    """スキルのレーダーチャート"""
    fig = plt.figure(figsize=(7, 6))
    ax = fig.add_subplot(polar=True)
    th = np.linspace(0, 2 * np.pi, 6)
    v = [4, 3, 5, 2, 4, 4]
    ax.plot(th, v, c="#7c3aed")
    ax.fill(th, v, alpha=0.3, color="#7c3aed")
    ax.set_xticks(th[:-1], ["速さ", "正確さ", "協調", "知識", "発想"])
    ax.set_title("スキルの評価", fontsize=18)
    save(fig, "radar")


def draw_funnel():
    """購入までのじょうご型の図"""
    fig, ax = blank(8, 7)
    ax.set_title("購入までの流れ（人数の減り方）", fontsize=18)
    for i, s in enumerate(["見た人", "クリック", "かごに入れた", "買った"]):
        ax.fill(
            [10 + i * 9, 90 - i * 9, 81 - i * 9, 19 + i * 9],
            [88 - i * 20] * 2 + [70 - i * 20] * 2,
            c=plt.cm.Blues(0.4 + 0.15 * i),
        )
        ax.text(50, 79 - i * 20, s, ha="center", va="center", fontsize=14)
    save(fig, "funnel")


def draw_history():
    """会社の歩みの年表"""
    fig, ax = blank(10, 5)
    ax.set_title("会社の歩み", fontsize=18)
    ax.plot([5, 95], [50, 50], lw=5, c="#0ea5e9")
    for i, s in enumerate(["2005 創業", "2010 移転", "2015 新工場", "2020 海外", "2025 20周年"]):
        ax.plot(10 + i * 20, 50, "o", ms=18, c="#0369a1")
        ax.text(10 + i * 20, 62 if i % 2 else 34, s, ha="center", fontsize=12)
    save(fig, "history")


def draw_seat():
    """事務所の座席表"""
    fig, ax = blank(9, 6.5)
    ax.set_title("座席表", fontsize=18)
    for i, s in enumerate(
        [
            "佐藤",
            "鈴木",
            "高橋",
            "田中",
            "伊藤",
            "渡辺",
            "山本",
            "中村",
            "小林",
            "加藤",
            "吉田",
            "山田",
        ]
    ):
        box(ax, 8 + i % 4 * 23, 70 - i // 4 * 22, 16, 12, s, "#e0e7ff", 12)
    save(fig, "seat")


def draw_scr_code():
    """プログラムのコードの画面"""
    fig, ax = screen("#1e1e1e", "#333", "main.py")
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
    ):
        ax.text(6, 84 - i * 9, s, color=c, fontsize=13, family="monospace")
    save(fig, "scr_code")


def draw_scr_vc():
    """オンライン会議の画面"""
    fig, ax = screen("#111827", "#111827", "オンライン会議")
    for i, c in enumerate(["#1d4ed8", "#047857", "#b45309", "#7e22ce", "#be123c", "#0f766e"]):
        ax.add_patch(Rectangle((4 + i % 3 * 32, 50 - i // 3 * 38), 29, 34, fc=c))
        ax.add_patch(Circle((18 + i % 3 * 32, 70 - i // 3 * 38), 5, fc="#fde68a"))
        ax.fill(
            [10 + i % 3 * 32, 27 + i % 3 * 32, 23 + i % 3 * 32, 14 + i % 3 * 32],
            [51 - i // 3 * 38] * 2 + [63 - i // 3 * 38] * 2,
            c="#64748b",
        )
    ax.plot(50, 5, "o", ms=18, c="red")
    save(fig, "scr_vc")


def draw_scr_kanban():
    """付箋を並べた作業ボードの画面"""
    fig, ax = screen(title="作業ボード")
    for i, (s, ws) in enumerate(
        [
            ("これから", ["看板の注文", "名札づくり", "案内の印刷"]),
            ("作業中", ["会場の下見", "予算の確認"]),
            ("完了", ["日程の決定", "講師の依頼", "告知"]),
        ]
    ):
        ax.add_patch(Rectangle((3 + i * 32, 5), 29, 84, fc="#e2e8f0"))
        ax.text(17 + i * 32, 83, s, ha="center", fontsize=14)
        for j, w in enumerate(ws):
            box(ax, 6 + i * 32, 68 - j * 16, 23, 9, w, "white", 10)
    save(fig, "scr_kanban")


def draw_tr_water():
    """水の循環の図"""
    fig, ax = blank(9, 6)
    ax.set_title("水の循環", fontsize=20)
    ax.fill([0, 40, 40, 0], [10, 10, 28, 28], c="#38bdf8")
    ax.fill([40, 70, 100, 100], [10, 65, 30, 10], c="#65a30d")
    ax.add_patch(FancyBboxPatch((58, 78), 24, 9, boxstyle="round,pad=2", fc="#cbd5e1"))
    ax.text(70, 82, "雲", ha="center", fontsize=15)
    arrow(ax, (18, 32), (55, 76))
    for i in range(5):
        ax.plot([62 + i * 4, 60 + i * 4], [74, 67], c="#0284c7", lw=3)
    ax.text(20, 56, "蒸発", fontsize=15)
    ax.text(18, 17, "海", fontsize=16)
    save(fig, "tr_water")


def draw_tr_bow():
    """お辞儀の角度の研修の図"""
    fig, ax = blank(9, 6, "#eff6ff")
    ax.set_title("お辞儀の角度", fontsize=20)
    for i, (s, d) in enumerate([("会釈", 15), ("敬礼", 30), ("最敬礼", 45)]):
        ax.plot([20 + i * 30, 20 + i * 30], [15, 50], c="k", lw=6)
        ax.plot(
            [20 + i * 30, 20 + i * 30 + 28 * np.sin(np.radians(d))],
            [50, 50 + 28 * np.cos(np.radians(d))],
            c="k",
            lw=6,
        )
        ax.add_patch(
            Circle(
                (20 + i * 30 + 34 * np.sin(np.radians(d)), 50 + 34 * np.cos(np.radians(d))),
                4,
                fc="#fcd34d",
                ec="k",
            )
        )
        ax.text(20 + i * 30, 5, f"{s} {d}度", ha="center", fontsize=15)
    save(fig, "tr_bow")


def draw_tr_trash():
    """ごみの分け方の図"""
    fig, ax = blank(9, 6)
    ax.set_title("ごみの分け方", fontsize=20)
    for i, (s, c) in enumerate(
        [("燃える", "#dc2626"), ("プラ", "#2563eb"), ("びん・缶", "#16a34a"), ("紙", "#a16207")]
    ):
        ax.add_patch(Rectangle((6 + i * 24, 20), 18, 40, fc=c, ec="k", lw=2))
        ax.add_patch(Rectangle((4 + i * 24, 60), 22, 6, fc=c, ec="k", lw=2))
        ax.text(15 + i * 24, 40, s, ha="center", fontsize=14, color="w")
    save(fig, "tr_trash")


def draw_scr_sheet():
    """数字が並んだ表計算の画面"""
    fig, ax = screen(title="表計算")
    for i in range(12):
        ax.plot([0, 100], [90 - i * 8] * 2, c="#cbd5e1")
    for i in range(7):
        ax.plot([10 + i * 15] * 2, [0, 92], c="#cbd5e1")
    for r in range(1, 9):
        for c in range(5):
            ax.text(12 + c * 15, 83.5 - r * 8, str(int(rng.integers(100, 999))), fontsize=11)
    for c in range(5):
        ax.text(16 + c * 15, 84, "ABCDE"[c])
    save(fig, "scr_sheet")


def draw_parts():
    """水筒の部品の名前の図"""
    fig, ax = blank(9, 6)
    ax.set_title("商品の部品の名前", fontsize=18)
    ax.add_patch(Rectangle((35, 25), 30, 40, fc="#93c5fd", ec="k", lw=2))
    ax.add_patch(Rectangle((42, 65), 16, 8, fc="#64748b", ec="k", lw=2))
    ax.plot([65, 75, 75, 65], [55, 55, 35, 35], c="k", lw=5)
    for s, p, q in [
        ("ふた", (50, 70), (15, 78)),
        ("本体", (40, 45), (8, 45)),
        ("取っ手", (75, 45), (86, 55)),
    ]:
        ax.annotate(s, p, q, fontsize=14, arrowprops=dict(arrowstyle="-"))
    save(fig, "parts")


def main():
    fix_style()
    use_japanese_font()
    out_dir.mkdir(parents=True, exist_ok=True)
    bar("bar1", "月別の売上（万円）", [f"{i}月" for i in range(1, 13)], rng.integers(80, 200, 12))
    bar(
        "bar2",
        "店舗ごとの来客数",
        ["本店", "駅前店", "東店", "西店", "南店"],
        [820, 1240, 560, 610, 430],
    )
    line("line1", "気温と電気使用量の推移", ["気温", "電気使用量"])
    line("line2", "問い合わせ件数の推移", ["電話", "メール", "チャット"])
    pie("pie1", "アンケート: 満足度", ["満足", "やや満足", "ふつう", "不満"], [45, 30, 18, 7])
    pie("pie2", "経費の内訳", ["人件費", "家賃", "広告", "仕入れ", "その他"], [40, 20, 10, 25, 5])
    flow("flow1", "経費精算の流れ", ["申請", "上長の承認", "経理の確認", "振り込み"])
    flow(
        "flow2",
        "新入社員研修の手順",
        ["受付", "オリエンテーション", "座学", "実習", "振り返り"],
        True,
    )
    flow("flow3", "商品の返品の手順", ["受付", "検品", "返金", "在庫へ戻す"])
    org("org1", "組織図", "社長", ["営業部", "製造部", "総務部"], ["1課", "2課"])
    org(
        "org2",
        "防災の役割分担",
        "本部長",
        ["通報係", "消火係", "避難誘導係", "救護係"],
        ["班長", "班員"],
    )
    net(
        "net1",
        "社内ネットワーク構成図",
        "ルーター",
        ["サーバー", "PC", "プリンター", "無線AP", "電話機"],
    )
    net("net2", "サービスの連携図", "本体", ["決済", "在庫", "配送", "会員", "分析", "通知"])
    gantt("gantt1", "新店オープンの工程表", ["企画", "設計", "内装工事", "採用", "研修", "開店"])
    gantt("gantt2", "システム更新のスケジュール", ["調査", "開発", "試験", "移行"])
    draw_venn()
    draw_pyramid()
    draw_matrix()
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
    draw_evac()
    draw_scr_login()
    draw_scr_cal()
    draw_scr_mail()
    draw_scr_chat()
    draw_scr_dash()
    draw_scr_err()
    draw_scr_table()
    draw_scr_map()
    draw_scr_form()
    draw_scr_files()
    draw_tr_lift()
    draw_tr_wash()
    draw_tr_pdca()
    draw_tr_fire()
    draw_hbar()
    draw_scatter()
    draw_heat()
    draw_radar()
    draw_funnel()
    draw_history()
    draw_seat()
    draw_scr_code()
    draw_scr_vc()
    draw_scr_kanban()
    draw_tr_water()
    draw_tr_bow()
    draw_tr_trash()
    draw_scr_sheet()
    draw_parts()


if __name__ == "__main__":
    if len(sys.argv) > 1:
        out_dir = pathlib.Path(sys.argv[1])
    main()
