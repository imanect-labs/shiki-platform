"""Markdown の入れ子の深さと解析時間の上限を、解析の前に別プロセスで確かめる。

Docling と同じ Markdown の部品（marko）に一度通し、上限に収まるかだけを返す。結果の木は
使わない。上限を超えた文書をどう扱うか（平文として読む）は呼び出し側（parse.py）が決める。

深さは引用とリスト項目の合計で、行頭の記号からの推測ではなく、部品が実際に入れ子へ入る所で
数える（コードブロックの中の記号や区切り線を数えない）。

子プロセスは `python -m ingestion_worker.markdown_limits` で動く。Docling や torch を読み込むと
起動とメモリが重くなるので、このファイルの先頭では標準ライブラリだけを import する。
"""

from __future__ import annotations

import math
import re
import resource
import signal
import subprocess
import sys
from enum import StrEnum
from typing import Any

# 引用・リスト項目を重ねられる段数。
MAX_MARKDOWN_NESTING = 12
# 確かめにかけてよい CPU 時間は、文書の大きさに応じて決める（全体の上限は呼び出し側の設定）。
BASE_TIMEOUT_SECS = 3.0
TIMEOUT_SECS_PER_MIB = 60.0
# 経過時間の上限は CPU 時間の何倍か。混み具合で結果が変わりにくいよう、CPU 時間より緩くする。
WALL_CLOCK_FACTOR = 2.0

_EXIT_OK = 0
_EXIT_TOO_DEEP = 10
_EXIT_NOT_UTF8 = 11
_EXIT_UNREADABLE = 12


class MarkdownCheck(StrEnum):
    """確かめた結果。"""

    OK = "ok"
    TOO_DEEP = "too_deep"
    TIMED_OUT = "timed_out"
    # Markdown の部品がこの文書を読めなかった。上限に収まると言えないので OK とは分ける。
    UNREADABLE = "unreadable"


class NestingTooDeepError(Exception):
    """入れ子が `MAX_MARKDOWN_NESTING` を超えた。"""


class CheckUnavailableError(Exception):
    """確かめの子プロセスが判定を返せない（起動・準備の失敗など。文書のせいではなく、時間を置けば直りうる）。"""


def timeout_for(size: int, max_timeout_secs: float) -> float:
    """`size` バイトの文書の確かめにかけてよい CPU 秒（最長で `max_timeout_secs`）。"""
    return min(max_timeout_secs, BASE_TIMEOUT_SECS + TIMEOUT_SECS_PER_MIB * size / (1024 * 1024))


def check_markdown(data: bytes, max_timeout_secs: float) -> MarkdownCheck:
    """`data` が上限に収まるかを子プロセスで確かめる（同期）。

    CPU 時間は最長で `max_timeout_secs`、経過時間はその `WALL_CLOCK_FACTOR` 倍まで。

    UTF-8 として読めない文書は OK を返し、Docling の失敗（`parse_failed`）に任せる。
    """
    cpu_secs = timeout_for(len(data), max_timeout_secs)
    module = "ingestion_worker.markdown_limits"
    try:
        # 時間を過ぎたら subprocess.run が子プロセスを kill し、終わりを待ってから投げる。
        done = subprocess.run(
            [sys.executable, "-I", "-m", module, str(math.ceil(cpu_secs))],
            input=data,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=cpu_secs * WALL_CLOCK_FACTOR,
            check=False,
        )
    except subprocess.TimeoutExpired:
        return MarkdownCheck.TIMED_OUT
    except OSError as exc:
        raise CheckUnavailableError(str(exc)) from exc
    if done.returncode == -signal.SIGXCPU:
        return MarkdownCheck.TIMED_OUT
    if done.returncode in (_EXIT_OK, _EXIT_NOT_UTF8):
        return MarkdownCheck.OK
    if done.returncode == _EXIT_TOO_DEEP:
        return MarkdownCheck.TOO_DEEP
    if done.returncode == _EXIT_UNREADABLE:
        return MarkdownCheck.UNREADABLE
    # 決めた終了コード以外は、文書を見る前の失敗か外からの終了。文書の結果として扱わない。
    raise CheckUnavailableError(f"確かめの子プロセスが終了コード {done.returncode} で終わりました")


def normalize_like_docling(text: str) -> str:
    """Docling が Markdown の部品へ渡す前に行う整形（`MarkdownDocumentBackend.__init__`）と同じ。

    整形の前の文字列で数えると、Docling が実際に読む形と深さが食い違う。
    """
    text = re.sub(r"_{11,}", "_" * 10, text)
    return re.sub(r"^([ \t]*)(?:-\s+){11,}-?(?=\S)", r"\1- ", text, flags=re.MULTILINE)


def ensure_nesting_within_limit(text: str) -> None:
    """Docling と同じ設定で解析し、入れ子が上限を超えたら `NestingTooDeepError`。"""
    import marko
    from marko.parser import Parser

    class _BoundedParser(Parser):
        # parse_source は文書の根で 1 回、引用・リスト項目に入るたびに 1 回呼ばれる。
        _depth = -1

        def parse_source(self, source: Any) -> Any:
            self._depth += 1
            if self._depth > MAX_MARKDOWN_NESTING:
                raise NestingTooDeepError
            try:
                return super().parse_source(source)
            finally:
                self._depth -= 1

    marko.Markdown(parser=_BoundedParser).parse(normalize_like_docling(text))


def _main(cpu_secs: int) -> int:
    # 超えると SIGXCPU でこのプロセスが終わる。
    resource.setrlimit(resource.RLIMIT_CPU, (cpu_secs, cpu_secs + 1))
    # 部品の読み込みと初期化（最初の解析で行われる）を、文書を見る前に済ませる。ここでの失敗は
    # 環境の失敗なので、文書の失敗（_EXIT_UNREADABLE）に混ぜず、そのまま終わらせる。
    ensure_nesting_within_limit("")
    try:
        text = sys.stdin.buffer.read().decode("utf-8")
    except UnicodeDecodeError:
        return _EXIT_NOT_UTF8
    try:
        ensure_nesting_within_limit(text)
    except NestingTooDeepError:
        return _EXIT_TOO_DEEP
    except (MemoryError, OSError, ImportError):
        # 資源の不足などは文書のせいと言えない。決めた終了コードを使わず、再試行に回す。
        raise
    except Exception:
        return _EXIT_UNREADABLE
    return _EXIT_OK


if __name__ == "__main__":
    sys.exit(_main(int(sys.argv[1])))
