/// 数字の前に付く接頭語（第 4 四半期・約 2.4 億円・計 5 件・全 4 地域・毎 10 日・各 3 名・同 3.0% 増・対 2 社・年 800 万円・
/// 毎月 120 件・週 2 回）と続く数字、括弧で囲んだ番号の並び（(1)(2)）、年月日の日付（2027 年 4 月 1 日・3 月 31 日・
/// 2027 年 1 月末）を行末で分けない。
///
/// 本文の折り返しは文節の区切り（`word-break: auto-phrase`）に任せているが、Chrome は漢字・かなと数字のあいだを常に
/// 区切れるとみなし、「〜が第｜4四半期へ」「合計で約｜2.4億円」と接頭語だけを行末に残す。日付も「2027年4月｜1日」
/// 「3月｜31日」「2027年｜1月末」と年・月・日のあいだで分ける。単語結合子（U+2060）を挟むと
/// 区切りは止まるが、和文と数字のあいだの空き（`text-autospace`）も消え、ほかの数字と字間がそろわなくなる。そこで
/// 接頭語と数字を `white-space: nowrap` の span（`NOBR_CLASS`）で包む。
///
/// 1 つの文字ノードは、包んだ後もクラスの無い span 1 つに収める（親から見た子の数を変えない。flex や grid の容器の
/// 直下の文字を「第4」と続きの 2 つのアイテムに分けると、あいだに gap が入る）。SVG の中の文字は折り返さないうえ、
/// span を置くとパーサが SVG を閉じてしまうので包まない。
///
/// 閲覧・発表・サムネイル・印刷の表示用の HTML にだけ入れ、保存する HTML には入れない（編集キャンバスは GrapesJS の
/// 部品として保存されてしまうので入れない）。
export const NOBR_CLASS = "slide-nobr";
/// 日付を包む span のクラス。日付は 11 字までと長く、`white-space: nowrap` では狭い表のセルからはみ出して隣のセルに
/// 重なるので、`word-break: keep-all` で塊の中の区切りだけを止める（収まらない幅では `overflow-wrap: anywhere` で折れる）。
export const DATE_CLASS = "slide-date";

/// 「第」はいつも接頭語。ほかの字は熟語の後ろの字にもなる（合計・契約・安全・反対・共同・各々）ので、前が漢字でないとき
/// だけ接頭語とみなす（「合計2.4億円」の「計2.4」を包むと、「合｜計2.4億円」と熟語の途中で割れる）。
/// 期間の語（年 800 万円・年間・月額・毎月 120 件・週 2 回）も、前が漢字・数字・空白・「か月」の「か」などでないときだけ
/// 接頭語とみなす（「前年800」「2026年4月」「3か月2回」の「年」「月」は熟語や日付の一部）。前の字は同じ文字ノードの中しか
/// 見ないので、「<b>2026</b>年4月」のように数字を別の要素に入れた日付は包む（「第」「約」なども同じ）。
const PERIOD = "年間|月間|年額|月額|日額|年率|毎年|毎月|毎週|毎日|年|月|週";
const PREFIX_WORD = String.raw`(?:第|(?<![\p{Script=Han}々〆])[約計全毎各同対]|(?<![\p{Script=Han}々〆0-9０-９\sかカヶケヵ])(?:${PERIOD}))`;
const PREFIX = String.raw`${PREFIX_WORD}[0-9０-９]`;
/// 括弧で囲んだ番号の並び（対策(1)(2)の予算）。番号と番号のあいだで行が分かれ、「(1)」だけが行末に残った。3 つまでにする
/// （4 つ以上を 1 つの塊にすると、狭い表のセルや箱からはみ出す）。
const NUMBER_RUN = String.raw`(?<![)）])(?:[(（][0-9０-９]{1,2}[)）]){2,3}(?![(（][0-9０-９])`;
/// 年月日の日付。年と月（2027年4月）、月と日（4月1日・3月31日・1月末）の組を 1 つの塊にする。年だけ・月だけは包まない
/// （「2027年」「4月」は Chrome も途中で分けない）。前に数字が続く所は日付とみなさない（「12345年4月」）。
/// 接頭語が付いた日付（毎年4月1日・同4月1日）は、接頭語ごと 1 つの日付の塊にする（接頭語の規則が先に「毎年4」だけを取り、
/// 「月｜1日」と分かれた）。
const DIGIT = "[0-9０-９]";
const DATE = String.raw`(?<!${DIGIT})(?:${DIGIT}{1,4}年${DIGIT}{1,2}月(?:${DIGIT}{1,2}日|末)?|${DIGIT}{1,2}月(?:${DIGIT}{1,2}日|末))`;
const DATE_ONLY = new RegExp(`${DATE}$`, "u");
const PREFIX_NUMBER = new RegExp(`(?:${PREFIX_WORD})?${DATE}|${PREFIX}[0-9０-９.,．，]*|${NUMBER_RUN}`, "gu");
/// 包む文字があるか（`g` の無い版。`g` 付きで test すると lastIndex が進み、後の matchAll が途中から探す）。
const HAS_PREFIX_NUMBER = new RegExp(`${DATE}|${PREFIX}|${NUMBER_RUN}`, "u");

const XHTML = "http://www.w3.org/1999/xhtml";

/// サニタイズ済みのスライド HTML の文字の中で、接頭語と数字を `span.slide-nobr` で包む。
export function keepNumberPrefixes(html: string, doc: Document | undefined = globalThis.document): string {
  if (!doc) return html;
  if (!HAS_PREFIX_NUMBER.test(html)) return html;
  const tpl = doc.createElement("template");
  tpl.innerHTML = html;
  const walker = doc.createTreeWalker(tpl.content, NodeFilter.SHOW_TEXT);
  const texts: Text[] = [];
  for (let node = walker.nextNode(); node; node = walker.nextNode()) texts.push(node as Text);
  for (const text of texts) {
    if (text.parentElement?.namespaceURI !== XHTML) continue;
    const value = text.data;
    const matches = [...value.matchAll(PREFIX_NUMBER)];
    if (matches.length === 0) continue;
    const wrap = doc.createElement("span");
    let at = 0;
    for (const m of matches) {
      const start = m.index ?? 0;
      if (start > at) wrap.append(value.slice(at, start));
      const span = doc.createElement("span");
      span.className = DATE_ONLY.test(m[0]) ? DATE_CLASS : NOBR_CLASS;
      span.textContent = m[0];
      wrap.append(span);
      at = start + m[0].length;
    }
    if (at < value.length) wrap.append(value.slice(at));
    text.replaceWith(wrap);
  }
  return tpl.innerHTML;
}
