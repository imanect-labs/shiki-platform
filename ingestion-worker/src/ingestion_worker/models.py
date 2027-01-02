"""使うモデルの一覧（`models.lock.json`）と、事前に置いたモデルの取得・検証・解決。

モデルは版（リビジョン）とファイルのハッシュで固定する。使い方は 2 通り。

- `MODELS_DIR` が空（既定）: 初回に Hugging Face Hub から一覧の版を取り、`HF_HOME` に置く。
- `MODELS_DIR` を指定: その置き場だけを使い、**外へは取りに行かない**。足りなければ起動を止める。

置き場は次のコマンドで作り、そのまま別の環境へ運べる::

    python -m ingestion_worker.models fetch --dir ./models   # 取得して検証する
    python -m ingestion_worker.models verify --dir ./models  # ハッシュまで確かめる
    python -m ingestion_worker.models list                   # 一覧を JSON で出す

`EMBED_MODEL` / `RERANK_MODEL` を一覧に無いモデルへ差し替えるときは、
`fetch --model <組織>/<名前>@<版>` で同じ置き場に足す。揃ってからファイルの一覧
（`shiki-model.json`）と一緒に置くので、途中で止まった配布は起動時に見つかる。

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

from .settings import get_settings

# Docling が使うモデル。
DOCLING_ROLES = frozenset({"layout", "table-structure"})
LOCK_FILE = Path(__file__).with_name("models.lock.json")
# 差し替えたモデルの置き場に書く、そのモデルの一覧（形は models.lock.json の 1 件と同じ）。
MANIFEST = "shiki-model.json"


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
    return tuple(_parse(m) for m in raw["models"])


def _parse(raw: dict) -> LockedModel:
    return LockedModel(**{**raw, "files": tuple(ModelFile(**f) for f in raw["files"])})


def _manifest(models_dir: str | Path, repo_id: str) -> LockedModel | None:
    """差し替えたモデルの一覧。無い・読めない・別のモデルのものなら `None`。"""
    try:
        text = (local_path(models_dir, repo_id) / MANIFEST).read_text(encoding="utf-8")
        model = _parse(json.loads(text))
    except (OSError, ValueError, TypeError, KeyError):
        return None
    return model if model.repo_id == repo_id and model.files else None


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

    設定で埋め込み・並べ替えを差し替えたときは、一覧の既定のモデルではなく、差し替えたモデルの
    `shiki-model.json` にあるファイルを見る。
    """
    found: list[str] = []
    configured = {"embedding": embed_model, "reranker": rerank_model}
    for model in locked_models():
        wanted = configured.pop(model.role, model.repo_id)
        target = model if wanted == model.repo_id else _manifest(models_dir, wanted)
        if target is None:
            found.append(f"{wanted}: {MANIFEST} がありません（fetch --model で用意してください）")
        else:
            found += problems(models_dir, target, full=False)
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
    for model in locked_models():
        if problems(models_dir, model, full=True):
            print(f"取得: {model.repo_id}@{model.revision}", file=sys.stderr)
            _download(models_dir, model)
            # 取得の途中経過の記録。運ぶ物に含めない。
            shutil.rmtree(local_path(models_dir, model.repo_id) / ".cache", ignore_errors=True)
        else:
            print(f"取得済み: {model.repo_id}@{model.revision}", file=sys.stderr)
    verify(models_dir)


def fetch_replacement(models_dir: str | Path, repo_id: str, revision: str) -> None:
    """一覧に無いモデルを取得し、ファイルの一覧を付けて置き場に入れる。

    別の場所に取ってから入れ替える。前の版に上書きすると、新しい版で無くなったファイルが混ざる。
    """
    from huggingface_hub import HfApi, snapshot_download

    target = local_path(models_dir, repo_id)
    work = target.with_name(f".fetching-{target.name}")
    shutil.rmtree(work, ignore_errors=True)
    commit = HfApi().model_info(repo_id, revision=revision).sha
    print(f"取得: {repo_id}@{commit}", file=sys.stderr)
    snapshot_download(repo_id=repo_id, revision=commit, local_dir=work)
    shutil.rmtree(work / ".cache", ignore_errors=True)
    files = tuple(
        ModelFile(path=str(p.relative_to(work)), size=p.stat().st_size, sha256=_sha256(p))
        for p in sorted(work.rglob("*"))
        if p.is_file()
    )
    model = LockedModel("replacement", repo_id, commit, "", files)
    (work / MANIFEST).write_text(json.dumps(asdict(model), indent=2), encoding="utf-8")
    shutil.rmtree(target, ignore_errors=True)
    work.replace(target)


def docling_artifacts() -> Path:
    """Docling に渡す置き場。`MODELS_DIR` が無ければ、一覧の版を `HF_HOME` の下に取ってくる。

    Docling に任せると、レイアウトは main、表の構造はタグから取るので、
    事前に配ったものと中身がずれうる。
    """
    if models_dir := get_settings().models_dir:
        return Path(models_dir)
    from huggingface_hub import constants

    root = Path(constants.HF_HOME) / "shiki-docling"
    for model in locked_models():
        if model.role in DOCLING_ROLES and problems(root, model, full=False):
            _download(root, model)
            if broken := problems(root, model, full=True):
                raise ModelsMissingError("取得したモデルが壊れています:\n  " + "\n  ".join(broken))
    return root


def _download(models_dir: str | Path, model: LockedModel) -> None:
    from huggingface_hub import snapshot_download

    snapshot_download(
        repo_id=model.repo_id,
        revision=model.revision,
        local_dir=local_path(models_dir, model.repo_id),
        allow_patterns=[f.path for f in model.files],
    )


def verify(models_dir: str | Path) -> None:
    """置き場の全モデル（差し替えたものも）をハッシュまで確かめる。取得の途中のものも挙げる。"""
    found = [p for m in locked_models() for p in problems(models_dir, m, full=True)]
    locked = {local_path(models_dir, m.repo_id).name for m in locked_models()}
    for path in sorted(Path(models_dir).glob("*--*")):
        if not path.is_dir() or path.name in locked:
            continue
        model = _manifest(models_dir, path.name.replace("--", "/", 1))
        if model is None:
            found.append(f"{path.name}: {MANIFEST} がありません（取得が途中で止まっています）")
        else:
            found += problems(models_dir, model, full=True)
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
    sub.choices["fetch"].add_argument(
        "--model", metavar="<組織>/<名前>@<版>", help="一覧に無いモデルも足す（差し替えるとき）"
    )
    sub.add_parser("list")
    args = parser.parse_args(argv)
    if args.command == "list":
        listed = {"models": [asdict(m) for m in locked_models()]}
        print(json.dumps(listed, ensure_ascii=False, indent=2))
        return 0
    try:
        if args.command == "fetch":
            repo_id, _, revision = (args.model or "").partition("@")
            if args.model and not (revision and repo_id.count("/") == 1):
                parser.error("--model は <組織>/<名前>@<版> の形で指定してください")
            if locked_revision(repo_id):
                parser.error(f"{repo_id} は一覧で版を固定しています（--model では変えられません）")
            # 前の取得が途中で止まっていても、やり直せるように先に取る。
            if args.model:
                fetch_replacement(args.dir, repo_id, revision)
            fetch(args.dir)
        else:
            verify(args.dir)
    except ModelsMissingError as e:
        print(e, file=sys.stderr)
        return 1
    print(f"{args.dir}: モデルが揃っています", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
