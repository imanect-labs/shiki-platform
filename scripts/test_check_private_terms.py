"""scripts/check-private-terms.py と .claude/hooks/private-terms.sh の検査（quality ジョブの unittest discover が走らせる）。

辞書は架空の会社のもの。本物の辞書と origin には触らない。
"""

import base64
import json
import os
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts/check-private-terms.py"
HOOK = ROOT / ".claude/hooks/private-terms.sh"

COMPANY = "ホシゾラ架空商会"
LATIN = "Hoshizora Demo"
TOWN, TRADE = "まぼろし町", "風船の卸"
DICT = f"""# 架空の辞書
{COMPANY}
{LATIN}
re:HZ-\\d{{4}}
pair:a:{TOWN}
pair:a:re:幻[市村]
pair:b:{TRADE}
"""
# 出力のどこにも出てはいけないもの（語の一部も含む）。
SECRETS = ["ホシゾラ", "架空商会", "hoshizora", "hz-", "まぼろし", "風船", "幻市", "ﾎｼｿﾞﾗ", "行の中身"]
NOT_CHECKED = "具体名は調べていない"


class Base(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.repo = self.tmp / "repo"
        self.env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        self.env.update(HOME=str(self.tmp), GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_SYSTEM=os.devnull,
                        SHIKI_PRIVATE_TERMS_FILE=str(self.tmp / "none.txt"))
        self.set_dict(DICT)
        subprocess.run(["git", "init", "-q", "--bare", str(self.tmp / "origin.git")], check=True, env=self.env)
        subprocess.run(["git", "init", "-q", "-b", "main", str(self.repo)], check=True, env=self.env)
        self.git("config", "user.name", "t")
        self.git("config", "user.email", "t@example.invalid")
        self.git("remote", "add", "origin", str(self.tmp / "origin.git"))
        self.commit("最初", {"README.md": "はじめに\n"})
        self.git("push", "-q", "origin", "main")
        self.git("switch", "-q", "-c", "work")

    def set_dict(self, text):
        self.env["FACTORY_DENYLIST_B64"] = base64.b64encode(text.encode()).decode()

    def git(self, *args):
        return subprocess.run(["git", *args], cwd=self.repo, env=self.env, check=True, capture_output=True, text=True).stdout

    def write(self, files):
        for name, body in files.items():
            path = self.repo / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(body, encoding="utf-8")

    def commit(self, message, files=None):
        self.write(files or {})
        self.git("add", "-A")
        self.git("commit", "-q", "--allow-empty", "-m", message)

    def run_script(self, *args, stdin=""):
        return self.done(subprocess.run([sys.executable, str(SCRIPT), *args], cwd=self.repo, env=self.env,
                                        input=stdin, capture_output=True, text=True))

    def tool(self, name, tool_input):
        event = {"hook_event_name": "PreToolUse", "tool_name": name, "tool_input": tool_input, "cwd": str(self.repo)}
        return self.done(subprocess.run(["sh", str(HOOK)], cwd=self.repo, env=self.env, capture_output=True, text=True,
                                        input=json.dumps(event, ensure_ascii=False, separators=(",", ":"))))

    def bash(self, command):
        return self.tool("Bash", {"command": command})

    def done(self, p):
        out = (p.stdout + p.stderr).lower()
        for secret in SECRETS:
            self.assertNotIn(secret, out)
        return p

    def assertStops(self, p, where=""):
        self.assertEqual(p.returncode, 2, p.stdout + p.stderr)
        self.assertIn("見つかったので止めた", p.stderr)
        self.assertIn(where, p.stderr)

    def assertPasses(self, p):
        self.assertEqual((p.returncode, p.stderr), (0, ""))
        self.assertNotIn(NOT_CHECKED, p.stdout)

    def assertNotInspected(self, p, why=""):
        self.assertEqual(p.returncode, 2, p.stdout + p.stderr)
        self.assertIn("調べられなかったので止めた", p.stderr)
        self.assertIn(why, p.stderr)

    def assertSplit(self, p):
        self.assertNotInspected(p, "別の呼び出しに分ける")


class CommitTest(Base):
    def test_clean_branch_passes(self):
        self.commit("機能を足す", {"src/a.txt": "ふつうの行\n"})
        self.assertPasses(self.run_script("commits"))
        self.assertPasses(self.bash("git push -u origin work"))

    def test_commit_message(self):
        self.commit(f"件名\n\n{COMPANY}の依頼")
        self.assertStops(self.bash("git push"), "の文 3 行目（辞書の 2 行目）")

    def test_added_line_reports_file_and_line(self):
        self.commit("足す", {"src/a.txt": f"一\n二\n行の中身 {COMPANY}\n"})
        self.assertStops(self.bash("git push origin HEAD"), "src/a.txt:3（辞書の 2 行目）")

    def test_added_line_that_looks_like_a_diff_header(self):
        self.commit("足す", {"a.txt": f"++ b/x\n-- a/x\n@@ -1 +1 @@\ndiff --git a/q b/q\n{COMPANY}\n"})
        self.assertStops(self.bash("git push"), "a.txt:5")

    def test_files_saved_by_spreadsheets_are_read(self):
        text = f"番号,取引先\r\n1,見本\r\n2,{COMPANY}\r\n"
        for encoding in ("cp932", "utf-16", "utf-16-le", "utf-16-be", "euc_jp", "utf-8-sig"):
            with self.subTest(encoding=encoding):
                self.git("reset", "-q", "--hard", "origin/main")
                data = self.repo / "data.csv"
                data.write_bytes(text.encode(encoding))
                self.assertStops(self.run_script("commits", "--worktree"), "data.csv:3")
                self.assertStops(self.run_script("text", str(data)), "3 行目")
                self.assertStops(self.bash("gh gist create data.csv"), "3 行目")
                self.assertStops(self.bash("git add -A && git commit -m x"), "data.csv:3")
                self.commit("足す")
                self.assertStops(self.bash("git push"), "data.csv:3")
                self.assertStops(self.run_script("tree"), "data.csv:3")
                self.git("push", "-q", "-f", "origin", "work")
                data.write_bytes((text + "3,別\r\n").encode(encoding))  # 前からある行では止めない
                self.assertPasses(self.run_script("commits", "--worktree"))
                self.commit("足す")
                self.assertPasses(self.bash("git push"))
                self.git("push", "-q", "origin", "--delete", "work")
        self.git("reset", "-q", "--hard", "origin/main")
        (self.repo / "raw").write_bytes(bytes(range(256)) * 40)
        self.assertPasses(self.bash("git add -A && git commit -m x"))

    def test_slightly_broken_text_is_still_read(self):
        words = f"見出し\n{COMPANY}\n".encode()
        for data in (words + b"\0\n" + words, words + "あ".encode()[:2], b"x\n" * 5000 + words + b"\0\n"):
            with self.subTest(size=len(data)):
                self.git("reset", "-q", "--hard", "origin/main")
                (self.repo / "app.log").write_bytes(data)
                self.assertStops(self.run_script("text", "app.log"))
                self.assertStops(self.bash("gh pr comment 1 -F app.log"))
                self.commit("足す")
                self.assertStops(self.bash("git push"), "app.log:")

    def test_many_hits_are_counted_quickly(self):
        start = time.monotonic()
        p = self.run_script("text", "-", stdin=f"{COMPANY}\n" * 40000)
        self.assertStops(p, "ほか 39970 か所")
        self.assertLess(time.monotonic() - start, 3)

    def test_new_renamed_and_empty_paths(self):
        for step in ({f"docs/{COMPANY}.md": "x\n"}, {f"docs/{COMPANY}": ""}):
            with self.subTest(step=len(step)):
                self.git("reset", "-q", "--hard", "origin/main")
                self.commit("足す", step)
                self.assertStops(self.bash("git push"), "新しいパスの名前")
        self.git("reset", "-q", "--hard", "origin/main")
        self.git("mv", "README.md", f"{COMPANY}.md")
        self.commit("改名")
        self.assertStops(self.bash("git push"), "新しいパスの名前")

    def test_path_is_hidden_when_its_content_hits(self):
        self.commit("足す", {f"{COMPANY}.md": f"行の中身 {LATIN}\n"})
        self.assertStops(self.bash("git push"), "（名前を出せないファイル）:1")

    def test_path_with_half_of_a_pair_is_hidden(self):
        self.commit("足す", {f"{TOWN}.md": f"{COMPANY}\n"})
        self.assertStops(self.bash("git push"), "（名前を出せないファイル）:1")

    def test_branch_name(self):
        self.git("switch", "-q", "-c", f"feat/{COMPANY}")
        self.assertStops(self.bash("git push"), "ブランチ名")
        self.assertStops(self.bash("git push -u origin HEAD"), "ブランチ名")
        self.assertStops(self.bash("gh pr create -t x -b y"), "ブランチ名")
        self.git("switch", "-q", "work")
        self.assertStops(self.bash(f"git push origin work:refs/heads/{COMPANY}"), "push する参照の名前")
        self.assertStops(self.bash("git push --all"), "push する参照の名前")

    def test_whole_name_patterns_see_each_branch(self):
        self.set_dict("re:^hz-\\d{4}$\n")
        self.git("branch", "hz-1234")
        for command in ("git push origin hz-1234", "git push origin hz-1234:other", "git push origin work:hz-1234",
                        "git push origin HEAD:refs/heads/hz-1234", "git push --all", "git push --mirror origin",
                        "git push origin 'refs/heads/*:refs/heads/*'"):
            with self.subTest(command=command.replace("hz-1234", "…")):
                self.assertStops(self.bash(command), "push する参照の名前")
        self.assertPasses(self.bash("git push origin work"))
        self.assertStops(self.bash("git push origin :"), "push する参照の名前")
        self.git("branch", "-D", "hz-1234")
        self.git("branch", "x-1234")
        self.assertStops(self.bash("git push origin 'refs/heads/x-*:refs/heads/hz-*'"), "push する参照の名前")
        self.assertPasses(self.bash("git push origin 'refs/heads/x-*:refs/heads/y-*'"))

    def test_push_targets_from_the_configuration_are_refused(self):
        self.assertNotInspected(self.bash("git -c push.default=matching push"), "設定で決まっている")
        for key, value in (("remote.origin.push", "refs/heads/other"), ("push.default", "matching")):
            self.git("config", key, value)
            self.assertNotInspected(self.bash("git push"), "設定で決まっている")
            self.assertPasses(self.bash("git push origin work"))
            self.git("config", "--unset", key)
        self.assertPasses(self.bash("git push"))

    def test_term_removed_by_a_later_commit(self):
        self.commit("足す", {"a.txt": f"{COMPANY}\n"})
        self.commit("消す", {"a.txt": "一般の言い方\n"})
        self.assertStops(self.bash("git push"), "a.txt:1")
        self.assertStops(self.run_script("commits"), "a.txt:1")

    def test_term_only_in_removed_lines_passes(self):
        self.commit("古い", {"a.txt": f"{COMPANY}\n残る\n"})
        self.git("push", "-q", "origin", "work")
        self.commit("直す", {"a.txt": "残る\n"})
        self.assertPasses(self.bash("git push"))

    def test_other_branch_and_tag_are_checked_when_pushed(self):
        self.git("switch", "-q", "-c", "other")
        self.commit(COMPANY)
        self.git("tag", "-a", "v1", "-m", COMPANY)
        self.git("switch", "-q", "work")
        self.assertPasses(self.bash("git push origin work"))
        self.assertStops(self.bash("git push origin other"), "の文 1 行目")
        self.assertStops(self.bash("git push --all origin"), "の文 1 行目")
        self.assertStops(self.bash("git push --tags"), "push するタグ")

    def test_relative_diffs_do_not_hide_files_outside_the_directory(self):
        self.git("config", "diff.relative", "true")
        self.commit("足す", {"a.txt": f"一\n{COMPANY}\n", "sub/b.txt": "ふつう\n"})
        for where in (".", "sub"):
            with self.subTest(where=where):
                self.assertStops(self.bash(f"cd {where} && git push origin HEAD"), "a.txt:2（")
                self.assertStops(self.bash(f"cd {where} && gh pr create --title 題 --body 本文"), "a.txt:2（")
                p = subprocess.run([sys.executable, str(SCRIPT), "commits"], cwd=self.repo / where, env=self.env,
                                   capture_output=True, text=True)
                self.assertStops(self.done(p), "a.txt:2（")

    def test_repeated_lines_are_added_lines_in_every_encoding(self):
        old = f"一\n{TOWN}\n三\n"
        for encoding in ("utf-8", "utf-16", "utf-16-le", "utf-16-be"):
            with self.subTest(encoding=encoding):
                self.git("reset", "-q", "--hard", "origin/main")
                data = self.repo / "data.csv"
                data.write_bytes(old.encode(encoding))
                self.commit("古い")
                self.git("push", "-q", "-f", "origin", "work")
                data.write_bytes(f"一\n{TOWN}\n三\n{TOWN}\n{TRADE}\n".encode(encoding))
                for p in (self.run_script("commits", "--worktree"), self.bash("git add -A && git commit -m x")):
                    self.assertStops(p, "data.csv:4（")
                    self.assertIn("data.csv:5（", p.stderr)
                    self.assertNotIn("data.csv:2（", p.stderr)
                self.commit("足す")
                p = self.bash("git push")
                self.assertStops(p, "data.csv:4（")
                self.assertIn("data.csv:5（", p.stderr)
                self.git("push", "-q", "-f", "origin", "work")
                data.write_bytes(f"{TOWN}\n{TRADE}\n".encode(encoding))  # 消すだけ
                self.assertPasses(self.run_script("commits", "--worktree"))
                self.assertPasses(self.bash("git add -A && git commit -m x"))
                self.commit("消す")
                self.assertPasses(self.bash("git push"))
                self.git("push", "-q", "origin", "--delete", "work")

    def test_appending_to_a_file_without_a_final_newline(self):
        for encoding in ("utf-8", "utf-16", "utf-16-le", "utf-16-be"):
            with self.subTest(encoding=encoding):
                self.git("reset", "-q", "--hard", "origin/main")
                data = self.repo / "data.csv"
                data.write_bytes(f"一\n{TOWN}".encode(encoding))
                self.commit("古い")
                self.git("push", "-q", "-f", "origin", "work")
                data.write_bytes(f"一\n{TOWN}\n{TRADE}".encode(encoding))
                results = [self.run_script("commits", "--worktree"), self.bash("git add -A && git commit -m x")]
                self.commit("足す")
                for p in [*results, self.bash("git push")]:
                    self.assertStops(p, "data.csv:2（")
                    self.assertIn("data.csv:3（", p.stderr)
                self.git("push", "-q", "origin", "--delete", "work")

    def test_merging_a_utf16_file_ignores_lines_of_either_parent(self):
        def save(*lines):
            (self.repo / "data.csv").write_bytes("".join(l + "\n" for l in lines).encode("utf-16"))
            self.git("add", "-A")

        save("一", "二", "三")
        self.commit("元")
        self.git("push", "-q", "origin", "work:main")
        self.git("switch", "-q", "-c", "side")
        save("一", "二", "三", COMPANY)
        self.commit("あちら")
        self.git("push", "-q", "origin", "side")
        self.git("switch", "-q", "work")
        save("先頭", "一", "二", "三")
        self.commit("こちら")
        subprocess.run(["git", "merge", "side"], cwd=self.repo, env=self.env, capture_output=True)
        save("先頭", "一", "二", "三", COMPANY)
        self.assertPasses(self.bash("git commit -m 取り込む"))
        save("先頭", "一", "二", LATIN, COMPANY)
        self.assertStops(self.bash("git commit -m 取り込む"), "data.csv:4（")
        self.commit("取り込む")
        self.assertStops(self.bash("git push"), "data.csv:4（")

    def test_changes_in_a_large_utf16_file_are_found(self):
        lines = [f"{i % 50}" for i in range(200_000)]
        data = self.repo / "data.csv"
        data.write_bytes("\n".join(lines).encode("utf-16"))
        self.commit("古い")
        self.git("push", "-q", "origin", "work")
        lines[1000:1000] = ["別"] * 500
        lines[150_000] = COMPANY
        data.write_bytes("\n".join(lines).encode("utf-16"))
        self.assertStops(self.run_script("commits", "--worktree"), "data.csv:150001（")

    def test_tags_are_checked_when_a_branch_is_deleted(self):
        self.git("push", "-q", "origin", "work:old")
        self.git("switch", "-q", "-c", "far")
        self.commit(COMPANY)
        self.git("tag", "light")
        self.git("switch", "-q", "work")
        self.assertPasses(self.bash("git push origin :old"))
        self.assertStops(self.bash("git push origin --tags :old"), "の文 1 行目")
        self.git("tag", "-d", "light")
        self.assertPasses(self.bash("git push origin --tags :old"))
        self.git("tag", "-a", "v1", "-m", COMPANY)
        self.assertStops(self.bash("git push origin --tags :old"), "push するタグの文")
        self.git("tag", "-d", "v1")
        self.git("tag", "hz-1234")
        self.assertStops(self.bash("git push origin --tags :old"), "push する参照の名前")
        self.assertPasses(self.bash("git push origin :old"))

    def test_follow_tags_checks_only_the_tags_that_are_sent(self):
        self.commit("足す")
        self.git("push", "-q", "origin", "work:old")
        self.git("switch", "-q", "-c", "far")
        self.commit("遠い")
        self.git("tag", "-a", "v9", "-m", COMPANY)  # どこからも届かない
        self.git("switch", "-q", "work")
        self.git("tag", "hz-1234")  # 軽量タグは送られない
        self.git("switch", "-q", "-c", "next", "origin/main")
        self.commit("次")
        self.git("config", "push.default", "current")

        pushes = ["push --follow-tags origin next", "push --follow-tags", "push --follow-tags origin :old",
                  "push --follow-tags -d origin old", "push --follow-tags --all origin", "push --follow-tags --repo=origin"]
        with_config = ["push origin next", "push origin :old", "push --delete origin old"]

        def check(expect, commands):
            for command in commands:
                with self.subTest(command=command):
                    expect(self.bash(f"git {command}"))

        check(self.assertPasses, [c for c in pushes if "--all" not in c])
        check(lambda p: self.assertStops(p, "push するタグの文"), ["push --follow-tags --all origin"])  # far も送る
        self.git("config", "push.followTags", "true")
        check(self.assertPasses, with_config)
        self.git("config", "--unset", "push.followTags")
        # 送る枝からは届かないが、リモートに既にある枝（old）から届くタグは送られる。
        self.git("tag", "-a", "v1", "-m", COMPANY, "work")
        stops = lambda p: self.assertStops(p, "push するタグの文")  # noqa: E731
        check(stops, pushes)
        check(self.assertPasses, with_config)
        self.git("config", "push.followTags", "true")
        check(stops, with_config)
        check(self.assertPasses, ["push --no-follow-tags origin next", "-c push.followTags=false push origin next"])
        # 送る枝から届くタグ。
        self.git("tag", "-d", "v1")
        check(self.assertPasses, with_config)
        self.git("tag", "-a", "v1", "-m", COMPANY, "next")
        check(stops, ["push origin next", "push"])
        check(self.assertPasses, ["push origin :old"])

    def test_follow_tags_looks_at_the_remote_it_pushes_to(self):
        subprocess.run(["git", "init", "-q", "--bare", str(self.tmp / "fork.git")], check=True, env=self.env)
        self.git("remote", "add", "fork", str(self.tmp / "fork.git"))
        self.git("switch", "-q", "-c", "far")
        self.commit("遠い")
        self.git("push", "-q", "fork", "far")
        self.git("tag", "-a", "v1", "-m", COMPANY)
        self.git("switch", "-q", "work")
        self.assertPasses(self.bash("git push --follow-tags origin work"))
        self.git("config", "push.default", "current")
        self.assertPasses(self.bash("git push --follow-tags"))
        self.assertStops(self.bash("git push --follow-tags fork work"), "push するタグの文")
        # 送り先が分からないときや、-c で設定を変えているときは、全部調べる。
        fork = self.tmp / "fork.git"
        self.assertStops(self.bash(f"git push --follow-tags {fork} work"), "push するタグの文")
        self.assertStops(self.bash("git push --follow-tags --receive-pack=x origin work"), "push するタグの文")
        for setting in (f"-c remote.origin.pushurl={fork}", f"-c url.{fork}.pushInsteadOf={self.tmp}/origin.git",
                        "-c branch.work.pushRemote=fork", "-c remote.pushDefault=fork",
                        "--config-env=remote.pushDefault=NAME", "-c push.followTags=true"):
            with self.subTest(setting=setting):
                self.assertStops(self.bash(f"git {setting} push --follow-tags origin work"), "push するタグの文")
        self.git("config", "remote.pushDefault", "fork")
        self.assertStops(self.bash("git push --follow-tags"), "push するタグの文")

    def test_every_annotated_tag_is_checked_when_the_remote_is_not_well_known(self):
        self.commit("足す")
        self.git("switch", "-q", "-c", "far")
        self.commit("遠い")
        self.git("tag", "-a", "v1", "-m", COMPANY)
        self.git("switch", "-q", "work")
        second = self.tmp / "second.git"
        subprocess.run(["git", "init", "-q", "--bare", str(second)], check=True, env=self.env)
        push, known = "git push --follow-tags origin work", "+refs/heads/*:refs/remotes/origin/*"
        self.assertPasses(self.bash(push))
        for key, value, before in (("remote.origin.fetch", "+refs/heads/main:refs/remotes/origin/main", known),  # 枝を絞ったクローン
                                   ("remote.origin.fetch", "^refs/heads/secret", None),
                                   ("remote.origin.pushurl", str(second), None),
                                   (f"url.{second}.pushInsteadOf", str(self.tmp / "origin.git"), None),
                                   ("remote.origin.push", "refs/heads/work:refs/heads/other", None),  # 送り先の枝の名前を変える
                                   ("push.default", "upstream", None),
                                   ("remote.origin.receivepack", "x", None)):
            with self.subTest(key=key):
                self.git("config", *([] if before else ["--add"]), key, value)
                self.assertStops(self.bash(push), "push するタグの文")
                self.git("config", *([key, before] if before else ["--unset", key, value.replace("^", r"\^")]))
                self.assertPasses(self.bash(push))
        self.git("remote", "add", "new", str(second))  # まだ取得していない
        self.assertStops(self.bash("git push --follow-tags new work"), "push するタグの文")

    def test_the_only_remote_is_the_default(self):
        self.git("config", "push.default", "current")
        self.git("remote", "rename", "origin", "up")
        self.git("switch", "-q", "-c", "far")
        self.commit("遠い")
        self.git("tag", "-a", "v1", "-m", COMPANY)
        self.git("switch", "-q", "work")
        self.assertPasses(self.bash("git push --follow-tags"))

    def test_follow_tags_starts_from_the_refs_that_remain_after_the_push(self):
        self.commit("古い")
        self.git("tag", "-a", "v1", "-m", COMPANY)
        self.git("push", "-q", "origin", "work")
        self.git("push", "-q", "origin", "main:x-1")
        self.git("branch", "x-1", "main")
        for push in ("origin +main:work", "--force origin main:work"):  # 巻き戻すと、古い履歴からは届かない
            with self.subTest(push=push):
                self.assertPasses(self.bash(f"git push --follow-tags {push}"))
        self.git("push", "-q", "origin", "--delete", "work")
        for push in ("origin :", "origin 'refs/heads/x-*:refs/heads/x-*'", "origin 'refs/heads/x-*'"):  # work は送らない
            with self.subTest(push=push):
                self.assertPasses(self.bash(f"git push --follow-tags {push}"))
        self.assertStops(self.bash("git push --follow-tags origin 'refs/heads/w*:refs/heads/w*'"), "push するタグの文")
        self.assertStops(self.bash("git push origin 'refs/tags/*:refs/tags/*'"), "push するタグの文")

        self.assertPasses(self.bash("git push --follow-tags origin 'refs/heads/none-*:refs/heads/none-*'"))  # 当たる枝が無い

    def test_force_pushing_the_current_branch_drops_its_old_history(self):
        self.git("config", "push.default", "current")
        self.commit("古い")
        self.git("tag", "-a", "v1", "-m", COMPANY)
        self.git("push", "-q", "-u", "origin", "work")
        self.assertStops(self.bash("git push --force --follow-tags"), "push するタグの文")
        self.git("reset", "-q", "--hard", "origin/main")
        self.commit("作り直し")
        self.assertPasses(self.bash("git push --force --follow-tags"))

    def test_push_options_are_read_as_git_reads_them(self):
        fork = self.tmp / "fork.git"
        subprocess.run(["git", "init", "-q", "--bare", str(fork)], check=True, env=self.env)
        self.git("remote", "add", "fork", str(fork))
        self.git("config", "push.default", "current")
        self.git("switch", "-q", "-c", "far")
        self.commit("遠い")
        self.git("push", "-q", "fork", "far")
        self.git("tag", "-a", "v1", "-m", COMPANY)  # fork にある枝からだけ届く
        self.git("switch", "-q", "work")
        self.assertPasses(self.bash("git push --follow-tags origin work"))
        for push in ("--follow-tags --repo=origin --repo=fork", "--follow-tags --repo origin --rep fork",
                     "--follow-tags --receive=x origin work", "--follow-tags --exe x origin work",
                     "--follow-t fork work", "--tag origin", "--follow-tags --no-delete --all origin",
                     "--follow-tags --recurse-submodules check fork work"):
            with self.subTest(push=push):
                self.assertStops(self.bash(f"git push {push}"), "push するタグの文")
        for push in ("--follow-tags --repo=fork --repo=origin", "--follow-tags --recurse-submodules check origin work",
                     "--follow-tags --repo=fork --no-repo", "--follow-tags --no-repo origin work", "--follow-tags --tags --no-tags origin work",
                     "--follow-tags --all --no-all origin work", "--follow-tags --no-recurse-submodules --no-delete origin work"):
            with self.subTest(push=push):
                self.assertPasses(self.bash(f"git push {push}"))

    def test_settings_from_environment_variables_do_not_hide_the_push(self):
        self.commit("足す")
        self.git("tag", "-a", "v1", "-m", COMPANY)
        for form in ("--config-env push.followTags=NAME", "--config-env=push.followTags=NAME", "--attr-source HEAD --config-env push.followTags=NAME"):
            with self.subTest(form=form):  # 値は分からないので、タグを送るとみなす
                self.assertStops(self.bash(f"git {form} push origin work"), "push するタグの文")
                self.assertPasses(self.bash(f"git {form} push --no-follow-tags origin work"))
        self.assertPasses(self.bash("git --config-env user.name=NAME push origin work"))
        for form in ("-c include.path=x", "--config-env include.path=NAME", "--config-env=include.path=NAME"):  # 読み込む先は分からない
            with self.subTest(form=form):
                self.assertStops(self.bash(f"git {form} push origin work"), "push するタグの文")
        self.write({"a.txt": f"{COMPANY}\n"})
        self.git("add", "-A")
        self.assertStops(self.bash("git --config-env user.name=NAME commit -m x"), "a.txt:1")

    def test_original_name_of_a_renamed_tag(self):
        self.set_dict(DICT + "re:^HZ-tag$\n")
        self.git("tag", "-a", "HZ-tag", "-m", "ふつう")
        self.git("tag", "other", "HZ-tag")  # 参照の名前は違うが、タグの中の名前は HZ-tag
        for push in ("'refs/tags/HZ-*:refs/tags/x-*'", "'refs/tags/o*:refs/tags/x*'", "refs/tags/other:refs/tags/x"):
            with self.subTest(push=push):
                self.assertStops(self.bash(f"git push origin {push}"), "push するタグの名前")

    def test_name_and_message_of_a_tag_are_one_document(self):
        self.set_dict(DICT + "pair:a:re:^HZ-tag$\n")
        self.git("tag", "-a", "HZ-tag", "-m", TRADE)
        for push in ("'refs/tags/HZ-*:refs/tags/x-*'", "HZ-tag:refs/tags/x", "--tags"):
            with self.subTest(push=push):
                self.assertStops(self.bash(f"git push origin {push}"), "push するタグの名前")
        self.git("tag", "-d", "HZ-tag")
        self.git("tag", "-a", "v1", "-m", TOWN)
        self.git("tag", "-a", "v2", "-m", TRADE)  # 別のタグどうしは組にしない
        self.assertPasses(self.bash("git push origin --tags"))

    def test_changing_remotes_or_settings_and_publishing_must_be_split(self):
        self.git("tag", "-a", "v1", "-m", "ふつう")
        for first in ("git config push.followTags true", "git config set push.followTags true", "git config --global push.followTags true",
                      "git config --unset remote.origin.push", "git config include.path x", 'git config "$KEY" x'):
            for push in ("git push origin work", "gh pr create -t x -b y", "git push --delete origin old"):
                with self.subTest(first=first, push=push):
                    self.assertSplit(self.bash(f"{first} && {push}"))
        for first in ("git remote set-url --push origin x", "git remote add up x", "git fetch --tags", "git fetch origin",
                      "git config url.x.pushInsteadOf y", "git config branch.work.pushRemote x"):
            with self.subTest(first=first):
                self.assertSplit(self.bash(f"{first} && git push --follow-tags origin work"))
                self.assertSplit(self.bash(f"{first} && git push --tags origin"))
                self.assertPasses(self.bash(f"{first} && git push origin work"))
        self.git("update-ref", "refs/remotes/up/x", "HEAD")
        for source in ("v9", "refs/remotes/up/x:refs/heads/x", "up/x:refs/heads/x", "FETCH_HEAD:refs/heads/x"):  # 先の fetch で変わる
            (self.repo / ".git/FETCH_HEAD").write_text(self.git("rev-parse", "HEAD"))
            with self.subTest(source=source):
                self.assertSplit(self.bash(f"git fetch up && git push origin {source}"))
        # 別のリポジトリや worktree で変えた場合。
        other, tree = self.tmp / "other", self.tmp / "tree"
        subprocess.run(["git", "init", "-q", str(other)], check=True, env=self.env)
        self.git("worktree", "add", "-q", str(tree), "main")
        setting = "config push.followTags true"
        self.assertSplit(self.bash(f"git -C {other} config --global push.followTags true && git push origin work"))
        self.assertPasses(self.bash(f"git -C {other} {setting} && git push origin work"))
        self.assertSplit(self.bash(f"git -C {tree} {setting} && git push origin work"))
        # 手元のブランチやタグ、設定のまとまりを書き換える形。
        self.git("tag", "light")
        for command in ("git fetch up main:work && git push origin work", "git fetch up '+refs/heads/*:refs/heads/*' && git push --all origin",
                        "git fetch --stdin up < list && git push origin work", 'git fetch up "$SPEC" && git push origin work',
                        "git fetch up main:work && gh pr create -t x -b y", "git fetch up --tags --force && git push origin v1",
                        "git fetch up --tags --force && git push origin light", "git fetch up 'refs/tags/*:refs/tags/*' && git push origin v1",
                        "git remote add --mirror=fetch -f up x && git push origin work",
                        "git config --rename-section temporary push && git push origin work",
                        "git config rename-section temporary remote.origin && git push origin work",
                        "git config --rename-section push temporary && git push origin work"):
            with self.subTest(command=command):
                self.assertSplit(self.bash(command))
        for command in ("git fetch git@example.invalid:x/y.git main && git push origin work", "git fetch --depth 5 origin && git push origin work",
                        "git fetch origin main:refs/remotes/origin/main && git push origin work", "git fetch --tags && git push --all origin",
                        "git config --rename-section a b && git push origin work", "git fetch origin && git push origin v1",
                        "git push origin work && git push origin v1", "git push && git push --tags", "git push origin v1 && git push origin light",
                        "git push origin main && git push --follow-tags origin work", "git push -u origin work && gh pr create -t x -b y",
                        'BASE=main; git fetch origin "$BASE" && git push origin work'):
            with self.subTest(command=command):
                self.assertPasses(self.bash(command))
        self.git("config", "remote.up.fetch", "+refs/*:refs/*")  # 設定で手元の枝へ書く
        self.assertSplit(self.bash("git fetch up && git push origin work"))
        for first in ("git config user.name x", "git config push.autoSetupRemote true", "git config remote.origin.prune true",
                      "git config --get push.followTags", "git config get push.followTags", "git config push.followTags",
                      "git config --list", "git remote -v", "git remote get-url origin", "git remote"):
            with self.subTest(first=first):
                self.assertPasses(self.bash(f"{first} && git push --follow-tags origin work"))

    def test_pr_create_checks_the_tags_its_push_would_send(self):
        create = "gh pr create -t 題 -b 本文"
        self.commit("足す")
        self.git("tag", "-a", "v1", "-m", COMPANY)
        self.assertPasses(self.bash(create))  # 設定が無ければ、タグは送られない
        self.git("config", "push.followTags", "true")
        self.assertStops(self.bash(create), "push するタグの文")
        self.assertPasses(self.bash(f"{create} --head work"))
        self.git("push", "-q", "--no-follow-tags", "origin", "work")
        self.assertPasses(self.bash(create))  # もう push しない
        self.git("switch", "-q", "-c", "next", "origin/main")
        self.commit("次")
        self.git("tag", "-d", "v1")
        self.git("switch", "-q", "-c", "far")
        self.commit("遠い")
        self.git("tag", "-a", "v2", "-m", COMPANY)
        self.git("switch", "-q", "next")
        self.assertPasses(self.bash("git push origin next"))
        self.assertStops(self.bash(create), "push するタグの文")  # gh が未登録のフォークへ送るかもしれない

    def test_names_and_commits_of_followed_tags_are_checked(self):
        # fork にだけ公開したコミットに、タグが付いている。送り先の枝から届くので、タグと一緒に調べる。
        self.git("config", "push.followTags", "true")
        self.git("config", "push.default", "current")
        self.git("remote", "rename", "origin", "up")
        create = "gh pr create -t 題 -b 本文"
        self.git("switch", "-q", "-c", "far")
        self.commit(COMPANY)
        self.git("push", "-q", "up", "far")
        self.git("switch", "-q", "work")
        self.commit("足す")
        self.git("remote", "add", "origin", str(self.tmp / "origin.git"))
        self.git("update-ref", "refs/remotes/origin/main", "main")
        self.assertPasses(self.bash("git push up work"))
        self.git("tag", "-a", "v1", "-m", "ふつう", "far")
        self.assertStops(self.bash("git push up work"), "の文 1 行目（辞書の 2 行目）")
        self.assertStops(self.bash(create), "の文 1 行目（辞書の 2 行目）")
        self.git("tag", "-d", "v1")
        self.git("tag", "-a", "plain", "-m", "ふつう", "work")
        self.git("update-ref", "refs/tags/hz-1234", "plain")
        self.git("tag", "-d", "plain")
        for command in ("git push up work", create):
            with self.subTest(command=command):
                self.assertStops(self.bash(command), "push する参照の名前")
        self.git("tag", "-d", "hz-1234")
        self.set_dict("pair:a:AAA\npair:b:BBB\n")
        for name in ("AAA", "BBB"):  # 別のタグの名前どうしは組にしない
            self.git("tag", "-a", name, "-m", "ふつう", "work")
        for command in ("git push up work", create):
            with self.subTest(command=command):
                self.assertPasses(self.bash(command))

    def test_checking_does_not_contact_the_remote(self):
        self.commit("足す")
        self.git("tag", "-a", "v1", "-m", "ふつう")
        self.git("config", "push.followTags", "true")
        self.git("config", "push.negotiate", "true")
        program = self.tmp / "ssh.sh"
        program.write_text(f"#!/bin/sh\ntouch {self.tmp}/ran\nexit 1\n")
        program.chmod(0o755)
        self.git("config", "core.sshCommand", str(program))
        self.git("remote", "set-url", "origin", "ssh://example.invalid/x.git")
        for command in ("git push origin work", "gh pr create -t 題 -b 本文"):
            self.assertPasses(self.bash(command))
        self.assertFalse((self.tmp / "ran").exists())

    def test_an_earlier_push_makes_every_annotated_tag_suspect(self):
        self.commit("足す")
        self.git("switch", "-q", "-c", "far")
        self.commit("遠い")
        self.git("tag", "-a", "v1", "-m", COMPANY)
        self.git("switch", "-q", "work")
        self.git("config", "push.followTags", "true")
        self.assertPasses(self.bash("git push origin work"))
        self.assertStops(self.bash("git push --no-follow-tags origin far && git push origin work"), "push するタグの文")
        self.git("push", "-q", "--no-follow-tags", "origin", "work")
        self.assertPasses(self.bash("gh pr create -t 題 -b 本文"))
        self.assertStops(self.bash("git push --no-follow-tags origin :work && gh pr create -t 題 -b 本文"), "push するタグの文")

    def test_configured_programs_are_not_run(self):
        program = self.tmp / "program.sh"
        program.write_text(f"#!/bin/sh\ntouch {self.tmp}/ran\ncat\n")
        program.chmod(0o755)
        # 署名の確認。
        raw = self.git("cat-file", "commit", "HEAD").replace("\n\n", "\ngpgsig -----BEGIN PGP SIGNATURE-----\n \n x\n -----END PGP SIGNATURE-----\n\n", 1)
        oid = subprocess.run(["git", "hash-object", "-t", "commit", "-w", "--stdin"], cwd=self.repo, env=self.env, input=raw, check=True,
                             capture_output=True, text=True).stdout.strip()
        self.git("reset", "-q", "--hard", oid)
        self.git("config", "log.showSignature", "true")
        self.git("config", "gpg.program", str(program))
        for command in ("git commit --allow-empty -C HEAD", "git commit --amend --allow-empty -m x"):
            with self.subTest(command=command):
                self.assertPasses(self.bash(command))
                self.assertFalse((self.tmp / "ran").exists())
        # サブモジュールの設定にあるフィルター。
        sub = self.repo / "sub"
        subprocess.run(["git", "init", "-q", str(sub)], check=True, env=self.env)
        (sub / ".gitattributes").write_text("*.txt filter=f\n")
        (sub / "a.txt").write_text("一\n")
        for args in (["add", "-A"], ["-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-q", "-m", "x"],
                     ["config", "filter.f.clean", str(program)]):
            subprocess.run(["git", "-C", str(sub), *args], check=True, env=self.env)
        self.git("-c", "advice.addEmbeddedRepo=false", "add", "sub")
        self.git("commit", "-q", "-m", "足す")
        (self.tmp / "ran").unlink(missing_ok=True)
        (sub / "a.txt").write_text("二\n")
        for command in ("git add -A && git commit -m x", "git commit -a -m x", "git commit -m x sub"):
            with self.subTest(command=command):
                self.assertPasses(self.bash(command))
                self.assertFalse((self.tmp / "ran").exists())

    def test_partial_clones_are_not_completed_while_checking(self):
        origin = self.tmp / "origin.git"
        for key in ("uploadpack.allowFilter", "uploadpack.allowAnySHA1InWant"):
            subprocess.run(["git", "-C", str(origin), "config", key, "true"], check=True, env=self.env)
        data = self.repo / "data.csv"
        data.write_bytes("一\n".encode("utf-16"))
        self.commit("足す", {"a.txt": "一\n"})
        self.git("push", "-q", "origin", "work:main")
        for name in ("a.txt", "data.csv"):
            with self.subTest(name=name):
                self.repo = self.tmp / f"partial-{name}"
                subprocess.run(["git", "clone", "-q", "-b", "main", "--no-checkout", "--filter=blob:none", f"file://{origin}", str(self.repo)],
                               check=True, env=self.env)
                self.git("reset", "-q")
                self.git("config", "user.name", "t")
                self.git("config", "user.email", "t@example.invalid")
                (self.repo / name).write_bytes("一\n二\n".encode("utf-16" if name == "data.csv" else "utf-8"))
                self.git("add", name)
                self.git("commit", "-q", "-m", "直す")
                missing = ["rev-list", "--objects", "--all", "--missing=print"]
                before = self.git(*missing)
                self.assertIn("\n?", before)
                for command in ("git push origin main", "git commit --amend -m x"):
                    self.assertNotInspected(self.bash(command), "部分クローン")
                self.assertEqual(self.git(*missing), before)
                self.git("log", "-p", "-M", "--cc", "HEAD", "--not", "--remotes=origin")  # 案内どおりに取り寄せると調べられる
                self.assertPasses(self.bash("git push origin main"))

    def test_many_tags_do_not_start_git_for_each(self):
        oid = self.git("rev-parse", "HEAD").strip()
        made = "".join(f"create refs/tags/t{i} {oid}\n" for i in range(3000))
        subprocess.run(["git", "update-ref", "--stdin"], cwd=self.repo, env=self.env, input=made, check=True, text=True)
        log = self.tmp / "trace"
        self.env["GIT_TRACE"] = str(log)
        self.assertPasses(self.bash("git push origin 'refs/tags/t*:refs/tags/t*'"))
        del self.env["GIT_TRACE"]
        self.assertLess(log.read_text().count("trace: built-in"), 50)

    def test_merge_resolution(self):
        self.commit("こちら", {"a.txt": "こちら\n"})
        self.git("switch", "-q", "-c", "side", "origin/main")
        self.commit("あちら", {"a.txt": "あちら\n"})
        subprocess.run(["git", "merge", "work"], cwd=self.repo, env=self.env, capture_output=True)
        self.commit("合わせる", {"a.txt": f"{COMPANY}\n"})
        self.assertStops(self.bash("git push"), "a.txt:1")

    def test_commit_checks_message_and_pending_changes(self):
        self.assertStops(self.bash(f"git commit -m '{COMPANY}'"), "コミットの文の 1 行目")
        self.assertStops(self.bash(f"git commit -F - <<'EOF'\nit's\n{COMPANY}\nEOF"), "コミットの文の 2 行目")
        (self.tmp / "msg").write_text(f"件名\n{COMPANY}\n")
        self.assertStops(self.bash(f"git commit -F {self.tmp}/msg"), "コミットの文の 2 行目")
        self.write({"new.txt": f"{COMPANY}\n", "README.md": f"{LATIN}\n"})
        self.assertPasses(self.bash("git commit --allow-empty -m x 2>&1 | tail -1"))
        self.assertStops(self.bash("git commit -am x"), "README.md:1")
        self.assertStops(self.bash("git add -A && git commit -m x"), "new.txt:1")
        self.assertEqual(self.git("diff", "--cached"), "")  # 確かめるだけで、元の索引は変えない
        self.git("add", "-A")
        self.assertStops(self.bash("git commit -m x"), "new.txt:1")

    def test_amend_can_repair_the_last_commit(self):
        self.commit(COMPANY, {"a.txt": f"{LATIN}\n"})
        self.assertStops(self.bash("git commit --amend --no-edit"), "コミットの文")
        self.assertStops(self.bash("git commit --amend -m 直した"), "a.txt:1")
        self.write({"a.txt": "一般の言い方\n"})
        self.assertPasses(self.bash("git add -A && git commit --amend -m 直した"))

    def test_changing_history_and_publishing_must_be_split(self):
        self.commit("前", {"a.txt": "x\n"})
        for command in ("git commit --allow-empty -m x && git push", "git commit --amend -m x; git push",
                        "git reset --soft HEAD~1 && git commit -m x", "git switch - && git push -u origin HEAD",
                        "git checkout - && gh pr create -t x -b y", "git switch -c new && git push", "git merge x; git push",
                        "git pull --rebase && git push", "git cherry-pick x && git push", "git tag v1 && git push --tags",
                        f"git -C {self.repo} switch main && git push", "git stash pop && git commit -am x",
                        "gh pr checkout 1 && git push", "gh repo sync && gh pr create -t x -b y",
                        "gh issue develop 1 --name x --checkout && git push",
                        "git push || (git pull --rebase && git push)", "git commit -m x && git commit --amend -m y"):
            with self.subTest(command=command.split(str(self.tmp))[0]):
                self.assertSplit(self.bash(command))
        for command in ("git fetch origin && git push", "git branch --show-current && git push", "git status; git push",
                        "git push && git switch main", "(git push)", "git add -A && git commit --allow-empty -m x"):
            with self.subTest(command=command):
                self.assertPasses(self.bash(command))

    def test_amend_still_checks_older_commits(self):
        self.commit(COMPANY)
        self.commit("2 つ目")
        self.assertStops(self.bash("git commit --amend -m 直した"), "の文 1 行目")

    def test_add_takes_the_worktree_version(self):
        self.write({"a.txt": f"{COMPANY}\n", "b.txt": "x\n"})
        self.git("add", "a.txt")
        self.write({"a.txt": "一般の言い方\n"})
        for add in ("git add .", "git add a.txt", "git add -A", "git add a.txt b.txt"):
            with self.subTest(add=add):
                self.assertPasses(self.bash(f"{add} && git commit -m x"))
        self.assertStops(self.bash("git add b.txt && git commit -m x"), "a.txt:1")
        self.git("add", "a.txt")
        self.write({"b.txt": f"{COMPANY}\n"})
        self.assertPasses(self.bash("git add a.txt && git commit -m x"))
        self.assertStops(self.bash("git add b.txt && git commit -m x"), "b.txt:1")

    def test_tracked_only_forms_ignore_untracked_files(self):
        self.write({"memo.txt": f"{COMPANY}\n", "README.md": "直した\n"})
        for command in ("git commit -am x", "git add -u && git commit -m x", "git add README.md && git commit -m x",
                        "git commit README.md -m x"):
            with self.subTest(command=command):
                self.assertPasses(self.bash(command))
        self.assertStops(self.bash("git add -A && git commit -m x"), "memo.txt:1")
        self.assertStops(self.bash("git add memo.txt && git commit -am x"), "memo.txt:1")

    def test_add_with_paths_keeps_the_rest_of_the_index(self):
        self.write({"a.txt": f"{COMPANY}\n", "b.txt": "x\n"})
        self.git("add", "-A")
        self.write({"a.txt": "一般の言い方\n"})
        for add in ("git add -A b.txt", "git add -u b.txt", f"cd {self.repo} && git add b.txt", f"git -C {self.repo} add b.txt"):
            with self.subTest(add=add.split()[1]):
                self.assertStops(self.bash(f"{add} && git commit -m x"), "a.txt:1")
        self.assertPasses(self.bash(f"cd {self.repo} && git add a.txt && git commit -m x"))
        self.assertNotInspected(self.bash("git add $FILES && git commit -m x"))

    def test_writing_and_committing_must_be_split(self):
        self.write({"a.txt": "x\n"})
        self.git("add", "a.txt")
        for command in (f"printf '{COMPANY}' > README.md; git add README.md; git commit -m x",
                        f"echo '{COMPANY}' >> README.md && git commit -am x", "sed -i s/a/b/ README.md; git commit README.md -m x",
                        "cp /etc/hostname b.txt && git add -A && git commit -m x",
                        "cp -t . /tmp/README.md && git add -A && git commit -m x",
                        f"cp --target-directory={self.repo} /tmp/README.md; git commit -am x",
                        "install -m 644 -t . /tmp/README.md && git commit -am x"):
            with self.subTest(command=command.replace(COMPANY, "…")):
                self.assertNotInspected(self.bash(command), "別の呼び出しに分ける")
        self.assertPasses(self.bash("ls > README.md; git commit -m x"))  # 索引は変わらない
        self.assertPasses(self.bash("ls > /tmp/not-in-the-repo.log 2>&1; git add -A && git commit -m x"))

    def test_checking_runs_no_repository_hooks_or_filters(self):
        hooks, seen = self.repo / ".git/hooks", self.tmp / "seen"
        hooks.mkdir(exist_ok=True)
        hook = hooks / "post-index-change"
        hook.write_text(f"#!/bin/sh\ntouch {seen}\n")
        hook.chmod(0o755)
        self.write({"a.txt": "x\n"})
        for command in ("git add -A && git commit -m x", "git commit -am x", "git commit README.md -m x"):
            self.assertPasses(self.bash(command))
        self.assertFalse(seen.exists())
        hook.unlink()  # ここからは、準備で本物の git add・git rm を動かすため
        quiet = ("-c", "filter.demo.clean=", "-c", "filter.demo.required=false")
        self.git("config", "filter.demo.clean", f"touch {seen}; cat")
        self.git("config", "filter.demo.required", "true")
        self.write({".gitattributes": "*.txt filter=demo\n*.log filter=unset\n", ".gitignore": "*.log\n", "x.log": "x\n"})
        self.git(*quiet, "add", "a.txt", ".gitattributes")
        self.git(*quiet, "commit", "-q", "-m", "属性")
        (self.tmp / "xdg/git").mkdir(parents=True)
        (self.tmp / "xdg/git/attributes").write_text("*.md filter=demo\n")
        self.env["XDG_CONFIG_HOME"] = str(self.tmp / "xdg")
        self.write({"a.txt": "y\n", "README.md": "y\n"})
        for command in ("git add -A && git commit -m x", "git commit -am x", "git commit a.txt README.md -m x",
                        "F=-f; git add $F x.log && git commit -m x", "git rm -q --cached .gitattributes && git add a.txt && git commit -m x"):
            with self.subTest(command=command):
                self.assertPasses(self.bash(command))
                self.assertFalse(seen.exists())
        self.assertPasses(self.run_script("commits", "--worktree"))
        self.write({"a.txt": f"{COMPANY}\n"})
        self.assertStops(self.bash("git commit -am x"), "a.txt:1")
        self.assertStops(self.run_script("commits", "--worktree"), "a.txt:1")
        self.assertFalse(seen.exists())

    def test_commit_with_paths_takes_only_them(self):
        self.write({"a.txt": f"{COMPANY}\n", "README.md": "直した\n"})
        self.git("add", "a.txt")
        self.assertPasses(self.bash("git commit README.md -m x"))
        self.assertStops(self.bash("git commit a.txt -m x"), "a.txt:1")
        self.assertStops(self.bash("git commit --include README.md -m x"), "a.txt:1")

    def test_forced_add_of_an_ignored_file(self):
        self.write({".gitignore": "*.log\n", "x.log": f"{COMPANY}\n"})
        self.assertPasses(self.bash("git add -A && git commit -m x"))
        for add in ("git add -f x.log", "git add -A -f", "git add --force --all", "git add -fA ."):
            with self.subTest(add=add):
                self.assertStops(self.bash(f"{add} && git commit -m x"), "x.log:1")

    def test_mirror_sends_every_ref(self):
        self.git("notes", "add", "-m", COMPANY)
        self.assertPasses(self.bash("git push --all"))
        self.assertStops(self.bash("git push --mirror origin"), "コミット")
        self.assertStops(self.bash("git push origin 'refs/*:refs/*'"), "コミット")
        self.assertStops(self.bash("git push origin refs/notes/commits"), "コミット")
        self.git("update-ref", "-d", "refs/notes/commits")
        self.assertPasses(self.bash("git push --mirror origin"))
        self.git("tag", "-a", "v1", "-m", COMPANY)
        self.assertStops(self.bash("git push --mirror origin"), "push するタグの文")

    def test_index_changes_that_may_not_run_are_refused(self):
        self.write({"a.txt": f"{COMPANY}\n"})
        self.git("add", "a.txt")
        self.write({"a.txt": "一般の言い方\n"})
        for command in ("false && git add a.txt; git commit -m x", "git add a.txt & git commit -m x",
                        "test -f no && git rm --cached a.txt\ngit commit -m x", "true || git add a.txt; git commit -m x",
                        "(git add a.txt) & git commit -m x", "if x; then git add a.txt; fi; git commit -m x"):
            with self.subTest(command=command):
                self.assertNotInspected(self.bash(command), "別の呼び出しに分ける")
        for command in (f"cd {self.repo} && git add -A\ngit commit -m x", "pnpm fmt && git add -A && git commit -m x",
                        "git status && git add a.txt; git commit -m x"):
            with self.subTest(command=command):
                self.assertPasses(self.bash(command))

    def test_annotated_tag_pushed_by_name(self):
        self.git("tag", "-a", "v1", "-m", COMPANY)
        self.assertStops(self.bash("git push origin v1"), "push するタグの文")

    def test_removing_a_file_repairs_the_commit(self):
        self.commit("足す", {"memo.txt": f"{COMPANY}\n"})
        for rm in ("git rm --cached memo.txt", "git rm memo.txt", "git rm -r ."):
            self.assertPasses(self.bash(f"{rm} && git commit --amend --no-edit"))
        self.assertStops(self.bash("git rm README.md && git commit --amend --no-edit"), "memo.txt:1")

    def test_first_commit_can_be_amended(self):
        repo = self.tmp / "fresh"
        subprocess.run(["git", "init", "-q", str(repo)], check=True, env=self.env)
        self.repo = repo
        self.git("config", "user.name", "t")
        self.git("config", "user.email", "t@example.invalid")
        self.write({"a.txt": f"{COMPANY}\n"})
        self.assertStops(self.bash("git add a.txt && git commit -m x"), "a.txt:1")
        self.commit("最初")
        self.assertStops(self.bash("git commit --amend -m x"), "a.txt:1")
        self.write({"a.txt": "x\n"})
        self.assertPasses(self.bash("git commit -a --amend -m x"))

    def test_merge_commit_ignores_lines_already_public(self):
        self.commit("こちら", {"a.txt": "こちら\n"})
        self.git("switch", "-q", "main")
        self.commit("あちら", {"a.txt": "あちら\n", "b.txt": f"{COMPANY}\n"})
        self.git("push", "-q", "origin", "main")
        self.git("switch", "-q", "work")
        subprocess.run(["git", "merge", "main"], cwd=self.repo, env=self.env, capture_output=True)
        self.write({"a.txt": "両方\n"})
        self.assertPasses(self.bash("git add -A && git commit --no-edit"))
        self.write({"a.txt": f"{LATIN}\n"})
        self.assertStops(self.bash("git add -A && git commit --no-edit"), "a.txt:1")
        self.write({"a.txt": "両方\n"})
        self.commit("取り込む")
        self.assertPasses(self.bash("git commit --amend -m 'main を取り込む'"))

    def test_worktree_mode_and_tree_mode(self):
        self.write({"new.txt": f"{COMPANY}\n"})
        self.assertPasses(self.run_script("commits"))
        self.assertStops(self.run_script("commits", "--worktree"), "new.txt:1")
        self.git("add", "-A")
        self.assertStops(self.run_script("tree"), "new.txt:1")


class TermTest(Base):
    def text(self, body):
        return self.run_script("text", "-", stdin=body)

    def test_pair_needs_both(self):
        self.assertPasses(self.text(f"{TOWN}の話"))
        self.assertPasses(self.text(f"{TRADE}の話"))
        self.assertPasses(self.text(f"{TOWN}と幻市"))
        p = self.text(f"{TOWN}の話\n\n{TRADE}")
        self.assertStops(p, "1 行目（辞書の 5 行目）")
        self.assertIn("3 行目（辞書の 7 行目）", p.stderr)
        self.assertStops(self.text(f"幻市の{TRADE}"), "辞書の 6 行目")

    def test_pair_is_judged_per_document(self):
        self.commit("足す", {"a.txt": f"{TOWN}\n", "b.txt": f"{TRADE}\n"})
        self.assertPasses(self.bash("git push"))
        self.commit("足す", {"a.txt": f"{TOWN}\nx\n{TRADE}\n"})
        self.assertPasses(self.bash("git push"))  # 足した行は b の語だけ
        self.commit("足す", {"c.txt": f"{TOWN}\nx\n{TRADE}\n"})
        self.assertStops(self.bash("git push"), "c.txt:3")

    def test_width_and_case(self):
        for body in ("ﾎｼｿﾞﾗ架空商会", "ＨＯＳＨＩＺＯＲＡ　ｄｅｍｏ", "hOSHIZORA DEMO", "ｈｚ－１２３４"):
            with self.subTest(n=len(body)):
                self.assertStops(self.text(body), "1 行目")
        self.set_dict("ﾎｼｿﾞﾗ架空商会\nre:ＨＺ（Ａ）\n")
        self.assertStops(self.text(COMPANY), "辞書の 1 行目")
        self.assertStops(self.text("hz(a)"), "辞書の 2 行目")

    def test_local_file_is_used_with_the_environment(self):
        path = self.tmp / "terms.txt"
        path.write_text("# 注釈\nカナタ見本社\n", encoding="utf-8")
        self.env["SHIKI_PRIVATE_TERMS_FILE"] = str(path)
        self.assertStops(self.text("カナタ見本社"), "手元の辞書のファイルの 2 行目")
        self.assertStops(self.text(COMPANY), "（辞書の 2 行目）")
        del self.env["FACTORY_DENYLIST_B64"]
        self.assertStops(self.text("カナタ見本社"))
        self.assertPasses(self.text(COMPANY))

    def test_without_a_dictionary_it_says_so_and_passes(self):
        for value in (None, "", base64.b64encode("# 注釈だけ\n".encode()).decode()):
            self.env.pop("FACTORY_DENYLIST_B64", None)
            if value is not None:
                self.env["FACTORY_DENYLIST_B64"] = value
            for p in (self.run_script("commits"), self.run_script("tree"), self.text("x"), self.bash("git push"),
                      self.bash("gh pr create --body-file /nowhere"), self.tool("mcp__github__issue_write", {"body": "x"})):
                self.assertEqual((p.returncode, p.stderr), (0, ""))
                self.assertIn(NOT_CHECKED, p.stdout)
        out = json.loads(self.bash("git push").stdout)
        self.assertIn(NOT_CHECKED, out["hookSpecificOutput"]["additionalContext"])

    def test_broken_dictionary_stops_only_publishing(self):
        for bad in ("re:ホシゾラ(", "pair:c:ホシゾラ", "re:x*", "pair:a:"):
            self.set_dict(f"# 1\n{bad}\n")
            self.assertNotInspected(self.text("x"))
            p = self.bash("git push")
            self.assertNotInspected(p)
            self.assertIn("辞書の 2 行目の書き方", p.stderr)
            self.assertPasses(self.bash("git status; echo push"))
        for bad in ("あ", "!!!!", "%%%", "a"):
            self.env["FACTORY_DENYLIST_B64"] = bad
            self.assertNotInspected(self.bash("git push"))

    def test_unreachable_dictionary_file_is_not_treated_as_missing(self):
        # 権限の失敗は root では起こせないので、たどれないパス（輪になったリンク・ディレクトリ）で確かめる。
        loop = self.tmp / "loop"
        loop.symlink_to(loop)
        del self.env["FACTORY_DENYLIST_B64"]
        gone = self.tmp / "gone"
        gone.symlink_to(self.tmp / "removed")
        for path in (loop / "terms.txt", self.tmp, gone, gone / "terms.txt"):
            self.env["SHIKI_PRIVATE_TERMS_FILE"] = str(path)
            self.assertNotInspected(self.bash("git push"))
            self.assertNotInspected(self.text("x"))

    def test_wrapped_base64_is_read(self):
        self.env["FACTORY_DENYLIST_B64"] = base64.encodebytes((DICT * 3).encode()).decode()
        self.assertStops(self.text(COMPANY))


class PostTest(Base):
    def test_gh_commands(self):
        body = self.tmp / "body.md"
        body.write_text(f"# 見出し\n\n{COMPANY}\n")
        for command in (
            f"gh pr create --title x --body '{COMPANY}'",
            f"gh issue create -t '{COMPANY}' -b x",
            f"gh pr create --title x --body-file {body}",
            f"gh pr edit 1 --body-file={body}",
            f"gh issue comment 1 -F {body}",
            f"gh pr comment 1 --body \"$(cat {body})\"",
            f"cat {body} | gh pr comment 1 --body-file -",
            f"gh pr review 1 --comment --body-file - < {body}",
            f"D={self.tmp}; gh issue edit 1 --body-file \"$D/body.md\"",
            f"cd {self.tmp} && gh pr comment 1 -F body.md",
            f"gh api repos/o/r/pulls/1/comments/2/replies -F body=@{body}",
            f"gh api -X PATCH repos/o/r/issues/1 --input {body}",
            f"gh api repos/o/r/issues -f title='{COMPANY}'",
            f"gh api repos/o/r/issues/1/comments -Fbody=@{body}",
            f"B='{COMPANY}'; gh api repos/o/r/issues/1/comments -fbody=\"$B\"",
            f"D={self.tmp}; gh api repos/o/r/issues/1/comments -Fbody=@\"$D/body.md\"",
            f"gh pr -R o/r comment 1 -F {body}",
            f"gh pr --repo=o/r create -t x -F {body}",
            f"gh workflow run a.yml -f note='{COMPANY}'",
            f"gh workflow run a.yml -F note=@{body}",
            f"echo '{{\"note\": \"{COMPANY}\"}}' | gh workflow run a.yml --json",
            f"gh api -X PUT repos/o/r/contents/docs/{COMPANY}.md -f message=x -f content=eA==",
            f"gh api -X PUT repos/o/r/contents/a.md -f message=x -f content={base64.b64encode(COMPANY.encode()).decode()}",
            f"gh api repos/o/r/issues -f title=x -f body='{COMPANY} は curl -X GET で失敗する'",
            f"cat >> {body} <<'EOF'\nx\nEOF\ngh pr create -t x --body-file {body}",
            f"URL=\"$(gh api repos/o/r/issues --input {body})\"",
            f"bash -c 'gh pr comment 1 -F {body}'",
            f"timeout 60 gh pr create -t x --body-file - <<'EOF'\nit's `x`\n{COMPANY}\nEOF",
            f"cat > /tmp/not-made-yet.md <<'EOF'\n{COMPANY}\nEOF\ngh pr create -t x --body-file /tmp/not-made-yet.md",
        ):
            with self.subTest(command=command.split("\n")[0].replace(COMPANY, "…")):
                self.assertStops(self.bash(command))

    def test_pr_create_checks_the_commits_it_publishes(self):
        self.assertPasses(self.bash("gh pr create -t x -b y"))
        self.commit(COMPANY)
        for command in ("gh pr create --title x --body y", "gh -R o/r pr new -t x -b y"):
            with self.subTest(command=command):
                self.assertStops(self.bash(command), "の文 1 行目")
        # --head を渡すと、gh は push しない。
        self.assertPasses(self.bash("gh pr create -t x -b y --head work"))
        self.assertStops(self.bash('gh pr create -t x -b y --head=""'), "の文 1 行目")
        self.git("switch", "-q", "-c", "clean", "origin/main")
        self.assertPasses(self.bash("gh pr create -t x -b y"))
        self.assertPasses(self.bash(f"cd {self.tmp} && gh pr create -R o/r --head work -t x -b y"))

    def test_autofilled_titles_and_bodies_are_refused(self):
        for command in ("gh pr create --fill", "gh pr create -f -t x", "gh pr new --fill-verbose -b x", "gh pr create",
                        "gh pr create -t x -T a.md", "gh pr create -t x -b y --recover f", "gh issue create -t x",
                        "gh issue create --web", "gh release create v1 --notes-from-tag"):
            with self.subTest(command=command):
                self.assertNotInspected(self.bash(command), "自動や対話で決まる")
        self.assertPasses(self.bash("gh pr create --fill -t x -b y"))

    def test_texts_decided_later_are_refused(self):
        for command in ("gh pr comment 1", "gh issue comment 1 --editor", "gh pr comment 1 -b x -e", "gh pr comment 1 -w",
                        "gh pr review 1", "gh pr edit 1", "gh issue edit 1 -R o/r", "gh gist edit abc", "gh gist edit abc -f a.md",
                        "gh pr merge 1", "gh release create v1", "gh release create v1 -n x --generate-notes",
                        "gh pr create -t x -b y --web --fill", "gh pr create -t x -b y --editor", "gh issue develop 1"):
            with self.subTest(command=command):
                self.assertNotInspected(self.bash(command), "自動や対話で決まる")
        for command in ("gh pr review 1 --approve", "gh pr edit 1 --add-label x", "gh pr merge 1 --squash",
                        "gh pr merge 1 --match-head-commit abc", "gh pr close 1", "gh issue comment 1 --delete-last",
                        "gh gist edit abc README.md", "gh issue develop 1 --list", "gh issue develop 1 --name x"):
            with self.subTest(command=command):
                self.assertPasses(self.bash(command))
        self.assertStops(self.bash(f"gh issue develop 1 --name '{COMPANY}'"), "指定の値")

    def test_json_escapes_are_read(self):
        body = self.tmp / "body.json"
        body.write_text(json.dumps({"body": f"x\n{COMPANY}"}))
        self.assertStops(self.bash(f"gh api repos/o/r/issues/1/comments --input {body}"), "JSON の値")

    def test_whole_line_patterns_see_the_posted_values(self):
        self.set_dict("re:^HZ-\\d{4}$\nre:^\\d{4}$\n")
        value, body, crlf = "hz-1234", self.tmp / "b.json", self.tmp / "crlf.md"
        body.write_text(json.dumps({"title": "x", "body": f"件名\r\n{value}\r\n"}))
        crlf.write_bytes(f"件名\r\n{value}\r\n終わり".encode())
        self.env["POSTED"] = value
        for command in (f"gh pr create --title '{value}' --body x", f"gh issue create -t x --body='{value}'",
                        f"gh issue create -t x -b \"{value}\"", f"gh api repos/o/r/issues -f title={value}",
                        f"gh api repos/o/r/issues --field=title={value}", f"gh api repos/o/r/issues --input {body}",
                        f"gh api repos/o/r/issues --input - <<'EOF'\n{body.read_text()}\nEOF",
                        f"echo '{body.read_text()}' | gh api repos/o/r/issues --input -",
                        f"git commit --allow-empty -m '{value}'", f"git commit --allow-empty -m'{value}'",
                        f"git commit --allow-empty -m \"件名\n\n{value}\"", f"T='{value}'; gh issue create -t \"$T\" -b x",
                        f"gh pr comment 1 -F {crlf}", 'gh issue create -t "$POSTED" -b x', "git commit --allow-empty -m $POSTED",
                        "gh api repos/o/r/issues -f title=$POSTED", 'export T="$POSTED" && gh pr comment 1 -b "${T}"'):
            with self.subTest(command=command.split("\n")[0].replace(value, "…")):
                self.assertStops(self.bash(command))
        for command in ("gh pr create --title 'x HZ-1234 y' --body x", "gh pr comment 1234 --body x", "gh pr close 1234",
                        "gh issue create -t 'T=1234' -b x", "gh api repos/o/r/issues/1234/comments -f body=x",
                        "gh api repos/o/r/pulls/1/comments -f body=x -F in_reply_to=1234", "gh pr edit '#1234' -t x"):
            with self.subTest(command=command):
                self.assertPasses(self.bash(command))

    def test_values_that_cannot_be_resolved_are_refused(self):
        for command in ('gh pr comment 1 -b "$UNSET_NAME"', 'gh pr comment 1 -b "$(date)"', 'gh pr comment 1 -b "${T:-x}"',
                        "gh pr comment 1 -b $'a'", 'read T; gh pr comment 1 -b "$T"', '. ./env; gh pr comment 1 -b "$HOME"',
                        'if x; then T=a; else T=b; fi; gh pr comment 1 -b "$T"', '[ x ] && HOME=a; gh pr comment 1 -b "$HOME"',
                        "T=a; false && T=b || gh pr comment 1 -b $T", "T=a; false && T=b; gh pr comment 1 -b $T",
                        "cat <<'EOF' | bash\ngh pr comment 1 -b \"$(date)\"\nEOF", "bash -c 'gh pr comment 1 -b $(date)'",
                        "gh pr comment 1 -F -", "curl x | gh pr comment 1 -F -", "ls | xargs gh pr comment 1 -b",
                        "for f in a b; do gh pr comment 1 -F $f; done", 'git commit -m "wip $(date)"', 'bash -c "git push $X"'):
            with self.subTest(command=command):
                self.assertNotInspected(self.bash(command))

    def test_published_values_are_checked_whatever_they_look_like(self):
        self.set_dict("re:^\\d{4}$\nre:^https://github.com/hz-demo$\n")
        for command in ("gh label create 1234", "gh pr edit 1 --add-label 1234", "gh repo edit --description 1234",
                        "gh repo edit --homepage https://github.com/hz-demo", "gh release create 1234 -n x"):
            with self.subTest(command=command.split()[1]):
                self.assertStops(self.bash(command), "指定の値")
        self.assertPasses(self.bash("gh pr merge 1234 --squash"))
        self.assertPasses(self.bash("gh release edit 1234 -n x"))

    def test_text_is_checked_as_it_is_posted(self):
        self.set_dict('re:^=hz$\nre:^\\{"a": 1\\}$\n')
        body = self.tmp / "b.json"
        body.write_text('{"a": 1}')
        self.assertStops(self.bash("git commit --allow-empty -m=hz"), "コミットの文")
        self.assertStops(self.bash(f"gh pr comment 1 -F {body}"), "本文のファイル")
        self.assertStops(self.bash(f"gh gist create {body}"), "公開するファイル")

    def test_separate_posts_do_not_make_a_pair(self):
        self.assertPasses(self.bash(f"gh pr comment 1 -b '{TOWN}'; gh pr comment 2 -b '{TRADE}'"))
        self.assertStops(self.bash(f"gh pr comment 1 -b '{TOWN}と{TRADE}'"))

    def test_json_keys_are_checked_but_not_shown(self):
        body = self.tmp / "gist.json"
        body.write_text(json.dumps({"files": {COMPANY: {"content": LATIN}}}))
        self.assertStops(self.bash(f"gh api gists --input {body}"), "JSON の値")
        self.assertStops(self.tool("mcp__github__create_gist", {"files": {COMPANY: LATIN}}), "（名前を出せない項目）")

    def test_body_files_are_read_from_the_directory_of_their_command(self):
        other = self.tmp / "other"
        subprocess.run(["git", "clone", "-q", str(self.tmp / "origin.git"), str(other)], env=self.env, capture_output=True)
        (other / "m.md").write_text("ふつう\n")
        (self.repo / "m.md").write_text(f"{COMPANY}\n")
        for command in ("cat m.md | gh pr comment 1 --body-file -; cd ../other", "gh pr comment 1 -F - < m.md; cd ../other",
                        "cd ../other && ls && cd - && gh pr comment 1 -F m.md", "bash -c 'gh pr comment 1 -F m.md'; cd ../other",
                        f"cd ../other; git -C {self.repo} commit --allow-empty -F m.md",
                        f"cd ../other; bash -c 'cd {self.repo} && gh pr comment 1 -F m.md'",
                        f"cd ../other; cd {self.repo}; cd \"$(git rev-parse --show-toplevel)\" && gh pr comment 1 -F m.md",
                        "git -C ../other commit --allow-empty -F - < m.md",
                        "cat m.md | git -C ../other commit --allow-empty -F -",
                        'git -C ../other commit --allow-empty -m "$(cat m.md)"',
                        f"F={self.repo}/m.md; cat $F | gh pr comment 1 -F -; F=../other/m.md",
                        f"F=m.md; gh pr comment 1 -F - < $F; F=../other/m.md"):
            with self.subTest(command=command.replace(str(self.tmp), "…")):
                self.assertStops(self.bash(command))
        self.assertPasses(self.bash("cd ../other && gh pr comment 1 -F m.md"))
        self.assertPasses(self.bash("sleep 0 & cd ../other && gh pr comment 1 -F m.md"))
        self.assertStops(self.bash("cd ../other && sleep 0 & gh pr comment 1 -F m.md"))
        self.assertPasses(self.bash("cat > m.md <<'EOF'\nx\nEOF\ncd ../other && gh pr comment 1 -F m.md"))
        self.assertStops(self.bash(f"cd ../other; cat > m.md <<'EOF'\n{COMPANY}\nEOF\ngh pr comment 1 -F m.md"))
        self.assertPasses(self.bash("if echo a | grep b; then ls; fi; cat > m.md <<'EOF'\nx\nEOF\ngh pr comment 1 -F m.md"))
        self.assertPasses(self.bash(f"cd ../other; python3 {SCRIPT} text m.md && gh pr comment 1 -F m.md"))
        self.assertPasses(self.bash("cat > m.md <<'EOF'\n直した\nEOF\ngh pr comment 1 -F m.md"))
        self.assertPasses(self.bash("cd ../other || exit 1; gh pr comment 1 -F m.md"))
        (self.tmp / "link").symlink_to(self.repo)
        write = "cat > m.md <<'EOF'\nx\nEOF\n"
        for command in (f"false && {write}gh pr comment 1 -F m.md", f"true || {write}gh pr comment 1 -F m.md",
                        f"x && (true; {write})\ngh pr comment 1 -F m.md", "x && cat <<'EOF' | tee m.md\nx\nEOF\ngh pr comment 1 -F m.md",
                        "cat > m.md <<'EOF' &\nx\nEOF\ngh pr comment 1 -F m.md",
                        "(cat > m.md <<'EOF'\nx\nEOF\n) &\ngh pr comment 1 -F m.md",
                        "bash -c 'echo x | cat > m.md' & gh pr comment 1 -F m.md",
                        "mkdir a && cat > m.md <<'EOF'\nx\nEOF\ngh pr comment 1 -F m.md",
                        "cat no && cat > m.md <<'EOF'\nx\nEOF\ngh pr comment 1 -F m.md",
                        f"cd {self.tmp}/link && git restore m.md; gh pr comment 1 -F m.md",
                        "git restore m.md && gh pr comment 1 -F m.md", "git checkout HEAD -- m.md; gh pr comment 1 -F m.md",
                        "gh pr checkout 1; gh pr comment 1 -F m.md"):
            with self.subTest(command=command):
                self.assertNotInspected(self.bash(command))
        for append in ("-a", "--append", "-ai"):
            self.assertStops(self.bash(f"tee {append} m.md <<'EOF'\nx\nEOF\ngh pr comment 1 -F m.md"), "本文のファイル")
        self.assertPasses(self.bash("tee m.md <<'EOF'\nx\nEOF\ngh pr comment 1 -F m.md"))
        self.assertPasses(self.bash("cd ../other && cat > m.md <<'EOF' && gh pr comment 1 -F m.md\nx\nEOF"))
        for command in ("test -d no && (cat > m.md <<'EOF' || exit 1\nx\nEOF\n)\ngh pr comment 1 -F m.md",
                        "test -d no && cat > m.md <<'EOF' && (true || exit 1)\nx\nEOF\ngh pr comment 1 -F m.md"):
            self.assertNotInspected(self.bash(command))
        for command in ("cd . && cat > m.md <<'EOF' && gh pr comment 1 -b \"$(git branch --show-current)\" -F m.md\nx\nEOF",
                        "cd . && cat > m.md <<'EOF' && (gh pr comment 1 -F m.md)\nx\nEOF",
                        "cd . && (cat > m.md <<'EOF'\nx\nEOF\ngh pr comment 1 -F m.md)"):
            self.assertPasses(self.bash(command))
        self.assertPasses(self.bash("mkdir -p a && cat > a/new.md <<'EOF'\nx\nEOF\ngh pr comment 1 -F a/new.md"))
        self.assertStops(self.bash(f"mkdir -p a && cat > a/new.md <<'EOF'\n{COMPANY}\nEOF\ngh pr comment 1 -F a/new.md"))
        self.assertPasses(self.bash("test -d ../other && cd ../other || exit 1\ngh pr comment 1 -F m.md"))
        for command in ("if echo a | grep -q b; then cd ../other; fi; gh pr comment 1 -F m.md",
                        "python3 -c \"open('m.md')\" && gh pr comment 1 -F m.md", "python3 gen.py --out m.md; gh pr comment 1 -F m.md",
                        "false && cd ../other || gh pr comment 1 -F m.md", "cd ../other || echo x; gh pr comment 1 -F m.md",
                        "cat x > $UNSET_NAME; gh pr comment 1 -F m.md", 'cd "$(mktemp -d)"; gh pr comment 1 -F m.md', "if x; then cd ../other; fi; gh pr comment 1 -F m.md",
                        "test -d y && cd ../other; gh pr comment 1 -F m.md", "sed s/a/b/ x > m.md; gh pr comment 1 -F m.md",
                        "cp ../other/m.md m.md; gh pr comment 1 -F m.md", "cp ../other/m.md . && gh pr comment 1 -F m.md",
                        "sed -i s/a/b/ m.md && gh pr comment 1 -F m.md"):
            with self.subTest(command=command):
                self.assertNotInspected(self.bash(command))

    def test_command_examples_inside_a_body_are_not_run(self):
        for body in ("'先に `gh pr create --body-file none.md` を実行する $(cat none.md)'",
                     '"先に \\`gh pr create --body-file none.md\\` を実行する"'):
            self.assertPasses(self.bash(f"gh pr comment 1 --body {body}"))
        self.assertNotInspected(self.bash('gh pr comment 1 --body "$(cat none.md)"'))
        self.assertStops(self.bash(f"gh pr comment 1 --body 'it `x` {COMPANY}'"))

    def test_uploaded_files(self):
        self.write({"n.md": f"{COMPANY}\n", "ok.md": "x\n"})
        self.assertStops(self.bash("gh gist create --public -d memo n.md"), "公開するファイル")
        self.assertStops(self.bash("gh gist create - < n.md"), "公開するファイル")
        self.assertStops(self.bash("gh release create v1 ok.md 'n.md#label' --notes x"), "公開するファイル")
        self.assertStops(self.bash(f"gh release create v1 --notes '{COMPANY}'"), "本文")
        for command in ("gh release upload v1", "gh release create v1 -n x"):
            self.assertStops(self.bash(f"{command} 'ok.md#{COMPANY}'"), "公開するファイルのラベル")
            self.assertPasses(self.bash(f"{command} 'ok.md#見本'"))
        self.assertStops(self.bash(f"gh gist create ok.md --desc '{COMPANY}'"), "説明")
        for command in ('gh gist create -d "Ready?" ok.md', 'gh release create v1.2.3 --notes "Ready?"',
                        "gh gist create --desc 'a * b' ok.md", "gh release create v1 -n 'n.md' -t ok.md"):
            with self.subTest(command=command):
                self.assertPasses(self.bash(command))
        self.assertNotInspected(self.bash("gh gist create *.md"))
        self.write({f"{COMPANY}.md": "x\n"})
        for flag in ("--add ", "-a ", "--add="):
            self.assertStops(self.bash(f"gh gist edit abc {flag}n.md"), "本文のファイル")
            self.assertStops(self.bash(f"gh gist edit abc {flag}{COMPANY}.md"), "公開するファイルの名前")
            self.assertStops(self.bash(f"gh gist edit abc {flag}new.md n.md"), "公開するファイル")
            self.assertStops(self.bash(f"gh gist edit abc {flag}new.md - < n.md"), "公開するファイル")
            self.assertPasses(self.bash(f"gh gist edit abc {flag}new.md - < ok.md"))

    def test_text_mode_with_a_title(self):
        body = self.tmp / "body.md"
        body.write_text(f"{TRADE}\n")
        self.assertPasses(self.run_script("text", "--title", "x", str(body)))
        self.assertStops(self.run_script("text", "--title", TOWN, str(body)), "題の 1 行目")

    def test_title_and_body_are_one_document(self):
        self.assertStops(self.bash(f"gh pr create --title '{TOWN}' --body '{TRADE}'"))
        self.assertStops(self.tool("mcp__github__create_pull_request", {"title": TOWN, "body": TRADE}), "title の 1 行目")

    def test_clean_posts_pass(self):
        body = self.tmp / "body.md"
        body.write_text("ふつうの本文\n")
        for command in (f"gh pr create -t x -F {body}", f"gh api repos/o/r/issues --input {body} 2>/dev/null",
                        "gh pr create -t x --body-file - <<'EOF'\nuse `git push` and --body-file nothing.md\nEOF",
                        "cat <<'EOF' > /tmp/not-made-yet.md\nx\nEOF\ngh pr create -t x --body-file /tmp/not-made-yet.md"):
            with self.subTest(command=command):
                self.assertPasses(self.bash(command))

    def test_the_steps_written_in_the_pr_skill_pass(self):
        skill = (ROOT / ".claude/skills/pr/SKILL.md").read_text()
        block = next(b for b in skill.split("```bash\n") if "gh pr create --base" in b).split("```")[0]
        lines = [l[3:] if l.startswith("   ") else l for l in block.split("\n")]
        command = "\n".join(lines).replace("<スクラッチパッドの絶対パス>", str(self.tmp))
        self.assertPasses(self.bash(command))
        self.assertStops(self.bash(command.replace("<タイトル>", COMPANY)), "題の 1 行目")
        self.assertStops(self.bash(command.replace("## 検証", COMPANY)), "本文のファイル")

    def test_unreadable_body_stops(self):
        for command in ("gh pr create -t x --body-file /nowhere/body.md", "gh pr comment 1 -F $UNKNOWN/body.md",
                        "python3 gen.py > README.md && gh pr create -t x --body-file README.md"):
            with self.subTest(command=command):
                self.assertNotInspected(self.bash(command))

    def test_github_mcp_writes(self):
        for tool, data in (
            ("mcp__github__create_pull_request", {"title": "x", "body": COMPANY}),
            ("mcp__github__update_pull_request", {"body": COMPANY}),
            ("mcp__github__issue_write", {"method": "create", "title": COMPANY}),
            ("mcp__github__add_issue_comment", {"body": COMPANY}),
            ("mcp__github__add_reply_to_pull_request_comment", {"commentId": 1, "body": COMPANY}),
            ("mcp__github__pull_request_review_write", {"body": COMPANY}),
            ("mcp__github__push_files", {"files": [{"path": "a", "content": f"x\n{COMPANY}"}], "message": "x"}),
            ("mcp__plugin_x_GitHub__create_branch", {"branch": COMPANY}),
        ):
            with self.subTest(tool=tool):
                self.assertStops(self.tool(tool, data))
                self.assertPasses(self.tool(tool, {"body": "ふつう"}))
        self.assertPasses(self.tool("mcp__github__search_issues", {"query": COMPANY}))
        self.assertPasses(self.tool("mcp__github__issue_read", {"x": COMPANY}))
        self.assertPasses(self.tool("mcp__other__create", {"x": COMPANY}))

    def test_reads_and_unrelated_commands_pass(self):
        self.commit(COMPANY)
        for command in (f"grep -r {COMPANY} .", "git status", "git log --oneline", "git stash push", "gh pr view 1",
                        f"gh api repos/o/r/pulls/1 --jq '.{LATIN}'", f"gh api -X GET search/issues -f q='{COMPANY}'",
                        "git push origin --delete old"):
            with self.subTest(command=command.split()[0]):
                self.assertPasses(self.bash(command))


class ShellTest(Base):
    def test_commands_after_shell_syntax_are_seen(self):
        self.commit(COMPANY)
        for before in ("cat <<< foo", "echo $((1<<3))", "cat <<EOF\nEOF", "cat <<'EOF' > /dev/null\nit's\nEOF", "# don't"):
            with self.subTest(before=before):
                self.assertStops(self.bash(f"{before}\ngit push"))
        self.assertStops(self.bash("(git push)"))
        self.assertStops(self.bash(f"(cd {self.tmp} && ls); git push"))
        self.assertStops(self.bash(f"(cd {self.tmp}) && (git push)"))
        self.assertNotInspected(self.bash(f"(cd {self.tmp} && git push)"))
        self.assertStops(self.bash("if true; then git push; fi"))
        self.assertNotInspected(self.bash("for d in a b; do cd \"$d\" && git push; done"))
        self.assertNotInspected(self.bash(f"if true; then cd {self.tmp}; git push; fi"))
        self.assertStops(self.bash("bash <<'EOF'\ngit push\nEOF"))

    def test_common_forms_are_not_stopped(self):
        (self.repo / "sub").mkdir()
        for command in ('git push > /tmp/p.log 2>&1; cat /tmp/p.log', "cat *.log 2>/dev/null; git push",
                        'cd "$(git rev-parse --show-toplevel)" && git push', "cd $(git rev-parse --show-toplevel); git push",
                        "cd sub && ls && cd - && git push", "git push 2>&1 | tail -3",
                        "git commit --allow-empty -m \"$(cat <<'EOF'\n件名\n\nit's `x`\nEOF\n)\""):
            with self.subTest(command=command):
                self.assertPasses(self.bash(command))
        self.assertNotInspected(self.bash('cd "$(mktemp -d)" && git push'))


class FailureTest(Base):
    def test_git_failure_stops(self):
        self.assertNotInspected(self.bash(f"cd {self.tmp} && git push"))
        self.assertNotInspected(self.bash("git -C /nowhere push"))

    def test_missing_python_is_not_silent(self):
        bin_dir = self.tmp / "bin"
        bin_dir.mkdir()
        for name in ("cat", "dirname", "ls", "sh"):
            os.symlink(next(p for p in (Path("/bin") / name, Path("/usr/bin") / name) if p.exists()), bin_dir / name)
        self.env["PATH"] = str(bin_dir)

        def push(command):
            return subprocess.run([str(bin_dir / "sh"), str(HOOK)], env=self.env, capture_output=True, text=True,
                                  input=json.dumps({"tool_name": "Bash", "tool_input": {"command": command}}))
        p = push("git push")
        self.assertEqual(p.returncode, 2)
        self.assertIn("検査を動かせなかった", p.stderr)
        self.assertEqual(push("ls").returncode, 0)
        del self.env["FACTORY_DENYLIST_B64"]
        loop = self.tmp / "loop"
        loop.symlink_to(loop)
        missing, self.env["SHIKI_PRIVATE_TERMS_FILE"] = self.env["SHIKI_PRIVATE_TERMS_FILE"], str(loop / "terms.txt")
        self.assertEqual(push("git push").returncode, 2)
        gone = self.tmp / "gone"
        gone.symlink_to(self.tmp / "removed")
        for path in (gone, gone / "terms.txt"):
            self.env["SHIKI_PRIVATE_TERMS_FILE"] = str(path)
            self.assertEqual(push("git push").returncode, 2)
        self.env["SHIKI_PRIVATE_TERMS_FILE"] = missing
        p = push("git push")
        self.assertEqual(p.returncode, 0)
        self.assertIn(NOT_CHECKED, json.loads(p.stdout)["systemMessage"])

    def test_broken_hook_input_stops(self):
        p = self.run_script("hook", stdin="{ホシゾラ")
        self.assertNotInspected(p)

    def test_unrelated_commands_are_fast(self):
        best = min(self.elapsed("ls -la") for _ in range(5))
        self.assertLess(best, 0.2)

    def elapsed(self, command):
        start = time.monotonic()
        self.assertPasses(self.bash(command))
        return time.monotonic() - start

    def test_settings_call_the_hook(self):
        settings = json.loads((ROOT / ".claude/settings.json").read_text())
        entry = settings["hooks"]["PreToolUse"][0]
        self.assertIn("/.claude/hooks/private-terms.sh", entry["hooks"][0]["command"])
        for tool in ("Bash", "mcp__github__create_pull_request", "mcp__plugin_x_GitHub__create_branch"):
            self.assertRegex(tool, entry["matcher"])
        self.assertNotRegex("Read", entry["matcher"])
        self.assertTrue(os.access(HOOK, os.X_OK))


if __name__ == "__main__":
    unittest.main()
