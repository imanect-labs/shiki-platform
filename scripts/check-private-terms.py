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
うっかりを止めるもので、書き方を変えれば抜けられる。例外を書く口は作らない（当たる語が分かるため）。辞書の側を直す。
"""

import base64
import json
import os
import re
import shlex
import subprocess
import sys
import unicodedata
import uuid

NOT_CHECKED = "check-private-terms: 辞書が無いので、具体名は調べていない"
GIT_TIMEOUT = 40
MAX_LOCATIONS = 30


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
            pass  # 置いていない。権限が無い・壊れているときは、下で止める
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

    def scan(self, segments):
        """1 つの文を調べる。segments は (場所, 本文, 行番号) の列。

        行番号は、None なら出さない、"text" なら本文の行、列なら本文の行ごとの元の行番号。
        pair: の組は、segments の全体を 1 つの文として見る。
        """
        found = []
        for where, text, numbers in segments:
            lines = normalize(text).split("\n")
            folded = normalize(text).casefold()
            folded_lines = folded.split("\n")
            for term in self.terms:
                for n in term.lines(lines, folded_lines, folded):
                    at = where
                    if numbers == "text":
                        at = f"{where} {n} 行目"
                    elif numbers:
                        at = f"{where}:{numbers[n - 1]}"
                    found.append((term, at))
        both = {t.group for t, _ in found} >= {"a:", "b:"}
        for term, at in found:
            if term.group is None or both:
                hit = f"{at}（{term.at}）"
                if hit not in self.hits:
                    self.hits.append(hit)

    def label(self, name, fallback):
        """パスなどの名前を、出してよいときだけ返す。組の片方だけの当たりでも出さない。"""
        text = normalize(name)
        folded = text.casefold()
        if any(t.lines([text], [folded], folded) for t in self.terms):
            return fallback
        return name


# ---------------------------------------------------------------- git

def git(args, cwd=None, check=True):
    env = dict(os.environ, GIT_OPTIONAL_LOCKS="0", LC_ALL="C")
    try:
        p = subprocess.run(["git", "-c", "core.quotePath=false", *args], cwd=cwd, env=env,
                           stdin=subprocess.DEVNULL, capture_output=True, timeout=GIT_TIMEOUT)
    except (OSError, subprocess.TimeoutExpired):
        raise CheckError("git を実行できない、または時間がかかりすぎた") from None
    if p.returncode != 0:
        if check:
            # git の標準エラーにはブランチ名やパスが入るので出さない。
            raise CheckError(f"git {args[0]} が失敗した")
        return None
    return p.stdout.decode("utf-8", "replace")


DIFF_OPTS = ["--unified=0", "--no-color", "--no-ext-diff", "--no-textconv", "-M", "--ignore-submodules=none",
             "--src-prefix=a/", "--dst-prefix=b/"]


def unquote(path):
    if len(path) >= 2 and path.startswith('"') and path.endswith('"'):
        return re.sub(r"\\(.)", r"\1", path[1:-1])
    return path


def parse_patch(patch):
    """差分から、ファイルごとの (パス, 新しいパスか, [(行番号, 追加した行)]) を返す。"""
    files, cur, in_hunk, parents, number = [], None, False, 1, 0
    for line in patch.split("\n"):
        if line.startswith("diff --"):
            cur = {"path": "", "new": False, "added": []}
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
        elif line.startswith("new file mode"):
            cur["new"] = True
        elif line.startswith(("rename to ", "copy to ")):
            cur["new"], cur["path"] = True, unquote(line.split(" to ", 1)[1])
        elif line.startswith("+++ ") and line != "+++ /dev/null":
            path = line[4:].rstrip("\t")
            cur["path"] = unquote(path)[2:]
    return files


def scan_patch(scanner, patch, prefix):
    for f in parse_patch(patch):
        if f["new"]:
            scanner.scan([(f"{prefix}新しいパスの名前", f["path"], None)])
        if f["added"]:
            name = scanner.label(f["path"], "（名前を出せないファイル）")
            scanner.scan([(prefix + name, "\n".join(b for _, b in f["added"]), [n for n, _ in f["added"]])])


def scan_branch(scanner, cwd):
    name = git(["symbolic-ref", "--quiet", "--short", "HEAD"], cwd, check=False)
    if name:
        scanner.scan([("ブランチ名", name.strip(), None)])


def resolve(rev, cwd, kind="commit"):
    out = git(["rev-parse", "--verify", "--quiet", "--end-of-options", rev + "^{" + kind + "}"], cwd, check=False)
    return out.strip() if out else None


def scan_commits(scanner, cwd, revs=("HEAD",)):
    """origin にまだ無いコミットを 1 つずつ調べる。最後の差分だけを見ると、途中で消した語が公開される。"""
    git(["rev-parse", "--git-dir"], cwd)  # リポジトリの外なら、ここで失敗させる
    revs = [r for r in revs if r.startswith("--") or resolve(r, cwd)]
    if not revs:
        return
    begin, end = f"begin-{uuid.uuid4()}", f"end-{uuid.uuid4()}"
    out = git(["log", "--cc", *DIFF_OPTS, "--no-show-signature", "--no-notes",
               f"--format={begin}%n%h%n%B%n{end}", *revs, "--not", "--remotes=origin", "--"], cwd)
    for chunk in out.split(begin + "\n")[1:]:
        head, _, patch = chunk.partition("\n" + end)
        sha, _, message = head.partition("\n")
        scanner.scan([(f"コミット {sha} の文", message, "text")])
        scan_patch(scanner, patch, f"コミット {sha} の ")


class Taken:
    """同じコマンドの git add と git commit が、索引ではなく作業ツリーから取り込む範囲。

    tracked・untracked は、追跡しているファイルと追跡していないファイルのパス（None なら全部）。
    index は、範囲の外の索引も見るか。forced は .gitignore を無視して足すパス。
    """
    def __init__(self, tracked=(), untracked=(), index=True):
        self.tracked, self.untracked, self.index, self.forced = tracked, untracked, index, []

    def add(self, name, paths):
        old = getattr(self, name)
        setattr(self, name, None if old is None or paths is None else [*old, *paths])


def scan_pending(scanner, cwd, taken, base="HEAD"):
    """これからコミットする変更を調べる。base は比べる相手（作り直すときは、残るコミット）。"""
    base = (base and resolve(base, cwd)) or git(["hash-object", "-t", "tree", "/dev/null"], cwd).strip()
    root = git(["rev-parse", "--show-toplevel"], cwd).strip()
    if taken.index:
        left = [f":(exclude){t}" for t in taken.tracked or ()]
        scan_patch(scanner, git(["diff", "--cached", *DIFF_OPTS, base, "--", ":/", *left], root), "コミットする変更の ")
    if taken.tracked is None or taken.tracked:
        scan_patch(scanner, git(["diff", *DIFF_OPTS, base, "--", *(taken.tracked or ())], root), "作業ツリーの ")
    others = ["ls-files", "-z", "--full-name", "--others"]
    listed = ""
    if taken.untracked is None or taken.untracked:
        listed += git([*others, "--exclude-standard", "--", *(taken.untracked or ())], root)
    if taken.forced:
        listed += git([*others, "--", *taken.forced], root)
    scan_files(scanner, root, listed.split("\0"), "追跡していない ")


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
        if b"\0" in data[:8000]:
            continue
        text = data.decode("utf-8", "replace")
        name = scanner.label(path, "（名前を出せないファイル）")
        scanner.scan([(prefix + name, text, range(1, text.count("\n") + 2))])


# ---------------------------------------------------------------- フック（コマンドの読み取り）

SEPARATORS = ";|&()\n"
# 終わりの行が無いもの（`<<<` やシフト演算の `<<` を含む）は、ヒアドキュメントとみなさない。後ろのコマンドを読み落とすため。
HEREDOC = re.compile(r"((?<!<)<<-?[ \t]*(['\"]?)([\w.-]+)\2(?![<\w])[^\n]*\n)((?:[^\n]*\n)*?)[ \t]*\3(?=[ \t]*(?:[\n)\"'`;]|$))")
# 値を先に求めてよい、読むだけの置き換え。`cd "$(git rev-parse --show-toplevel)"` などでよく使う。
GIT_VALUE = re.compile(r"\$\(\s*git ((?:rev-parse|merge-base|branch --show-current)(?: [\w./@{}~^-]+)*)\s*\)")
GH_READS = {"view", "list", "status", "checks", "diff", "checkout", "watch", "download", "clone", "search",
            "auth", "browse", "config", "help", "version", "verify", "token", "--version", "--help"}
GH_FILE_OPTS = {"-F", "--body-file", "--notes-file", "--recover"}
FIELD_OPTS = {"-f", "-F", "--field", "--raw-field"}


class Command(list):
    """1 つの単純なコマンド。piped = 出力が次のコマンドへ流れる、inner = 出力が $(…) の値になる。"""
    piped = inner = False
    depth = low = 0  # 括弧の深さと、前のコマンドとの間でいちばん浅くなった深さ（サブシェルの中の cd を外へ漏らさない）


# 値の前に付いて、コマンドの名前の位置をずらすシェルの語。
KEYWORDS = {"do", "then", "else", "elif", "if", "while", "until", "{", "!", "time"}
MASK = str.maketrans("`$", "\ue000\ue001")
UNMASK = str.maketrans("\ue000\ue001", "`$")


def mask_quoted(text):
    """実行されない `…` と $(…)（単一引用符の中と、\\ を付けたもの）を、別の文字に替える。"""
    out, quote, i = [], "", 0
    while i < len(text):
        c = text[i]
        if c == "\\" and quote != "'":
            pair = text[i:i + 2]
            out.append(pair[1:].translate(MASK) if pair[1:] in ("`", "$") else pair)
            i += 2
            continue
        if c in "'\"" and quote in ("", c):
            quote = "" if quote else c
        out.append(c.translate(MASK) if quote == "'" else c)
        i += 1
    return text if quote else "".join(out)


def split_commands(command, inner=False):
    """コマンドの文字列を、単純なコマンド（語の列）に分ける。引用が閉じていないときは、粗く分ける。"""
    bodies = []

    def drop(m):
        if re.search(r"\b(ba|z|da)?sh\b[^\n]*$", m.string[:m.start()].rsplit("\n", 1)[-1]):
            bodies.append(m.group(4))
        return m.group(1)

    text = mask_quoted(HEREDOC.sub(drop, command).replace("\\\n", " "))
    try:
        lex = shlex.shlex(text, posix=True, punctuation_chars=SEPARATORS + "<>")
        lex.whitespace, lex.whitespace_split, lex.commenters = " \t\r", True, ""
        tokens = list(lex)
    except ValueError:
        tokens = [t for t in re.split(r"[ \t\r'\"`$]+|([;|&()\n<>]+)", text) if t]
    commands, cur, values, depth = [], Command(), [], 0
    cur.inner = inner
    for t in tokens:
        if t and all(c in SEPARATORS for c in t):
            cur.piped = t.strip("\n()") in ("|", "|&")
            commands.append(cur)
            opened = bool(cur) and cur[-1].endswith("$") and "(" in t
            cur = Command()
            cur.inner, cur.low = inner or opened, depth
            for c in t:
                depth = max(0, depth + (c == "(") - (c == ")"))
                cur.low = min(cur.low, depth)
            cur.depth = depth
        else:
            plain = t.translate(UNMASK)
            if cur or plain not in KEYWORDS:
                cur.append(plain)
            # `sh -c "…"` と、引用の中の "$(…)"・`…` も読む。
            if (len(cur) >= 2 and re.fullmatch(r"-\w*c|eval", cur[-2])) or plain.startswith("eval "):
                bodies.append(plain)
            values += [v.translate(UNMASK) for v in
                       re.findall(r"\$\((.*)\)", t, re.S) + re.findall(r"`([^`]*)`", t)]
    commands.append(cur)
    for body, is_value in [(b, inner) for b in bodies] + [(v, True) for v in values]:
        if body != command and re.search(r"\b(git|gh|cat)\b", body):
            nested = split_commands(body, is_value)
            for i, c in enumerate(nested):
                c.depth, c.low = c.depth + 1, c.low + 1 if i else 0
            commands += nested
    return [c for c in commands if c]


def find_program(words, name):
    """env や timeout を前に付けた形も拾えるよう、位置を決めずに探す。"""
    for i, w in enumerate(words):
        if w == name or w.endswith("/" + name):
            return words[i + 1:]
    return None


class HookScan:
    def __init__(self, scanner, command, cwd):
        self.scanner, self.command, self.cwd = scanner, command, cwd
        self.env = dict(os.environ)
        self.segments = [("コマンドの", command, "text")]
        self.publishes = False
        self.jobs = []
        self.previous_cwd = cwd
        self.adds = {}  # リポジトリの場所 → ここまでの git add の (指定, パス) の列
        self.tips = {}  # リポジトリの場所 → (調べるコミットの起点, 差分の相手)。同じコマンドの中の作り直しを追う

    def expand(self, path):
        return re.sub(r"\$(?:\{(\w+)\}|(\w+))", lambda m: self.env.get(m[1] or m[2], m[0]), os.path.expanduser(path))

    def add_file(self, path, cwd):
        """投稿に使うファイルの中身を足す。cwd は、それを読むコマンドの作業ディレクトリ。"""
        if path in ("-", "/dev/stdin", ""):
            return
        # 同じコマンドの中のヒアドキュメントで書くファイルは、中身がコマンドの文に出ている。
        quoted = r"['\"]?" + re.escape(path) + r"['\"]?(?=[\s;)&|]|$)"
        lines = HEREDOC.sub(lambda m: m[1], self.command).split("\n")
        at = [i for i, l in enumerate(lines) if re.search(r">\s*" + quoted + r"|\btee\s+(-a\s+)?" + quoted, l)]
        writes = [lines[i] for i in at]
        full = os.path.join(cwd or "", self.expand(path))
        if writes:
            moved = not os.path.isabs(self.expand(path)) and any(
                re.search(r"\b(cd|pushd|popd)\b|\s-C\s", l) for l in lines[at[0]:])
            if moved or not all("<<" in l for l in writes):
                raise CheckError("本文のファイルを同じコマンドの中で作っている。作るのと投稿するのを、別のコマンドに分ける")
            added_only = any(">>" in l or re.search(r"\btee\s+-a", l) for l in writes)
            if not (added_only and os.path.exists(full)):
                return  # 足すだけのときは、元の分がファイルにある
        try:
            with open(full, "rb") as f:
                text = f.read().decode("utf-8", "replace")
        except OSError:
            raise CheckError("本文のファイルを読めない。パスを直に書き、先に作っておく") from None
        self.segments.append(("本文のファイルの", text, "text"))
        self.segments += json_segments(text)

    def add_files(self, words, opts, cwd, fields=False):
        for i, w in enumerate(words):
            nxt = words[i + 1] if i + 1 < len(words) else ""
            if fields and re.match(r"-F[^=]", w):
                w = "-F=" + w[2:]
            name, eq, value = w.partition("=")
            if fields and (w in FIELD_OPTS or (eq and name in FIELD_OPTS)):
                value = nxt if w in FIELD_OPTS else value
                if name != "-f" and name != "--raw-field" and "=@" in value:
                    self.add_file(value.split("=@", 1)[1], cwd)
            elif w in opts:
                self.add_file(nxt, cwd)
            elif eq and name in opts and name.startswith("--"):
                self.add_file(value, cwd)
            elif re.match(r"-F.", w) and "-F" in opts and not fields:
                self.add_file(w[2:], cwd)

    def git_value(self, m):
        out = git(m[1].split(), self.cwd, check=False)
        return out.strip() if out else m[0]

    def change_dir(self, words):
        to = "-" if words[0] == "popd" else words[1] if len(words) > 1 else "~"
        path = self.previous_cwd if to == "-" else os.path.join(self.cwd or "/", self.expand(to))
        # 読み取れない移動先は None にして、git を調べるときに止める。
        self.previous_cwd, self.cwd = self.cwd, None if re.search(r"[$`]", path or "$") else path

    def read(self):
        inputs = []
        commands = split_commands(GIT_VALUE.sub(self.git_value, self.command))
        outer = []
        for n, words in enumerate(commands):
            # 空のコマンドは捨ててあるので、深さは前に見たコマンドとの差で追う。
            low = min(words.low, words.depth)
            if low < len(outer):
                self.cwd, self.previous_cwd = outer[low]
                del outer[low:]
            outer += [(self.cwd, self.previous_cwd)] * (words.depth - len(outer))
            for w in words:
                m = re.fullmatch(r"([A-Za-z_]\w*)=(.*)", w, re.S)
                if not m:
                    break
                self.env[m[1]] = self.expand(m[2])
            if words[0] in ("cd", "pushd", "popd"):
                self.change_dir(words)
            git_args, gh_args = find_program(words, "git"), find_program(words, "gh")
            if words[0] == "cat" and (words.inner or self.feeds(commands, n)):
                inputs += [(w, self.cwd) for w in words[1:self.redirect(words)] if not w.startswith("-")]
            if git_args is not None or gh_args is not None or words[0] == "cat" and self.feeds(commands, n):
                inputs += [(words[i + 1], self.cwd) for i, w in enumerate(words[:-1]) if w == "<"]
            if git_args is not None:
                self.read_git(git_args)
            if gh_args is not None:
                self.read_gh(gh_args)
        if self.publishes:
            for path, cwd in inputs:
                self.add_file(path, cwd)
            # 行全体に当てる正規表現が、引用符や指定の名前に邪魔されないよう、渡す値そのものも調べる。
            for value in {v for words in commands for w in words for v in argument_values(w)}:
                self.segments.append(("コマンドの引数の", value, "text"))
                self.segments += json_segments(value)
            for m in HEREDOC.finditer(self.command):
                self.segments += json_segments(m[4])

    @staticmethod
    def feeds(commands, n):
        """パイプの先に git か gh があるか。"""
        while commands[n].piped and n + 1 < len(commands):
            n += 1
            if find_program(commands[n], "git") is not None or find_program(commands[n], "gh") is not None:
                return True
        return False

    @staticmethod
    def redirect(words):
        """リダイレクトが始まる位置。`2>` の番号も含める。"""
        i = next((i for i, w in enumerate(words) if w and w[0] in "<>&"), len(words))
        return i - 1 if 0 < i < len(words) and words[i - 1].isdigit() else i

    def read_git(self, args):
        cwd = self.cwd
        while args and args[0].startswith("-"):
            if args[0] == "-C" and len(args) > 1:
                cwd = os.path.join(cwd or "/", self.expand(args[1]))
            args = args[2:] if args[0] in ("-C", "-c", "--git-dir", "--work-tree", "--namespace") else args[1:]
        moves = ("reset", "switch", "checkout", "merge", "cherry-pick", "rebase", "pull", "revert")
        if not args or args[0] not in ("push", "commit", "add", "stage", *moves):
            return
        sub, args = args[0], args[1:self.redirect(args)]
        if sub in ("add", "stage"):
            paths = [self.full_path(cwd, a) for a in args if not a.startswith("-")]
            self.adds.setdefault(self.toplevel(cwd), []).append(([a for a in args if a.startswith("-")], paths))
            return
        top = self.toplevel(cwd)
        tips, base = self.tips.get(top, (["HEAD"], "HEAD"))
        if sub in moves:
            # この後の commit・push が見るコミットは、これで変わる。
            plain = ["@{-1}" if a == "-" else self.expand(a) for i, a in enumerate(args)
                     if (a == "-" or not a.startswith("-"))
                     and not (i and args[i - 1] in ("-c", "-C", "-b", "-B", "-m", "--create"))]
            revs = [a for a in plain if resolve(a, cwd)] if top and "--" not in args else []
            if sub in ("reset", "switch", "checkout"):
                # `git checkout <コミット> <ファイル>` のようにパスが付く形は、HEAD を動かさない。
                if len(plain) == len(revs) == 1:
                    self.tips[top] = (revs, revs[0])
            elif revs:
                self.tips[top] = (tips + revs, base)
            return
        self.publishes = True
        if cwd is None:
            raise CheckError("cd の移動先を読み取れない。パスを直に書く")
        if sub == "push":
            self.jobs.append(lambda: self.scan_push(args, cwd, tips))
            return
        self.add_files(args, {"-F", "--file", "-t", "--template"}, cwd)
        old = base
        if "--amend" in args:
            # 作り直すコミットは消えるので、直した後の形（親との差分）だけを見る。
            parents = git(["log", "-1", "--format=%P", base, "--"], cwd).split()
            tips, base = parents + [t for t in tips if t != base], parents[0] if parents else None
            self.tips[top] = (tips, base)
        reused = "--amend" in args and not any(re.match(r"-[a-zA-Z]*[mF]|--(message|file)\b", a) for a in args)
        taken = self.taken(args, cwd)

        def job():
            scan_branch(self.scanner, cwd)
            scan_commits(self.scanner, cwd, tips)
            if reused:
                self.scanner.scan([("直すコミットの文", git(["log", "-1", "--format=%B", old, "--"], cwd), "text")])
            scan_pending(self.scanner, cwd, taken, base)
        self.jobs.append(job)

    @staticmethod
    def toplevel(cwd):
        """リポジトリの場所。分からなければ None。"""
        out = git(["rev-parse", "--show-toplevel"], cwd, check=False) if cwd and os.path.isdir(cwd) else None
        return out.strip() if out else None

    def full_path(self, cwd, path):
        """どこからでも同じ意味になるパス。読み取れない書き方なら None。"""
        path = self.expand(path)
        if cwd is None or path.startswith(":") or re.search(r"[$`]", path):
            return None
        return os.path.normpath(os.path.join(cwd, path))

    def taken(self, args, cwd):
        taken = Taken()
        adds = self.adds.get(self.toplevel(cwd), []) + self.adds.get(None, [])
        for flags, paths in adds:
            tracked_only = any(re.fullmatch(r"-[a-zA-Z]*u[a-zA-Z]*|--update", f) for f in flags)
            whole = tracked_only or any(re.fullmatch(r"-[a-zA-Z]*A[a-zA-Z]*|--all", f) for f in flags)
            if None in paths:
                # 範囲を読み取れないときは、索引も作業ツリーも全部見る。
                return Taken(None, None)
            if not paths and whole:
                paths, taken.index = None, False
            taken.add("tracked", paths)
            if not tracked_only:
                taken.add("untracked", paths)
                if paths and any(re.fullmatch(r"-[a-zA-Z]*f[a-zA-Z]*|--force", f) for f in flags):
                    taken.forced += paths
        # 値を取る短い指定（-m など）より前に a があれば --all。取り込むのは、追跡しているファイルだけ。
        if "--all" in args or any(re.match(r"-[a-ln-zA-Z]*a", a) and not a.startswith("--") for a in args):
            taken.tracked, taken.index = None, False
        paths = [self.full_path(cwd, a) for i, a in enumerate(args) if not a.startswith("-")
                 and not (i and re.fullmatch(r"-[a-zA-Z]*[mFCct]|--(message|file|author|date|trailer|template|cleanup|"
                                             r"reuse-message|reedit-message|fixup|squash)", args[i - 1]))]
        if None in paths:
            return Taken(None, None)
        taken.add("tracked", paths)
        return taken

    def scan_push(self, args, cwd, tips):
        if "--delete" in args or "-d" in args:
            return
        plain = [a for i, a in enumerate(args) if not a.startswith("-")
                 and not (i and args[i - 1] in ("-o", "--push-option", "--receive-pack", "--exec", "--repo"))]
        revs, head = [], resolve("HEAD", cwd)
        everything = "--mirror" in args
        for spec in plain[1:]:
            spec = self.expand(spec).lstrip("+")
            src = spec.partition(":")[0]
            if not src:
                continue
            if "*" in src:
                everything = True
                continue
            self.scanner.scan([("push するブランチ名", spec, None)])
            known = resolve(src, cwd)
            revs += [known] if known and known != head else ["HEAD"]
            tag = resolve(src, cwd, "tag")
            if tag:
                self.scanner.scan([("push するタグの文", git(["cat-file", "tag", tag], cwd), None)])
        if everything:
            # --mirror と `refs/*` は、notes などブランチでもタグでもない参照も送る。
            revs.append("--all")
            names = git(["for-each-ref", "--format=%(refname) %(if:equals=tag)%(objecttype)%(then)%(contents)%(end)"], cwd)
            self.scanner.scan([("push する参照の名前か文", names, None)])
        if plain[1:] and not revs:
            return  # 消すだけの push
        if {"--all", "--branches"} & set(args):
            revs.append("--branches")
            names = git(["for-each-ref", "--format=%(refname:short)", "refs/heads"], cwd)
            self.scanner.scan([("push するブランチ名", names, None)])
        if {"--tags", "--follow-tags"} & set(args):
            revs.append("--tags")
            names = git(["for-each-ref", "--format=%(refname:short) %(contents)", "refs/tags"], cwd)
            self.scanner.scan([("push するタグの名前か文", names, None)])
        if not revs or revs == ["--tags"]:
            revs.append("HEAD")
        if "HEAD" in revs:
            scan_branch(self.scanner, cwd)
            revs = [r for r in revs if r != "HEAD"] + list(tips)
        scan_commits(self.scanner, cwd, revs)

    def read_gh(self, args):
        words = [a for a in args if not a.startswith("-")]
        if not words or words[0] in GH_READS:
            return
        if words[0] == "api":
            method = [args[i + 1] if a in ("-X", "--method") else re.sub(r"^(-X|--method=)", "", a)
                      for i, a in enumerate(args) if re.match(r"-X|--method\b", a) and (a not in ("-X", "--method")
                                                                                      or i + 1 < len(args))]
            sends = any(re.match(r"-[fF]|--(field|raw-field|input)\b", a) for a in args)
            if method and method[-1].upper() in ("GET", "HEAD") or not (method or sends):
                return
            self.publishes = True
            self.add_files(args, {"--input"}, self.cwd, fields=True)
            return
        if len(words) > 1 and words[1] in GH_READS:
            return
        self.publishes = True
        self.add_files(args, GH_FILE_OPTS, self.cwd)
        if {"gist", "release"} & set(words[:2]):
            # 引数で渡すファイルは、中身がそのまま公開される。
            for w in (w.partition("#")[0] for w in words[2:]):
                if re.search(r"[*?$`]", self.expand(w)):
                    raise CheckError("公開するファイルを読み取れない。パスを直に書く")
                if os.path.isfile(os.path.join(self.cwd or "", self.expand(w))):
                    self.add_file(w, self.cwd)
        if {"create", "new"} & set(words[1:3]):
            for i, a in enumerate(args):
                if a in ("-T", "--template") and i + 1 < len(args) or a.startswith("--template="):
                    self.add_template(args[i + 1] if "=" not in a else a.partition("=")[2])
        if "pr" in words and words[words.index("pr") + 1:][:1] in (["create"], ["new"]):
            self.read_pr_create(args)

    def add_template(self, name):
        top = self.toplevel(self.cwd) or ""
        places = [self.cwd or "", top, *(os.path.join(top, ".github", d)
                                         for d in ("", "PULL_REQUEST_TEMPLATE", "ISSUE_TEMPLATE"))]
        found = {os.path.join(d, self.expand(name)) for d in places}
        found = [f for f in found if os.path.isfile(f)]
        if not found:
            raise CheckError("テンプレートの中身を読めない。題と本文を --title と --body-file で渡す")
        for path in found:
            self.add_file(path, self.cwd)

    def read_pr_create(self, args):
        """gh pr create は、push していないブランチを自分で push し、--fill ではコミットの文を題と本文にする。"""
        def value(*names):
            for i, a in enumerate(args):
                if a in names and i + 1 < len(args):
                    return self.expand(args[i + 1])
                if a.startswith("--") and a.partition("=")[0] in names and "=" in a:
                    return self.expand(a.partition("=")[2])
            return None

        cwd = self.cwd
        fill = any(re.fullmatch(r"-f|--fill(-first|-verbose)?", a) for a in args)
        if self.toplevel(cwd) is None:
            if fill or cwd is None:
                raise CheckError("PR にするコミットの場所を読み取れない")
            return
        head, base = (value("--head", "-H") or "HEAD").rpartition(":")[2], value("--base", "-B")
        tips, _ = self.tips.get(self.toplevel(cwd), (["HEAD"], "HEAD"))

        def job():
            self.scan_push(["origin", head], cwd, tips)
            if not fill:
                return
            into = next((b for b in ([f"origin/{base}"] if base else ["origin/HEAD", "origin/main"]) if resolve(b, cwd)), None)
            source = head if resolve(head, cwd) else None
            if into is None or source is None:
                raise CheckError("--fill で作られる本文を読み取れない。--title と --body-file で渡す")
            text = git(["log", "--format=%B", source, "--not", into, "--"], cwd)
            self.scanner.scan([("--fill で作られる本文の", text, "text")])
        self.jobs.append(job)

    def run(self):
        self.read()
        if not self.publishes:
            return False
        if not self.scanner.terms:
            return True
        self.scanner.scan([(w, decode_escapes(t), n) for w, t, n in self.segments])
        for job in self.jobs:
            job()
        return True


def decode_escapes(text):
    r"""JSON の \uXXXX で書かれた日本語も読む（json.dumps の既定の形）。"""
    if "\\u" not in text:
        return text
    return re.sub(r"(?:\\u[0-9a-fA-F]{4})+",
                  lambda m: bytes.fromhex(m[0].replace("\\u", "")).decode("utf-16-be", "replace").replace("\n", " "), text)


def argument_values(word):
    """引数 1 つから、投稿される値になり得る文字列を取り出す（`--title=値`・`-f title=値`・`-m値`）。"""
    yield word
    m = re.match(r"(-{0,2}[\w.\[\]-]+)=(.*)", word, re.S)
    if m:
        yield from argument_values(m[2]) if m[1].startswith("-") else [m[2]]
    if re.match(r"-[a-zA-Z]+[^=]", word, re.S) and not word.startswith("--"):
        flags = re.match(r"-[a-zA-Z]*?[mtbfF]", word)
        if flags:
            yield from argument_values(word[flags.end():])


def json_segments(text):
    """本文が JSON なら、項目の名前と値を 1 つずつ取り出す。名前は出力に使わない。"""
    if text.lstrip()[:1] not in ("{", "["):
        return []
    try:
        value = json.loads(text)
    except ValueError:
        return []
    return [("JSON の値の", t, n) for _, t, n in string_leaves(value, "", str)]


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


def run_hook(scanner, event):
    """調べる対象の呼び出しなら True。"""
    tool, data = event.get("tool_name", ""), event.get("tool_input") or {}
    if tool == "Bash":
        return HookScan(scanner, data.get("command", ""), event.get("cwd") or os.getcwd()).run()
    if is_github_write(tool):
        scanner.scan([(f"{w} の", t, n) for w, t, n in string_leaves(
            data, "", lambda k: scanner.label(k, "（名前を出せない項目）"))])
        return True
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
                 "語そのものを、コミット・PR・コメントに書かない。誤って当たるときは、human に辞書を直してもらう。")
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
        probe = Scanner([])
        try:
            published = run_hook(probe, event)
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
            scan_pending(scanner, None, Taken(None, None))
    elif mode == "tree":
        root = git(["rev-parse", "--show-toplevel"]).strip()
        scan_files(scanner, root, git(["ls-files", "-z"], root).split("\0"))
    else:
        if argv[-1] == "-":
            text = sys.stdin.buffer.read().decode("utf-8", "replace")
        else:
            try:
                with open(argv[-1], "rb") as f:
                    text = f.read().decode("utf-8", "replace")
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
