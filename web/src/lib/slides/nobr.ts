/// 数字の前に付く接頭語（第 4 四半期・約 2.4 億円・計 5 件・全 4 地域・毎 10 日・各 3 名・同 3.0% 増・対 2 社・年 800 万円・
/// 毎月 120 件・週 2 回）と続く数字、括弧で囲んだ番号の並び（(1)(2)）、年月日の日付（2027 年 4 月 1 日・3 月 31 日・
/// 2027 年 1 月末）、「〜」でつないだ数の範囲（2027 年 4〜9 月・10〜20%・4 月〜9 月）、万・億と数字の混ざる数（2 万 9,400 件）、
/// 指標の名前と続く数（入力率 85%・合計 2.4 億円）、ハイフンでつないだ番号（0120-118-552・KT-3080）を行末で分けない。かな 1 字と
/// 句読点（2 回にし、）だけで行を始めさせない。複合の助詞（として・に向けた）と、中黒でつないだ短い語の並び（関東・関西）も
/// 途中で行を分けない。
///
/// 本文の折り返しは文節の区切り（`word-break: auto-phrase`）に任せているが、Chrome は漢字・かなと数字のあいだを常に
/// 区切れるとみなし、「〜が第｜4四半期へ」「合計で約｜2.4億円」と接頭語だけを行末に残す。日付も「2027年4月｜1日」
/// 「3月｜31日」「2027年｜1月末」と年・月・日のあいだで分ける。単語結合子（U+2060）を挟むと
/// 区切りは止まるが、和文と数字のあいだの空き（`text-autospace`）も消え、ほかの数字と字間がそろわなくなる。そこで
/// 接頭語と数字を `white-space: nowrap` の span（`NOBR_CLASS`）で包む。
///
/// 1 つの文字ノードは、包んだ後もクラスの無い span 1 つに収める（親から見た子の数を変えない。flex や grid の容器の
/// 直下の文字を「第4」と続きの 2 つのアイテムに分けると、あいだに gap が入る）。ただし文の箱の直下の文字の頭の開き括弧は
/// span の前に文字のまま出す（`replaceWithWrap`。要素の数は変わらない）。div・section の直下で要素と並ぶ文字は
/// 包まない（span が要素の子になり、`.card > :last-child` のような子の順を見る規則の当たり方が変わる）。SVG の中の文字は折り返さないうえ、
/// span を置くとパーサが SVG を閉じてしまうので包まない。
///
/// 閲覧・発表・サムネイル・印刷の表示用の HTML にだけ入れ、保存する HTML には入れない（編集キャンバスは GrapesJS の
/// 部品として保存されてしまうので入れない）。
export const NOBR_CLASS = "slide-nobr";
/// 日付・数の範囲・万と数字の混ざる数・指標の名前と続く数を包む span のクラス。日付は 11 字までと長く、`white-space: nowrap` では狭い表のセルからはみ出して隣の
/// セルに重なるので、`word-break: keep-all` で塊の中の区切りだけを止める（収まらない幅では `overflow-wrap: anywhere` で
/// 折れる）。
export const DATE_CLASS = "slide-date";
/// 漢字の語（部門・方法・拠点・後始末）を包む span のクラス。Chrome の文節の区切りは、漢字 2〜3 字の語の途中にも切れ目を
/// 置くことがあり（「部｜門間の」「設置方｜法を」「全拠｜点展開」）、実 LLM のデッキ 319 本で 25 か所あった。語の区切りは
/// `Intl.Segmenter`（ICU の辞書）で求め、2〜4 字の漢字の語を `word-break: keep-all` の span に入れて、語の中の区切りだけを
/// 止める（区切りは語の前後に移る）。単語結合子（U+2060）は、閲覧の面の文字が保存する文字と変わるので使わない。収まらない
/// 幅では `overflow-wrap: anywhere` で語の中でも折れる。
export const WORD_CLASS = "slide-word";
/// かな 1 字と句読点の塊（2回にし、）の span のクラス。`NOBR_CLASS` と同じく `white-space: nowrap` で組む（クラスを分けるのは、
/// 文の終わりの「す。」など、ほとんどの文に入るため）。
export const KANA_CLASS = "slide-kana";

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
/// 「〜」「～」でつないだ短い数の範囲（2027年4〜9月・10〜20%・1.5〜2.0億円・500万〜1,000万円・4月〜9月）。Chrome は「〜」の
/// 後ろで（「2027年4〜｜9月」）、全角の「～」では前で（「10｜～20%」）行を分け、`keep-all` でもこの区切りは止まらない。そこで
/// 範囲を日付と同じ塊（keep-all）にし、記号の前の 1 字・記号・後ろの数の 1 字目だけを `nowrap` の span に入れる（後ろの数
/// まるごとを nowrap にすると、桁の多い数が狭い表のセルからはみ出した）。
/// 右側が年を持つ範囲や日まである範囲（2027年4月〜2028年3月・4月〜9月30日）は包まない（塊が長くなり、収まらない幅で
/// 日付や数の途中で折れた。こうした範囲は記号の後ろで分かれても読める）。右側の後ろに数字や「:」が続く所（9:00〜17:00）、
/// 片側だけの範囲（4月〜）も包まない。月末まである範囲（4月〜9月末）は「末」まで塊にする（「月」で切ると、日付として
/// 包んでいた「9月末」が「月｜末」で分かれうる）。
const NUM = String.raw`${DIGIT}+(?:[,，]${DIGIT}{3})*(?:[.．]${DIGIT}+)?`;
const TILDE = "[〜～]";
/// 万・億・兆と数字が混ざる数（2万9,400件・3億4,560万円・1,234万5,678円・1億2千万円）。Chrome は「万」と後ろの数字のあいだで
/// 行を分け（「2万｜9,400件」）、1 つの数が 2 行に割れる。日付と同じ塊（keep-all）にする。「万」の後ろに数字が続くときだけ取る
/// （「2万件」は分かれない）。後ろに数字・桁区切り・小数点が続く崩れた数（2万9,4000件）は取らない。範囲の両側にもなる
/// （2万9,400〜3万件・1万2,000〜1万5,000円）。
const PLACE = String.raw`(?:${DIGIT}{1,3}[,，]${DIGIT}{3}|${DIGIT}{1,4})(?:[.．]${DIGIT}+)?千?`;
const MIXED_NUM = String.raw`(?:${DIGIT}{1,3}[,，]${DIGIT}{3}|${DIGIT}{1,4})(?:[兆億万]${PLACE})+(?![0-9０-９,，.．])`;
const NUM_OR_MIXED = `(?:${MIXED_NUM}|${NUM})`;
/// 数の後ろの単位は、よく使う助数詞・単位に限る（漢字をどれでも取ると「第4〜5四半期」の「四」まで取り、語の途中で塊が切れる）。
const COUNTER = "[円件名人社台回個本枚点倍行]";
const UNIT = `(?:[万億兆]${COUNTER}?|${COUNTER}|[代割]|時間|か月|ヶ月|カ月|月末|[年月日週時分秒%％])`;
const UNIT_START = "[万億兆円件名人社台回個本枚点倍行代割時かヶカ年月日週分秒%％]";
/// 数の後ろの「以上・以下・未満・超・前後・程度・相当」（開封率5%未満・目標10%以下・3年以上・約10%以上・購入費1.08億円相当）。Chrome は単位と後ろの漢字の
/// あいだを区切れるとみなし、「開封率5%｜未満」と数の条件の後ろ半分だけを次の行に送る（読み手は行末で「5%」と読んでしまう）。
/// 数の最後の 1 字・単位・この語を `nowrap` の塊にする（数まるごとではないので、桁の多い数でも塊は短い）。前に名前・接頭語の
/// 付く数や範囲は全体を keep-all の塊にし、その中でこの部分だけを `nowrap` にする（狭い箱では数の途中で折れられる。指標の名前の
/// 付く数は数の始めから `nowrap` にし、名前と数のあいだで折れる。`QUAL_END`）。「超」は
/// 後ろに「過・え・ー・し・す」や漢字・カタカナが続く所（10%超過・3年超え・10倍超高速）を取らない（「超」が後ろの語の頭）。
/// 「相当」は後ろに漢字・カタカナが続く所（100件相当数・1億円相当額）を取らない（「相当」が後ろの語の頭）。
/// 単位は数の単位のほか、期間（3週間・5日間・3ヵ月）・年齢（18歳）・英字 3 字まで（3GB・5pt）とポイントを取る。
const QUAL = String.raw`(?:以上|以下|未満|超(?![過えーしす\p{Script=Han}\p{Script=Katakana}々〆])|前後|程度|相当(?![\p{Script=Han}\p{Script=Katakana}々〆]))`;
const QUAL_UNIT = String.raw`(?:[かヶカヵケ]月間?|[年日週]間|時間|歳|ポイント|[A-Za-zＡ-Ｚａ-ｚ]{1,3}|${UNIT})`;
const QUAL_SUFFIX = `(?:${QUAL_UNIT}?${QUAL})`;
const QUAL_TAIL = `${DIGIT}${QUAL_SUFFIX}`;
/// この語の直後の読点・句点（開封率5%未満。・購入費1.08億円相当、）。指標の塊の外に残すと、塊がちょうど行に収まる幅では非常用の
/// 折り返しが句点の前で行を分け、行を「。」で始めた（購入費1.08億円相当｜。）。数の始めから `nowrap` にする指標の塊（`QUAL_END`）
/// では、塊と `nowrap` の span に含めて、句読点だけで行を始めさせない（名前と数のあいだで折れる）。数の最後の 1 字から `nowrap`
/// にする塊（名前の無い数・範囲・長い数）には含めない（含めると、その幅で数の途中で折れる）。
const QUAL_PUNCT = String.raw`(?<=${QUAL})[、。，．]`;
const NOT_AFTER = "(?![0-9０-９:：])";
const RANGE = String.raw`(?<![0-9０-９.,．，:：])(?:${DIGIT}{1,4}年)?${NUM_OR_MIXED}${UNIT}?${TILDE}${NUM_OR_MIXED}(?:${UNIT}|(?!${UNIT_START}))${NOT_AFTER}`;
const RANGE_JOINT = new RegExp(`.${TILDE}${DIGIT}`, "u");
const MIXED = String.raw`(?<![0-9０-９.,．，])${MIXED_NUM}[兆億万]?${COUNTER}?`;
/// ハイフンでつないだ番号（電話番号 0120-118-552・型番 KT-3080・郵便番号 100-0001）。Chrome はハイフンの後ろを区切れるとみなし、
/// 「0120-｜118-552」と番号を 2 行に分ける。先頭は数字か英字の 4 字まで、ハイフンの後ろは数字の 4 字までを 2 つまで（長くても
/// 14 字。nowrap の塊は折れないので、狭い箱からはみ出さない長さに限る）。前後に数字・英字・ハイフンが続く所（長い英数字の
/// 列の途中）は取らない。
const HYPHEN = "[-‐−－]";
const HYPHEN_EDGE = "[0-9０-９A-Za-zＡ-Ｚａ-ｚ\\-‐−－]";
const HYPHEN_DIGITS = String.raw`${DIGIT}{1,4}(?:${HYPHEN}${DIGIT}{1,4}){1,2}(?!${HYPHEN_EDGE})`;
const HYPHEN_NUM = String.raw`(?<!${HYPHEN_EDGE})(?:${DIGIT}{1,4}|[A-Za-zＡ-Ｚａ-ｚ]{1,4})(?:${HYPHEN}${DIGIT}{1,4}){1,2}(?!${HYPHEN_EDGE})`;
/// 指標の塊（電話0120-118-552）の中の番号。塊は keep-all でハイフンの後ろの区切りは止まらないので、番号を nowrap の span に入れる。
const HYPHEN_RUN = new RegExp(HYPHEN_DIGITS, "u");
/// 指標の名前と続く数（入力率85%・全体受注率22%・合計2.4億円・受注件数1,200件）。Chrome は名前の最後の字と数字のあいだを
/// 区切れるとみなし、「入力率｜85%」と名前だけを行末に残す。最後の字と数字だけを nowrap で包むと、包んだ所の前で「入力｜率85%」と
/// 熟語の途中で割れるので、名前ごと日付と同じ塊（keep-all）にする（区切りは名前の前の助詞・読点の後ろに移る）。
/// 名前は漢字・カタカナの 5 字までで、前が文の始め・空白・句読点・括弧・助詞（に・は・を・で・と・へ・も・や・が・の・ら）の
/// ものに限る。長い名前（コンバージョン率）、前に数字・英字が続く名前（第4四半期売上・KPI達成率）、前に送りがなや助詞でない
/// かなが付く語（見積もり額500万円の「額」・3か月2回の「月」・お客様3名の「客様」）は取らない（塊が長くなって狭い箱で数の
/// 途中で折れる、または語の途中から塊が始まって「見積もり｜額500万円」と割れる）。数の後ろに漢字・カタカナが続く所（午後3時30分・
/// 業界第3位・丸の内1丁目・前年比12%増）、数が % や英字・「〜」・「か月」に続く所（期間4〜9月中・3か月間）も取らない（塊が語や
/// 数の途中で終わる。「第3」は接頭語の規則に任せる。範囲は終わりまで取れれば名前ごと塊にする（期間4〜9月の））。年から始まる日付（期限2027年4月1日）も取らない（日付の規則に
/// 任せる。名前まで足すと塊が長すぎる）。表のセル（td・th）の中では取らない（狭い列で塊が収まらないと、`overflow-wrap: anywhere`
/// で「受注件数1,2｜00件」と数の途中で折れる。包まなければ名前と数のあいだで折れる）。
/// 文字ノードの始めは、同じ段落の前の文字ノードの最後の字で見る（「<b>コンバージョン</b>率3.5%」の「率」は文の始めではない）。
const NAME_CHAR = String.raw`[\p{Script=Han}\p{Script=Katakana}ー々〆]`;
const NAME_BEFORE_CHAR = String.raw`[\s、。，．,.・：:；;（(「『【［\[〔）)」』】］\]〕／/にはをでとへもやがのら]`;
/// 前の文字ノードの最後の字が、名前の前に来てよい字か。
const ENDS_BEFORE_NAME = new RegExp(`${NAME_BEFORE_CHAR}$`, "u");
const metric = (atStart: boolean) =>
  String.raw`(?<=${atStart ? "^|" : ""}${NAME_BEFORE_CHAR})${NAME_CHAR}{1,5}(?!${DATE}|${DIGIT}{1,4}年${DIGIT})(?:(?:${RANGE}|${MIXED})${QUAL_SUFFIX}?|${HYPHEN_DIGITS}|${NUM}(?:${QUAL_SUFFIX}|${UNIT})?)(?![0-9０-９:：.．,，%％〜～A-Za-zＡ-Ｚａ-ｚ]|[かヶカ]月|${NAME_CHAR})`;
