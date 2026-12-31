"""流した結果を数える。Shiki のコードもツールも使わず、CSV とできた pptx だけから照合する。

使い方: cd ingestion-worker && uv run python ../eval/pptx-template/score.py <結果のフォルダ>
（できた pptx の画像と、あふれの確認に LibreOffice と poppler を使う）
"""

import csv
import json
import re
import subprocess
import sys
from collections import Counter
from datetime import date
from pathlib import Path

from pptx import Presentation

HERE = Path(__file__).parent


def rows(name: str) -> list[dict[str, str]]:
    with open(HERE / "samples" / name, encoding="utf-8") as f:
        return list(csv.DictReader(f))


def day(raw: str) -> str:
    d = date.fromisoformat(raw)
    return f"{d.month}月{d.day}日"


def expected(case: str) -> tuple[list[str], list[list[str]]]:
    """紙に出るはずの値と表を、CSV から数え直す。"""
    if case == "event":
        picked = sorted((r for r in rows("event.csv") if r["開催日"] == "2027-01-23"), key=lambda r: r["開始"])
        low = min(int(r["参加費"]) for r in picked)
        values = [f"{day('2027-01-23')}　こもれび 2階", f"この日の催しは全部で {len(picked)} 件。参加費は {low} 円から。"]
        table = [[f"{r['開始']}〜{r['終了']}", r["催し"], r["場所"], f"{r['定員']}名", f"{int(r['参加費']):,}円"] for r in picked]
    elif case == "training":
        name = "伝わる資料の作り方"
        picked = sorted((r for r in rows("training.csv") if r["研修名"] == name), key=lambda r: r["開始"])
        total = sum(int(r["分"]) for r in picked)
        values = [name, day(picked[0]["開催日"]), "第1会議室", f"全{len(picked)}コマ・{total}分"]
        table = [[r["開始"], r["内容"], r["進め方"], r["分"]] for r in picked]
    else:
        name = "持ち歩ける保温カップ"
        picked = [r for r in rows("product.csv") if r["商品名"] == name]
        picked.sort(key=lambda r: (int(r["価格"]), r["発売日"], r["色"]))
        low = min(int(r["価格"]) for r in picked)
        values = [name, f"全{len(picked)}種類", f"{low:,}円から"]
        table = [[r["色"], r["大きさ"], f"{int(r['価格']):,}円", day(r["発売日"])] for r in picked]
    return values, table


def same(text: str) -> str:
    """書き方の違い（日付の年の有無）をそろえる。数字そのものは変えない。"""
    return text.replace("2027年", "")


def check_file(case: str, path: Path) -> list[str]:
    """数字と表の誤り（空なら一致）。"""
    slide = Presentation(path).slides[0]
    values, table = expected(case)
    texts = [same(s.text_frame.text) for s in slide.shapes if s.has_text_frame]
    wrong = [f"値「{v}」が無い" for v in values if v not in texts]
    found = [[same(c.text) for c in r.cells] for s in slide.shapes if s.has_table for r in s.table.rows][1:]
    # 並び順の同じ行（価格も発売日も同じ色違い）の前後は、どちらでも正しい。
    if Counter(map(tuple, found)) != Counter(map(tuple, table)):
        wrong.append(f"表が違う: {found}")
    if any("{{" in t for t in texts):
        wrong.append("{{ が残っている")
    return wrong


def overflow(path: Path) -> list[str]:
    """描いた字が、どの枠の中にも入っていない語（はみ出し）。画像も作る。"""
    for command in (
        ["soffice", "--headless", "--convert-to", "pdf", "--outdir", str(path.parent), str(path)],
        ["pdftoppm", "-r", "80", "-png", "-singlefile", str(path.with_suffix(".pdf")), str(path.with_suffix(""))],
    ):
        subprocess.run(command, check=True, capture_output=True)
    out = subprocess.run(
        ["pdftotext", "-bbox", str(path.with_suffix(".pdf")), "-"], check=True, capture_output=True, text=True
    ).stdout
    path.with_suffix(".pdf").unlink()
    boxes = [
        (s.left / 12700, s.top / 12700, (s.left + s.width) / 12700, (s.top + s.height) / 12700)
        for s in Presentation(path).slides[0].shapes
        if s.has_table or (s.has_text_frame and s.text_frame.text)
    ]
    slack = 2.0
    bad = []
    for m in re.finditer(r'<word xMin="(.+?)" yMin="(.+?)" xMax="(.+?)" yMax="(.+?)">(.*?)</word>', out):
        x0, y0, x1, y1 = (float(v) for v in m.groups()[:4])
        # 行の末の句読点は、枠の右へ半分ほどぶら下げて組まれる（日本語の組版）。はみ出しに数えない。
        if m[5][-1:] in "、。":
            x1 -= y1 - y0
        # 上下は字の四角ではなく中心線で見る（書体の四角は、見える字より大きい）。
        middle, half = (y0 + y1) / 2, (y1 - y0) * 0.3
        inside = any(
            b[0] - slack <= x0 and x1 <= b[2] + slack and b[1] - slack <= middle - half and middle + half <= b[3] + slack
            for b in boxes
        )
        if not inside:
            bad.append(m[5])
    return bad


def main(folder: Path) -> None:
    summary = []
    for path in sorted(folder.glob("*-[0-9]*.json")):
        r = json.loads(path.read_text())
        calls = r.get("calls") or []
        creates = [c for c in calls if c["name"] == "pptx.create"]
        made = path.with_suffix(".pptx")
        summary.append({
            "id": r["id"],
            "made": r["made"],
            "rewrites": max(len(creates) - 1, 0),
            "approvals": len(r["approvals"]),
            "seconds": round((r.get("elapsed_ms") or 0) / 1000),
            "tokens": r.get("tokens"),
            "tools": len(calls),
            "opened": r.get("opened"),
            "used_slide": any(c["name"] == "save_slide" for c in calls),
            "wrong": check_file(r["case"], made) if made.exists() else None,
            "overflow": overflow(made) if made.exists() else None,
            "unsourced": sorted({n for a in r["approvals"] for t in a["content"]["texts"] for n in t["unsourced"]}),
            "texts": {t["slot"]: t["text"] for a in r["approvals"][-1:] for t in a["content"]["texts"]},
        })  # fmt: skip
    (folder / "summary.json").write_text(json.dumps(summary, ensure_ascii=False, indent=2) + "\n")
    print("| 回 | できた | 書き直し | 承認 | 秒 | トークン（入力/出力） | 数字と表の誤り | あふれ | 出どころの無い数字 |")
    print("|---|---|---|---|---|---|---|---|---|")
    for s in summary:
        t = s["tokens"] or {}
        print(
            f"| {s['id']} | {'○' if s['made'] else '×'} | {s['rewrites']} | {s['approvals']} | {s['seconds']} | "
            f"{t.get('input', '-')}/{t.get('output', '-')} | {'—' if s['wrong'] is None else '、'.join(s['wrong']) or '0'} | "
            f"{'—' if s['overflow'] is None else '、'.join(s['overflow']) or '0'} | {'、'.join(s['unsourced']) or 'なし'} |"
        )
    made = [s for s in summary if s["made"]]
    print(f"\nできた: {len(made)}/{len(summary)}")


if __name__ == "__main__":
    main(Path(sys.argv[1]))
