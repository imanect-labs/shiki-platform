#!/usr/bin/env python3
"""cargo-deny の advisories の結果（`--format json`）から、落ちた advisory の一覧と Issue の本文を作る。

.github/workflows/deps-advisories.yml（main の定期実行）が使う。Lock ごとに次の 3 ファイルが --dir にある前提:
  <名前>.jsonl     `cargo deny --format json check advisories` の stderr（1 行 1 件の JSON・JSON でない行も混ざる）
  <名前>.manifest  検査した Cargo.toml のパス
  <名前>.code      cargo deny の終了コード

--text はログ向けの短い一覧、--output は Issue の本文（Markdown）を書く。依存は標準ライブラリのみ。
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

# 本文に生の出力を載せる行数（診断を読めなかったとき・診断の要点）。Issue の本文は 65536 文字が上限。
RAW_TAIL_LINES = 40
MESSAGE_LIMIT = 300
TABLE_LIMIT = 100
# Issue の本文・コメントは GitHub の上限が 65536 文字。余裕を見てここで切る（起票の失敗で通知が消えないように）。
BODY_LIMIT = 60000


def parse_lines(text: str) -> tuple[list[dict], list[str]]:
    """JSON の診断（type=diagnostic）と、JSON として読めなかった行（ログ・エラー）に分ける。"""
    diagnostics: list[dict] = []
    raw: list[str] = []
    for line in text.splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            obj = json.loads(line)
        except json.JSONDecodeError:
            raw.append(line)
            continue
        if isinstance(obj, dict) and obj.get("type") == "diagnostic" and isinstance(obj.get("fields"), dict):
            diagnostics.append(obj["fields"])
    return diagnostics, raw


def finding(fields: dict) -> dict:
    """1 件の診断 → {severity, kind, id, crate, version, title, url}。advisory の無い診断（yanked 等）も扱う。"""
    advisory = fields.get("advisory") if isinstance(fields.get("advisory"), dict) else {}
    crates = []
    for graph in fields.get("graphs") or []:
        krate = graph.get("Krate") if isinstance(graph, dict) else None
        if isinstance(krate, dict) and krate.get("name"):
            crates.append((str(krate["name"]), str(krate.get("version", ""))))
    if not crates and advisory.get("package"):
        crates.append((str(advisory["package"]), ""))
    if not crates:
        # 最後の手段: ラベルの span は「名前 版 出所」の形（例 `pin-project-lite 0.2.17 registry+…`）。
        for label in fields.get("labels") or []:
            parts = str(label.get("span", "")).split()
            if len(parts) >= 2:
                crates.append((parts[0], parts[1]))
                break
    advisory_id = str(advisory.get("id", ""))
    # 直し方の手がかり（`Solution: Upgrade to ...`・更新を妨げている依存元）。本文の説明（長い note）と ID・URL の行は外す。
    hints = [str(n).strip() for n in fields.get("notes") or []
             if len(str(n)) <= MESSAGE_LIMIT and not str(n).startswith(("ID:", "Advisory:", "Announcement:"))]
    return {
        "severity": str(fields.get("severity", "")),
        "kind": str(fields.get("code", "")),
        "id": advisory_id,
        "crates": crates,
        "title": str(advisory.get("title") or fields.get("message", ""))[:MESSAGE_LIMIT],
        "url": f"https://rustsec.org/advisories/{advisory_id}" if advisory_id.startswith("RUSTSEC-") else "",
        "hints": hints,
    }


def load(directory: Path, only: str | None = None) -> list[dict]:
    """--dir の Lock ごとの結果。名前順。"""
    results = []
    for code_file in sorted(directory.glob("*.code")):
        name = code_file.stem
        if only and name != only:
            continue
        stderr_file = directory / f"{name}.jsonl"
        manifest_file = directory / f"{name}.manifest"
        text = stderr_file.read_text(encoding="utf-8", errors="replace") if stderr_file.exists() else ""
        diagnostics, raw = parse_lines(text)
        try:
            code = int(code_file.read_text().strip() or "0")
        except ValueError:
            code = -1
        results.append({
            "name": name,
            "manifest": manifest_file.read_text().strip() if manifest_file.exists() else name,
            "code": code,
            "findings": [finding(d) for d in diagnostics],
            "raw": raw,
        })
    return results


def errors(result: dict) -> list[dict]:
    return [f for f in result["findings"] if f["severity"] == "error"]


def lock_path(manifest: str) -> str:
    """検査した Cargo.toml → その Cargo.lock（表示用）。"""
    return manifest[: -len("Cargo.toml")] + "Cargo.lock" if manifest.endswith("Cargo.toml") else manifest


def confirming_jobs(failed: list[dict]) -> list[str]:
    """落ちた lock ごとに、直した PR のどのジョブを見ればよいか。desktop は自分のワークフローだけが検査する。"""
    desktop = [r for r in failed if r["manifest"].startswith("desktop/")]
    out = []
    if len(desktop) < len(failed):
        out.append("- ルート・guest・runner の Cargo.lock: `cargo-deny (advisories・依存を変えた PR)`")
    if desktop:
        out.append("- `desktop/Cargo.lock`: `Desktop / fmt / cargo-deny`（設定は `desktop/deny.toml`）")
    return out


def crate_label(f: dict) -> str:
    return ", ".join(f"{name} {version}".strip() for name, version in f["crates"]) or "（不明）"


def md(text: str) -> str:
    """表のセルに入れる文字列（縦棒と改行を潰す）。"""
    return " ".join(text.replace("|", "\\|").split())


def render_text(results: list[dict]) -> str:
    lines = []
    for r in results:
        errs = errors(r)
        state = "OK" if r["code"] == 0 else f"FAILED（exit {r['code']}）"
        lines.append(f"{lock_path(r['manifest'])}: {state}・error {len(errs)} 件")
        for f in errs:
            lines.append(f"  - [{f['kind']}] {f['id'] or '-'} {crate_label(f)}: {f['title']}")
            lines.extend(f"      {h}" for h in f["hints"])
        if r["code"] != 0 and not errs:
            lines.extend(f"  | {line}" for line in r["raw"][-RAW_TAIL_LINES:])
    return "\n".join(lines)


def render_markdown(results: list[dict], run_url: str = "", sha: str = "", ref: str = "") -> str:
    failed = [r for r in results if r["code"] != 0]
    out = ["main の定期実行で `cargo deny check advisories`（脆弱性・yanked）が落ちた。", ""]
    if run_url:
        out.append(f"- 実行: {run_url}")
    if sha:
        out.append(f"- コミット: `{ref + '@' if ref else ''}{sha}`")
    locks = ", ".join(f"`{lock_path(r['manifest'])}`" for r in failed) or "なし"
    out.append(f"- 落ちた Cargo.lock: {locks}")
    out.append("")

    rows = []
    for r in failed:
        for f in errors(r):
            advisory = f"[{f['id']}]({f['url']})" if f["id"] and f["url"] else (f["id"] or "-")
            rows.append(f"| `{lock_path(r['manifest'])}` | {md(f['kind'])} | {advisory} | {md(crate_label(f))} "
                        f"| {md(f['title'])} | {md(' / '.join(f['hints'])) or '-'} |")
    if rows:
        out += ["## 落ちた advisory", "",
                "| Cargo.lock | 種類 | ID | crate・版 | 内容 | 直し方の手がかり |", "|---|---|---|---|---|---|"]
        out += rows[:TABLE_LIMIT]
        if len(rows) > TABLE_LIMIT:
            out.append(f"\n（ほか {len(rows) - TABLE_LIMIT} 件は実行のログを見る）")
        out.append("")

    for r in failed:
        if errors(r):
            continue
        # 診断が無いのに落ちた（advisory DB の取得失敗・lock を読めない等）。生の出力の末尾を載せる。
        out += [f"## `{lock_path(r['manifest'])}` の出力の末尾（advisory の診断なし・exit {r['code']}）", "", "```"]
        out += [line[:MESSAGE_LIMIT] for line in r["raw"][-RAW_TAIL_LINES:]] or ["（出力なし）"]
        out += ["```", ""]

    all_locks = "・".join(f"`{lock_path(r['manifest'])}`" for r in results)
    out += [
        "## 直し方",
        "",
        "- 脆弱性（vulnerability）: advisory の `Solution: Upgrade to ...` の版へ "
        "`cargo update -p <crate> --precise <版>` で上げる（推移依存で届かなければ親の crate を上げる）",
        "- yanked: `cargo update -p <crate> --precise <未 yank の版>` で lock の 1 件だけ上げる",
        f"- Cargo.lock は {len(results)} つある（{all_locks}）。"
        "同じ crate が落ちた lock の全部で直す",
        "",
        "このワークフロー（`.github/workflows/deps-advisories.yml`）は PR のゲート（ci-ok）に入らない。"
        "直す PR は Cargo.lock を変えるので、その PR の次のジョブで直ったか確かめられる。",
        "",
        *confirming_jobs(failed),
    ]
    body = "\n".join(out) + "\n"
    if len(body) > BODY_LIMIT:
        note = "\n\n（本文が長いので途中で切った。続きは実行のログを見る）\n"
        body = body[: BODY_LIMIT - len(note)] + note
    return body


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument("--dir", required=True, help="Lock ごとの結果（<名前>.jsonl / .manifest / .code）があるディレクトリ")
    p.add_argument("--only", help="この名前の結果だけ")
    p.add_argument("--text", action="store_true", help="ログ向けの一覧を標準出力に出す")
    p.add_argument("--output", help="Issue の本文（Markdown）を書くファイル")
    p.add_argument("--run-url", default="")
    p.add_argument("--sha", default="")
    p.add_argument("--ref", default="")
    args = p.parse_args(argv)
    results = load(Path(args.dir), args.only)
    if not results:
        print(f"結果が無い: {args.dir}", file=sys.stderr)
        return 1
    if args.text:
        print(render_text(results))
    if args.output:
        Path(args.output).write_text(render_markdown(results, args.run_url, args.sha, args.ref), encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main())