const METRIC = metric(true);
/// かな 1 字と読点・句点（2回にし、・24人とし、）。Chrome は「に」「と」と「し」のあいだを文節の区切りとみなし、行を「し、」で
/// 始める。前の 1 字・かな・句読点を `nowrap` の塊にして、かな 1 字と句読点だけで行を始めさせない（区切りは前の字の前に移る）。
/// 前の字が空白・句読点・開き括弧なら包まない（塊にしても行頭のかなは変わらない）。結合文字・絵文字・ZWJ も前の字にしない
/// （1 つの字の途中で span が始まる）。接頭語・番号の並び・日付・範囲の塊の後ろに続くかな 1 字と句読点（第1に、・2027年1月末に、）
/// は、その塊に含める（前の字が先に塊に取られ、「第1｜に、」と分かれた）。指標の名前の塊（keep-all）では、かなの前が % や数字
/// （受注率85%に、）だと keep-all でもあいだで行が分かれるので、前の 1 字とかな・句読点を塊の中で `KANA_CLASS` の span に入れる。
const KANA_TAIL = String.raw`\p{Script=Hiragana}[、。，．]`;
const KANA_PUNCT = String.raw`[^\s、。，．,.(（「『\p{M}\p{Emoji_Modifier}\p{Extended_Pictographic}\u200d]${KANA_TAIL}`;
/// 複合の助詞（として・に対して・に向けた・に基づく）と続く読点・句点。Chrome は「関連と｜して」「配属に｜向けた」「品質に｜
/// 対して」と、助詞の途中を文節の区切りとみなして行を分け、行を「して捉えます。」「向けた不安や…」で始めた。助詞を `nowrap`
/// の塊にすると、区切りは前の語の前（「、｜関連として」）に移る。
const COMPOUND =
  "として|について|に対し[てた]?|に対する|によって|により|において|における|にとって|に関し[てた]?|に関する|にわたって|にわたり|" +
  "に向け[てた]?|に沿って|に沿った|に応じ[てた]|に基づいて|に基づき|に基づく|を通じて|を通して|をもって|に加えて|とともに";
