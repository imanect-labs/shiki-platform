"""差し込みの印 `{{` が残っていないかを、部品とその先の部品（グラフ・SmartArt など）まで見る。"""

from collections.abc import Iterator
from typing import Any

from lxml import etree
from pptx.oxml.ns import qn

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


def related_have_mark(part: Any) -> bool:
    return any(root is not None and has_mark(root) for root in map(root_of, related(part)))


def left_in(package: Any) -> bool:
    """できたファイルのどこかに `{{` が残っているか。"""
    return any(
        root is not None and has_mark(root) for root in map(root_of, package.iter_parts())
    )
