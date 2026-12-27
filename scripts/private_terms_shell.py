"""check-private-terms.py が使う、シェルのコマンドの読み取り（bash のよく使う範囲だけ）。

実行はせず、単純なコマンドの列に分ける。値が実行するまで決まらない部分は Bad・Var・Sub として残し、使う側が
「決められないなら止める」と判断できるようにする。読めない構文は ShellError にする（推測で読み進めない）。
"""

import re


class ShellError(Exception):
    pass


class Var:
    def __init__(self, name):
        self.name = name


class Sub:
    """$(…) か `…`。"""
    def __init__(self, items):
        self.items = items


class Bad:
    """${x:-y}・$((…))・$'…'・プロセス置換など、値を決められない部分。"""


class Word:
    def __init__(self, parts=None):
        self.parts = parts if parts is not None else []

    def literal(self):
        """展開の要らない語なら、その文字列。"""
        return "".join(self.parts) if all(isinstance(p, str) for p in self.parts) else None


class Command:
    """単純なコマンド（words）か、( … ) のサブシェル（items）。"""
    def __init__(self, op, items=None):
        self.op = op            # 前にある演算子（"&&"・"||"・"|"・"&"・";"）
        self.items = items
        self.words, self.redirects = [], []  # redirects は (演算子, Word) の列。"<<" の Word は本文
        self.piped = False      # 出力が次のコマンドへ流れる
        self.background = False  # `&` で背景に回る（cd や代入は、後ろに効かない）

    def empty(self):
        return not self.words and not self.redirects and self.items is None


NAME = re.compile(r"[A-Za-z_]\w*")
REDIRECT = re.compile(r"\d*(<<<|<<-|<<|<\(|>\(|<&|>&|<>|>>|>\||<|>)|&>>?")