/// 後ろのかな 1 字と句読点（については、・に向ける。）も塊に含める（助詞の最後の字が塊に取られ、かなと句読点だけが残った）。
const COMPOUND_RUN = `(?:${COMPOUND})(?:[、。，．]|${KANA_TAIL})?`;
const COMPOUND_ONLY = new RegExp(`^${COMPOUND_RUN}$`, "u");
/// 中黒でつないだ 2〜3 語（関東・関西、営業・開発・製造）。Chrome は中黒の後ろで「関東・｜関西」と組を分けることがある。
/// 8 字までの並び（関東・関西に、）は全体を 1 つの `nowrap` の塊にする。それより長い並びは、全体を塊にすると狭い箱で非常用の
/// 折り返し（`overflow-wrap: anywhere`）も効かずにはみ出すので、語と後ろの中黒（営業企画・）をそれぞれ塊にし、行は中黒の後ろ
/// でだけ分ける（中黒と続く語「・開発推進」を塊にすると、「営業企画｜・開発推進」と行を中黒で始めた）。
/// 語は漢字・カタカナの 6 字まで、全体は 14 字までにし、前後に漢字・カタカナ・中黒・数字・英字が続く所（語の途中・4 語以上の
/// 並び・指標の名前と数「売上・利益率85%」）は取らない。表のセル（td・th）の中では取らない。後ろのかな 1 字と句読点も含める。
const NAKAGURO_ITEM = String.raw`[\p{Script=Han}\p{Script=Katakana}ー々〆]{1,6}`;
const NAKAGURO_EDGE = String.raw`[\p{Script=Han}\p{Script=Katakana}ー々〆・0-9０-９A-Za-zＡ-Ｚａ-ｚ]`;
const NAKAGURO_BARE = String.raw`(?<!${NAKAGURO_EDGE})${NAKAGURO_ITEM}(?:・${NAKAGURO_ITEM}){1,2}(?!${NAKAGURO_EDGE})`;
const NAKAGURO = `${NAKAGURO_BARE}(?:${KANA_TAIL})?`;
const NAKAGURO_MAX = 14;
const NAKAGURO_WHOLE = 8;
const NAKAGURO_ONLY = new RegExp(`^${NAKAGURO}$`, "u");
const NAKAGURO_TAIL = new RegExp(`${KANA_TAIL}$`, "u");
/// 包まない塊（後ろのかなと句読点を除いて 14 字を超える中黒の並び）。
/// 字数は UTF-16 の単位ではなく字で数える（𠮟・𩸽 は 2 単位）。
const chars = (run: string) => [...run].length;
const tooLong = (run: string) => NAKAGURO_ONLY.test(run) && chars(run.replace(NAKAGURO_TAIL, "")) > NAKAGURO_MAX;
/// 包まない長い並びの後ろのかな 1 字と句読点（製造管理部に、）は、並びの最後の字とともにかな 1 字と句読点の塊にする（並びに
/// 取られて、かなと句読点だけで行を始める規則から漏れた）。返すのは塊の始まりの位置（並びの中の位置）。無ければ null。
/// 並びの最後の字が 2 単位の字（𩸽に、）でも、字の途中で分けない。
const longTail = (run: string) =>
  tooLong(run) && NAKAGURO_TAIL.test(run) ? run.length - [...run].slice(-3).join("").length : null;
