#!/usr/bin/env python3
"""顧客が分かる言葉を、公開の場所（push・PR・Issue・コメント）に出す前に止める検査。

使い方:
  check-private-terms.py commits [--worktree]  ブランチ名と、origin に無いコミットごとの文・追加した行・新しいパス
                                               （--worktree なら、まだコミットしていない変更も）
  check-private-terms.py tree                  追跡している全ファイルの中身とパス
  check-private-terms.py text [--title <題>] <ファイル|->
                                               1 つの投稿（題と本文を合わせて見る）
  check-private-terms.py hook                  Claude Code の PreToolUse（標準入力の JSON。.claude/hooks/private-terms.sh が呼ぶ）

終了コード: 0 = 当たりなし（辞書が無いときも）／ 2 = 当たった、または辞書があるのに調べられなかった。

辞書（語の一覧）は公開の場所に置かない。環境変数 FACTORY_DENYLIST_B64（base64）と、リポジトリの外のファイル
（既定は ~/.config/shiki/private-terms.txt。SHIKI_PRIVATE_TERMS_FILE で変えられる）から読む（両方あれば合わせる）。
1 行に 1 つ書く:
  # 注釈
  <語>                 1 つ当たれば止める
  re:<正規表現>        同じ（行ごとに照合する）
  pair:a:<語>          pair:b: の語と、同じ文に両方あるときだけ止める（<語> の所に re:<正規表現> も書ける）
  pair:b:<語>
大文字小文字は区別せず、照合の前に NFKC で揃える。

出力は場所と辞書の行番号だけ。語・当たった行の中身・当たったパスやブランチ名は、伏せ字にしても出さない。
うっかりを止めるもので、書き方を変えれば抜けられる（見ないものは .claude/skills/pr/references/gates.md）。例外を書く口は作らない（当たる語が分かるため）。辞書の側を直す。
"""

import base64
import functools
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unicodedata
import urllib.parse
import uuid

# フックは `python3 -I` で呼ぶので、隣のファイルは自分で探す所に足す。
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from private_terms_shell import Bad, ShellError, Sub, Var, Word, options, parse  # noqa: E402

NOT_CHECKED = "check-private-terms: 辞書が無いので、具体名は調べていない"
GIT_TIMEOUT = 40
MAX_LOCATIONS = 30
READING = "\n\0別の文字コードで読んだ形\n"  # 1 つの本文を何通りかに読んだときの区切り。行番号はここで数え直す


class CheckError(Exception):
    """調べられなかった。文には、語や名前を含めない。"""


# ---------------------------------------------------------------- 辞書

def normalize(text):
    return text if text.isascii() else unicodedata.normalize("NFKC", text)


def normalize_pattern(pattern):
    """正規表現を NFKC で揃える。全角の記号が、揃えた後に正規表現の記号へ化けないようにする。"""
    out = []
    for ch in pattern:
        n = ch if ch.isascii() else unicodedata.normalize("NFKC", ch)
        out.append(n if n == ch else re.escape(n))
    return unicodedata.normalize("NFC", "".join(out))


class Term:
    def __init__(self, at, group, body):
        self.at, self.group = at, group
        if body.startswith("re:"):
            self.literal, self.regex = None, re.compile(normalize_pattern(body[3:]), re.I)
            if self.regex.search(""):
                raise ValueError("空の文に当たる")
        else:
            self.literal, self.regex = normalize(body).casefold(), None
            if not self.literal.strip():
                raise ValueError("空の語")

    def lines(self, lines, folded_lines, folded):
        """当たった行の番号（1 始まり）。"""
        if self.literal is not None:
            if self.literal not in folded:
                return []
            return [i for i, l in enumerate(folded_lines, 1) if self.literal in l]
        return [i for i, l in enumerate(lines, 1) if self.regex.search(l)]


def terms_file():
    return os.environ.get("SHIKI_PRIVATE_TERMS_FILE") or os.path.expanduser("~/.config/shiki/private-terms.txt")


def load_terms():
    raw = "".join(os.environ.get("FACTORY_DENYLIST_B64", "").split())
    sources = []
    try:
        if raw:
            sources.append(("辞書の", base64.b64decode(raw, validate=True).decode("utf-8")))
        try:
            with open(terms_file(), encoding="utf-8") as f:
                sources.append(("手元の辞書のファイルの", f.read()))
        except FileNotFoundError:
            # 置いていないなら辞書なし。途中か先のリンクが切れているのは、置いたつもりの壊れた設定なので止める。
            path = os.path.abspath(terms_file())
            while path != os.path.dirname(path):
                if os.path.islink(path) and not os.path.exists(path):
                    raise
                path = os.path.dirname(path)
    except (ValueError, OSError):
        raise CheckError("辞書を読めない") from None
    return [t for name, text in sources for t in parse_terms(name, text)]


def parse_terms(name, text):
    for i, line in enumerate(text.lstrip("\ufeff").splitlines(), 1):
        line, at, group = line.strip(), f"{name} {i} 行目", None
        if not line or line.startswith("#"):
            continue
        if line.startswith("pair:"):
            group, line = line[5:7], line[7:].strip()
            if group not in ("a:", "b:"):
                raise CheckError(f"{at}の書き方が正しくない")
        try:
            yield Term(at, group, line)
        except (re.error, ValueError):
            raise CheckError(f"{at}の書き方が正しくない") from None


# ---------------------------------------------------------------- 照合

class Scanner:
    def __init__(self, terms):
        self.terms = terms
        self.hits = []
        self.seen = set()

    def scan(self, segments):
        """1 つの文を調べる。segments は (場所, 本文, 行番号) の列。

        行番号は、None なら出さない、"text" なら本文の行、列なら本文の行ごとの元の行番号。
        pair: の組は、segments の全体を 1 つの文として見る。
        """
        found = []
        for where, text, numbers in segments:
            text = re.sub(r"\r(?=\n|$)", "", normalize(text))
            lines, folded = text.split("\n"), text.casefold()
            folded_lines = folded.split("\n")
            restarts = [i for i, l in enumerate(lines, 1) if l == READING.strip("\n")] if numbers == "text" else []
            for term in self.terms:
                for n in term.lines(lines, folded_lines, folded):
                    at = where
                    if numbers == "text":
                        at = f"{where} {n - max((i for i in restarts if i < n), default=0)} 行目"
                    elif numbers:
                        at = f"{where}:{numbers[n - 1]}"
                    found.append((term, at))
        both = {t.group for t, _ in found} >= {"a:", "b:"}
        for term, at in found:
            if term.group is None or both:
                hit = f"{at}（{term.at}）"
                if hit not in self.seen:
                    self.seen.add(hit)
                    self.hits.append(hit)

    def label(self, name, fallback):
        """パスなどの名前を、出してよいときだけ返す。組の片方だけの当たりでも出さない。"""
        text = normalize(name)
        folded = text.casefold()
        if any(t.lines([text], [folded], folded) for t in self.terms):
            return fallback
        return name


# ---------------------------------------------------------------- git

def filter_drivers(cwd):
    """フィルターの設定の名前。変更の有無を見るときに、サブモジュールの設定のフィルターも動くので、それも含める。"""
    def run(*args):
        p = subprocess.run(["git", *args], cwd=cwd, stdin=subprocess.DEVNULL, capture_output=True, timeout=GIT_TIMEOUT)
        return p.stdout.decode("utf-8", "surrogateescape")

    found = {k.rpartition(".")[0] for k in run("config", "-z", "--name-only", "--get-regexp", r"^filter\.").split("\0") if k.count(".") > 1}
    top = run("rev-parse", "--show-toplevel").rstrip("\n")
    for entry in run("ls-files", "-z", "-s", "--full-name", ":/").split("\0") if top else ():
        path = os.path.join(top, entry.partition("\t")[2])
        if entry.startswith("160000 ") and os.path.exists(os.path.join(path, ".git")):
            found |= filter_drivers(path)
    return found


@functools.lru_cache(maxsize=None)
def without_filters(cwd):
    """clean フィルター（設定した外のコマンド）を空にする指定。中身は、変換する前のまま調べる。"""
    drivers = filter_drivers(cwd)
    if any("=" in d for d in drivers):
        raise CheckError("clean フィルターの設定を読み取れない")
    return [a for d in sorted(drivers) for a in ("-c", f"{d}.clean=", "-c", f"{d}.process=", "-c", f"{d}.required=false")]


# 調べるだけで、リポジトリのフックを動かさない。
QUIET_GIT = ["-c", "core.quotePath=false", "-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false",
             "-c", "log.showSignature=false"]


def git(args, cwd=None, check=True, env=None, stdin=b"", raw=False, passed=(0,)):
    # フックは承認の前に走るので、部分クローンに足りない中身も取り寄せない（古い Git は前者を知らないので、接続も禁じる）。
    env = dict(os.environ, GIT_OPTIONAL_LOCKS="0", GIT_NO_LAZY_FETCH="1", GIT_ALLOW_PROTOCOL="", LC_ALL="C", **(env or {}))
    try:
        quiet = QUIET_GIT + (without_filters(cwd) if args[0] in ("add", "diff", "rm") else [])
        p = subprocess.run(["git", *quiet, *args], cwd=cwd, env=env,
                           input=stdin, capture_output=True, timeout=GIT_TIMEOUT)
    except (OSError, subprocess.TimeoutExpired):
        raise CheckError("git を実行できない、または時間がかかりすぎた") from None
    if p.returncode not in passed:
        if check:
            # git の標準エラーにはブランチ名やパスが入るので出さない。
            if args[0] != "config" and git(["config", "--get-regexp", r"^(extensions\.partialclone|remote\..*\.promisor)$"], cwd, check=False):
                raise CheckError(f"git {args[0]} が失敗した。部分クローンで、調べる中身が手元に無いのかもしれない。先に別の呼び出しで "
                                 "`git log -p -M --cc HEAD --not --remotes=origin >/dev/null` を動かして取り寄せる")
            raise CheckError(f"git {args[0]} が失敗した")
        return None
    return p.stdout if raw else p.stdout.decode("utf-8", "surrogateescape")


