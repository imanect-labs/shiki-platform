#!/usr/bin/env python3
"""ファジングの対象の一覧（ci/fuzz/README.md の表）を読み、CI の確認と、手元・定期の作業の実行を担う。

  toolchain  使う nightly の名前を出す（CI と手元で同じものを使う）
  smoke      ビルドして seeds/ の見本を 1 回ずつ流す（CI 用）。探索はしない
  run        新しい入力を探す（CI の外で使う。理由は ci/fuzz/README.md）

依存は標準ライブラリのみ。検査は scripts/test_fuzz_targets.py。
"""

from __future__ import annotations

import argparse
import gzip
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
from dataclasses import dataclass
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
TABLE = "ci/fuzz/README.md"
# cargo-fuzz は nightly でしか動かない。日付で固定し、上げるときはここだけ直す。
TOOLCHAIN = "nightly-2026-12-20"
SEED_TOTAL_BYTES = 1_000_000
# smoke は最適化なしで動かし、製品の上限いっぱいの見本も流すので、1 件の時間の上限をこの倍率で緩める。
SMOKE_TIMEOUT_FACTOR = 6

BEGIN, END = "<!-- fuzz-targets:begin -->", "<!-- fuzz-targets:end -->"
# 値はコマンドの引数・パスになるので、想定外の文字は通さない。
NAME = re.compile(r"[a-z0-9_]+")
CRATE = re.compile(r"crates/[a-z0-9-]+")


@dataclass(frozen=True)
class Target:
    name: str
    crate: str
    max_len: int
    timeout: int
    rss_mb: int

    def limits(self, timeout_factor: int = 1) -> list[str]:
        return [f"-timeout={self.timeout * timeout_factor}", f"-rss_limit_mb={self.rss_mb}"]


def parse(text: str) -> list[Target]:
    """README の表 → 対象の一覧。読めない行は飛ばさずに落とす（黙って対象から外さない）。"""
    if text.count(BEGIN) != 1 or text.count(END) != 1:
        raise ValueError(f"{TABLE} に {BEGIN} と {END} が 1 つずつ要る")
    rows = text.split(BEGIN)[1].split(END)[0].strip().splitlines()[2:]
    targets = []
    for row in rows:
        cells = [c.strip() for c in row.strip().strip("|").split("|")]
        if len(cells) != 6:
            raise ValueError(f"{TABLE} の一覧の列の数が違う: {row}")
        name, crate, _, *numbers = cells
        if not NAME.fullmatch(name) or not CRATE.fullmatch(crate):
            raise ValueError(f"{TABLE} の一覧の対象・クレートの書き方が違う: {row}")
        if not all(re.fullmatch(r"[1-9][0-9]*", n) for n in numbers):
            raise ValueError(f"{TABLE} の一覧の上限は正の整数で書く: {row}")
        targets.append(Target(name, crate, *map(int, numbers)))
    if not targets:
        raise ValueError(f"{TABLE} の一覧が空")
    if len({t.name for t in targets}) != len(targets):
        raise ValueError(f"{TABLE} の一覧の対象の名前が重複している")
    return targets


def load(root: Path = REPO) -> list[Target]:
    return parse((root / TABLE).read_text(encoding="utf-8"))


def seed_dir(root: Path, target: Target) -> Path:
    return root / target.crate / "fuzz/seeds" / target.name


def errors(root: Path, targets: list[Target]) -> list[str]:
    """一覧と、実際のクレート・見本との食い違い。"""
    found = []
    listed = {(t.crate, t.name) for t in targets}
    actual = set()
    for manifest in sorted(root.glob("crates/*/fuzz/Cargo.toml")):
        crate = manifest.parent.parent.relative_to(root).as_posix()
        actual |= {(crate, b["name"]) for b in tomllib.loads(manifest.read_text(encoding="utf-8")).get("bin", [])}
    found += [f"{TABLE} の一覧に無い: {c} の {n}" for c, n in sorted(actual - listed)]
    found += [f"一覧にあるが [[bin]] が無い: {c} の {n}" for c, n in sorted(listed - actual)]
    total = 0
    for target in targets:
        seeds = [p for p in seed_dir(root, target).glob("*") if p.is_file()]
        if not seeds:
            found.append(f"見本が無い: {seed_dir(root, target).relative_to(root)}")
        total += sum(p.stat().st_size for p in seeds)
    if total > SEED_TOTAL_BYTES:
        found.append(f"見本が合計 {total} バイトで、上限の {SEED_TOTAL_BYTES} バイトを超えている")
    return found