/// 包む中黒の並びを塊に分ける（8 字までは全体、それより長ければ語と後ろの中黒ごと）。中黒の並びでなければ null。
const nakaguroPieces = (run: string) =>
  NAKAGURO_ONLY.test(run) ? (chars(run) <= NAKAGURO_WHOLE ? [run] : run.split(/(?<=・)/u)) : null;
const KEEP_ALL = new RegExp(`(?:${DATE}|${RANGE}|${MIXED})${QUAL_SUFFIX}?(?:${KANA_TAIL})?$`, "u");
/// 表のセルでは数の後ろの「以上」などを取らない（狭い列で nowrap の塊がセルからはみ出す）。
const prefixNumber = (name: string, cell = false, qual = cell ? "" : `${QUAL_SUFFIX}?`) =>
  new RegExp(
    `(?:(?:${PREFIX_WORD})?(?:${RANGE}|${DATE}|${MIXED})${qual}|${PREFIX}[0-9０-９.,．，]*${qual}${cell ? "" : `|${QUAL_TAIL}`}|${NUMBER_RUN}${cell ? "" : `|${HYPHEN_NUM}`}${name ? `|(?<metric>${name}(?:${QUAL_PUNCT})?)` : ""})(?:${KANA_TAIL})?|${KANA_PUNCT}|${COMPOUND_RUN}${cell ? "" : `|${NAKAGURO}`}`,
    "gu",
  );
