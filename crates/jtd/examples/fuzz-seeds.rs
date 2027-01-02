//! fuzz の見本（`crates/jtd/fuzz/seeds/fuzz_open/`）を作り直す。実在の文書は使わず、すべて合成する。
//!
//! ```bash
//! cargo run -p shiki-jtd --example fuzz-seeds -- crates/jtd/fuzz/seeds/fuzz_open
//! gzip -9nf crates/jtd/fuzz/seeds/fuzz_open/input-limit.jtd
//! ```
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stdout)]

use std::fmt::Write as _;
use std::io::{Cursor, Write as _};
use std::path::PathBuf;

use jtd::{JtdFile, JtdFormat, JtdLimits};

/// 1 ストリームだけを持つ CFB。
fn cfb_with(path: &str, payload: &[u8]) -> Vec<u8> {
    let mut compound = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    compound
        .create_stream(path)
        .unwrap()
        .write_all(payload)
        .unwrap();
    compound.into_inner().into_inner()
}

/// 本文 `text` を持つ `DocumentText`。
fn document_text(text: &str) -> Vec<u8> {
    let mut bytes = b"SsmgV.01".to_vec();
    bytes.extend_from_slice(&0x001f_u16.to_be_bytes());
    bytes.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
    bytes
}

/// `data` を圧縮形式（`-lh5-`）の入れ物に収める。どのバイトも 8 ビットの符号のまま並べる（縮まない）。
fn just_compressed(data: &[u8]) -> Vec<u8> {
    let mut bits = String::new();
    for block in data.chunks(0xffff) {
        // 符号長の表は「256 種のバイトがすべて長さ 8」。距離の表は使わないので 1 種だけ。
        write!(bits, "{:016b}", block.len()).unwrap();
        write!(bits, "{:05b}{:05b}{:09b}{:04b}{:04b}", 0, 8 + 2, 256, 0, 0).unwrap();
        for byte in block {
            write!(bits, "{byte:08b}").unwrap();
        }
    }
    while !bits.len().is_multiple_of(8) {
        bits.push('0');
    }
    let packed: Vec<u8> = bits
        .as_bytes()
        .chunks(8)
        .map(|byte| byte.iter().fold(0, |acc, bit| acc << 1 | (bit - b'0')))
        .collect();

    let mut out = b"\x26\0JustCompressedDocument\0".to_vec();
    out.extend_from_slice(&[22, 0]);
    out.extend_from_slice(b"-lh5-");
    out.extend_from_slice(&u32::try_from(packed.len()).unwrap().to_le_bytes());
    out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
    out.extend_from_slice(&[0, 0, 0, 0, 0x20, 0, 0, 0, 0]);
    out.extend_from_slice(&packed);
    out
}

/// 入力の上限ちょうどの大きさのファイル。
fn at_input_limit() -> Vec<u8> {
    let limit = JtdLimits::DEFAULT.max_input_bytes();
    // CFB はセクタ単位で大きくなる。本文を 1 セクタずつ削り、上限に収まる最大のものを取る。
    let mut chars = limit / 2;
    loop {
        let file = cfb_with("/DocumentText", &document_text(&"あ".repeat(chars)));
        if file.len() <= limit {
            assert_eq!(file.len(), limit, "上限ちょうどの大きさになること");
            return file;
        }
        chars -= 256;
    }
}

fn main() {
    let dir = PathBuf::from(std::env::args().nth(1).expect("書き出し先のディレクトリ"));
    let body = document_text("見出し\n本文の一行目。𠮷 ABC 123\n");
    let mut fragments = body.clone();
    fragments.extend_from_slice(&[0, 0]);
    fragments.extend_from_slice(&document_text("二つ目の断片"));

    for (name, bytes, format) in [
        (
            "document-text.jtd",
            cfb_with("/DocumentText", &body),
            JtdFormat::DocumentText,
        ),
        (
            "compressed.jtd",
            cfb_with(
                "/JSCompDocument",
                &just_compressed(&cfb_with("/DocumentText", &body)),
            ),
            JtdFormat::CompressedDocument,
        ),
        (
            "embedded.jtd",
            cfb_with("/Contents", &fragments),
            JtdFormat::EmbeddedDocumentText,
        ),
        ("input-limit.jtd", at_input_limit(), JtdFormat::DocumentText),
    ] {
        // 狙った経路を通らない見本は置かない。
        let file = JtdFile::open(&bytes).expect("見本は読めること");
        assert_eq!(file.format(), format, "{name}");
        std::fs::write(dir.join(name), &bytes).unwrap();
        println!("{name}: {} bytes", bytes.len());
    }
}
