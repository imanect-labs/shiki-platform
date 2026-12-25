"""見本文書（架空）の原文から、評価用の PDF・docx・md を決定的に作る。

    uv run python corpus/build.py [--out DIR]

- 原文は `corpus/src/`、作る文書の一覧は `corpus/corpus.json`。生成物は既定で `corpus/out/`
  （コミットしない）。
- 文字のある PDF は reportlab 同梱の CID フォント（HeiseiKakuGo-W5・埋め込まない）で描くので、
  手元のフォントに依存しない。`invariant=1` で日時と ID を固定し、2 回作るとバイト単位で一致する。
- スキャン PDF は文字を画像に描いて貼るだけで、テキスト層を持たない。画像に描くための日本語
  TrueType フォントは `RAG_EVAL_SCAN_FONT` か既知の置き場所から探す（使ったフォントは
  `manifest.json` に記録する）。
"""

from __future__ import annotations

import argparse
import hashlib
import io
import json
import os
import random
import shutil
import subprocess
import zipfile
from dataclasses import dataclass
from pathlib import Path

CORPUS_DIR = Path(__file__).resolve().parent
SRC_DIR = CORPUS_DIR / "src"
DEFAULT_OUT = CORPUS_DIR / "out"
CID_FONT = "HeiseiKakuGo-W5"
SCAN_FONT_CANDIDATES = (
    "/usr/share/fonts/opentype/ipafont-gothic/ipag.ttf",
    "/usr/share/fonts/truetype/fonts-japanese-gothic.ttf",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
    "/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc",
)
# docx の zip に入れる日時（決定的にするため固定）。
FIXED_ZIP_DATE = (2026, 1, 1, 0, 0, 0)


def load_corpus() -> list[dict]:
    return json.loads((CORPUS_DIR / "corpus.json").read_text(encoding="utf-8"))["documents"]


def safe_child(base: Path, name: str, what: str) -> Path:
    """base 直下のファイル名だけを許す（`../x`・絶対パス・サブディレクトリを拒む）。

    corpus.json の書き方次第で、出力先の外のファイルを上書きしたり原文の置き場の外を読んだりしないため。
    """
    p = Path(name)
    if (
        not name
        or p.is_absolute()
        or p.name != name
        or name in {".", ".."}
        or "\\" in name
        or (base / name).resolve().parent != base.resolve()
    ):
        raise SystemExit(
            f"corpus.json の {what}「{name}」はディレクトリを含まないファイル名にしてください"
        )
    return base / name


# ---- 原文（Markdown の小さな部分集合）の読み取り ----


@dataclass
class Block:
    kind: str  # heading / para / list / table
    level: int = 0
    text: str = ""
    rows: list[list[str]] | None = None


def parse_markdown(text: str) -> list[Block]:
    """見出し・段落・箇条書き・表だけを読む。見本文書の原文に必要な分だけ。"""
    blocks: list[Block] = []
    lines = text.splitlines()
    i = 0
    while i < len(lines):
        line = lines[i].rstrip()
        if not line.strip():
            i += 1
            continue
        if line.startswith("#"):
            level = len(line) - len(line.lstrip("#"))
            blocks.append(Block("heading", level=level, text=line[level:].strip()))
            i += 1
        elif line.startswith("|"):
            rows: list[list[str]] = []
            while i < len(lines) and lines[i].startswith("|"):
                cells = [c.strip() for c in lines[i].strip().strip("|").split("|")]
                if not all(set(c) <= set("-: ") for c in cells):
                    rows.append(cells)
                i += 1
            blocks.append(Block("table", rows=rows))
        elif line.startswith("- "):
            blocks.append(Block("list", text=line[2:].strip()))
            i += 1
        else:
            blocks.append(Block("para", text=line.strip()))
            i += 1
    return blocks


# ---- 文字のある PDF ----