const PREFIX_NUMBER = prefixNumber(METRIC);
/// 前の文字ノードが名前の前に来てよい字で終わらない文字ノードに掛ける版（文字ノードの始めの名前を取らない）。
const PREFIX_NUMBER_AFTER_WORD = prefixNumber(metric(false));
/// 表のセルの中の文字に掛ける版（指標の名前・中黒の並び・ハイフンでつないだ番号・数の後ろの「以上」などを取らない。番号は nowrap の塊で、狭い列では
/// セルからはみ出すため。広い列ではもともと 1 行に収まる）。
const PREFIX_NUMBER_IN_CELL = prefixNumber("", true);
/// 段落にあたる要素（前の文字ノードを同じ文の続きとみなす範囲）。
const BLOCK = "p, li, td, th, h1, h2, h3, h4, h5, h6, blockquote, dt, dd, figcaption, div, section";
/// 包む文字があるか（`g` の無い版。`g` 付きで test すると lastIndex が進み、後の matchAll が途中から探す）。HTML 全体に掛けるので、
/// 指標の名前は前の字を見ずに「漢字・カタカナと数字」で見る（`METRIC` の前の字の条件は、文字ノードの始めを `^` で見るため、
/// HTML の始めにしか当たらない）。
const KANA_ONLY = new RegExp(`^${KANA_PUNCT}$`, "u");
/// 指標の塊の終わりの、和字でない 1 字（% や数字）とかな・句読点（受注率85%に、）。
const METRIC_KANA = new RegExp(`[^\\p{Script=Han}\\p{Script=Hiragana}\\p{Script=Katakana}ー々〆]${KANA_TAIL}$`, "u");
/// 塊（指標の開封率5%未満・範囲の10〜20%以上・混ざる数の2万9,400件以上）の終わりの、数の最後の 1 字から後ろ。塊は keep-all で
/// 単位と「未満」のあいだは止まらないので、nowrap の span に入れる（後ろのかなと句読点も含める。範囲の記号の nowrap と重なれば
/// そこから終わりまでを 1 つにする）。指標の塊（範囲を除く）は数の始めから nowrap にする: 塊が行に収まらない幅での非常用の
/// 折り返しを、数の途中（報告率6｜0%以上・購入費1.0｜8億円相当）ではなく名前と数のあいだ（報告率｜60%以上）に寄せる。数の始め
/// から終わりまでが 9 字を超える塊（売上2万9,400件以上。）は、狭い箱からはみ出さないよう数の最後の 1 字からにする。
const QUAL_END = new RegExp(`${QUAL_TAIL}(?:${KANA_TAIL}|${QUAL_PUNCT})?$`, "u");
const DIGIT_AT = new RegExp(DIGIT, "u");
const QUAL_PUNCT_END = new RegExp(`${QUAL_PUNCT}$`, "u");
const QUAL_WHOLE = 9;
/// 指標の塊（範囲を除く）の数の始めの位置。数の始めから終わり（後ろのかな・句読点を含む）が 9 字を超えれば -1。
const numberStart = (run: string) => {
  if (RANGE_JOINT.test(run)) return -1;
  const at = run.search(DIGIT_AT);
  return at >= 0 && chars(run.slice(at)) <= QUAL_WHOLE ? at : -1;
};
/// 塊として包む字（指標の塊の後ろの句読点は、数の始めから nowrap にする塊だけに含める。`QUAL_PUNCT`）。
const keptText = (m: RegExpMatchArray) =>
  m.groups?.metric && numberStart(m[0]) < 0 ? m[0].replace(QUAL_PUNCT_END, "") : m[0];
const HAS_PREFIX_NUMBER = new RegExp(
  `${RANGE}|${DATE}|${MIXED}|${PREFIX}|${QUAL_TAIL}|${NUMBER_RUN}|${HYPHEN_NUM}|${NAME_CHAR}${DIGIT}|${KANA_PUNCT}|${COMPOUND}|${NAKAGURO}`,
  "u",
);

const XHTML = "http://www.w3.org/1999/xhtml";

/// 包む漢字の語（2〜4 字。5 字以上の語は塊が長く、狭い箱で行末に大きな空きを残すので包まない）。
const KANJI_WORD = /^[\p{Script=Han}々〆]{2,4}$/u;
/// 漢字が 2 字続く所があるか（無ければ語を探さない）。
const HAS_KANJI_PAIR = /[\p{Script=Han}々〆]{2}/u;
/// 語の前後に来てよい字（和字・和文の約物・空白）。前後が数字・英字・記号（2026年度・Web移行・②報酬率）の語は包まない。
/// keep-all は語と隣の数字・英字を 1 つの語とみなし、あいだの区切りまで消すので、塊が長くなって収まらない幅では
/// `overflow-wrap: anywhere` で語の中（「2026年｜度」）で折れた。
const WORD_NEIGHBOR = /^$|^[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}ー々〆\s、。，．・「」『』（）【】〔〕［］：；！？]$/u;
/// 中の文字を包まない塊（行末で分けない塊は中に区切りが無い。かなと句読点の塊を語の頭から始めた語の span も含める）と、中身を文字として読む要素（span を入れると
/// 印の文字のまま出る）。
const KEPT = `.${NOBR_CLASS}, .${DATE_CLASS}, .${KANA_CLASS}, .${WORD_CLASS}, textarea, title`;
let wordSegmenter: Intl.Segmenter | null | undefined;
/// 語の区切り（Intl.Segmenter が無い環境では null。そのときは包まない）。
function segmenter(): Intl.Segmenter | null {
  if (wordSegmenter === undefined) {
    wordSegmenter = typeof Intl.Segmenter === "function" ? new Intl.Segmenter("ja", { granularity: "word" }) : null;
  }
  return wordSegmenter;
}

