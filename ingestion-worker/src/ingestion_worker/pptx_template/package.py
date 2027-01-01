"""pptx の zip としての検査。python-pptx に渡す前に、危ないものと扱えないものを断る。"""

import io
import re
import zipfile
from collections.abc import Callable
from pathlib import PurePosixPath

from lxml import etree

_MAX_ENTRIES = 5000
_MAX_TOTAL_BYTES = 200 * 1024 * 1024
_MAX_XML_BYTES = 10 * 1024 * 1024
_MAX_TOTAL_XML_BYTES = 40 * 1024 * 1024
# 図形の数の上限（1 ページ・全体）。小さなファイルに図形を詰めて、計算を長引かせる入力を断る。
_MAX_SHAPES = 1000
_MAX_TOTAL_SHAPES = 5000
_REL_NS = "{http://schemas.openxmlformats.org/package/2006/relationships}"
_XML_SUFFIXES = (".xml", ".rels", ".vml", ".svg")
_LINK_SCHEMES = ("http://", "https://", "mailto:")
_MAIN_TYPE = b"application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"


class TemplateError(Exception):
    """見本として受け取れない。`message` は PowerPoint で直す人向けの言葉。"""

    def __init__(self, code: str, message: str) -> None:
        super().__init__(message)
        self.code = code
        self.message = message


def check_package(data: bytes) -> None:
    """見本の pptx を検査する。問題があれば `TemplateError`。"""
    try:
        archive = zipfile.ZipFile(io.BytesIO(data))
        infos = archive.infolist()
    except (zipfile.BadZipFile, ValueError, OSError, NotImplementedError) as exc:
        raise TemplateError(
            "not_pptx",
            "PowerPoint のファイル（.pptx）として開けません。"
            "パスワードを付けている場合は外し、.pptx で保存し直してください。",
        ) from exc
    with archive:
        _check_entries(infos)
        try:
            is_xml = _check_content_types(archive)
            total_bytes = total_shapes = 0
            for info in infos:
                size, shapes = _check_part(archive, info, is_xml)
                total_bytes, total_shapes = total_bytes + size, total_shapes + shapes
                if total_bytes > _MAX_TOTAL_XML_BYTES or total_shapes > _MAX_TOTAL_SHAPES:
                    raise _too_many()
        except (zipfile.BadZipFile, KeyError, OSError, NotImplementedError, EOFError) as exc:
            raise TemplateError(
                "broken", "ファイルが壊れています。PowerPoint で開いて保存し直してください。"
            ) from exc
        except (RuntimeError, etree.XMLSyntaxError) as exc:
            raise TemplateError(
                "broken", "ファイルの中身を読めません。PowerPoint で開いて保存し直してください。"
            ) from exc


def _too_many() -> TemplateError:
    return TemplateError(
        "too_large", "図形の数か文字の量が多すぎます。使わないページと図形を減らしてください。"
    )


def _embedded() -> TemplateError:
    return TemplateError(
        "embedded",
        "別のファイル（Excel のグラフの元データなど）や部品が埋め込まれています。"
        "グラフや表は「図として貼り付け」に替えてください。",
    )


def _check_entries(infos: list[zipfile.ZipInfo]) -> None:
    names = [i.filename.lower() for i in infos]
    if len(names) > _MAX_ENTRIES or sum(i.file_size for i in infos) > _MAX_TOTAL_BYTES:
        raise TemplateError(
            "too_large",
            "ファイルの中身が大きすぎます。使わないページや大きな画像を減らしてください。",
        )
    if len(set(names)) != len(names):
        raise TemplateError(
            "broken", "ファイルの中身が重複しています。PowerPoint で開いて保存し直してください。"
        )
    for name in names:
        base = PurePosixPath(name).name
        if base.startswith("vbaproject") or base.startswith("vbadata"):
            raise TemplateError(
                "macro",
                "マクロが入っています。「PowerPoint プレゼンテーション（.pptx）」"
                "で保存し直してください。",
            )
        if "/embeddings/" in f"/{name}" or "/activex/" in f"/{name}":
            raise _embedded()