# 中身を文字として読まない形式。
MEDIA = re.compile(r"\.(png|jpe?g|gif|webp|ico|bmp|pdf|zip|gz|bz2|xz|zst|tar|7z|woff2?|ttf|otf|wasm|mp[34]|webm|mov|wav|"
                   r"xlsx?|docx?|pptx?|jtd|so|a|o|exe|bin|db|sqlite3?|parquet)$", re.I)


def looks_like_text(text, share):
    head = text[:4000]
    return sum(c.isprintable() and c != "\ufffd" or c in "\r\n\t\f" for c in head) >= share * len(head)


def decodings(data, known_text=False):
    """文字の並びとして読める形を全部返す。日本語の表計算ソフトが出す CP932・UTF-16 も読む。バイナリなら空。

    どの文字コードか決められないときは、1 つに絞らず、読めた形を全部調べる。known_text は、Git が文字とみなした中身か。
    """
    if data[:2] in (b"\xff\xfe", b"\xfe\xff"):
        return [data.decode("utf-16", "replace")]
    if b"\0" not in data[:8000]:
        try:
            return [data.decode("utf-8-sig")]
        except ValueError:
            candidates = ["cp932", "euc_jp"]
    else:
        # 大きなバイナリを全部展開しないよう、先頭だけで見分ける。
        head = data[:8000]
        candidates = [e for e in ("utf-16-le", "utf-16-be") if looks_like_text(head.decode(e, "replace"), 0.9)]
        if not candidates and not known_text and not looks_like_text(head.decode("utf-8", "replace"), 0.8):
            return []
    broken = data.decode("utf-8", "replace")  # NUL や壊れたバイトが少し混じっただけの UTF-8
    found = [broken] if known_text or b"\0" not in data[:8000] or looks_like_text(broken, 0.8) else []
    for encoding in candidates:
        try:
            text = data.decode(encoding)
        except ValueError:
            continue
        if encoding.startswith("utf-16") and not looks_like_text(text, 0.95):
            continue
        found.append(text)
    return found


DIFF_OPTS = ["--no-relative", "--unified=0", "--full-index", "--no-color", "--no-ext-diff", "--no-textconv", "-M",
             "--ignore-submodules=none", "--src-prefix=a/", "--dst-prefix=b/"]


def unquote(path):
    if len(path) >= 2 and path.startswith('"') and path.endswith('"'):
        return re.sub(r"\\(.)", r"\1", path[1:-1])
    return path


