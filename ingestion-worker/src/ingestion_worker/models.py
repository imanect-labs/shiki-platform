"""使うモデルの一覧（`models.lock.json`）と、事前に置いたモデルの取得・検証・解決。

モデルは版（リビジョン）とファイルのハッシュで固定する。使い方は 2 通り。

- `MODELS_DIR` が空（既定）: 初回に Hugging Face Hub から取り、`HF_HOME` にキャッシュする。
- `MODELS_DIR` を指定: その置き場だけを使い、**外へは取りに行かない**。足りなければ起動を止める。

置き場は次のコマンドで作り、そのまま別の環境へ運べる::

    python -m ingestion_worker.models fetch --dir ./models   # 取得して検証する
    python -m ingestion_worker.models verify --dir ./models  # ハッシュまで確かめる
    python -m ingestion_worker.models list                   # 一覧を JSON で出す

置き場の中の名前は `<組織>--<名前>`。Docling の `artifacts_path` が
期待する形と同じにして、全モデルを 1 か所に置く。
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import sys
from dataclasses import asdict, dataclass
from functools import lru_cache
from pathlib import Path

LOCK_FILE = Path(__file__).with_name("models.lock.json")


@dataclass(frozen=True)
class ModelFile:
    path: str
    size: int
    sha256: str


@dataclass(frozen=True)
class LockedModel:
    role: str
    repo_id: str
    revision: str
    license: str
    files: tuple[ModelFile, ...]


class ModelsMissingError(RuntimeError):
    """置き場に、要るモデルが揃っていない。"""


@lru_cache
def locked_models() -> tuple[LockedModel, ...]:
    raw = json.loads(LOCK_FILE.read_text(encoding="utf-8"))
    return tuple(
        LockedModel(**{**m, "files": tuple(ModelFile(**f) for f in m["files"])})
        for m in raw["models"]
    )


def locked_revision(repo_id: str) -> str | None:
    """一覧にあるモデルの版。一覧に無いモデル（設定で差し替えたもの）は `None`（Hub の既定）。"""
    return next((m.revision for m in locked_models() if m.repo_id == repo_id), None)


def local_path(models_dir: str | Path, repo_id: str) -> Path:
    return Path(models_dir) / repo_id.replace("/", "--")


def problems(models_dir: str | Path, model: LockedModel, *, full: bool) -> list[str]:
    """置き場の 1 モデルの不備。`full` でハッシュまで確かめる（重い）。"""
    found = []
    for f in model.files:
        path = local_path(models_dir, model.repo_id) / f.path
        if not path.is_file():
            found.append(f"{model.repo_id}: {f.path} がありません")
        elif path.stat().st_size != f.size:
            found.append(f"{model.repo_id}: {f.path} の大きさが違います")
        elif full and _sha256(path) != f.sha256:
            found.append(f"{model.repo_id}: {f.path} のハッシュが違います")
    return found


def require_local_models(models_dir: str | Path, embed_model: str, rerank_model: str) -> None:
    """起動時の確認。要るモデルが置き場に無ければ、足りないものを全部挙げて止める（ハッシュは見ない）。

    設定で埋め込み・並べ替えを差し替えたときは、一覧の既定のモデルではなく、差し替えたモデルの置き場があることを見る。
    """
    found: list[str] = []
    configured = {"embedding": embed_model, "reranker": rerank_model}
    for model in locked_models():
        wanted = configured.pop(model.role, model.repo_id)
        if wanted == model.repo_id:
            found += problems(models_dir, model, full=False)
        elif not local_path(models_dir, wanted).is_dir():
            found.append(f"{wanted}: {local_path(models_dir, wanted)} がありません")
    if found:
        raise ModelsMissingError(
            f"MODELS_DIR={models_dir} にモデルが揃っていません"
            f"（外へは取りに行きません）:\n  " + "\n  ".join(found)
        )


def go_offline() -> None:
    """Hugging Face のライブラリに、外へ出ないよう指示する（ライブラリの import より前に呼ぶ）。"""
    for name in ("HF_HUB_OFFLINE", "TRANSFORMERS_OFFLINE"):
        os.environ[name] = "1"


def fetch(models_dir: str | Path) -> None:
    """一覧のモデルを取得し、ハッシュを確かめる。揃っているモデルは取り直さない。"""
    from huggingface_hub import snapshot_download

    for model in locked_models():
        target = local_path(models_dir, model.repo_id)
        if problems(models_dir, model, full=True):
            print(f"取得: {model.repo_id}@{model.revision}", file=sys.stderr)
            snapshot_download(
                repo_id=model.repo_id,
                revision=model.revision,
                local_dir=target,
                allow_patterns=[f.path for f in model.files],
            )
            # 取得の途中経過の記録。運ぶ物に含めない。
            shutil.rmtree(target / ".cache", ignore_errors=True)
        else:
            print(f"取得済み: {model.repo_id}@{model.revision}", file=sys.stderr)
    verify(models_dir)


def verify(models_dir: str | Path) -> None:
    found = [p for m in locked_models() for p in problems(models_dir, m, full=True)]
    if found:
        raise ModelsMissingError("モデルの検証に失敗しました:\n  " + "\n  ".join(found))


def _sha256(path: Path) -> str:
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="python -m ingestion_worker.models")
    sub = parser.add_subparsers(dest="command", required=True)
    for name in ("fetch", "verify"):
        sub.add_parser(name).add_argument("--dir", required=True)
    sub.add_parser("list")
    args = parser.parse_args(argv)
    if args.command == "list":
        listed = {"models": [asdict(m) for m in locked_models()]}
        print(json.dumps(listed, ensure_ascii=False, indent=2))
        return 0
    try:
        (fetch if args.command == "fetch" else verify)(args.dir)
    except ModelsMissingError as e:
        print(e, file=sys.stderr)
        return 1
    print(f"{args.dir}: {len(locked_models())} 個のモデルが揃っています", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