/// 文字の頭の開き括弧（「『（など。前の空白も含める）。
const OPEN_BRACKETS = /^\s*[「『（【〔［〈《｛〘〚]+/u;
/// 頭の開き括弧を span の外に出してよい親（文の箱）。flex・grid の容器（目次の行・左右分割の直下の要素）の直下の文字を
/// 括弧と続きの 2 つに分けると、あいだに gap が入ったり縦に積まれたりするので出さない。
const BRACKET_PARENT = "p, h1, h2, h3, h4, h5, h6, td, th, blockquote, dt, dd, figcaption, li:not(.agenda > li)";
/// 文字ノードを包んだ span に置き換える。文の箱の直下の文字の頭の開き括弧は、span の前に文字のまま出す（括弧で始まる
/// 番号（（1）（2））を包んだ span の中の括弧も出す）。Chrome は、インラインの要素の中の 1 字目にある行頭の開き括弧の
/// 半角の空きを詰めない（`text-spacing-trim: trim-start` が効かない）ので、閲覧の面だけ段落の 1 行目の「が半角右へ
/// 入った。開き括弧の後ろでは行を分けないので、外に出しても折り返しは変わらない。
function replaceWithWrap(text: Text, wrap: HTMLElement): void {
  const parent = text.parentElement;
  let head: ChildNode | null = wrap.firstChild;
  while (head && head.nodeType !== 3) head = head.firstChild;
  const open =
    head && parent?.matches(BRACKET_PARENT) && !parent.matches(".layout-split > *")
      ? OPEN_BRACKETS.exec((head as Text).data)
      : null;
  if (!head || !open) {
    text.replaceWith(wrap);
    return;
  }
  (head as Text).deleteData(0, open[0].length);
  // 字の無くなった文字ノードと、それだけを包んでいた span を外す。
  for (let node: ChildNode | null = head; node && node !== wrap && node.textContent === ""; ) {
    const up: HTMLElement | null = node.parentElement;
    node.remove();
    node = up;
  }
  text.replaceWith(open[0], ...(wrap.firstChild ? [wrap] : []));
}

/// 文字ノードの中の漢字の語を `span.slide-word` で包む。文字ノードはクラスの無い span 1 つに置き換える（親から見た子の数を
/// 変えない）。div・section の直下の文字（子に要素が加わると、箱の先頭の要素を見る型の当たり方が変わる）・SVG の中の
/// 文字・行末で分けない塊の中の文字・段落の文字が 4 字以下（語 1 つで、分ける所が無い）の文字は包まない。
function keepKanjiWords(root: DocumentFragment, doc: Document): void {
  const seg = segmenter();
  if (!seg) return;
  const walker = doc.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  const texts: Text[] = [];
  for (let node = walker.nextNode(); node; node = walker.nextNode()) texts.push(node as Text);
  // 文字ノードの段落（包んだ文字ノードは DOM から外れ、後の文字ノードの隣を見るときに段落が取れなくなるので、先に取る）。
  const blocks = texts.map((node) => node.parentElement?.closest(BLOCK) ?? null);
  for (const [i, text] of texts.entries()) {
    const parent = text.parentElement;
    if (parent?.namespaceURI !== XHTML || !HAS_KANJI_PAIR.test(text.data) || parent.closest(KEPT)) continue;
    if (parent.localName === "div" || parent.localName === "section") continue;
    const block = blocks[i];
    if ((block?.textContent ?? "").trim().length <= 4) continue;
    // 文字ノードの端の語は、同じ段落の前後の文字ノードの字を隣とみなす（「<b>2026</b>年度」）。
    const data = text.data;
    const near = (j: number) => (blocks[j] === block ? (texts[j]?.data ?? "") : "");
    const before = (k: number) => (k > 0 ? data[k - 1] : near(i - 1).slice(-1));
    const after = (k: number) => (k < data.length ? data[k] : (near(i + 1)[0] ?? ""));
    const words = [...seg.segment(data)].filter(
      (w) =>
        KANJI_WORD.test(w.segment) &&
        WORD_NEIGHBOR.test(before(w.index)) &&
        WORD_NEIGHBOR.test(after(w.index + w.segment.length)),
    );
    if (words.length === 0) continue;
    const wrap = doc.createElement("span");
    let at = 0;
    for (const w of words) {
      if (w.index > at) wrap.append(data.slice(at, w.index));
      const span = doc.createElement("span");
      span.className = WORD_CLASS;
      span.textContent = w.segment;
      wrap.append(span);
      at = w.index + w.segment.length;
    }
    if (at < data.length) wrap.append(data.slice(at));
    replaceWithWrap(text, wrap);
  }
}