def unpack_seeds(source: Path, dest: Path) -> list[Path]:
    """見本を dest へ写す（.gz は展開する）。`a` と `a.gz` が並んでいても上書きしないよう、番号を付ける。"""
    out = []
    for number, path in enumerate(sorted(p for p in source.iterdir() if p.is_file())):
        packed = path.suffix == ".gz"
        copy = dest / f"{number:03}-{path.stem if packed else path.name}"
        copy.write_bytes(gzip.decompress(path.read_bytes()) if packed else path.read_bytes())
        out.append(copy)
    return out


def cargo_fuzz(root: Path, crate: str, *args: str) -> bool:
    command = ["cargo", f"+{TOOLCHAIN}", "fuzz", *args]
    print(f"$ (cd {crate} && {' '.join(command)})", flush=True)
    return subprocess.run(command, cwd=root / crate).returncode == 0


def sync_lock(root: Path, crate: str) -> None:
    """製品と同じ版の依存を調べる。余る分は cargo が落とす。"""
    shutil.copyfile(root / "Cargo.lock", root / crate / "fuzz/Cargo.lock")


def smoke(root: Path, targets: list[Target]) -> list[str]:
    """最適化なしでビルドし（CI の時間のため）、見本を 1 件ずつ流す。落ちた対象を返す。"""
    failed = []
    for crate in dict.fromkeys(t.crate for t in targets):
        mine = [t for t in targets if t.crate == crate]
        sync_lock(root, crate)
        if not cargo_fuzz(root, crate, "build", "--dev"):
            failed += [t.name for t in mine]
            continue
        for target in mine:
            with tempfile.TemporaryDirectory() as tmp:
                source = seed_dir(root, target)
                seeds = [str(p) for p in unpack_seeds(source, Path(tmp))] if source.is_dir() else []
                if not seeds:
                    # ファイルを 1 つも渡さないと、cargo-fuzz は既定の corpus で探索を始める（公開のログに再現入力が出うる）。
                    print(f"見本が無いので動かさない: {target.name}（{source.relative_to(root)} の直下に置く）", flush=True)
                    failed.append(target.name)
                    continue
                if not cargo_fuzz(root, crate, "run", "--dev", target.name, *seeds, "--",
                                  *target.limits(SMOKE_TIMEOUT_FACTOR)):
                    failed.append(target.name)
    return failed


def search(root: Path, targets: list[Target], seconds: int) -> list[str]:
    """1 つずつ seconds 秒探す。異常終了した対象（ビルドの失敗を含む）を返す。"""
    failed = []
    for target in targets:
        sync_lock(root, target.crate)
        corpus = root / target.crate / "fuzz/corpus" / target.name
        corpus.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory() as tmp:
            for seed in unpack_seeds(seed_dir(root, target), Path(tmp)):
                # libFuzzer は長さの上限を超える見本を途中で切って読む。別の入力になるので渡さない（元の長さでは smoke が流す）。
                if seed.stat().st_size > target.max_len:
                    seed.unlink()
            # libFuzzer は最初のディレクトリにだけ書き足す（見本の側は読むだけ）。
            if not cargo_fuzz(root, target.crate, "run", target.name, str(corpus), tmp, "--", *target.limits(),
                              f"-max_len={target.max_len}", f"-max_total_time={seconds}", "-print_final_stats=1"):
                failed.append(target.name)
    return failed


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("toolchain")
    smoke_args = commands.add_parser("smoke")
    smoke_args.add_argument("--crate", help="このクレートの対象だけ")
    run_args = commands.add_parser("run")
    run_args.add_argument("target", nargs="*", help="対象の名前（省くと一覧のすべて）")
    run_args.add_argument("--seconds", type=int, default=600, help="1 つあたりの秒数")
    args = parser.parse_args(argv)

    if args.command == "toolchain":
        print(TOOLCHAIN)
        return 0
    targets = load()
    if args.command == "smoke":
        targets = [t for t in targets if args.crate in (None, t.crate)]
        if not targets:
            parser.error(f"一覧に無いクレート: {args.crate}")
        failed = smoke(REPO, targets)
    else:
        unknown = set(args.target) - {t.name for t in targets}
        if unknown:
            parser.error(f"一覧に無い対象: {', '.join(sorted(unknown))}")
        failed = search(REPO, [t for t in targets if not args.target or t.name in args.target], args.seconds)
    print(f"落ちた対象: {', '.join(failed)}" if failed else "落ちた対象はない")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
