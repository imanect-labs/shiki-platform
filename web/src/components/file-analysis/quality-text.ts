/// 解析品質の信号を、文書の持ち主が読める言葉にする（#44）。
///
/// 信号の語彙はサーバの `QualitySignal`（OpenAPI 生成）が正。`Record` で網羅させるので、
/// 語彙が増えたら型検査で気づける。根拠の数値は保存された品質の値から作り、無ければ文だけ出す。
import type { DocChunk, QualitySignal, VersionQuality } from "@/lib/storage";

export type SignalText = { title: string; detail: string };

const pct = (ratio: number) => `${Math.round(ratio * 100)}%`;

const SIGNAL_TEXT: Record<QualitySignal, (m: VersionQuality | null) => SignalText> = {
  table_structure_lost: (m) => {
    const p = m?.parse;
    return {
      title: "表の構造が失われた可能性があります",
      detail:
        (p && p.table_count > 0
          ? `${p.table_count} 個の表のうち ${p.tables_without_cells} 個で、セルを読み取れませんでした。`
          : "セルを読み取れなかった表があります。") +
        "表の中身を尋ねる質問に、正しく答えられないことがあります。",
    };
  },
  no_text_pages: (m) => {
    const p = m?.parse;
    return {
      title: "文字を取り出せないページがあります",
      detail:
        (p && p.page_count > 0
          ? `${p.page_count} ページのうち ${p.page_count - p.pages_with_text} ページで文字が取れませんでした。`
          : "文字が取れなかったページがあります。") +
        "画像だけのページやスキャンの読み取りに失敗したページは、検索に入りません。",
    };
  },
  ocr_heavy: (m) => ({
    title: "画像から文字を読み取ったページが多い文書です",
    detail:
      (m?.parse ? `${pct(m.parse.ocr_page_ratio)} のページを画像から読み取りました（OCR）。` : "") +
      "読み違いが混ざっていることがあります。",
  }),
  no_headings: () => ({
    title: "見出しが見つかりませんでした",
    detail: "区切りに見出しの文脈が付かないため、検索で該当する箇所を絞り込みにくくなります。",
  }),
  short_chunks: (m) => ({
    title: "細かく切れすぎた区切りが多い文書です",
    detail:
      (m ? `区切りの ${pct(m.chunks.short_ratio)} が極端に短くなっています。` : "") +
      "段落や表が途中で切れている可能性があります。",
  }),
  long_chunks: (m) => ({
    title: "長すぎる区切りがあります",
    detail:
      (m && m.chunks.long_threshold > 0
        ? `区切りの ${pct(m.chunks.long_ratio)} が ${m.chunks.long_threshold.toLocaleString()} 文字を超えています。`
        : "") + "長い区切りは、質問と関係のない部分まで一緒に引かれやすくなります。",
  }),
  garbled_text: (m) => ({
    title: "文字化けしている可能性があります",
    detail:
      (m?.parse ? `本文の ${pct(m.parse.replacement_char_ratio)} が読めない文字でした。` : "") +
      "元のファイルの文字コードやフォントの埋め込みを確かめてください。",
  }),
  fallback: () => ({
    title: "通常の方法で解析できませんでした",
    detail: "代わりの簡易な方法で文字だけを取り出しました。表や見出しの構造は失われています。",
  }),
};

export function signalText(signal: QualitySignal, metrics: VersionQuality | null): SignalText {
  return SIGNAL_TEXT[signal](metrics);
}

export const CHUNK_KIND_LABEL: Record<DocChunk["kind"], string> = {
  leaf: "本文",
  table: "表",
  parent: "前後の文脈",
};

/// サーバは本文の文字数を Unicode のスカラー値で数える（JS の length は UTF-16 単位）。
export function scalarLength(s: string): number {
  return Array.from(s).length;
}
