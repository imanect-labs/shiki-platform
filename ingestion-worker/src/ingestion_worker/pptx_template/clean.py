"""できたファイルから、見本の残り（使わないページ・ノート・縮小画像・作成者の名前など）を落とす。"""

import datetime
from typing import Any

from pptx.oxml.ns import qn

_PRESENTATION_ELEMENTS = (
    "p:notesMasterIdLst",
    "p:handoutMasterIdLst",
    "p:custShowLst",
    "p:custDataLst",
    "p:smartTags",
    "p:modifyVerifier",
    # セクションの一覧など。消したページの番号が残ると、PowerPoint が修復を求める。
    "p:extLst",
)
_KEPT_PRESENTATION_RELS = ("slide", "slideMaster", "theme", "tableStyles", "font")
_DROPPED_SLIDE_RELS = ("notesSlide", "comments", "comment", "tags", "customXml", "slideUpdateInfo")


def _kind(rel: Any) -> str:
    return rel.reltype.rstrip("/").rpartition("/")[2]


def _drop(rels: Any, unwanted: Any) -> None:
    for rid in [rid for rid, rel in rels.items() if unwanted(rel)]:
        rels.pop(rid)


def keep_only(prs: Any, slide: Any) -> None:
    """`slide` のページだけにし、見本の作り手の情報を消す。"""
    root = prs.part._element  # noqa: SLF001
    ids = root.find(qn("p:sldIdLst"))
    for item in list(ids):
        rid = item.get(qn("r:id"))
        if prs.part.related_part(rid) is not slide.part:
            ids.remove(item)
            prs.part.rels.pop(rid)
    for tag in _PRESENTATION_ELEMENTS:
        for el in root.findall(qn(tag)):
            root.remove(el)
    _drop(prs.part.rels, lambda rel: _kind(rel) not in _KEPT_PRESENTATION_RELS)
    _clean_slide(slide)

    core = prs.core_properties
    for name in (
        "author", "last_modified_by", "title", "subject", "keywords", "comments", "category",
        "content_status", "identifier", "version",
    ):  # fmt: skip
        setattr(core, name, "")
    core.revision = 1
    core.created = core.modified = datetime.datetime.now(datetime.UTC).replace(tzinfo=None)
    # 残すのは本体と core だけ（縮小画像・会社名やページの題を持つ app.xml・独自の項目は落とす）。
    _drop(
        prs.part.package._rels,  # noqa: SLF001
        lambda rel: _kind(rel) not in ("officeDocument", "core-properties"),
    )


def _clean_slide(slide: Any) -> None:
    root = slide._element  # noqa: SLF001
    root.attrib.pop("show", None)
    for el in list(root.iter(qn("p:custDataLst"))):
        el.getparent().remove(el)
    jumps = {rid for rid, rel in slide.part.rels.items() if _kind(rel) == "slide"}
    for tag in ("a:hlinkClick", "a:hlinkMouseOver", "a:hlinkHover"):
        for el in list(root.iter(qn(tag))):
            action = el.get("action") or ""
            if el.get(qn("r:id")) in jumps or "customshow" in action:
                el.getparent().remove(el)
    _drop(slide.part.rels, lambda rel: _kind(rel) in (*_DROPPED_SLIDE_RELS, "slide"))


def drop_animation_of(slide: Any, shape_ids: set[int]) -> None:
    """中身を入れ替えた図形に付いた動きを消す（消えた段落を指したまま残さない）。"""
    timing = slide._element.find(qn("p:timing"))  # noqa: SLF001
    if timing is None:
        return
    if any(int(t.get("spid", "0")) in shape_ids for t in timing.iter() if t.get("spid")):
        timing.getparent().remove(timing)