def build_text_pdf(src: Path, dest: Path) -> None:
    from reportlab.lib import colors
    from reportlab.lib.pagesizes import A4
    from reportlab.lib.styles import ParagraphStyle
    from reportlab.lib.units import mm
    from reportlab.pdfbase import pdfmetrics
    from reportlab.pdfbase.cidfonts import UnicodeCIDFont
    from reportlab.platypus import (
        ListFlowable,
        Paragraph,
        SimpleDocTemplate,
        Spacer,
        Table,
        TableStyle,
    )

    pdfmetrics.registerFont(UnicodeCIDFont(CID_FONT))
    base = ParagraphStyle("base", fontName=CID_FONT, fontSize=10.5, leading=16, wordWrap="CJK")
    heads = {
        1: ParagraphStyle("h1", parent=base, fontSize=16, leading=22, spaceAfter=8),
        2: ParagraphStyle("h2", parent=base, fontSize=13, leading=18, spaceBefore=8, spaceAfter=4),
        3: ParagraphStyle("h3", parent=base, fontSize=11.5, leading=17, spaceBefore=4),
    }
    cell = ParagraphStyle("cell", parent=base, fontSize=9.5, leading=13)

    story = []
    for b in parse_markdown(src.read_text(encoding="utf-8")):
        if b.kind == "heading":
            story.append(Paragraph(b.text, heads[min(b.level, 3)]))
        elif b.kind == "para":
            story.append(Paragraph(b.text, base))
            story.append(Spacer(1, 4))
        elif b.kind == "list":
            story.append(ListFlowable([Paragraph(b.text, base)], bulletType="bullet", start="・"))
        elif b.kind == "table":
            assert b.rows
            data = [[Paragraph(c, cell) for c in row] for row in b.rows]
            t = Table(data, repeatRows=1, hAlign="LEFT")
            t.setStyle(
                TableStyle(
                    [
                        ("GRID", (0, 0), (-1, -1), 0.5, colors.black),
                        ("BACKGROUND", (0, 0), (-1, 0), colors.HexColor("#e6e6e6")),
                        ("VALIGN", (0, 0), (-1, -1), "TOP"),
                    ]
                )
            )
            story.append(t)
            story.append(Spacer(1, 8))
    doc = SimpleDocTemplate(
        str(dest),
        pagesize=A4,
        leftMargin=20 * mm,
        rightMargin=20 * mm,
        topMargin=20 * mm,
        bottomMargin=20 * mm,
        title=src.stem,
        author="shiki-platform eval (fictional sample)",
        invariant=1,
    )
    doc.build(story)


# ---- スキャン PDF（画像のみ） ----


def find_scan_font() -> Path:
    env = os.environ.get("RAG_EVAL_SCAN_FONT")
    if env:
        p = Path(env)
        if not p.is_file():
            raise SystemExit(f"RAG_EVAL_SCAN_FONT が指すファイルがありません: {p}")
        return p
    for c in SCAN_FONT_CANDIDATES:
        if Path(c).is_file():
            return Path(c)
    if shutil.which("fc-match"):
        out = subprocess.run(
            ["fc-match", "-f", "%{file}", ":lang=ja"], capture_output=True, text=True, check=False
        ).stdout.strip()
        if out and Path(out).is_file() and Path(out).suffix.lower() in {".ttf", ".otf", ".ttc"}:
            return Path(out)
    raise SystemExit(
        "スキャン PDF を描く日本語フォントが見つかりません。RAG_EVAL_SCAN_FONT に .ttf/.otf/.ttc を指定してください"
    )


def missing_glyphs(text: str, font_path: Path) -> list[str]:
    """フォントの文字表（cmap）に無い文字を返す。空白・改行は見ない。

    字形の無い文字は豆腐（□）や空白で描かれ、文字が欠けたスキャン PDF になる。それを防ぐ。
    """
    from fontTools.ttLib import TTFont

    font = TTFont(str(font_path), fontNumber=0, lazy=True)
    try:
        cmap = font.getBestCmap() or {}
    finally:
        font.close()
    return sorted({ch for ch in text if not ch.isspace() and ord(ch) not in cmap})


def render_scan_pages(text: str, font_path: Path) -> list:
    """原文を A4・150dpi の画像に描く。わずかな傾きと粒状のノイズを固定の乱数で足す。"""
    from PIL import Image, ImageDraw, ImageFont

    missing = missing_glyphs(text, font_path)
    if missing:
        raise SystemExit(
            f"スキャン PDF のフォント {font_path} に字形の無い文字があります（{len(missing)} 字: "
            f"{''.join(missing[:20])}）。日本語フォントを RAG_EVAL_SCAN_FONT で指定してください"
        )

    width, height, margin = 1240, 1754, 110
    font = ImageFont.truetype(str(font_path), 26)
    title_font = ImageFont.truetype(str(font_path), 34)
    rng = random.Random(20260417)
    pages = []
    lines = text.splitlines()
    y = margin
    page = Image.new("L", (width, height), 255)
    draw = ImageDraw.Draw(page)
    for idx, line in enumerate(lines):
        f = title_font if idx == 0 else font
        step = 56 if idx == 0 else 42
        if y + step > height - margin:
            pages.append(page)
            page = Image.new("L", (width, height), 255)
            draw = ImageDraw.Draw(page)
            y = margin
        if line.strip():
            draw.text((margin, y), line, font=f, fill=25)
        y += step
    pages.append(page)

    scanned = []
    for p in pages:
        noisy = p.copy()
        px = noisy.load()
        for _ in range(4000):
            x, yy = rng.randrange(width), rng.randrange(height)
            px[x, yy] = rng.randrange(150, 235)
        noisy = noisy.rotate(0.4, resample=Image.Resampling.BICUBIC, fillcolor=255)
        scanned.append(noisy)
    return scanned