class Parser:
    def __init__(self, text):
        self.text, self.i, self.pending = text, 0, []

    def peek(self, s):
        return self.text.startswith(s, self.i)

    def commands(self, end=""):
        """end（")" か空）までの Command の列。"""
        out, cur = [], Command(";")

        def finish(op):
            nonlocal cur
            cur.piped = op == "|"
            if not cur.empty():
                out.append(cur)
                if op == "&":
                    for done in reversed(out):
                        done.background = True
                        if done.op not in ("&&", "||", "|"):
                            break
            elif op == ";" and out and cur.op in ("&&", "||", "|"):
                return  # `a &&` の後の改行は、続きの行を同じ列として読む
            cur = Command(op)

        while self.i < len(self.text):
            c = self.text[self.i]
            m = REDIRECT.match(self.text, self.i)
            if c == ")":
                if end != ")":
                    raise ShellError
                self.i += 1
                finish(";")
                return out
            if c in " \t\r":
                self.i += 1
            elif self.peek("\\\n"):
                self.i += 2
            elif c == "\n":
                self.i += 1
                self.read_heredocs()
                finish(";")
            elif c == "#":
                self.i = (self.text + "\n").index("\n", self.i)
            elif m:
                self.redirect(cur, m)
            elif c in ";&|":
                op = next(o for o in ("&&", "||", "|&", ";;", ";", "&", "|") if self.peek(o))
                self.i += len(op)
                finish({"|&": "|", ";;": ";"}.get(op, op))
            elif c == "(":
                self.i += 1
                items = self.commands(")")
                if not cur.words:
                    cur.items = items
                elif items or len(cur.words) != 1:
                    cur.words[-1].parts.append(Bad())  # 配列の代入など
                else:
                    cur.words = []  # 関数の定義 `名前()`。中身は続きの { … } として読む
            else:
                cur.words.append(self.word())
        if end:
            raise ShellError
        self.read_heredocs()
        finish(";")
        return out

    def redirect(self, cur, m):
        op = m[1] or m[0]
        self.i = m.end()
        if op in ("<(", ">("):
            self.commands(")")
            cur.words.append(Word([Bad()]))
            return
        while self.peek(" ") or self.peek("\t"):
            self.i += 1
        if op in ("<<", "<<-"):
            m = re.compile(r"(?:'[^'\n]*'|\"[^\"\n]*\"|\\.|[^\s;&|<>()'\"\\])+").match(self.text, self.i)
            if not m:
                raise ShellError
            self.i = m.end()
            body = Word()
            self.pending.append((re.sub(r"['\"\\]", "", m[0]), op == "<<-", re.search(r"['\"\\]", m[0]), body))
            cur.redirects.append(("<<", body))
            return
        word = self.word()
        if not word.parts and not self.quoted:
            raise ShellError
        cur.redirects.append((op, word))

    def read_heredocs(self):
        for delimiter, dash, quoted, body in self.pending:
            lines = []
            while self.i < len(self.text):
                line, newline, _ = self.text[self.i:].partition("\n")
                self.i += len(line) + len(newline)
                line = line.lstrip("\t") if dash else line
                if line == delimiter:
                    break
                lines.append(line + newline)
            text = "".join(lines)
            body.parts = [text] if quoted else Parser(text).expansions()
        self.pending = []

    def expansions(self, end=""):
        """二重引用符の中（end が '"'）か、引用していないヒアドキュメントの本文。"""
        parts = []
        while self.i < len(self.text):
            c = self.text[self.i]
            if c == end:
                self.i += 1
                return parts
            if c == "\\" and self.text[self.i + 1:self.i + 2] in ("$", "`", "\\", "\n", end or "\\"):
                following = self.text[self.i + 1:self.i + 2]
                parts.append("" if following == "\n" else following)
                self.i += 2
            elif c in "$`":
                parts.append(self.dollar(in_quotes=True))
            else:
                parts.append(c)
                self.i += 1
        if end:
            raise ShellError
        return parts

    def word(self):
        parts, self.quoted = [], False
        while self.i < len(self.text):
            c = self.text[self.i]
            if c in " \t\r\n;&|()<>":
                break
            if c == "'":
                close = self.text.find("'", self.i + 1)
                if close < 0:
                    raise ShellError
                parts.append(self.text[self.i + 1:close])
                self.i, self.quoted = close + 1, True
            elif c == '"':
                self.i += 1
                parts += self.expansions('"')
                self.quoted = True
            elif c == "\\":
                following = self.text[self.i + 1:self.i + 2]
                parts.append("" if following == "\n" else following)
                self.i += 2
            elif c in "$`":
                parts.append(self.dollar(in_quotes=False))
            else:
                parts.append(c)
                self.i += 1
        return Word(parts)

    def dollar(self, in_quotes):
        if self.peek("`"):
            m = re.compile(r"`((?:\\.|[^`\\])*)`", re.S).match(self.text, self.i)
            if not m:
                raise ShellError
            self.i = m.end()
            return Sub(Parser(re.sub(r"\\([`$\\])", r"\1", m[1])).commands())
        self.i += 1
        if self.peek("(("):
            depth, self.i = 2, self.i + 2
            while depth and self.i < len(self.text):
                depth += {"(": 1, ")": -1}.get(self.text[self.i], 0)
                self.i += 1
            return Bad()
        if self.peek("("):
            self.i += 1
            pending, self.pending = self.pending, []
            items = self.commands(")")
            self.pending = pending + self.pending
            return Sub(items)
        if self.peek("{"):
            m = re.compile(r"\{([A-Za-z_]\w*)\}").match(self.text, self.i)
            if m:
                self.i = m.end()
                return Var(m[1])
            depth = 0
            while self.i < len(self.text):
                depth += {"{": 1, "}": -1}.get(self.text[self.i], 0)
                self.i += 1
                if not depth:
                    return Bad()
            raise ShellError
        m = NAME.match(self.text, self.i)
        if m:
            self.i = m.end()
            return Var(m[0])
        if self.peek("'") and not in_quotes:
            m = re.compile(r"'(?:\\.|[^'\\])*'", re.S).match(self.text, self.i)
            if not m:
                raise ShellError
            self.i = m.end()
            return Bad()
        if self.peek('"') and not in_quotes:
            return ""
        if re.compile(r"[0-9?!@#*$-]").match(self.text, self.i):
            self.i += 1
            return Bad()
        return "$"


def parse(text):
    return Parser(text).commands()


def options(args, short_values="", long_values=(), eq=True):
    """引数を ([(指定, 値か None)], [指定でない引数]) に分ける。値を取る指定は、短い形の文字と長い形の名前で渡す。

    eq は、短い形の `-m=値` の `=` を区切りとみなすか（gh はみなし、git は値に含める）。
    """
    opts, plain, rest = [], [], list(args)
    while rest:
        a = rest.pop(0)
        if a == "--":
            return opts, plain + rest
        if a.startswith("--"):
            name, eq, value = a.partition("=")
            if eq:
                opts.append((name, value))
            else:
                opts.append((name, rest.pop(0) if name[2:] in long_values and rest else None))
        elif a.startswith("-") and len(a) > 1:
            for i, c in enumerate(a[1:], 2):
                if c in short_values:
                    value = a[i:] or (rest.pop(0) if rest else "")
                    opts.append(("-" + c, value[1:] if eq and a[i:].startswith("=") else value))
                    break
                opts.append(("-" + c, None))
        else:
            plain.append(a)
    return opts, plain