const HAN_CHAR = /^[\p{Script=Han}々〆]$/u;
/// 文字の `at` の前の 1 字（2 単位の字も 1 字として返す）。文字の始めなら `before`。
const charBefore = (text: string, at: number, before: string) => {
  if (at === 0) return before;
  const low = text.charCodeAt(at - 1);
  return text.slice(at >= 2 && low >= 0xdc00 && low <= 0xdfff ? at - 2 : at - 1, at);
};
/// かな 1 字と句読点の塊（`KANA_PUNCT`）が前の 1 字として取った漢字が 2〜4 字の漢字の語の最後の字なら、塊を語の頭から始める
/// （「全拠点に、」の「点に、」だけを塊にすると、語が 2 つの文字ノードに分かれて `keepKanjiWords` が語を包めず、
/// 「全拠｜点に、」と語の途中の区切りが残った）。語の区切りは文字ノードの元の文で取る。語の頭が `floor`（前の塊の終わり）より
/// 前のとき、語の前の字（文字の始めなら同じ段落の前の文字ノードの最後の字 `before`）が数字・英字・記号のとき（`WORD_NEIGHBOR`。
/// 「2026｜年度に、」と数字と語のあいだで分けるだけになる）は広げない。返すのは塊の始まり。
function kanaWordStart(text: string, start: number, floor: number, before = ""): number {
  const first = text.codePointAt(start);
  if (first === undefined || !HAN_CHAR.test(String.fromCodePoint(first))) return start;
  const word = segmenter()?.segment(text).containing(start);
  if (!word || word.index >= start || word.index < floor) return start;
  if (word.index + word.segment.length !== start + String.fromCodePoint(first).length) return start;
  if (!KANJI_WORD.test(word.segment) || !WORD_NEIGHBOR.test(charBefore(text, word.index, before))) return start;
  return word.index;
}

/// 数字に続く年・月の後ろで、次も数字の所（2025年｜10月・4月｜1日）。
const DATE_BREAK = /(?<=[0-9０-９][年月])(?=[0-9０-９])/u;

/// 日付だけの段落の日付の文字を、年・月の後ろに `<wbr>` を挟んで `span` に足す。日付の塊は `keep-all` で年・月・日の
/// あいだで分けないので、段落の幅より長いと非常用の折り返し（`overflow-wrap: anywhere`）が入る最後の字で折り、
/// 「2025年1｜0月」「2025年4｜月」と数字の途中や「月」1 字で行が分かれた（狭い年表の時期）。日付だけの段落なら
/// 年・月の後ろで分けても続きの文と離れないので、そこを先に折れる所にする（収まる幅なら 1 行のまま）。
/// 文の中の日付には挟まない（行末で「2027年｜4月」と分けず、日付ごと次の行へ送る）。
function appendBreakingDate(span: HTMLElement, text: string, doc: Document): void {
  const parts = text.split(DATE_BREAK);
  for (const [k, part] of parts.entries()) {
    if (k > 0) span.append(doc.createElement("wbr"));
    span.append(part);
  }
}

/// 文の中で行末で分けない塊（`keepNumberPrefixes` が包む接頭語と数字・日付・数の範囲・かなと句読点など）。字の大きさの
/// 見積もり（fit.ts）が、塊ごと次の行へ送られて行末に残る空きを見込むのに使う。要素をまたいでつないだ文に掛ける近似で、
/// 文字ノードごとに掛ける `keepNumberPrefixes` と塊の取り方が違うことがある。多くは塊を長く取って行を多く数える側に
/// 外れるが、「<b>12</b>4月1日」のように数字が要素に分かれた日付は取らず、行を少なく数えうる。`wordStart` は、漢字の語の
/// 頭から始めたかなと句読点の塊（`kanaWordStart`）。語の前ではいつも行を分けられるので、前の塊とつながっていてもまとめない。
export function keptRuns(text: string): { start: number; end: number; wordStart?: boolean }[] {
  if (!HAS_PREFIX_NUMBER.test(text)) return [];
  let floor = 0;
  return Array.from(text.matchAll(PREFIX_NUMBER)).flatMap((m) => {
    const end = (m.index ?? 0) + keptText(m).length;
    const start = KANA_ONLY.test(m[0]) ? kanaWordStart(text, m.index ?? 0, floor) : (m.index ?? 0);
    floor = (m.index ?? 0) + m[0].length;
    if (start !== m.index) return [{ start, end, wordStart: true }];
    if (!tooLong(m[0])) {
      let at = start;
      return (nakaguroPieces(m[0]) ?? [keptText(m)]).map((piece) => ({ start: at, end: (at += piece.length) }));
    }
    const tail = longTail(m[0]);
    return tail === null ? [] : [{ start: start + tail, end }];
  });
}