def build_scanned_pdf(src: Path, dest: Path, font_path: Path) -> None:
    from reportlab.lib.pagesizes import A4
    from reportlab.lib.utils import ImageReader
    from reportlab.pdfgen import canvas

    c = canvas.Canvas(str(dest), pagesize=A4, invariant=1)
    c.setTitle(src.stem)
    w, h = A4
    for img in render_scan_pages(src.read_text(encoding="utf-8"), font_path):
        buf = io.BytesIO()
        img.save(buf, format="PNG", optimize=False)
        buf.seek(0)
        c.drawImage(ImageReader(buf), 0, 0, width=w, height=h)
        c.showPage()
    c.save()


# ---- docx ----


def build_docx(src: Path, dest: Path) -> None:
    import datetime as dt

    from docx import Document

    d = Document()
    cp = d.core_properties
    fixed = dt.datetime(2026, 1, 1, tzinfo=dt.UTC)
    cp.created = cp.modified = fixed
    cp.author = cp.last_modified_by = "shiki-platform eval (fictional sample)"
    cp.title = src.stem
    cp.revision = 1
    for b in parse_markdown(src.read_text(encoding="utf-8")):
        if b.kind == "heading":
            d.add_heading(b.text, level=min(b.level, 3))
        elif b.kind == "para":
            d.add_paragraph(b.text)
        elif b.kind == "list":
            d.add_paragraph(b.text, style="List Bullet")
        elif b.kind == "table":
            assert b.rows
            t = d.add_table(rows=len(b.rows), cols=len(b.rows[0]))
            t.style = "Table Grid"
            for r, row in enumerate(b.rows):
                for c, v in enumerate(row):
                    t.cell(r, c).text = v
    buf = io.BytesIO()
    d.save(buf)
    _rezip_fixed(buf.getvalue(), dest)


def _rezip_fixed(data: bytes, dest: Path) -> None:
    """zip の各項目の日時を固定し、名前順に並べ直す（docx をバイト単位で決定的にする）。"""
    src = zipfile.ZipFile(io.BytesIO(data))
    with zipfile.ZipFile(dest, "w", zipfile.ZIP_DEFLATED) as out:
        for name in sorted(src.namelist()):
            info = zipfile.ZipInfo(name, date_time=FIXED_ZIP_DATE)
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = 0o644 << 16
            out.writestr(info, src.read(name))


# ---- テキスト層の取り出し（検査用） ----


def extract_text_layer(path: Path) -> str:
    """生成物のテキスト層を取り出す。スキャン PDF なら空文字になるはず。"""
    suffix = path.suffix.lower()
    if suffix == ".pdf":
        from pypdf import PdfReader

        return "\n".join((p.extract_text() or "") for p in PdfReader(str(path)).pages)
    if suffix == ".docx":
        from docx import Document

        d = Document(str(path))
        parts = [p.text for p in d.paragraphs]
        for t in d.tables:
            for row in t.rows:
                parts.append(" | ".join(c.text for c in row.cells))
        return "\n".join(parts)
    return path.read_text(encoding="utf-8")


def sha256_bytes(b: bytes) -> str:
    return hashlib.sha256(b).hexdigest()


def build(out_dir: Path) -> dict:
    out_dir.mkdir(parents=True, exist_ok=True)
    scan_font: Path | None = None
    entries = []
    for doc in load_corpus():
        src = safe_child(SRC_DIR, doc["src"], "src")
        dest = safe_child(out_dir, doc["name"], "name")
        if dest.name == "manifest.json":
            raise SystemExit("corpus.json の name に manifest.json は使えません")
        fmt = doc["format"]
        if fmt in {"table_pdf", "text_pdf"}:
            build_text_pdf(src, dest)
        elif fmt == "scanned_pdf":
            scan_font = scan_font or find_scan_font()
            build_scanned_pdf(src, dest, scan_font)
        elif fmt == "docx":
            build_docx(src, dest)
        elif fmt == "markdown":
            shutil.copyfile(src, dest)
        else:
            raise SystemExit(f"未知の format: {fmt}（{doc['name']}）")
        text = extract_text_layer(dest)
        entries.append(
            {
                "name": doc["name"],
                "format": fmt,
                "src": doc["src"],
                "sha256": sha256_bytes(dest.read_bytes()),
                "text_layer_sha256": sha256_bytes(text.encode("utf-8")),
                "text_layer_chars": len(text.strip()),
            }
        )
    manifest = {
        "scan_font": None
        if scan_font is None
        else {"path": str(scan_font), "sha256": sha256_bytes(scan_font.read_bytes())},
        "documents": entries,
    }
    (out_dir / "manifest.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    return manifest


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--out", type=Path, default=DEFAULT_OUT, help="生成先（既定: corpus/out）")
    args = ap.parse_args()
    m = build(args.out)
    for e in m["documents"]:
        print(f"{e['name']:28} {e['format']:12} text_layer_chars={e['text_layer_chars']}")
    print(f"→ {args.out}")


if __name__ == "__main__":
    main()