def parse_patch(patch):
    """差分から、ファイルごとの (パス, 新しいパスか, [(行番号, 追加した行)]) を返す。"""
    files, cur, in_hunk, parents, number = [], None, False, 1, 0
    for line in patch.split("\n"):
        if line.startswith("diff --"):
            cur = {"path": "", "new": False, "added": [], "binary": False, "blobs": None}
            files.append(cur)
            in_hunk = False
            if line.startswith("diff --git "):
                # 空のファイルやバイナリには +++ の行が無い。両側が同じ名前なら、ここから取れる。
                rest = line[len("diff --git "):]
                half = rest[:len(rest) // 2]
                cur["path"] = unquote(half)[2:] if half[2:].strip('"') == rest[len(rest) // 2 + 3:].strip('"') else rest
            else:
                cur["path"] = unquote(line.split(" ", 2)[2])
        elif cur is None:
            continue
        elif line.startswith("@@"):
            parents = len(line) - len(line.lstrip("@")) - 1
            m = re.search(r"\+(\d+)", line)
            number, in_hunk = int(m.group(1)) if m else 0, True
        elif in_hunk:
            mark, body = line[:parents], line[parents:]
            if "-" in mark or line.startswith("\\"):
                continue
            if "+" in mark:
                cur["added"].append((number, body))
            number += 1
        elif line.startswith("Binary files "):
            cur["binary"] = True
        elif line.startswith("index "):
            cur["blobs"] = re.split(r"\.\.|,", line.split(" ")[1])
        elif line.startswith("new file mode"):
            cur["new"] = True
        elif line.startswith(("rename to ", "copy to ")):
            cur["new"], cur["path"] = True, unquote(line.split(" to ", 1)[1])
        elif line.startswith("+++ ") and line != "+++ /dev/null":
            path = line[4:].rstrip("\t")
            cur["path"] = unquote(path)[2:]
    return files


def binary_additions(f, cwd, env, worktree=False):
    """Git がバイナリとみなしたファイルのうち、UTF-16 などの文字のもの。足した行を、読めた形ごとに返す。"""
    if not f["binary"] or not f["blobs"] or MEDIA.search(f["path"]) or not f["blobs"][-1].strip("0"):
        return []
    *old, new = [git(["cat-file", "blob", b], cwd, check=False, env=env, raw=True) if b.strip("0") else b""
                 for b in f["blobs"]]
    if None in old or new is None and not worktree:
        raise CheckError("調べる中身が手元に無い")
    if new is None:  # 作業ツリーにだけある中身
        try:
            with open(os.path.join(cwd or "", f["path"]), "rb") as file:
                new = file.read()
        except OSError:
            raise CheckError("読めないファイルがある") from None
    before = [t for data in old for t in decodings(data)]
    if len(old) > 1:  # マージでは、どの親にも無い行だけを見る
        public = {l for t in before for l in t.split("\n")}
        return [[(n, l) for n, l in enumerate(t.split("\n"), 1) if l not in public] for t in decodings(new)]
    # 前の版の文字コードを決められないときは、いちばん近い読み方と比べる。
    return [min((added_lines(b, t) for b in before or [""]), key=len) for t in decodings(new)]


def added_lines(before, after):
    """文字として読んだ 2 つの版から、足した行を (行番号, 行) で返す。UTF-8 のファイルと同じく、Git に比べさせる。"""
    with tempfile.TemporaryDirectory() as tmp:
        paths = [os.path.join(tmp, name) for name in ("before", "after")]
        for path, text in zip(paths, (before, after)):
            with open(path, "wb") as f:
                f.write(text.encode("utf-8", "replace"))
        patch = git(["diff", "--no-index", "--text", *DIFF_OPTS, "--", *paths], tmp, passed=(0, 1))
    return [line for f in parse_patch(patch) for line in f["added"]]


def scan_patch(scanner, patch, prefix, cwd=None, env=None, worktree=False):
    for f in parse_patch(patch):
        if f["new"]:
            scanner.scan([(f"{prefix}新しいパスの名前", f["path"], None)])
        versions = binary_additions(f, cwd, env, worktree)
        if f["added"]:
            data = "\n".join(b for _, b in f["added"]).encode("utf-8", "surrogateescape")
            numbers = [n for n, _ in f["added"]]
            versions += [list(zip(numbers, t.split("\n"))) for t in decodings(data, known_text=True)
                         if t.count("\n") == len(numbers) - 1]
        name = scanner.label(f["path"], "（名前を出せないファイル）")
        for added in filter(None, versions):
            scanner.scan([(prefix + name, "\n".join(b for _, b in added), [n for n, _ in added])])


def scan_branch(scanner, cwd):
    name = git(["symbolic-ref", "--quiet", "--short", "HEAD"], cwd, check=False)
    if name:
        scanner.scan([("ブランチ名", name.strip(), None)])


def resolve(rev, cwd, kind="commit"):
    out = git(["rev-parse", "--verify", "--quiet", "--end-of-options", rev + "^{" + kind + "}"], cwd, check=False)
    return out.strip() if out else None


def commits_of(revs, cwd):
    """指すコミットの番号。コミットでないものは落とし、重複は除く。タグが多くても Git は 1 回だけ起動する。"""
    asked = "".join(f"{r}^{{commit}}\n" for r in dict.fromkeys(revs) if "\n" not in r)
    out = git(["cat-file", "--batch-check=%(objecttype) %(objectname)"], cwd, stdin=asked.encode("utf-8", "surrogateescape"))
    return list(dict.fromkeys(l.split(" ")[1] for l in out.split("\n") if re.fullmatch(r"commit [0-9a-f]+", l)))


def scan_commits(scanner, cwd, revs=("HEAD",)):
    """origin にまだ無いコミットを 1 つずつ調べる。最後の差分だけを見ると、途中で消した語が公開される。"""
    git(["rev-parse", "--git-dir"], cwd)  # リポジトリの外なら、ここで失敗させる
    revs = [*dict.fromkeys(r for r in revs if r.startswith("--")), *commits_of([r for r in revs if not r.startswith("--")], cwd)]
    if not revs:
        return
    begin, end = f"begin-{uuid.uuid4()}", f"end-{uuid.uuid4()}"
    out = git(["log", "--cc", *DIFF_OPTS, "--no-show-signature", "--no-notes",
               f"--format={begin}%n%h%n%B%n{end}", *revs, "--not", "--remotes=origin", "--"], cwd)
    for chunk in out.split(begin + "\n")[1:]:
        head, _, patch = chunk.partition("\n" + end)
        sha, _, message = head.partition("\n")
        scanner.scan([(f"コミット {sha} の文", message, "text")])
        scan_patch(scanner, patch, f"コミット {sha} の ", cwd)


EMPTY_TREE = ["hash-object", "-t", "tree", "/dev/null"]


def scan_worktree(scanner, cwd):
    """まだコミットしていない変更（索引・作業ツリー・追跡していないファイル）を調べる。"""
    base = resolve("HEAD", cwd) or git(EMPTY_TREE, cwd).strip()
    root = git(["rev-parse", "--show-toplevel"], cwd).strip()
    scan_patch(scanner, git(["diff", "--cached", *DIFF_OPTS, base, "--"], root), "コミットする変更の ", root)
    scan_patch(scanner, git(["diff", *DIFF_OPTS, base, "--"], root), "作業ツリーの ", root, worktree=True)
    scan_files(scanner, root, git(["ls-files", "-z", "--others", "--exclude-standard"], root).split("\0"), "追跡していない ")


def scan_files(scanner, root, paths, prefix=""):
    for path in filter(None, paths):
        scanner.scan([(f"{prefix}パスの名前", path, None)])
        full = os.path.join(root, path)
        if os.path.islink(full):
            data = os.readlink(full).encode("utf-8", "replace")
        elif os.path.isfile(full):
            try:
                with open(full, "rb") as f:
                    data = f.read()
            except OSError:
                raise CheckError("読めないファイルがある") from None
        else:
            continue  # 消したファイル・サブモジュール
        if MEDIA.search(path):
            continue
        name = scanner.label(path, "（名前を出せないファイル）")
        for text in decodings(data):
            scanner.scan([(prefix + name, text, range(1, text.count("\n") + 2))])


# ---------------------------------------------------------------- フック（コマンドの読み取り）
#
# 方針: 公開するコマンドは、実際に送る内容を確定できるときだけ通す。確定できない書き方は、推測せずに止めて、
# 「直に書く」「呼び出しを分ける」よう案内する。

UNREADABLE = "公開する値を読み取れない。変数や $(…) を使わずに直に書くか、ファイルに書いて別の呼び出しで投稿する"
SPLIT = "ブランチやコミットを変えてから公開している。変える操作と、push・PR の作成を、別の呼び出しに分ける"
RECONFIGURED = "リモート・設定・参照を変えてから公開している。変える操作と、push・PR の作成を、別の呼び出しに分ける"
KEYWORDS_IN = {"if", "while", "until", "for", "case", "select", "{"}
KEYWORDS_MID = {"then", "do", "else", "elif", "!"}
KEYWORDS_OUT = {"fi", "done", "esac", "}"}
WRAPPERS = {"env", "timeout", "nohup", "command", "exec", "time", "nice", "sudo", "stdbuf", "builtin"}
# 引数のファイルを書き換えないと分かっているもの（リダイレクトと tee・cp などは、別に追う）。
READERS = {"cat", "head", "tail", "wc", "ls", "grep", "rg", "test", "[", "[[", "echo", "printf", "diff", "stat", "file", "jq",
           "git", "gh", "cd", "true", "false", "sleep", "export", "factory-check", "tee", "cp", "mv", "install", "rsync", "ln",
           "sed", "perl", "ruby", "truncate", "patch", "mkdir", "eval"} | {"sh", "bash", "zsh", "dash"}
SHELLS = {"sh", "bash", "zsh", "dash"}
# HEAD・ブランチ・タグ・索引・作業ツリーを変える git の操作（add と commit は、それぞれで扱う）。
MOVES = {"reset", "switch", "checkout", "merge", "cherry-pick", "rebase", "pull", "revert", "am", "apply", "restore", "mv",
         "stash", "tag", "branch", "notes", "update-ref", "symbolic-ref", "filter-branch", "filter-repo"}
LISTING = {"--show-current", "--list", "-l", "-a", "-r", "-v", "-vv", "list", "show"}

# gh の、値を取る指定。短い形はコマンドごとに意味が違う。
GH_SHORT = {
    ("pr", "create"): "aBbFHlmprtTR", ("pr", "edit"): "BbFmtR", ("pr", "comment"): "bFR", ("pr", "review"): "bFR",
    ("pr", "close"): "cR", ("pr", "reopen"): "cR", ("pr", "merge"): "bFtAR",
    ("issue", "create"): "abFlmptTR", ("issue", "edit"): "bFmtR", ("issue", "comment"): "bFR",
    ("issue", "close"): "crR", ("issue", "reopen"): "cR",
    ("issue", "develop"): "bnR", ("release", "create"): "FntR", ("release", "edit"): "FntR", ("release", "upload"): "R",
    ("workflow", "run"): "fFrR", ("gist", "create"): "df", ("gist", "edit"): "adfr",
}
GH_LONG = {"assignee", "base", "body", "body-file", "head", "label", "milestone", "project", "reviewer", "title", "template",
           "recover", "repo", "subject", "author-email", "match-head-commit", "notes", "notes-file", "target", "tag",
           "notes-start-tag", "discussion-category", "desc", "filename", "add", "remove", "reason", "duplicate-of",
           "add-assignee", "remove-assignee", "add-label", "remove-label", "add-project", "remove-project",
           "add-reviewer", "remove-reviewer", "add-project-card", "branch-repo", "name", "description", "homepage", "color",
           "add-topic", "remove-topic", "default-branch", "gitignore", "license", "source", "remote", "team"}
API_LONG = {"cache", "field", "header", "hostname", "input", "jq", "method", "preview", "raw-field", "template"}
GH_READS = {"view", "list", "status", "checks", "diff", "checkout", "watch", "download", "clone", "search",
            "verify", "verify-asset", "co"}
GH_LOCAL = {"auth", "browse", "config", "help", "version", "search", "status", "completion", "extension", "alias"}
COMMIT_LONG = {"message", "file", "author", "date", "trailer", "template", "cleanup", "reuse-message", "reedit-message",
               "fixup", "squash", "pathspec-from-file"}


PUSH_LONG = {"verbose", "quiet", "repo", "all", "branches", "mirror", "delete", "tags", "dry-run", "porcelain", "force",
             "force-with-lease", "force-if-includes", "recurse-submodules", "thin", "receive-pack", "exec", "set-upstream",
             "progress", "prune", "verify", "follow-tags", "signed", "atomic", "push-option", "ipv4", "ipv6"}
def full_names(args):
    """git push の長い指定の省略形（`--tag` など）を、Git と同じく、1 つに決まるときだけ元の名前に直す。"""
    known, out = PUSH_LONG | {f"no-{name}" for name in PUSH_LONG}, []
    for at, a in enumerate(args):
        if a == "--":
            return out + list(args[at:])
        name, eq, value = a[2:].partition("=")
        if a.startswith("--") and name not in known:
            found = [k for k in known if k.startswith(name)]
            a = f"--{found[0]}{eq}{value}" if len(found) == 1 else a
        out.append(a)
    return out


INDEX = "\0index"  # written の中で、索引を表す印


class Published(Exception):
    """公開するコマンドがある（辞書を読む前の見分けに使う）。"""


class Shell:
    """読み取り中の作業ディレクトリと変数。None は、分からないことを表す。"""
    def __init__(self, cwd, env=None):
        self.cwd, self.previous, self.env = cwd, None, env if env is not None else {}
        self.depth = 0          # if・for・{ … } などの深さ
        self.chain = set()      # 今の `&&`・`||` の列で変えた名前
        self.doubtful = set()   # 条件つきで変えた変数の名前（"" は作業ディレクトリ）

    def copy(self):
        new = Shell(self.cwd, dict(self.env))
        new.previous = self.previous
        return new

    def lookup(self, name):
        return self.env[name] if name in self.env else None if self.env.get("*", 1) is None else os.environ.get(name)

    def settle(self):
        """条件つきの変更が、起きたかどうか分からないまま先へ進むとき。"""
        for name in self.doubtful:
            if name:
                self.env[name] = None
            else:
                self.cwd = self.previous = None
        self.doubtful = set()


class HookScan:
    def __init__(self, scanner, cwd, detect=False):
        self.scanner, self.cwd, self.detect = scanner, cwd, detect
        self.moved = set()      # 公開の前に、HEAD などを変えたリポジトリ
        self.reset = set()      # 公開の前に、何を push するかを決める設定を変えたリポジトリ
        self.refreshed = set()  # 公開の前に、送り先か、送り先の様子を表す参照・タグを変えたリポジトリ
        self.pushed = set()     # 公開の前に、別の push をしたリポジトリ
        self.committed = set()  # 同じ呼び出しの中でコミットしたリポジトリ
        self.restored = set()   # 公開の前に、git で作業ツリーを変えたリポジトリ
        self.adds = []          # (作業ディレクトリ, git add の引数)
        self.conditional = False  # `&&`・`||` の後ろで、実行されないかもしれない所にいるか
        self.replaced = set()   # 古い中身があって、書き換えたファイル
        self.maybe = set()      # 書かれたかどうか決められないファイル
        self.mentions = []      # 読むだけと分からないコマンドの文
        self.written = {}       # 同じ呼び出しの中で書くファイル → 中身（分からなければ None）

    # ---- 値の読み取り

    def path(self, name, shell):
        name = os.path.expanduser(name)
        if not os.path.isabs(name) and shell.cwd is None:
            raise CheckError("cd の移動先を読み取れない。パスを直に書く")
        return os.path.normpath(os.path.join(shell.cwd or "/", name))

    def read_file(self, name, shell):
        path = self.path(name, shell)
        if None in self.written:
            raise CheckError("同じ呼び出しの中で、読み取れない場所に書いている。書くのと公開するのを、別の呼び出しに分ける")
        if any(top is None or os.path.realpath(path).startswith(os.path.realpath(top) + os.sep) for top in self.restored):
            raise CheckError("git で作業ツリーを変えてから、その中のファイルを公開している。別の呼び出しに分ける")
        if any(os.path.basename(path) in text for text in self.mentions):
            raise CheckError("同じ呼び出しのほかのコマンドが、公開するファイルを書き換え得る。別の呼び出しに分ける")
        if path in self.written:
            if self.written[path] is None:
                raise CheckError("公開するファイルを同じ呼び出しの中で作っている。作るのと公開するのを、別の呼び出しに分ける")
            return self.written[path]
        try:
            with open(path, "rb") as f:
                return READING.join(decodings(f.read()))
        except OSError:
            raise CheckError("公開するファイルを読めない。パスを直に書き、先に作っておく") from None

    def value(self, word, shell):
        out = []
        for part in word.parts:
            if isinstance(part, Var):
                part = shell.lookup(part.name)
            elif isinstance(part, Sub):
                part = self.substitute(part, shell)
            if part is None or isinstance(part, Bad):
                raise CheckError(UNREADABLE)
            out.append(part)
        return "".join(out)

    def try_value(self, word, shell):
        """公開に関わらない語の値。分からなければ None。読むだけの git も動かさない。"""
        if any(isinstance(p, Sub) for p in word.parts) and self.detect:
            return None
        try:
            return self.value(word, shell)
        except CheckError:
            return None

    def substitute(self, sub, shell):
        """$(cat …)・$(< …) と、読むだけの git の値。"""
        if len(sub.items) != 1 or sub.items[0].items is not None:
            raise CheckError(UNREADABLE)
        cmd = sub.items[0]
        words = [self.value(w, shell) for w in cmd.words]
        if words[:2] in (["git", "rev-parse"], ["git", "merge-base"]) or words == ["git", "branch", "--show-current"]:
            out = git(words[1:], self.path(".", shell), check=False)
            if out is None:
                raise CheckError(UNREADABLE)
            return out.rstrip("\n")
        if words and words[0] != "cat":
            raise CheckError(UNREADABLE)
        return self.output(cmd, None, shell).rstrip("\n")

    def stdin(self, cmd, before, shell):
        """コマンドの標準入力の中身。before は、パイプの前のコマンド。"""
        for op, word in reversed(cmd.redirects):
            if op == "<<":
                return self.value(word, shell)
            if op == "<<<":
                return self.value(word, shell) + "\n"
            if op == "<":
                return self.read_file(self.value(word, shell), shell)
        if cmd.op == "|" and before is not None:
            return self.output(before[0], before[1], shell)
        raise CheckError("標準入力の中身を読み取れない。ファイルに書いて渡す")

    def output(self, cmd, before, shell):
        """cat・echo・printf の出力。ほかのコマンドの出力は、読み取れない。"""
        if cmd.items is None and not any(op in (">", ">>", ">|", "&>", "&>>") for op, _ in cmd.redirects):
            words = [self.value(w, shell) for w in cmd.words]
            if not words or words[0] == "cat" and not [w for w in words[1:] if w != "-"]:
                return self.stdin(cmd, before, shell)
            if words[0] == "cat" and not any(w.startswith("-") for w in words):
                return "".join(self.read_file(w, shell) for w in words[1:])
            if words[0] == "echo" and not (len(words) > 1 and re.fullmatch(r"-[neE]+", words[1])):
                return " ".join(words[1:]) + "\n"
            if words[0] == "printf" and len(words) == 3 and words[1] in ("%s", "%s\\n"):
                return words[2] + ("\n" if words[1] != "%s" else "")
        raise CheckError("標準入力の中身を読み取れない。ファイルに書いて渡す")

    # ---- 実行の順に読む

    @staticmethod
    def rarely_fails(cmd):
        """`cd … && git add …` のように並べるだけの前置き。続きは、実行されたものとして読む。"""
        words = [w.literal() for w in cmd.words]
        return cmd.items is None and (words[:1] in (["cd"], ["export"], ["echo"], ["printf"], ["set"])
                                      or words[:2] == ["mkdir", "-p"] or words == ["cat"]
                                      or words[:2] in (["git", "add"], ["git", "fetch"], ["git", "status"]))

    def forget_doubtful_writes(self):
        self.written.update(dict.fromkeys(self.maybe))
        self.maybe = set()

    def run(self, items, shell):
        previous, sure = None, True  # sure = この列のここまでが、まず失敗しないコマンドだけか
        # 条件は入れ子ごとに追い、抜けるときに、外の列の条件を中で書いたものへ掛ける。
        outside = self.conditional, self.maybe, self.replaced
        self.conditional, self.maybe, self.replaced = False, set(), set()
        for n, cmd in enumerate(items):
            if cmd.op != "|":
                sure = sure and cmd.op == "&&"
                self.conditional = cmd.op == "||" or cmd.op == "&&" and not sure
                if cmd.op not in ("&&", "||"):
                    sure = True
            if cmd.op not in ("&&", "||", "|") and not shell.depth:
                shell.settle()
                shell.chain = set()
                self.forget_doubtful_writes()
            leaves = cmd.op == "||" and cmd.items is None and cmd.words and cmd.words[0].literal() in (
                "exit", "return", "break", "continue")
            if leaves:
                # `cd x || exit` の先へ進むのは、前が全部うまくいったときだけ。
                shell.doubtful, shell.chain = (shell.doubtful if shell.depth else set()), set()
                self.maybe = set()
                continue
            if cmd.op == "||":
                # 前のどこで失敗したか分からないので、同じ列で変えたものは、どちらの値とも決められない。
                shell.doubtful |= shell.chain
                shell.settle()
                self.forget_doubtful_writes()
            known, added = dict(self.written), len(self.adds)
            before = (items[n - 1], previous) if cmd.op == "|" and n else None
            previous = before
            for word in [*cmd.words, *(w for _, w in cmd.redirects)]:
                for part in word.parts:
                    if isinstance(part, Sub):
                        self.run(part.items, shell.copy())
            if cmd.items is not None:
                self.run(cmd.items, shell.copy())
            else:
                words = self.keywords(cmd, shell)
                self.command(cmd, words, before,
                             shell.copy() if cmd.piped or cmd.background or cmd.op == "|" else shell)
                self.record_mention(words, shell)
            self.record_writes(cmd, before, shell)
            sure = sure and self.rarely_fails(cmd)
            if cmd.background:
                # 背景で書くものは、後のコマンドが読むときに終わっているか分からない。
                self.written.update({p: None for p in self.written if self.written[p] != known.get(p, Ellipsis)})
                if len(self.adds) > added:
                    self.written[INDEX] = None
        conditional, maybe, replaced = outside
        self.maybe = maybe | self.maybe | (self.replaced if conditional else set())
        self.conditional, self.replaced = conditional, replaced | self.replaced

    def record_writes(self, cmd, before, shell):
        if self.detect:
            return
        words = [self.try_value(w, shell) for w in cmd.words]
        targets = [(op, self.try_value(w, shell)) for op, w in cmd.redirects if op in (">", ">>", ">|", "&>", "&>>")]
        if words[:1] == ["tee"]:
            appends = any(re.fullmatch(r"-\w*a\w*|--append", w or "") for w in words[1:])
            targets += [(">>" if appends else ">", w) for w in words[1:] if w and not w.startswith("-")]
        elif words[:1] in (["cp"], ["mv"], ["install"], ["ln"]) and any(
                re.match(r"-\w*t|--target-directory", w or "") for w in words[1:]):
            opts, sources = options([w or "" for w in words[1:]], "tSmog", {"target-directory", "suffix", "mode"})
            into = next((v for o, v in opts if o in ("-t", "--target-directory")), None)
            targets += [("?", os.path.join(into, os.path.basename(w.rstrip("/"))) if into and w else None) for w in sources]
        elif words[:1] in (["cp"], ["mv"], ["install"], ["rsync"], ["ln"]):
            targets += [("?", words[-1])] + [("?", os.path.join(words[-1] or "", os.path.basename(w.rstrip("/"))))
                                            for w in words[1:-1] if w and words[-1]]
        elif words[:1] in (["sed"], ["perl"], ["ruby"], ["truncate"], ["patch"]):
            targets += [("?", w) for w in words[1:] if w and not w.startswith("-")]
        for op, target in targets:
            try:
                path = self.path(target, shell) if target else None
                if path is None:
                    self.written[None] = None  # どこに書いたか分からない
                    continue
                if path.startswith("/dev/"):
                    continue
                text = None
                if op in (">", ">>") and (words == ["cat"] or words[:1] == ["tee"]) and not shell.depth and cmd.op != "||":
                    text = self.stdin(cmd, before, shell)
                    if op == ">>":
                        text = (self.read_file(target, shell) if path in self.written or os.path.exists(path) else "") + text
                if path in self.written or os.path.exists(path):
                    # 書かれなかったときに古い中身が残るファイルは、条件の列を抜けたら、中身を決められない。
                    self.replaced.add(path)
                    if self.conditional:
                        self.maybe.add(path)
                self.written[path] = None if cmd.background else text
            except CheckError:
                known = target and (os.path.isabs(target) or shell.cwd is not None)
                self.written[self.path(target, shell) if known else None] = None

    def assign(self, name, value, cmd, shell):
        shell.chain.add(name)
        if cmd.op in ("&&", "||") or shell.depth:
            shell.doubtful.add(name)
        if name:
            shell.env[name] = value
        else:
            shell.previous, shell.cwd = shell.cwd, value
        if cmd.op == "||":
            shell.settle()

    def record_mention(self, words, shell):
        """読むだけと分からないプログラムの引数に出たファイルは、書き換えられたかもしれない。"""
        program = os.path.basename((words[0].literal() if words else None) or "")
        text = " ".join("".join(p if isinstance(p, str) else shell.lookup(p.name) or "" if isinstance(p, Var) else ""
                                for p in w.parts) for w in words)
        if program and program not in READERS and "check-private-terms.py" not in text:
            self.mentions.append(text)

    @staticmethod
    def keywords(cmd, shell):
        """先頭の if・do・fi などを外し、残りの語を返す。深さは、パイプの中でも元のシェルで数える。"""
        words = list(cmd.words)
        while words and words[0].literal() in KEYWORDS_IN | KEYWORDS_MID | KEYWORDS_OUT:
            keyword = words.pop(0).literal()
            shell.depth += (keyword in KEYWORDS_IN) - (keyword in KEYWORDS_OUT)
            if keyword in KEYWORDS_OUT | {"else", "elif"}:
                shell.settle()
            if keyword in ("for", "select") and words:
                shell.env[words[0].literal() or "*"] = None
                return []
            if keyword == "case":
                return []
        return words

    def command(self, cmd, words, before, shell):
        assigned = []
        while words and isinstance((words[0].parts or [None])[0], str):
            # 語は 1 文字ずつの部分に分かれているので、先頭の文字列の部分をつなげて見る。
            head, rest = "", list(words[0].parts)
            while rest and isinstance(rest[0], str):
                head += rest.pop(0)
            m = re.match(r"([A-Za-z_]\w*)=", head)
            if not m:
                break
            assigned.append((m[1], Word([head[m.end():], *rest])))
            words.pop(0)
        if not words:
            for name, word in assigned:
                self.assign(name, self.try_value(word, shell), cmd, shell)
            return
        git_env = any(name.startswith("GIT_") for name, _ in assigned)
        names = [w.literal() for w in words]
        if names[0] in ("export", "local", "declare", "readonly", "typeset"):
            for word in words[1:]:
                text = self.try_value(word, shell)
                m = re.match(r"([A-Za-z_]\w*)=(.*)", text or "", re.S)
                if m:
                    self.assign(m[1], m[2], cmd, shell)
                elif text is None:
                    shell.env["*"] = None
            return
        if names[0] in ("source", ".", "read", "mapfile", "readarray", "unset"):
            shell.env.clear()
            shell.env["*"] = None  # どの変数が変わったか分からない
            return
        if names[0] in ("cd", "pushd", "popd"):
            to = self.try_value(words[1], shell) if len(words) > 1 else "~"
            target = shell.previous if to == "-" or names[0] == "popd" else None
            if to not in (None, "-") and names[0] != "popd" and not to.startswith("-"):
                target = self.path(to, shell) if shell.cwd is not None or os.path.isabs(os.path.expanduser(to)) else None
            self.assign("", target, cmd, shell)
            return
        if names[0] == "eval":
            source = [self.try_value(w, shell) for w in words[1:]]
            self.nested(None if None in source else " ".join(source), words, shell)
            return
        at = 0
        if names[0] in WRAPPERS | {"xargs"}:
            git_env = git_env or any((n or "").startswith("GIT_") for n in names)
            at = next((i for i, n in enumerate(names) if n and os.path.basename(n) in {"git", "gh"} | SHELLS), 0)
            if names[0] == "xargs" and at and self.publishes(words[at:]):
                raise CheckError(UNREADABLE)
        program, args = os.path.basename(names[at] or ""), words[at + 1:]
        if program in SHELLS:
            flag = next((i for i, w in enumerate(args) if re.fullmatch(r"-\w*c", w.literal() or "")), None)
            if flag is not None and flag + 1 < len(args):
                self.nested(self.try_value(args[flag + 1], shell), args, shell.copy())
            elif not args or args[0].literal() == "-s":
                try:
                    source = self.stdin(cmd, before, shell)
                except CheckError:
                    if any(op == "<<" for op, _ in cmd.redirects):
                        raise
                    source = ""  # `curl … | sh` など。中身は分からない
                self.nested(source, args, shell.copy())
        elif program == "git":
            self.git(args, cmd, before, shell, git_env)
        elif program == "gh":
            self.gh(args, cmd, before, shell)

    def nested(self, source, words, shell):
        if source is None:
            text = " ".join("".join(p if isinstance(p, str) else " " for p in w.parts) for w in words)
            if PUBLISHING.search(text):
                raise CheckError(UNREADABLE)
            return
        self.run(read_shell(source), shell)

    def publishes(self, words):
        names = [w.literal() or "" for w in words]
        return names[0].endswith("gh") or bool({"push", "commit"} & set(names))

    # ---- git

    def git(self, args, cmd, before, outer, git_env):
        shell = outer.copy()  # -C は git だけに効く。標準入力は、外のシェルのディレクトリから開く
        configured = []  # -c で渡した設定。読み取れないものは空の文字列
        while args and (args[0].literal() or "").startswith("-"):
            option = args[0].literal()
            if option == "-c" and len(args) > 1:
                configured.append(args[1].literal() or "")
            if option.startswith("--config-env"):
                # 値は環境変数にあって決められないので、名前だけを残す。
                setting = option.partition("=")[2] or len(args) > 1 and args[1].literal() or ""
                configured.append(setting.partition("=")[0])
            if option == "-C" and len(args) > 1:
                to = self.try_value(args[1], outer)
                shell.cwd = self.path(to, shell) if to and (shell.cwd or os.path.isabs(to)) else None
            git_env = git_env or option.startswith(("--git-dir", "--work-tree", "--namespace"))
            args = args[2:] if option in ("-C", "-c", "--git-dir", "--work-tree", "--namespace", "--config-env", "--attr-source") else args[1:]
        sub = args[0].literal() if args else None
        if sub in ("push", "commit"):
            if self.detect:
                raise Published
            if git_env:
                raise CheckError("リポジトリの場所を差し替えている。その場所に cd してから行う")
            values = [self.value(a, outer) for a in args[1:]]  # $(cat …) は、外のシェルが先に展開する
            top = self.toplevel(shell)
            if sub == "push":
                self.push(values, shell, top, configured)
                self.pushed.add(self.shared(shell.cwd))
            else:
                self.commit(values, cmd, before, shell, top, outer)
        elif sub in ("add", "stage", "rm"):
            self.replaced.add(INDEX)
            if self.conditional or outer.depth:
                self.maybe.add(INDEX)
            self.adds.append((shell.cwd, args[1:], outer.copy(), ["rm", "-q", "--cached", "-f"] if sub == "rm" else ["add"]))
        elif sub in ("config", "remote", "fetch") and not self.detect:
            self.reconfigure(sub, [self.try_value(a, outer) for a in args[1:]], shell)
        elif sub in MOVES and not self.detect:
            first = args[1].literal() if len(args) > 1 else None
            if not (sub in ("branch", "tag", "stash", "notes") and (first in LISTING or len(args) == 1 and sub != "stash")):
                top = git(["rev-parse", "--show-toplevel"], shell.cwd, check=False) if (
                    shell.cwd and os.path.isdir(shell.cwd)) else None
                self.moved.add(top)
                if sub not in ("branch", "tag", "notes", "update-ref", "symbolic-ref"):
                    self.restored.add(top and top.rstrip("\n"))

    def reconfigure(self, sub, words, shell):
        """push の送り先・対象を変え得る操作を覚える。読むだけの形は除く。"""
        changed = self.refreshed
        if sub == "config":
            opts, plain = options([w or "" for w in words], "f", {"file", "blob", "type", "default", "comment", "value", "url"})
            names = {o for o, _ in opts}
            edits = names & {"--add", "--unset", "--unset-all", "--replace-all", "--rename-section", "--remove-section", "--edit", "-e"}
            verb = plain[0] if plain and plain[0] in ("set", "unset", "rename-section", "remove-section", "edit", "get", "list") else None
            if not edits and (verb in ("get", "list") or names & {"-l", "--list"} or any(n.startswith("--get") for n in names)
                              or verb is None and len(plain) == 1 and plain[0]):
                return
            renamed = "--rename-section" in names or verb == "rename-section"
            keys = [k.lower() for k in ([*plain[1 if verb else 0:], ""])[:2 if renamed else 1]]
            # 送り先にも、送るものにも関わらない設定は除く。
            keys = [k for k in keys if not re.fullmatch(r"push\.autosetupremote|remote\..*\.prune(tags)?", k)]
            if any(re.match(r"(push|remote|include|includeif)(\.|$)|$", k) for k in keys):
                changed = self.reset
            elif not any(re.match(r"(url|branch)(\.|$)", k) for k in keys):
                return
        elif sub == "remote" and (not words or words[0] in ("-v", "--verbose", "show", "get-url")) and "update" not in words:
            return
        elif self.writes_local_refs(sub, words, shell.cwd):
            changed = self.reset
        # どのリポジトリにも効く設定かもしれないので、--global などは場所を問わない。
        anywhere = sub == "config" and {"--global", "--system", "-f", "--file"} & names
        changed.add(None if anywhere or not shell.cwd or not os.path.isdir(shell.cwd) else self.shared(shell.cwd))

    @staticmethod
    def writes_local_refs(sub, words, cwd):
        """手元のブランチやタグを書き換え得る fetch か。取得済みのブランチ（refs/remotes）と新しいタグだけなら、含めない。"""
        def local(spec):
            to = spec.lstrip("+").partition(":")[2]
            return bool(to) and not to.startswith("refs/remotes/")

        if sub == "remote":
            return any(w is None or w.startswith("--mirror") for w in words)
        opts, plain = options([w or "" for w in words], "oj", {"depth", "deepen", "shallow-since", "shallow-exclude", "upload-pack", "refmap",
                                                              "jobs", "negotiation-tip", "filter", "server-option"})
        names = {o for o, _ in opts}
        fetched = git(["config", "--get-regexp", r"^remote\..*\.fetch$"], cwd, check=False) if cwd and os.path.isdir(cwd) else ""
        return (None in words or bool(names & {"--stdin", "--refmap", "-f", "--force"}) or any(map(local, plain[1:]))
                or any(local(l.split(" ", 1)[-1]) for l in (fetched or "").splitlines()))

    @staticmethod
    def shared(cwd):
        """設定と参照の置き場。worktree を分けていても、同じリポジトリなら同じになる。"""
        place = git(["rev-parse", "--git-common-dir"], cwd, check=False)
        return os.path.realpath(os.path.join(cwd, place.rstrip("\n"))) if place else None

    def check_settled(self, cwd, tags):
        """先に変えた設定や参照で、送るものが変わり得るなら止める。tags は、名前で選んでいないタグも送るか。"""
        changed = self.reset | (self.refreshed if tags else set())
        if changed and changed & {None, self.shared(cwd)}:
            raise CheckError(RECONFIGURED)

    def toplevel(self, shell):
        cwd = self.path(".", shell)
        if not os.path.isdir(cwd):
            raise CheckError("リポジトリの場所を読み取れない。先に作ってから、別の呼び出しで行う")
        return git(["rev-parse", "--show-toplevel"], cwd).rstrip("\n")

    def check_not_moved(self, top, commits=True):
        if (self.moved | (self.committed if commits else set())) & {None, top + "\n"}:
            raise CheckError(SPLIT)

    def message_file(self, name, cmd, before, shell, outer=None):
        return self.stdin(cmd, before, outer or shell) if name in ("-", "/dev/stdin") else self.read_file(name, shell)

    def commit(self, args, cmd, before, shell, top, outer):
        self.check_not_moved(top, commits=False)
        opts, paths = options(args, "mFCct", COMMIT_LONG, eq=False)
        names = {o for o, _ in opts}
        if names & {"-p", "--patch", "--interactive", "--pathspec-from-file"}:
            raise CheckError("コミットする範囲を読み取れない。git add と git commit を分ける")
        amend, cwd = "--amend" in names, shell.cwd
        if INDEX in self.written:
            raise CheckError("git add が実行されたか決められない。git add と git commit を、別の呼び出しに分ける")
        if (self.adds or paths or names & {"-a", "--all"}) and any(
                p is None or p != INDEX and os.path.realpath(p).startswith(os.path.realpath(top) + os.sep) for p in self.written):
            raise CheckError("ファイルの書き換えとコミットを、別の呼び出しに分ける")
        if amend and self.committed:
            raise CheckError(SPLIT)
        message = [v for o, v in opts if o in ("-m", "--message", "--trailer", "--author")]
        message += [self.message_file(v, cmd, before, shell, outer) for o, v in opts if o in ("-F", "--file", "-t", "--template")]
        reused = [v for o, v in opts if o in ("-C", "-c", "--reuse-message", "--reedit-message")]
        if amend and not names & {"-m", "--message", "-F", "--file"}:
            reused.append("HEAD")
        message += [git(["log", "-1", "--format=%B", v, "--"], cwd) for v in reused]
        parents = git(["log", "-1", "--format=%P", "HEAD", "--"], cwd).split() if amend else ["HEAD"] * bool(resolve("HEAD", cwd))
        if amend:
            merging = parents[1:]
        else:
            merging = [r for r in [resolve("MERGE_HEAD", cwd)] if r]
        prepared = os.path.join(top, git(["rev-parse", "--git-path", "MERGE_MSG"], top).rstrip("\n"))
        if merging and not amend and not names & {"-m", "--message", "-F", "--file"} and os.path.exists(prepared):
            message.append(self.read_file(prepared, shell))
        self.scanner.scan([("コミットの文の", m, "text") for m in message])
        scan_branch(self.scanner, cwd)
        # --amend で作り直すコミットは消えるので、直した後の形（親との差分）だけを見る。
        scan_commits(self.scanner, cwd, parents if amend else [*parents, *merging])
        self.scan_result(top, shell, paths, names, parents[0] if parents else None, merging)
        self.committed.add(top + "\n")

    def scan_result(self, top, shell, paths, names, base, merging):
        """コミットの中身を、一時的な索引で Git 自身に作らせて調べる（元の索引と、オブジェクトの置き場は変えない）。"""
        def place(name):
            return os.path.join(top, git(["rev-parse", "--git-path", name], top).rstrip("\n"))

        with tempfile.TemporaryDirectory() as tmp:
            os.mkdir(os.path.join(tmp, "objects"))
            env = {"GIT_INDEX_FILE": os.path.join(tmp, "index"), "GIT_OBJECT_DIRECTORY": os.path.join(tmp, "objects"),
                   "GIT_ALTERNATE_OBJECT_DIRECTORIES": place("objects")}
            if os.path.exists(place("index")):
                shutil.copyfile(place("index"), env["GIT_INDEX_FILE"])
            for cwd, words, then, verb in self.adds:
                if cwd is None:
                    raise CheckError("git add の場所を読み取れない。git add と git commit を分ける")
                values = [self.value(w, then) for w in words]
                flags = {o for o, _ in options(values)[0]}
                if flags & {"-p", "--patch", "-i", "--interactive", "-e", "--edit", "--pathspec-from-file"}:
                    raise CheckError("git add の範囲を読み取れない。git add と git commit を分ける")
                if os.path.isdir(cwd) and git(["rev-parse", "--show-toplevel"], cwd, check=False) != top + "\n":
                    continue
                self.stage([*verb, *values], cwd, env)
            if names & {"-a", "--all"}:
                self.stage(["add", "-u"], top, env)
            if paths:
                listed = git(["ls-files", "-z", "--full-name", "--", *paths], shell.cwd, env=env).split("\0")
                if not names & {"-i", "--include"}:
                    git(["read-tree", "HEAD"] if resolve("HEAD", top) else ["read-tree", "--empty"], top, env=env)
                there = "\0".join(f for f in listed if f and os.path.lexists(os.path.join(top, f)))
                git(["add", "-f", "--pathspec-from-file=-", "--pathspec-file-nul"], top,
                    env={**env, "GIT_LITERAL_PATHSPECS": "1"}, stdin=there.encode("utf-8", "surrogateescape"))
            if merging:
                # マージでは、どちらの親にも無い行だけを見る（取り込む側の公開済みの行で止めない）。
                who = {f"GIT_{r}_{k}": "x" for r in ("AUTHOR", "COMMITTER") for k in ("NAME", "EMAIL")}
                tree = git(["write-tree"], top, env=env).strip()
                made = git(["commit-tree", *(a for p in [base, *merging] for a in ("-p", p)), "-m", "x", tree], top, env={**env, **who}).strip()
                patch = git(["show", "--cc", *DIFF_OPTS, "--format=", made, "--"], top, env=env)
                return scan_patch(self.scanner, patch, "コミットする変更の ", top, env)
            base = base or git(EMPTY_TREE, top).strip()
            scan_patch(self.scanner, git(["diff", "--cached", *DIFF_OPTS, base, "--"], top, env=env), "コミットする変更の ", top, env)

    @staticmethod
    def stage(args, cwd, env):
        if git(args, cwd, check=False, env=env) is None:
            raise CheckError("git add を確かめられない。git add と git commit を、別の呼び出しに分ける")

    def push(self, args, shell, top, configured=()):
        self.check_not_moved(top)
        opts, plain = options(full_names(args), "o", {"push-option", "receive-pack", "exec", "repo", "recurse-submodules"}, eq=False)
        names, repo, cwd = set(), None, shell.cwd
        for option, value in opts:  # Git と同じく、後の指定が勝つ
            base = option[5:] if option.startswith("--no-") else {"-d": "delete"}.get(option, option[2:])
            same = {"--all", "--branches"} if base in ("all", "branches") else {"--" + base}
            names = names - same if option.startswith("--no-") else names | {"--" + base if base else option}
            repo = (None if option.startswith("--no-") else value) if base == "repo" else repo
        if self.follows_tags(opts, cwd, configured):
            names.add("--follow-tags")
        else:
            names.discard("--follow-tags")
        revs, refs, specs = [], [], plain[1:]
        self.check_settled(cwd, names & {"--follow-tags", "--tags", "--mirror"} or any("*" in s for s in specs))
        if "--delete" in names:
            if not specs:
                return
            specs = [":" + s for s in specs]
        if not specs and not names & {"--all", "--branches", "--mirror"}:
            chosen = git(["config", "--get-regexp", r"^(remote\..*\.(push|mirror)|push\.default)$"], cwd, check=False) or ""
            if any(re.match(r"(push|remote|include|includeif)\.|$", c, re.I) for c in configured) or any(
                    l and not re.match(r"push\.default (simple|current|upstream|tracking|nothing)$", l) for l in chosen.split("\n")):
                raise CheckError("push の対象が git の設定で決まっている。リモートと、送るブランチの名前を直に書く")
        every = "--mirror" in names
        every_name = git(["for-each-ref", "--format=%(refname)"], cwd).split() if any("*" in s for s in specs) else []
        tags = []  # 注釈を調べるタグの範囲
        replaced, matching = set(), False  # この push で指す先が変わる、送り先の参照
        for spec in specs:
            src, colon, dst = spec.lstrip("+").partition(":")
            if colon and not src and not dst:
                matching = True
                names.add("--branches")  # `:` は、同じ名前のブランチを全部送る
                continue
            if "*" in src:
                head, _, tail = src.partition("*")
                for ref in every_name:
                    if ref.startswith(head) and ref.endswith(tail) and len(ref) >= len(head) + len(tail):
                        revs.append(ref)
                        refs.append((dst or src).replace("*", ref[len(head):len(ref) - len(tail)], 1))
                        replaced.add(refs[-1])
                        tags += [ref] * ref.startswith("refs/tags/")
            if not src or "*" in src or src == "tag":
                continue
            full = (git(["rev-parse", "--symbolic-full-name", "--end-of-options", src], cwd, check=False) or "").split("\n")[-2:][0]
            if not resolve(src, cwd) or full.startswith("refs/remotes/") or src == "FETCH_HEAD":
                self.check_settled(cwd, True)  # 先の fetch などで、指すものが変わる
            revs.append(src if resolve(src, cwd) else "HEAD")
            refs += [src] * (src not in ("HEAD", "@")) + [dst] * bool(dst)
            tag = resolve(src, cwd, "tag")
            if tag:
                body = git(["cat-file", "tag", tag], cwd)
                self.scanner.scan([("push するタグの名前", body.partition("\ntag ")[2].partition("\n")[0], None),
                                   ("push するタグの文の", body, "text")])
            to = dst or full
            replaced.add(to if to.startswith("refs/") else "refs/heads/" + to)
        if specs and not revs and not every and not names & {"--branches", "--tags", "--follow-tags"}:
            return  # 消すだけの push
        for wanted, rev, where in ((every, "--all", []), (names & {"--all", "--branches"}, "--branches", ["refs/heads"]),
                                   ("--tags" in names, "--tags", ["refs/tags"])):
            if wanted:
                revs.append(rev)
                refs += git(["for-each-ref", "--format=%(refname)", *where], cwd).split("\n")
                tags = ["refs/tags"] if rev != "--branches" else tags
        if not specs and not set(revs) - {"--tags"}:
            revs.append("HEAD")
        if "--follow-tags" in names and "refs/tags" not in tags:
            # 先の push で、送り先に残る参照が変わっているかもしれない。
            known = not configured and self.shared(cwd) not in self.pushed and not names & {"--receive-pack", "--exec"}
            followed = self.followed_tags(plain[0] if plain else repo, revs, replaced, cwd, matching, known)
            tags += followed
            revs += followed
            refs += followed
        if tags:
            self.scan_tags(tags, cwd)
        if {"HEAD", "@"} & set(revs):
            scan_branch(self.scanner, cwd)
        for ref in filter(None, refs):
            for name in {ref, re.sub(r"^(refs/)?(heads|tags|notes|remotes)/", "", ref)}:
                self.scanner.scan([("push する参照の名前", name, None)])
        scan_commits(self.scanner, cwd, revs)

    def scan_tags(self, tags, cwd):
        """注釈付きタグの名前と文を、タグごとに 1 つの文として調べる。別の名前で送っても、タグの中には元の名前が残る。"""
        fields = "".join(f"%(if:equals=tag)%(objecttype)%(then)%({f})%(end)%00" for f in ("tag", "contents"))
        found = git(["for-each-ref", f"--format={fields}", *tags], cwd).split("\0")
        for name, text in zip(found[::2], found[1::2]):
            self.scanner.scan([("push するタグの名前", name.strip("\n"), None), ("push するタグの文の", text.strip("\n"), "text")])

    @staticmethod
    def follows_tags(opts, cwd, configured):
        """届く注釈付きタグも送る push か。Git と同じく、設定より -c、-c より引数、その中では後のものを採る。"""
        follow = (git(["config", "--type=bool", "push.followTags"], cwd, check=False) or "").strip() == "true"
        for setting in configured:  # `=` が無ければ有効。--config-env のように値が分からないときも、有効とみなす
            key, given, value = setting.partition("=")
            if key.lower().startswith(("include.", "includeif.")):
                follow = True  # 読み込む先で有効にしているかもしれない
            elif not key or key.lower() == "push.followtags":
                follow = not given or value.lower() not in ("false", "no", "off", "0", "")
        for option, _ in opts:
            if option in ("--follow-tags", "--no-follow-tags"):
                follow = option == "--follow-tags"
        return follow

    @staticmethod
    def followed_tags(repo, revs, replaced, cwd, matching=False, known=True):
        """--follow-tags が送り得る注釈付きタグ。

        Git は、送る参照のほか、送り先に残る参照から届くタグも送る。このフックはコマンドの実行が承認される前に走るので、
        送り先には聞かず、取得済みのブランチで見分ける（手元に見えない参照からだけ届くタグは分からない）。取得済みの
        ブランチが送り先の様子を表していると言えないとき（known でないときも）は、注釈付きタグを全部調べる。
        """
        listed = ["for-each-ref", "--format=%(if:equals=tag)%(objecttype)%(then)%(refname)%(end)"]
        every = git([*listed, "refs/tags"], cwd).split()
        if not every or not known:
            return every
        branch = (git(["symbolic-ref", "--quiet", "HEAD"], cwd, check=False) or "").strip()
        remotes = git(["remote"], cwd).split("\n")[:-1]
        if repo is None:
            repo = (branch and git(["for-each-ref", "--format=%(push:remotename)", branch], cwd).strip()
                    or (git(["config", "remote.pushDefault"], cwd, check=False) or "").strip()
                    or ("origin" if "origin" in remotes else remotes[0] if len(remotes) == 1 else None))
        if repo not in remotes:
            return every
        fetched = (git(["config", "--get-all", f"remote.{repo}.fetch"], cwd, check=False) or "").split("\n")[:-1]
        whole = f"refs/heads/*:refs/remotes/{repo}/*"
        if (not {whole, "+" + whole} & set(fetched) or any(f.startswith("^") for f in fetched)  # 枝を絞ったクローン
                or git(["remote", "get-url", repo], cwd) != git(["remote", "get-url", "--push", "--all", repo], cwd)
                or git(["config", "--get-regexp", r"^remote\..*\.(receivepack|vcs)$"], cwd, check=False)):
            return every
        # 送る枝の名前だけを書いた push でも、送り先の枝を別の名前にする設定。
        default = (git(["config", "push.default"], cwd, check=False) or "").strip()
        if default in ("upstream", "tracking") or git(["config", "--get-regexp", r"^remote\..*\.(push|mirror)$"], cwd, check=False):
            return every
        prefix = f"refs/remotes/{repo}/"
        there = {}
        for line in git(["for-each-ref", "--format=%(refname) %(objectname) %(symref)", prefix], cwd).splitlines():
            name, oid, symref = line.split(" ")
            if not symref:
                there[name[len(prefix):]] = oid
        if not there:
            return every  # まだ一度も取得していない
        replaced = {r[len("refs/heads/"):] for r in replaced if r.startswith("refs/heads/")}
        tips = [r for r in revs if not r.startswith("--")]
        if "--branches" in revs:
            for line in git(["for-each-ref", "--format=%(refname:lstrip=2) %(objectname)", "refs/heads"], cwd).splitlines():
                name, oid = line.split(" ")
                if not matching or name in there:
                    tips.append(oid)
                    replaced.add(name)
        elif not replaced and branch and "HEAD" in revs:
            replaced.add(git(["for-each-ref", "--format=%(push)", branch], cwd).strip().removeprefix(prefix))
        tips = commits_of([*tips, *(oid for name, oid in there.items() if name not in replaced)], cwd)
        return git([*listed, *(f"--merged={t}" for t in tips), "refs/tags"], cwd).split() if tips else []

    # ---- gh

    def gh(self, args, cmd, before, shell):
        names = [a.literal() for a in args]
        # `gh -R o/r pr create`・`gh pr -R o/r create` のように、サブコマンドの前に置く指定を除く。
        for at in (0, 1):
            while len(names) > at and (names[at] or "").startswith("-") and names[0] != "api":
                drop = 2 if names[at] in ("-R", "--repo") else 1
                names, args = names[:at] + names[at + drop:], args[:at] + args[at + drop:]
        if names[:2] in (["pr", "checkout"], ["pr", "co"], ["repo", "sync"]) and not self.detect:
            self.moved.add(None)  # 手元のブランチを変える
            self.restored.add(None)
        if names[:2] == ["repo", "sync"] or names[:1] == ["co"]:
            return
        if names[:2] == ["issue", "develop"] and {"--list", "-l"} & set(names):
            return
        if not names or names[0] in GH_LOCAL or names[0] != "api" and (len(names) < 2 or names[1] in GH_READS):
            return
        if names[0] == "api":
            return self.gh_api(args[1:], cmd, before, shell)
        if self.detect:
            raise Published
        kind = (names[0], {"new": "create"}.get(names[1], names[1]))
        values = [self.value(a, shell) for a in args[2:]]
        long = GH_LONG | ({"field", "raw-field", "ref"} if kind == ("workflow", "run") else set()) | ({"comment"} if kind[1] in ("close", "reopen") else set())
        opts, plain = options(values, GH_SHORT.get(kind, ""), long)
        given = {o for o, _ in opts}
        post, others = [], []
        short = {"b": "本文", "F": "file", "t": "題", "n": "本文", "d": "説明", "c": "本文"} if kind in GH_SHORT else {}
        if kind[0] == "gist":
            short.update(f="説明", a="attach")
        fields = {"--title": "題", "--subject": "題", "--body": "本文", "--notes": "本文", "--comment": "本文", "--desc": "説明",
                  "--filename": "説明", "--body-file": "file", "--notes-file": "file", "--add": "attach",
                  **{f"-{k}": v for k, v in short.items()}}
        for option, value in opts:
            field = fields.get(option)
            if value is None or option in ("-R", "--repo", "--duplicate-of", "--match-head-commit", "--notes-start-tag"):
                continue  # 投稿先や、照らし合わせる相手を指すだけの値
            if kind == ("workflow", "run") and option in ("-f", "-F", "--field", "--raw-field"):
                key, _, text = value.partition("=")
                if option in ("-F", "--field") and text.startswith("@"):
                    text = self.message_file(text[1:], cmd, before, shell)
                post += [("項目の名前の", key, "text"), ("項目の値の", text, "text")]
            elif field in ("file", "attach"):
                if field == "attach":
                    post.append(("公開するファイルの名前", os.path.basename(value), None))
                    if len(plain) > 1:
                        continue  # 中身は、位置で渡すファイルか標準入力から読まれる
                text = self.message_file(value, cmd, before, shell)
                post += [("本文のファイルの", text, "text"), *json_segments(text)]
            elif field:
                post.append((f"{field}の", value, "text"))
            else:
                others.append(value)
        self.check_complete(kind, given, plain)
        if kind == ("workflow", "run") and "--json" in given:
            post += self.contents("標準入力の", self.stdin(cmd, before, shell))
        if kind == ("issue", "develop") and given & {"-c", "--checkout"}:
            self.moved.add(None)
        if kind[0] == "gist" or kind[0] == "release" and kind[1] in ("create", "upload"):
            files = plain if kind == ("gist", "create") else plain[1:]
            if kind == ("gist", "create") and not files:
                files = ["-"]
            for name in files:
                if kind[0] == "release":
                    name, _, shown = name.partition("#")
                    post.append(("公開するファイルのラベルの", shown, "text"))
                others.append(os.path.basename(name))
                text = self.message_file(name, cmd, before, shell)
                post += [("公開するファイルの", text, "text"), *json_segments(text)]
        elif kind[0] not in ("pr", "issue", "run", "workflow", "cache") and kind != ("release", "edit"):
            others += plain
        if kind[0] == "release" and kind[1] == "create":
            others += plain[:1]
        self.scanner.scan(post)
        for value in others:
            self.scanner.scan([("指定の値の", value, "text")])
        if kind == ("pr", "create") and not any(v for o, v in opts if o in ("-H", "--head")):
            # --head が無いと、gh が今のブランチを push することがある。
            top = git(["rev-parse", "--show-toplevel"], self.path(".", shell), check=False)
            if top is not None:
                self.check_not_moved(top.rstrip("\n"))
                follow = self.follows_tags([], shell.cwd, [])
                self.check_settled(shell.cwd, follow)
                tags = self.followed_by_pr_create(shell.cwd) if follow else []
                if tags:
                    self.scan_tags(tags, shell.cwd)
                for tag in tags:
                    self.scanner.scan([("push する参照の名前", tag[len("refs/tags/"):], None)])
                scan_branch(self.scanner, shell.cwd)
                scan_commits(self.scanner, shell.cwd, ["HEAD", *tags])

    def followed_by_pr_create(self, cwd):
        """gh pr create が今のブランチを push するときに、push.followTags で一緒に送られる注釈付きタグ。"""
        branch = (git(["symbolic-ref", "--quiet", "--short", "HEAD"], cwd, check=False) or "").strip()
        head, remotes = resolve("HEAD", cwd), git(["remote"], cwd).split("\n")[:-1]
        if branch and self.shared(cwd) not in self.pushed and any(resolve(f"refs/remotes/{r}/{branch}", cwd) == head for r in remotes):
            return []  # 送り先と同じなら、gh は push しない
        # どこへ送るかは gh が決める（まだ登録していないフォークのこともある）ので、注釈付きタグを全部調べる。
        return self.followed_tags(None, [], set(), cwd, known=False)

    @staticmethod
    def check_complete(kind, given, plain):
        """題や本文が、エディタ・ブラウザ・対話・自動の補完で後から決まる形なら止める。"""
        body, title = given & {"-b", "--body", "-F", "--body-file"}, given & {"-t", "--title"}
        notes = given & {"-n", "--notes", "-F", "--notes-file"}
        late = {"--editor", "--web", "--recover", "--generate-notes", "--notes-from-tag"} & given
        if kind[1] in ("create", "comment", "develop") and kind[0] in ("pr", "issue"):
            late |= {"-e", "-w"} & given
        if kind[1] == "create" and kind[0] in ("pr", "issue"):
            complete = title and body and not given & {"-T", "--template"}
        elif kind[1] == "comment":
            complete = body or "--delete-last" in given
        elif kind == ("pr", "review"):
            complete = given & {"-a", "--approve", "-c", "--comment", "-r", "--request-changes"}
        elif kind == ("pr", "merge"):
            # マージキューでは方式を付けない。そのときは --match-head-commit のある形だけを通す。
            complete = given & {"-m", "--merge", "-s", "--squash", "-r", "--rebase", "--auto", "--disable-auto",
                                "--match-head-commit"}
        elif kind[1] == "edit" and kind[0] in ("pr", "issue", "release"):
            complete = given - {"-R", "--repo"}
        elif kind == ("gist", "edit"):
            complete = len(plain) > 1 or given & {"-a", "--add", "-d", "--desc", "-r", "--remove"} and not given & {
                "-f", "--filename"}
        elif kind == ("release", "create"):
            complete = notes
        elif kind == ("issue", "develop"):
            complete = given & {"-n", "--name"}
        else:
            complete = True
        if late or not complete:
            raise CheckError("自動や対話で決まる題・本文・名前は調べられない。題は --title、本文は --body-file"
                             "（リリースは --notes-file、ブランチは --name）のように、全部を直に渡す")

    @staticmethod
    def contents(label, text):
        return json_segments(text) or [(label, text, "text")]

    def gh_api(self, args, cmd, before, shell):
        literal = ["".join(p if isinstance(p, str) else "?" for p in a.parts) for a in args]
        opts, _ = options(literal, "XFfHpqt", API_LONG)
        method = [v.upper() for o, v in opts if o in ("-X", "--method") and v]
        sends = {"-f", "-F", "--field", "--raw-field", "--input"} & {o for o, _ in opts}
        if method and method[-1] in ("GET", "HEAD") or not (method or sends):
            return
        if self.detect:
            raise Published
        opts, plain = options([self.value(a, shell) for a in args], "XFfHpqt", API_LONG)
        post = []
        for part in re.split(r"[/?&=]+", "/".join(plain)):  # 新しいファイルのパスなどが入る。番号は投稿先
            if part and not part.isdigit():
                self.scanner.scan([("API のパスの", urllib.parse.unquote(part), "text")])
        for option, value in opts:
            if option == "--input":
                post += self.contents("本文のファイルの", self.message_file(value, cmd, before, shell))
            elif option in ("-f", "-F", "--field", "--raw-field"):
                key, _, value = value.partition("=")
                typed = option in ("-F", "--field")
                post += [("項目の名前の", k, "text") for k in re.split(r"[\[\]]+", key) if k]
                if typed and value.startswith("@"):
                    post += [("本文のファイルの", self.message_file(value[1:], cmd, before, shell), "text")]
                elif not (typed and value.isdigit()):
                    post.append(("項目の値の", value, "text"))
                    post += encoded(key, value)
        self.scanner.scan(post)


# 読み取れない構文のときに、公開に関わるかを粗く見分ける。
PUBLISHING = re.compile(r"\bgit\b[^\n;|&]*\b(push|commit)\b|\bgh\s+(-R\s+\S+\s+)?(pr|issue|api|release|gist|label|repo)\b")


def read_shell(command):
    try:
        return parse(command)
    except (ShellError, RecursionError):
        if PUBLISHING.search(command):
            raise CheckError("コマンドの書き方を読み取れない。公開するコマンドだけを、別の呼び出しにする") from None
        return []


def decode_escapes(text):
    r"""JSON の \uXXXX で書かれた日本語も読む（json.dumps の既定の形）。"""
    if "\\u" not in text:
        return text
    return re.sub(r"(?:\\u[0-9a-fA-F]{4})+",
                  lambda m: bytes.fromhex(m[0].replace("\\u", "")).decode("utf-16-be", "replace").replace("\n", " "), text)


def json_segments(text):
    """本文が JSON なら、項目の名前と値を 1 つずつ取り出す。名前は出力に使わない。"""
    if text.lstrip()[:1] not in ("{", "["):
        return []
    try:
        value = json.loads(text)
    except ValueError:
        return []
    found = []
    for where, t, n in string_leaves(value, "", str):
        found.append(("JSON の値の", t, n))
        found += encoded(where.rpartition(".")[2], t)
    return found


def encoded(key, value):
    """ファイルを置く API の content は base64 なので、戻した中身も調べる。"""
    if key != "content":
        return []
    try:
        return [("base64 の中身の", base64.b64decode("".join(value.split()), validate=True).decode("utf-8"), "text")]
    except ValueError:
        return []


def string_leaves(value, where, label):
    """(場所, 文字列, "text") の列。label は、項目の名前を出してよい形にする関数。"""
    if isinstance(value, str):
        yield where, decode_escapes(value), "text"
    elif isinstance(value, dict):
        for k, v in value.items():
            yield f"{where} の項目の名前", str(k), "text"
            yield from string_leaves(v, f"{where}.{label(str(k))}".lstrip("."), label)
    elif isinstance(value, list):
        for i, v in enumerate(value):
            yield from string_leaves(v, f"{where}[{i}]", label)


def is_github_write(tool):
    """GitHub の MCP の道具で、読むだけと分かるもの以外（知らない道具は書き込みとみなす）。"""
    m = re.fullmatch(r"mcp__(.*github.*?)__(.+)", tool, re.I)
    return bool(m) and not re.match(r"(get|list|search|download)_|.*_read$", m[2])


def run_hook(scanner, event, detect=False):
    """調べる。detect なら、公開する呼び出しかどうかだけを返す。"""
    tool, data = event.get("tool_name", ""), event.get("tool_input") or {}
    if tool == "Bash":
        cwd = event.get("cwd") or os.getcwd()
        try:
            HookScan(scanner, cwd, detect).run(read_shell(data.get("command", "")), Shell(cwd))
        except Published:
            return True
    elif is_github_write(tool):
        if detect:
            return True
        scanner.scan([(f"{w} の", t, n) for w, t, n in string_leaves(
            data, "", lambda k: scanner.label(k, "（名前を出せない項目）"))])
    return False


# ---------------------------------------------------------------- 入口

def report(scanner):
    if not scanner.hits:
        return 0
    lines = ["check-private-terms: 公開できない言葉が見つかったので止めた（語は出さない）。"]
    lines += [f"  - {h}" for h in scanner.hits[:MAX_LOCATIONS]]
    if len(scanner.hits) > MAX_LOCATIONS:
        lines.append(f"  - ほか {len(scanner.hits) - MAX_LOCATIONS} か所")
    lines.append("その場所を一般の言い方に直す。まだ push していないコミットに入っているときは、後のコミットで消しても公開される"
                 "ので、`git commit --amend` か `git reset --soft $(git merge-base origin/main HEAD)` でコミットを作り直す。"
                 "（作り直しと push は、別の呼び出しに分ける）語そのものを、コミット・PR・コメントに書かない。誤って当たるときは、human に辞書を直してもらう。")
    print("\n".join(lines), file=sys.stderr)
    return 2


def main(argv):
    mode = argv[0] if argv else ""
    if mode not in ("commits", "tree", "text", "hook") or (mode == "text" and not (
            len(argv) == 2 or len(argv) == 4 and argv[1] == "--title")):
        print(__doc__, file=sys.stderr)
        return 2
    event = {}
    if mode == "hook":
        try:
            event = json.loads(sys.stdin.buffer.read().decode("utf-8", "replace"))
        except ValueError:
            raise CheckError("フックの入力を読めない") from None
    scanner = Scanner(load_terms() if mode != "hook" else [])
    if mode == "hook":
        # 辞書の不備で、関係の無いコマンドまで止めない。
        try:
            published = run_hook(Scanner([]), event, detect=True)
        except CheckError:
            published = True
        if not published:
            return 0
        scanner.terms = load_terms()
        if not scanner.terms:
            print(json.dumps({"systemMessage": NOT_CHECKED, "hookSpecificOutput": {
                "hookEventName": "PreToolUse", "additionalContext": NOT_CHECKED}}, ensure_ascii=False))
            return 0
        run_hook(scanner, event)
        return report(scanner)
    if not scanner.terms:
        print(NOT_CHECKED)
        return 0
    if mode == "commits":
        scan_branch(scanner, None)
        scan_commits(scanner, None)
        if "--worktree" in argv:
            scan_worktree(scanner, None)
    elif mode == "tree":
        root = git(["rev-parse", "--show-toplevel"]).strip()
        scan_files(scanner, root, git(["ls-files", "-z"], root).split("\0"))
    else:
        if argv[-1] == "-":
            text = READING.join(decodings(sys.stdin.buffer.read()))
        else:
            try:
                with open(argv[-1], "rb") as f:
                    text = READING.join(decodings(f.read()))
            except OSError:
                raise CheckError("本文のファイルを読めない") from None
        title = [("題の", argv[2], "text")] if len(argv) == 4 else []
        scanner.scan([*title, ("本文の", text, "text"), *json_segments(text)])
    code = report(scanner)
    if code == 0:
        print("check-private-terms: 当たりなし")
    return code


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]))
    except CheckError as e:
        print(f"check-private-terms: 調べられなかったので止めた: {e}", file=sys.stderr)
    except Exception as e:  # 例外の文や traceback には、調べた本文が入り得るので種類だけを出す
        print(f"check-private-terms: 調べられなかったので止めた: 検査の中の失敗（{type(e).__name__}）", file=sys.stderr)
    sys.exit(2)
