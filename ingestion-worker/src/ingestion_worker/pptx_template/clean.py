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
_DROPPED_RELS = ("notesSlide", "comments", "comment", "tags", "customXml", "slideUpdateInfo")


_ALTERNATE = "{http://schemas.openxmlformats.org/markup-compatibility/2006}AlternateContent"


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
    slide._element.attrib.pop("show", None)  # noqa: SLF001
    _drop_marked_layouts(prs, slide)
    for master in prs.slide_masters:
        for part in (master.part, *(layout.part for layout in master.slide_layouts)):
            _clean_part(part)
    _clean_part(slide.part)
    drop_unused_links(slide)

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


def _drop_marked_layouts(prs: Any, slide: Any) -> None:
    """このページが使わないレイアウトとマスターのうち、`{{` の残るものを落とす。

    使っているものに `{{` があれば、読むときに見本の誤りとして断っている。使わないものは
    ほかのページ用なので、誤りとはせずに落とす。無いものは、ページを足すときに使えるよう残す。
    """
    used = slide.slide_layout
    for master in list(prs.slide_masters):
        mine = master.part is used.slide_master.part
        whole = not mine and _has_mark(master.part)
        for layout in list(master.slide_layouts):
            if layout.part is not used.part and (whole or _has_mark(layout.part)):
                master.slide_layouts.remove(layout)
        if not mine and len(master.slide_layouts) == 0:
            for item in list(prs.part._element.find(qn("p:sldMasterIdLst"))):  # noqa: SLF001
                rid = item.get(qn("r:id"))
                if prs.part.related_part(rid) is master.part:
                    item.getparent().remove(item)
                    prs.part.rels.pop(rid)


def _has_mark(part: Any) -> bool:
    root = part._element  # noqa: SLF001
    return (
        any("{{" in "".join(t.text or "" for t in p.iter(qn("a:t"))) for p in root.iter(qn("a:p")))
        or any("{{" in value for el in root.iter() for value in el.attrib.values())
        or any(
            b"{{" in rel.target_part.blob
            for rel in part.rels.values()
            if not rel.is_external and ("diagram" in rel.reltype or _kind(rel) == "chart")
        )
    )


def _clean_part(part: Any) -> None:
    """ページ・レイアウト・マスターから、ほかのページへの参照と付随する情報を落とす。"""
    root = part._element  # noqa: SLF001
    for props in root.iter(qn("p:cNvPr")):
        for name in ("descr", "title"):
            if "{{" in props.get(name, ""):
                del props.attrib[name]
    for el in list(root.iter(qn("p:custDataLst"))):
        el.getparent().remove(el)
    jumps = {rid for rid, rel in part.rels.items() if _kind(rel) == "slide"}
    for tag in ("a:hlinkClick", "a:hlinkMouseOver", "a:hlinkHover"):
        for el in list(root.iter(qn(tag))):
            action = el.get("action") or ""
            if el.get(qn("r:id")) in jumps or "customshow" in action:
                el.getparent().remove(el)
    _drop(part.rels, lambda rel: _kind(rel) in (*_DROPPED_RELS, "slide"))
    # 落とした関係を指す拡張（コメントの印など）が残ると、PowerPoint が修復を求める。
    for ext in list(root.iter(qn("p:ext"), qn("a:ext"))):
        if any(rid not in part.rels for rid in _referenced(ext)):
            ext.getparent().remove(ext)


def _referenced(root: Any) -> set[str]:
    """`r:id` や `r:embed` などで指している関係の番号。"""
    prefix = "{http://schemas.openxmlformats.org/officeDocument/2006/relationships}"
    return {
        value
        for el in root.iter()
        for name, value in el.attrib.items()
        if name.startswith(prefix) and value
    }


def drop_unused_links(slide: Any) -> None:
    """どこからも指されなくなった関係（差し替えた元の絵・外した文字のリンク）を落とす。"""
    used = _referenced(slide._element)  # noqa: SLF001
    rels = slide.part.rels
    for rid in [r for r, rel in rels.items() if r not in used and _kind(rel) != "slideLayout"]:
        rels.pop(rid)


def drop_animation_of(slide: Any, shape_ids: set[int]) -> None:
    """中身を入れ替えた図形に付いた動きを消す（消えた段落を指したまま残さない）。"""
    for timing in list(slide._element.iter(qn("p:timing"))):  # noqa: SLF001
        if not any(int(t.get("spid") or 0) in shape_ids for t in timing.iter() if t.get("spid")):
            continue
        # 新しい動きは、古い版向けの写しと一緒に mc:AlternateContent に包まれている。包みごと消す。
        wrapper = next((a for a in timing.iterancestors(_ALTERNATE)), timing)
        if wrapper.getparent() is not None:
            wrapper.getparent().remove(wrapper)
