"""差し込みの印 `{{` が残っていないかを、部品とその先の部品（グラフ・SmartArt など）まで見る。"""

from collections.abc import Iterator
from typing import Any

from lxml import etree
from pptx.oxml.ns import qn

# 図形の代替テキスト。
ALT_TEXT = ("descr", "title")
_PARSER = etree.XMLParser(resolve_entities=False, no_network=True)
# ここから先は別に見る（ページ・レイアウト・マスター）か、できたファイルに残らない。
_ELSEWHERE = (
    "slide", "slideLayout", "slideMaster", "notesSlide", "notesMaster", "comments", "tags",
)  # fmt: skip


def has_mark(root: Any) -> bool:
    """文・グラフの値・属性のどこかに `{{` があるか。書式で分かれた文は、段落ごとにつないで見る。"""
    for el in root.iter():
        if not isinstance(el.tag, str):
            continue
        if "{{" in (el.text or "") or any("{{" in value for value in el.attrib.values()):
            return True
        if el.tag == qn("a:p") and "{{" in "".join(t.text or "" for t in el.iter(qn("a:t"))):
            return True
    return False


def root_of(part: Any) -> Any | None:
    """部品の XML の根。XML でなければ None。"""
    element = getattr(part, "_element", None)
    if element is not None:
        return element
    if not part.content_type.lower().endswith("xml"):
        return None
    try:
        return etree.fromstring(part.blob, _PARSER)
    except etree.XMLSyntaxError:
        return None


def related(part: Any) -> Iterator[Any]:
    """この部品が使う、グラフや SmartArt などの部品（その先も含む）。"""
    seen, queue = {part}, [part]
    while queue:
        for rel in queue.pop().rels.values():
            if rel.is_external or rel.reltype.rpartition("/")[2] in _ELSEWHERE:
                continue
            if rel.target_part not in seen:
                seen.add(rel.target_part)
                queue.append(rel.target_part)
                yield rel.target_part


def marked_shapes(root: Any) -> list[str]:
    """属性（図形の名前・設定）に `{{` がある図形の名前。図形の中でなければ空文字。

    代替テキストは、できたファイルから消すので数えない（`clean._clean_part`）。
    """
    found = []
    for el in root.iter():
        if not isinstance(el.tag, str):
            continue
        gone = ALT_TEXT if el.tag == qn("p:cNvPr") else ()
        if any("{{" in value and name not in gone for name, value in el.attrib.items()):
            name = _shape_name(el)
            if name not in found:
                found.append(name)
    return found


def _shape_name(el: Any) -> str:
    for owner in (el, *el.iterancestors()):
        props = owner if owner.tag == qn("p:cNvPr") else owner.find(f"*/{qn('p:cNvPr')}")
        if props is not None:
            return props.get("name") or ""
    return ""


class Marks:
    """`{{` を探した結果を部品ごとに覚える（同じレイアウトのグラフを、ページごとに調べ直さない）。

    1 回の要求の中で、まだ書き換えていない部品にだけ使う。書き換えた後は `left_in` で読み直す。
    """

    def __init__(self) -> None:
        self._own: dict[Any, bool] = {}
        self._related: dict[Any, bool] = {}
        self._shapes: dict[Any, list[str]] = {}

    def own(self, part: Any) -> bool:
        if part not in self._own:
            root = root_of(part)
            self._own[part] = root is not None and has_mark(root)
        return self._own[part]

    def related(self, part: Any) -> bool:
        if part not in self._related:
            self._related[part] = any(map(self.own, related(part)))
        return self._related[part]

    def shapes(self, part: Any) -> list[str]:
        if part not in self._shapes:
            self._shapes[part] = marked_shapes(root_of(part))
        return self._shapes[part]


def left_in(package: Any) -> bool:
    """できたファイルのどこかに `{{` が残っているか。"""
    return any(
        root is not None and has_mark(root) for root in map(root_of, package.iter_parts())
    )