def _check_content_types(archive: zipfile.ZipFile) -> Callable[[str], bool]:
    """形式を確かめ、「XML として読まれる部品か」を名前から答える関数を返す。"""
    types = _read_xml(archive, archive.getinfo("[Content_Types].xml"))
    if b"macroenabled" in types.lower():
        raise TemplateError(
            "macro",
            "マクロつきの形式です。「PowerPoint プレゼンテーション（.pptx）」"
            "で保存し直してください。",
        )
    if _MAIN_TYPE not in types:
        raise TemplateError(
            "not_pptx",
            "PowerPoint のプレゼンテーション（.pptx）ではありません。"
            ".pptx で保存し直してください。",
        )
    _refuse_dtd(types)
    # XML として読まれるかは、拡張子ではなくここの種類で決まる（拡張子を変えて検査を避けさせない）。
    parser = etree.XMLParser(resolve_entities=False, no_network=True)
    by_name, by_ext = {}, {}
    for el in etree.fromstring(types, parser).iter("{*}Override", "{*}Default"):
        xml = (el.get("ContentType") or "").split(";")[0].strip().lower().endswith("xml")
        if el.get("PartName") is not None:
            by_name[el.get("PartName").lower().lstrip("/")] = xml
        else:
            by_ext[(el.get("Extension") or "").lower()] = xml

    def is_xml(name: str) -> bool:
        ext = name.rpartition(".")[2]
        return name.endswith(_XML_SUFFIXES) or by_name.get(name, False) or by_ext.get(ext, False)

    return is_xml


def _refuse_dtd(blob: bytes) -> None:
    """実体の展開を使う攻撃を、構文解析の前に断る（UTF-16 でも見つける）。"""
    if re.search(rb"<!(DOCTYPE|ENTITY)", blob.replace(b"\0", b""), re.IGNORECASE):
        raise TemplateError("broken", "ファイルに使えない記述（DTD）があります。")


def _read_xml(archive: zipfile.ZipFile, info: zipfile.ZipInfo) -> bytes:
    if info.file_size > _MAX_XML_BYTES:
        raise TemplateError("too_large", "ページの中身が大きすぎます。図形の数を減らしてください。")
    return archive.read(info)


def _check_part(
    archive: zipfile.ZipFile, info: zipfile.ZipInfo, is_xml: Callable[[str], bool]
) -> tuple[int, int]:
    """XML の部品を検査し、大きさと図形の数を返す（XML でなければ 0）。"""
    name = info.filename.lower()
    if not is_xml(name):
        return 0, 0
    blob = _read_xml(archive, info)
    _refuse_dtd(blob)
    if name.endswith(".rels"):
        _check_relationships(blob)
    shapes = len(re.findall(rb"<(?:\w+:)?cNvPr\b", blob))
    if shapes > _MAX_SHAPES:
        raise _too_many()
    return len(blob), shapes


def _check_relationships(blob: bytes) -> None:
    parser = etree.XMLParser(resolve_entities=False, no_network=True)
    for rel in etree.fromstring(blob, parser).iter(f"{_REL_NS}Relationship"):
        if (rel.get("TargetMode") or "").lower() != "external":
            # 置き場所の名前を変えても、つながりの種類で見つける。
            if (rel.get("Type") or "").rpartition("/")[2] in ("package", "oleObject", "control"):
                raise _embedded()
            continue
        # 文字に付けたリンクは、人が押すまで何も読みに行かないので通す。
        is_link = (rel.get("Type") or "").endswith("/hyperlink")
        if is_link and (rel.get("Target") or "").strip().lower().startswith(_LINK_SCHEMES):
            continue
        raise TemplateError(
            "external",
            "ファイルの外にある画像や動画、ほかのファイルを参照しています。"
            "画像は「リンク」ではなく「挿入」で入れ直してください。",
        )