/// サニタイズ済みのスライド HTML の文字の中で、接頭語と数字を `span.slide-nobr` で包み、漢字の語を `span.slide-word` で包む。
export function keepNumberPrefixes(html: string, doc: Document | undefined = globalThis.document): string {
  if (!doc) return html;
  const numbers = HAS_PREFIX_NUMBER.test(html);
  if (!numbers && !HAS_KANJI_PAIR.test(html)) return html;
  const tpl = doc.createElement("template");
  tpl.innerHTML = html;
  const walker = doc.createTreeWalker(tpl.content, NodeFilter.SHOW_TEXT);
  const texts: Text[] = [];
  for (let node = walker.nextNode(); node; node = walker.nextNode()) texts.push(node as Text);
  // 包む前の文字と段落（包んだ文字ノードは置き換わって木から外れるので、前の文字ノードの字と段落はここから読む）。
  const values = texts.map((node) => node.data);
  const blocks = texts.map((node) => node.parentElement?.closest(BLOCK) ?? null);
  for (const [i, text] of texts.entries()) {
    if (!numbers) break;
    const parent = text.parentElement;
    if (parent?.namespaceURI !== XHTML) continue;
    if ((parent.localName === "div" || parent.localName === "section") && parent.childElementCount > 0) continue;
    const value = values[i];
    const afterWord =
      i > 0 && blocks[i - 1] === blocks[i] && values[i - 1] !== "" && !ENDS_BEFORE_NAME.test(values[i - 1]);
    const pattern = parent.closest("td, th")
      ? PREFIX_NUMBER_IN_CELL
      : afterWord
        ? PREFIX_NUMBER_AFTER_WORD
        : PREFIX_NUMBER;
    const matches = [...value.matchAll(pattern)].filter((m) => !tooLong(m[0]) || longTail(m[0]) !== null);
    if (matches.length === 0) continue;
    const before = i > 0 && blocks[i - 1] === blocks[i] ? charBefore(values[i - 1], values[i - 1].length, "") : "";
    const wrap = doc.createElement("span");
    let at = 0;
    for (const m of matches) {
      const start = m.index ?? 0;
      // 漢字の語の最後の字で始まるかなと句読点の塊は、語の頭から塊にする。語は keep-all の span（`WORD_CLASS`）にし、
      // nowrap は語の最後の字・かな・句読点だけにする（塊まるごとを nowrap にすると、収まらない幅で非常用の折り返しも
      // 効かずに狭いセルや箱からはみ出す）。
      const word = KANA_ONLY.test(m[0]) ? kanaWordStart(value, start, at, before) : start;
      if (word < start) {
        if (word > at) wrap.append(value.slice(at, word));
        const outer = doc.createElement("span");
        outer.className = WORD_CLASS;
        const kana = doc.createElement("span");
        kana.className = KANA_CLASS;
        kana.textContent = m[0];
        outer.append(value.slice(word, start), kana);
        wrap.append(outer);
        at = start + m[0].length;
        continue;
      }
      if (start > at) wrap.append(value.slice(at, start));
      const tail = longTail(m[0]);
      if (tail !== null) {
        wrap.append(m[0].slice(0, tail));
        const kana = doc.createElement("span");
        kana.className = KANA_CLASS;
        kana.textContent = m[0].slice(tail);
        wrap.append(kana);
        at = start + m[0].length;
        continue;
      }
      const pieces = nakaguroPieces(m[0]);
      if (pieces) {
        for (const part of pieces) {
          const piece = doc.createElement("span");
          piece.className = NOBR_CLASS;
          piece.textContent = part;
          wrap.append(piece);
        }
        at = start + m[0].length;
        continue;
      }
      // 指標の塊の後ろの句読点は、数の始めから nowrap にする塊だけに含める（含めない塊では句読点を塊の後ろへ戻す）。
      const numberAt = m.groups?.metric ? numberStart(m[0]) : -1;
      const run = keptText(m);
      const span = doc.createElement("span");
      // 数の後ろの「以上」など。前に名前・接頭語・数の残りの付く塊（約1,000万円以上）は keep-all にし、ここだけを nowrap にする。
      const qual = QUAL_END.exec(run);
      span.className = KANA_ONLY.test(run) || COMPOUND_ONLY.test(run)
        ? KANA_CLASS
        : m.groups?.metric || KEEP_ALL.test(run) || (qual && qual.index > 0)
          ? DATE_CLASS
          : NOBR_CLASS;
      // 塊の中で nowrap にする所（範囲の記号の前後・指標の塊の中の番号・指標の塊の終わりのかなと句読点）。重なる所は前の
      // ものだけを使う（番号に続くかなと句読点（電話0120-118-552に、）は番号の span に含める）。
      const inner: { at: number; end: number; className: string }[] = [];
      const joint = span.className === DATE_CLASS ? RANGE_JOINT.exec(run) : null;
      if (joint) inner.push({ at: joint.index, end: joint.index + joint[0].length, className: NOBR_CLASS });
      const kana = m.groups?.metric ? METRIC_KANA.exec(run) : null;
      const hyphen = m.groups?.metric && !joint ? HYPHEN_RUN.exec(run) : null;
      if (hyphen) {
        const end = hyphen.index + hyphen[0].length;
        inner.push({ at: hyphen.index, end: kana && kana.index < end ? run.length : end, className: NOBR_CLASS });
      }
      const prev = inner.at(-1);
      if (qual && span.className === DATE_CLASS && !hyphen) {
        if (prev && qual.index < prev.end) prev.end = run.length;
        else inner.push({ at: numberAt >= 0 ? numberAt : qual.index, end: run.length, className: NOBR_CLASS });
      }
      const last = inner.at(-1);
      if (kana && (!last || kana.index >= last.end)) {
        inner.push({ at: kana.index, end: run.length, className: KANA_CLASS });
      }
      // 日付だけの段落（年表の時期・表のセル）では、年・月の後ろを塊の中の折れる所にする。
      const alone = span.className === DATE_CLASS && blocks[i]?.textContent?.trim() === run;
      const put = (s: string) => (alone ? appendBreakingDate(span, s, doc) : span.append(s));
      let from = 0;
      for (const part of inner) {
        const nobr = doc.createElement("span");
        nobr.className = part.className;
        nobr.textContent = run.slice(part.at, part.end);
        put(run.slice(from, part.at));
        span.append(nobr);
        from = part.end;
      }
      put(run.slice(from));
      wrap.append(span);
      at = start + run.length;
    }
    if (at < value.length) wrap.append(value.slice(at));
    replaceWithWrap(text, wrap);
  }
  keepKanjiWords(tpl.content, doc);
  return tpl.innerHTML;
}
