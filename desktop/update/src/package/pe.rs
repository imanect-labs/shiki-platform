//! Windows のインストーラー（PE）のバージョン情報から `ProductVersion` を読む。
//!
//! NSIS のインストーラーは、Tauri がアプリの版をここに書く。読むだけで、範囲外は読まずに `None` にする。

const RT_VERSION: u32 = 16;
const SUBDIRECTORY: u32 = 0x8000_0000;

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    let bytes = data.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes(bytes.try_into().ok()?))
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

fn usize_at(data: &[u8], at: usize) -> Option<usize> {
    u32_at(data, at).and_then(|value| usize::try_from(value).ok())
}

/// 全部の言語の `ProductVersion` が同じときだけ、その値を返す。
pub(super) fn product_version(file: &[u8]) -> Option<String> {
    let resources = version_resources(file)?;
    let mut found: Option<String> = None;
    for resource in resources {
        let root = Node::read(resource, 0)?;
        if root.key != "VS_VERSION_INFO" {
            return None;
        }
        let info = root
            .children()?
            .into_iter()
            .filter(|node| node.key == "StringFileInfo");
        for table in info.flat_map(|node| node.children().unwrap_or_default()) {
            for string in table.children()? {
                if string.key != "ProductVersion" {
                    continue;
                }
                let value = string.text()?;
                if found.as_ref().is_some_and(|first| *first != value) {
                    return None;
                }
                found = Some(value);
            }
        }
    }
    found
}

/// バージョン情報の資源（言語ごと）の中身。
fn version_resources(file: &[u8]) -> Option<Vec<&[u8]>> {
    if file.get(..2)? != b"MZ" {
        return None;
    }
    let pe = usize_at(file, 0x3c)?;
    if file.get(pe..pe.checked_add(4)?)? != b"PE\0\0" {
        return None;
    }
    let sections = usize::from(u16_at(file, pe + 6)?);
    let optional_size = usize::from(u16_at(file, pe + 20)?);
    let optional = pe + 24;
    // 資源の表は、データディレクトリの 3 番目。位置は 32 bit と 64 bit で違う。
    let directories = match u16_at(file, optional)? {
        0x10b => optional + 96,
        0x20b => optional + 112,
        _ => return None,
    };
    let root_rva = usize_at(file, directories + 16)?;
    let table = optional + optional_size;
    let at_rva = |rva: usize, length: usize| -> Option<&[u8]> {
        (0..sections).find_map(|index| {
            let section = table + index * 40;
            let virtual_address = usize_at(file, section + 12)?;
            let raw_size = usize_at(file, section + 16)?;
            let raw = usize_at(file, section + 20)?;
            let inside = rva.checked_sub(virtual_address)?;
            if inside.checked_add(length)? > raw_size {
                return None;
            }
            let start = raw.checked_add(inside)?;
            file.get(start..start.checked_add(length)?)
        })
    };
    // 表の中の位置は、資源の先頭から数える。
    let entries = |directory: usize| -> Option<Vec<(u32, u32)>> {
        let header = at_rva(root_rva.checked_add(directory)?, 16)?;
        let count = usize::from(u16_at(header, 12)?) + usize::from(u16_at(header, 14)?);
        let list = at_rva(root_rva.checked_add(directory)? + 16, count.checked_mul(8)?)?;
        (0..count)
            .map(|index| Some((u32_at(list, index * 8)?, u32_at(list, index * 8 + 4)?)))
            .collect()
    };
    let below = |offset: u32| {
        (offset & SUBDIRECTORY != 0)
            .then(|| usize::try_from(offset & !SUBDIRECTORY).ok())
            .flatten()
    };
    let mut found = Vec::new();
    for (kind, names) in entries(0)? {
        if kind != RT_VERSION {
            continue;
        }
        for (_, languages) in entries(below(names)?)? {
            for (_, data) in entries(below(languages)?)? {
                let entry = at_rva(root_rva.checked_add(usize::try_from(data).ok()?)?, 16)?;
                found.push(at_rva(usize_at(entry, 0)?, usize_at(entry, 4)?)?);
                if found.len() > 64 {
                    return None;
                }
            }
        }
    }
    Some(found)
}

/// `VS_VERSIONINFO` の入れ子の 1 つ。長さ、値の長さ、型、名前、値、子の順に 4 バイト境界で並ぶ。
struct Node<'a> {
    key: String,
    is_text: bool,
    value_length: usize,
    body: &'a [u8],
    /// 全体の長さ。次の兄弟を探すのに使う。
    length: usize,
    /// `body` の始まりの、節の先頭からの位置。
    header: usize,
}

const fn aligned(at: usize) -> usize {
    (at + 3) & !3
}

impl<'a> Node<'a> {
    fn read(data: &'a [u8], at: usize) -> Option<Self> {
        let length = usize::from(u16_at(data, at)?);
        let node = data.get(at..at.checked_add(length)?)?;
        let value_length = usize::from(u16_at(node, 2)?);
        let is_text = u16_at(node, 4)? == 1;
        let mut end = 6;
        let mut key = Vec::new();
        loop {
            let unit = u16_at(node, end)?;
            end += 2;
            if unit == 0 {
                break;
            }
            key.push(unit);
        }
        let header = aligned(end).min(length);
        Some(Self {
            key: String::from_utf16(&key).ok()?,
            is_text,
            value_length,
            body: node.get(header..)?,
            length,
            header,
        })
    }

    /// 文字列の値。長さは文字数で書かれる。
    fn text(&self) -> Option<String> {
        let units: Vec<u16> = (0..self.value_length)
            .map(|index| u16_at(self.body, index * 2))
            .collect::<Option<_>>()?;
        let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
        String::from_utf16(units.get(..end)?).ok()
    }

    fn children(&self) -> Option<Vec<Node<'a>>> {
        let value_bytes = self.value_length * if self.is_text { 2 } else { 1 };
        let mut at = aligned(self.header + value_bytes) - self.header;
        let mut children = Vec::new();
        while at + 6 <= self.body.len() {
            let child = Node::read(self.body, at)?;
            if child.length < 6 {
                return None;
            }
            at = aligned(self.header + at + child.length) - self.header;
            children.push(child);
        }
        Some(children)
    }
}
