//! app: 入力部品とボタンを並べた画面（`@imanect/yui` の kinds/app.ts の移植）。

use crate::ir::{ActionTarget, AppAction, AppField, AppSection, Base, ChoiceOption, FieldKind};
use crate::text::{
    cap, caps, clip, is_match, js_len, js_number, js_slice, nfkc, parse_option, re, replace_first,
    strip_list_marker, Diags, Line,
};
use crate::text::{APP_FIELDS, APP_LABEL, APP_SECTIONS, APP_SECTION_ACTIONS, APP_SECTION_FIELDS};
use serde_json::Value;

re!(FIELD, r"^([^=＝]+?)\s*[=＝]\s*(\S+)\s*(.*)$");
re!(
    BUTTON,
    r"(?i)^(?:button|ボタン)\s+(.+?)\s*(?:->|→|=>)\s*(.+)$"
);
re!(
    RANGE,
    r"^(-?[0-9]+(?:\.[0-9]+)?)\s*(?:\.\.|〜|~|～)\s*(-?[0-9]+(?:\.[0-9]+)?)\s*"
);
// 片側だけの範囲（`1..`・`..100`）。読まずに警告する（単位に紛れ込ませない）。
re!(
    HALF_RANGE,
    r"^(?:-?[0-9]+(?:\.[0-9]+)?\s*(?:\.\.|〜|~|～)|(?:\.\.|〜|~|～)\s*-?[0-9]+(?:\.[0-9]+)?)\s*"
);
re!(KEY, r"(^|\s)as\s+([A-Za-z_][A-Za-z0-9_.\-]{0,63})(\s|$)");
re!(REQUIRED, r"(?i)(^|\s)(?:必須|required)(\s|$)");
re!(MULTI, r"(?i)(^|\s)(?:multi|複数)(\s|$)");
re!(OTHER_OPT, r"(?i)(^|\s)(?:other|その他を受ける)(\s|$)");
re!(
    VALUED,
    r"(?i)(?:^|\s)(例|e\.g\.|placeholder|初期値?|initial|default|step|刻み)\s+"
);
re!(HEADING, r"^#{1,6}\s+(.+)$");
re!(QUOTE, r"^>\s?(.*)$");
re!(DATE_RANGE_WORD, r"(?i)^\s*range(\s|$)");
re!(CONFIRM, r"(?i)\s+(confirm|確認)$");
re!(CHAT, r"(?i)^(chat|会話|チャット)$");
re!(WORKFLOW, r"(?i)^(?:workflow|ワークフロー)\s*[:：]?\s*(.+)$");
re!(BAD_NAME, r#"[:/\\<>"'`{}]"#);
re!(OTHER_VALUE, r"(?i)^(その他|other)$");
re!(KV, r"^(.+?)\s*[=＝]\s*(.+)$");
re!(RATING_MAX, r"^([0-9]{1,2})(?-u:\b)");
re!(RANGE_SEP, r"\s*(?:〜|~|～)\s*");
re!(DATE, r"^[0-9]{4}-[0-9]{2}-[0-9]{2}$");
re!(MONTH, r"^[0-9]{4}-[0-9]{2}$");
re!(
    DATE_PAIR,
    r"^[0-9]{4}-[0-9]{2}-[0-9]{2}/[0-9]{4}-[0-9]{2}-[0-9]{2}$"
);
re!(ON, r"(?i)^(オン|on|1|true|はい)$");

/// 選択肢・初期値を区切る。直前が `\` の区切りは文字として残し、`\|` `\｜` は `|` `｜` に戻す
/// （TS 版の `(?<!\\)[|｜]` と `unescapeBar` と同じ）。
fn split_unescaped(s: &str, seps: &[char]) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut prev: Option<char> = None;
    for ch in s.chars() {
        if seps.contains(&ch) && prev != Some('\\') {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
        prev = Some(ch);
    }
    out.push(cur);
    out.into_iter()
        .map(|p| p.trim().replace("\\|", "|").replace("\\｜", "｜"))
        .collect()
}

fn field_kind(word: &str) -> Option<FieldKind> {
    let w = nfkc(word).to_lowercase();
    let k = |s: &str| -> Option<FieldKind> {
        Some(match s {
            "text" | "文字" | "テキスト" => FieldKind::Text,
            "textarea" | "longtext" | "文章" => FieldKind::Textarea,
            "number" | "数値" => FieldKind::Number,
            "slider" | "スライダー" => FieldKind::Slider,
            "count" | "stepper" => FieldKind::Count,
            "choice" | "select" | "選択" => FieldKind::Choice,
            "date" | "日付" => FieldKind::Date,
            "month" | "年月" => FieldKind::Month,
            "daterange" | "期間" => FieldKind::Daterange,
            "rating" | "評価" => FieldKind::Rating,
            "toggle" | "switch" | "checkbox" | "オンオフ" => FieldKind::Toggle,
            _ => return None,
        })
    };
    k(&w).or_else(|| k(word))
}

fn label(text: &str, line: usize, diags: &mut Diags) -> String {
    let t = text.trim();
    if js_len(t) <= APP_LABEL {
        return t.to_string();
    }
    diags.add(
        line,
        "warning",
        "text_too_long",
        format!("ラベルは {APP_LABEL} 文字までです"),
    );
    format!("{}…", js_slice(t, APP_LABEL - 1))
}

#[allow(clippy::too_many_lines)]
pub(crate) fn parse_app(base: &mut Base, body: &[Line], diags: &mut Diags) -> Vec<AppSection> {
    let mut sections: Vec<AppSection> = Vec::new();
    // 今の機能（sections の添字）。None は「まだ無い」
    let mut current: Option<usize> = None;
    let mut field_count = 0;
    let mut action_count = 0;
    let mut skipping = false;
    for line in body {
        let trimmed = line.text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((k, v)) = parse_option(trimmed) {
            if k == "note" {
                base.note = Some(v);
            } else {
                base.src = Some(v);
            }
            continue;
        }
        if let Some(c) = caps(&HEADING, trimmed) {
            let title = cap(&c, 1);
            // 中身の無い（見出しだけの）機能は見出しを付け替える
            if let Some(prev) = current.and_then(|i| sections.get_mut(i)) {
                if prev.fields.is_empty()
                    && prev.actions.is_empty()
                    && prev.desc.as_deref().is_none_or(str::is_empty)
                {
                    prev.title = Some(label(&title, line.no, diags));
                    continue;
                }
            }
            if sections.len() >= APP_SECTIONS {
                diags.add_once(
                    line.no,
                    "warning",
                    "limit_exceeded",
                    format!("機能は {APP_SECTIONS} 個までです"),
                );
                skipping = true;
                continue;
            }
            skipping = false;
            sections.push(AppSection {
                title: Some(label(&title, line.no, diags)),
                desc: None,
                fields: Vec::new(),
                actions: Vec::new(),
            });
            current = Some(sections.len() - 1);
            continue;
        }
        if skipping {
            continue;
        }
        let idx = if let Some(i) = current {
            i
        } else {
            sections.push(AppSection {
                title: None,
                desc: None,
                fields: Vec::new(),
                actions: Vec::new(),
            });
            sections.len() - 1
        };
        if let Some(c) = caps(&QUOTE, trimmed) {
            current = Some(idx);
            let q = cap(&c, 1).trim().to_string();
            let s = &mut sections[idx];
            let joined = match &s.desc {
                Some(d) if !d.is_empty() => format!("{d}\n{q}"),
                _ => q,
            };
            s.desc = Some(clip(&joined, line.no, diags));
            continue;
        }
        let (raw, _) = strip_list_marker(trimmed);
        if let Some(c) = caps(&BUTTON, &raw) {
            current = Some(idx);
            if sections[idx].actions.len() >= APP_SECTION_ACTIONS {
                diags.add(
                    line.no,
                    "warning",
                    "limit_exceeded",
                    format!("1 つの機能のボタンは {APP_SECTION_ACTIONS} 個までです"),
                );
                continue;
            }
            action_count += 1;
            match read_action(&cap(&c, 1), &cap(&c, 2), action_count, line.no, diags) {
                Some(a) => sections[idx].actions.push(a),
                None => action_count -= 1,
            }
            continue;
        }
        if let Some(c) = caps(&FIELD, &raw) {
            current = Some(idx);
            if field_count >= APP_FIELDS || sections[idx].fields.len() >= APP_SECTION_FIELDS {
                diags.add_once(line.no, "warning", "limit_exceeded", format!("入力は 1 つの機能に {APP_SECTION_FIELDS} 個、全体で {APP_FIELDS} 個までです"));
                continue;
            }
            let Some(field) = read_field(
                nfkc(&cap(&c, 1)).trim(),
                &cap(&c, 2),
                &cap(&c, 3),
                line.no,
                diags,
            ) else {
                continue;
            };
            if sections[idx].fields.iter().any(|x| x.key == field.key) {
                diags.add(
                    line.no,
                    "warning",
                    "unrecognized_line",
                    format!("「{}」は同じ機能に既にあります", field.key),
                );
                continue;
            }
            sections[idx].fields.push(field);
            field_count += 1;
            continue;
        }
        current = Some(idx);
        diags.add(
            line.no,
            "warning",
            "unrecognized_line",
            format!("解釈できない行を無視しました: {trimmed}"),
        );
    }
    // 入力もボタンも無い機能は落とす
    sections.retain(|s| !s.fields.is_empty() || !s.actions.is_empty());
    sections
}

fn read_action(
    text: &str,
    target: &str,
    n: usize,
    line: usize,
    diags: &mut Diags,
) -> Option<AppAction> {
    let mut t = target.trim().to_string();
    let mut confirm = None;
    if let Some(m) = CONFIRM.as_ref().and_then(|r| r.find(&t)) {
        confirm = Some(true);
        t = t[..m.start()].trim().to_string();
    }
    let id = format!("a{n}");
    if is_match(&CHAT, &t) {
        return Some(AppAction {
            id,
            label: label(text, line, diags),
            target: ActionTarget::Chat,
            confirm: confirm.unwrap_or(false),
        });
    }
    let name = match caps(&WORKFLOW, &t) {
        Some(c) => cap(&c, 1),
        None => t.clone(),
    };
    let name = name.trim().to_string();
    // 名前だけを受ける（URL・パス・記号は実行先にしない。解決はホストが行う）
    if name.is_empty() || is_match(&BAD_NAME, &name) || js_len(&name) > 64 {
        diags.add(
            line,
            "warning",
            "unrecognized_line",
            format!("ボタンの実行先が読めません（「-> workflow 名前」か「-> chat」）: {target}"),
        );
        return None;
    }
    Some(AppAction {
        id,
        label: label(text, line, diags),
        target: ActionTarget::Workflow { name },
        confirm: true,
    })
}

/// オプションの文字列から、値を取るオプション（例・初期・step）を取り出し、残りを返す。
fn take_valued(s: &str) -> (String, Vec<(&'static str, String)>) {
    let Some(r) = VALUED.as_ref() else {
        return (s.to_string(), Vec::new());
    };
    let marks: Vec<(&'static str, usize, usize)> = r
        .captures_iter(s)
        .filter_map(|c| {
            let whole = c.get(0)?;
            let word = c.get(1)?.as_str().to_lowercase();
            let key = match word.as_str() {
                "例" | "e.g." | "placeholder" => "例",
                "step" | "刻み" => "step",
                _ => "初期",
            };
            Some((key, whole.start(), whole.end()))
        })
        .collect();
    if marks.is_empty() {
        return (s.to_string(), Vec::new());
    }
    let mut values: Vec<(&'static str, String)> = Vec::new();
    for (i, (key, _, start)) in marks.iter().enumerate() {
        let end = marks.get(i + 1).map_or(s.len(), |m| m.1);
        let v = s[*start..end].trim().to_string();
        values.retain(|(k, _)| k != key);
        values.push((key, v));
    }
    (s[..marks[0].1].to_string(), values)
}

fn get<'a>(values: &'a [(&'static str, String)], key: &str) -> Option<&'a str> {
    values
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v.as_str())
}

#[allow(clippy::too_many_lines)]
fn read_field(
    name: &str,
    type_word: &str,
    opts: &str,
    line: usize,
    diags: &mut Diags,
) -> Option<AppField> {
    let Some(mut kind) = field_kind(type_word) else {
        diags.add(line, "warning", "unrecognized_line", format!("入力の種類が分かりません: {type_word}（text / textarea / number / choice / date / daterange / month / toggle / rating / slider / count）"));
        return None;
    };
    let mut opts = opts.to_string();
    // `date range` は期間
    if kind == FieldKind::Date && is_match(&DATE_RANGE_WORD, &opts) {
        kind = FieldKind::Daterange;
        let lower = opts.trim_start().to_string();
        opts = lower.get(5..).unwrap_or("").to_string();
    }
    let mut s = format!(" {opts} ");
    let key = caps(&KEY, &s).map(|c| cap(&c, 2));
    if key.is_some() {
        s = replace_first(&KEY, &s, |c| format!(" {}", cap(c, 3)));
    }
    let required = is_match(&REQUIRED, &s);
    s = replace_first(&REQUIRED, &s, |c| format!(" {}", cap(c, 2)));
    let multi = is_match(&MULTI, &s);
    s = replace_first(&MULTI, &s, |c| format!(" {}", cap(c, 2)));
    let other = is_match(&OTHER_OPT, &s);
    s = replace_first(&OTHER_OPT, &s, |c| format!(" {}", cap(c, 2)));
    let lab = label(name, line, diags);
    let mut field = AppField {
        key: key.unwrap_or_else(|| lab.clone()),
        label: lab,
        kind,
        required,
        placeholder: None,
        initial: None,
        min: None,
        max: None,
        step: None,
        unit: None,
        options: None,
        multi: None,
        other: None,
    };

    if kind == FieldKind::Choice {
        // 選択肢は `a | b | c`（`表示名=値` も可）。例・初期は後ろに書く
        let (rest, values) = take_valued(&s);
        let parts = split_unescaped(&rest, &['|', '｜']);
        let mut options: Vec<ChoiceOption> = parts
            .into_iter()
            .filter(|o| !o.is_empty())
            .map(|o| match caps(&KV, &o) {
                Some(c) => ChoiceOption {
                    label: label(&cap(&c, 1), line, diags),
                    value: cap(&c, 2).trim().to_string(),
                },
                None => ChoiceOption {
                    label: label(&o, line, diags),
                    value: o.clone(),
                },
            })
            .collect();
        // 選択肢に「その他」と書いたものは、自由記述を受ける印にする
        let other_idx = options
            .iter()
            .position(|o| is_match(&OTHER_VALUE, &o.value));
        if let Some(i) = other_idx {
            options.remove(i);
        }
        if options.len() < 2 {
            diags.add(
                line,
                "warning",
                "unrecognized_line",
                format!("選択肢は「a | b」のように 2 つ以上書いてください: {name}"),
            );
            return None;
        }
        options.truncate(20);
        if let Some(init) = get(&values, "初期").filter(|v| !v.is_empty()) {
            let picked: Vec<String> = split_unescaped(init, &[',', '、', '|'])
                .into_iter()
                .filter_map(|v| {
                    options
                        .iter()
                        .find(|o| o.value == v || o.label == v)
                        .map(|o| o.value.clone())
                })
                .collect();
            if let Some(first) = picked.first() {
                field.initial = Some(if multi {
                    Value::from(picked.clone())
                } else {
                    Value::from(first.clone())
                });
            }
        }
        field.options = Some(options);
        if multi {
            field.multi = Some(true);
        }
        if other || other_idx.is_some() {
            field.other = Some(true);
        }
        return Some(field);
    }

    let (rest, values) = take_valued(&s);
    if let Some(p) = get(&values, "例").filter(|v| !v.is_empty()) {
        field.placeholder = Some(clip(p, line, diags));
    }
    let mut tail = rest.trim().to_string();
    match kind {
        FieldKind::Number | FieldKind::Slider | FieldKind::Count => {
            if let Some(c) = caps(&RANGE, &tail) {
                let (a, b) = (js_number(&cap(&c, 1)), js_number(&cap(&c, 2)));
                let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                field.min = Some(lo);
                field.max = Some(hi);
                let used = c.get(0).map_or(0, |m| m.end());
                tail = tail[used..].trim().to_string();
            } else if kind == FieldKind::Number && is_match(&HALF_RANGE, &tail) {
                diags.add(
                    line,
                    "warning",
                    "unrecognized_line",
                    format!("範囲は「最小..最大」の両方を書いてください（片側だけの範囲は読みません）: {name}"),
                );
                tail = replace_first(&HALF_RANGE, &tail, |_| String::new())
                    .trim()
                    .to_string();
            } else if kind != FieldKind::Number {
                let word = if kind == FieldKind::Slider {
                    "slider"
                } else {
                    "count"
                };
                diags.add(
                    line,
                    "warning",
                    "unrecognized_line",
                    format!("{word} には範囲（最小..最大）が要ります: {name}"),
                );
                return None;
            }
            if let Some(st) = get(&values, "step").filter(|v| !v.is_empty()) {
                let n = js_number(st);
                if n.is_finite() {
                    field.step = Some(if n.abs() == 0.0 { 1.0 } else { n.abs() });
                }
            }
            if kind == FieldKind::Count {
                field.step = Some(1.0);
            }
            if let Some(init) = get(&values, "初期") {
                let n = js_number(init);
                if n.is_finite() {
                    field.initial = Some(crate::text::json_num(n));
                }
            }
            if !tail.is_empty() {
                field.unit = Some(label(&tail, line, diags));
            }
        }
        FieldKind::Rating => {
            // `rating 5`（最大。既定 5、2〜10）
            let max =
                caps(&RATING_MAX, &tail).map_or(5.0, |c| js_number(&cap(&c, 1)).clamp(2.0, 10.0));
            field.max = Some(max);
            field.min = Some(1.0);
            if let Some(init) = get(&values, "初期")
                .filter(|v| !v.is_empty() && v.chars().all(|c| c.is_ascii_digit()))
            {
                field.initial = Some(crate::text::json_num(js_number(init).clamp(1.0, max)));
            }
        }
        FieldKind::Daterange => {
            if let Some(init) = get(&values, "初期") {
                let v = init.replace('/', "-");
                let v = replace_first(&RANGE_SEP, &v, |_| "/".to_string());
                if is_match(&DATE_PAIR, &v) {
                    field.initial = Some(Value::from(v));
                }
            }
        }
        FieldKind::Toggle => {
            if let Some(init) = get(&values, "初期").filter(|v| !v.is_empty()) {
                field.initial = Some(Value::from(is_match(&ON, init)));
            }
        }
        FieldKind::Date | FieldKind::Month => {
            if let Some(init) = get(&values, "初期").filter(|v| !v.is_empty()) {
                let v = init.replace('/', "-");
                let ok = if kind == FieldKind::Date {
                    is_match(&DATE, &v)
                } else {
                    is_match(&MONTH, &v)
                };
                if ok {
                    field.initial = Some(Value::from(v));
                }
            }
        }
        FieldKind::Text | FieldKind::Textarea | FieldKind::Choice => {
            // オプション以外の残りは例として扱う（`件名 = text 4月の交通費` のような書き方）
            if let Some(init) = get(&values, "初期").filter(|v| !v.is_empty()) {
                field.initial = Some(Value::from(clip(init, line, diags)));
            }
            if field.placeholder.is_none() && !tail.is_empty() {
                field.placeholder = Some(clip(&tail, line, diags));
            }
        }
    }
    Some(field)
}

/// 図のワークフローのボタンの実行先の名前を付け替えた本文を返す（ホストの都合で、同じワークフローを指す別の名前を
/// 1 つにそろえるとき・shiki-test#110）。`renames` は「今の名前 → 新しい名前」。
///
/// ボタンの行（`button 文言 -> workflow 名前`、末尾の `confirm` も含む）だけを読み、実行先の部分だけを
/// `workflow 新しい名前` に書き換える（文言・確認の指定・行頭の箇条書きの印・ほかの行はそのまま）。名前の比べ方は
/// 解析と同じ（前後の空白を除いた完全一致）。
pub fn retarget_workflow_buttons<S: std::hash::BuildHasher>(
    source: &str,
    renames: &std::collections::HashMap<String, String, S>,
) -> String {
    if renames.is_empty() {
        return source.to_string();
    }
    source
        .split('\n')
        .map(|line| retarget_line(line, renames).unwrap_or_else(|| line.to_string()))
        .collect::<Vec<_>>()
        .join("\n")
}

fn retarget_line<S: std::hash::BuildHasher>(
    line: &str,
    renames: &std::collections::HashMap<String, String, S>,
) -> Option<String> {
    let trimmed = line.trim();
    let (raw, _) = strip_list_marker(trimmed);
    let c = caps(&BUTTON, &raw)?;
    let target = c.get(2)?;
    let mut t = target.as_str().trim_end();
    let mut suffix = "";
    if let Some(m) = CONFIRM.as_ref().and_then(|r| r.find(t)) {
        suffix = &t[m.start()..];
        t = t[..m.start()].trim_end();
    }
    if is_match(&CHAT, t) {
        return None;
    }
    // 解析と同じく、`workflow` の語の無い実行先も名前として読む。
    let name = caps(&WORKFLOW, t).map_or_else(|| t.to_string(), |c| cap(&c, 1));
    let to = renames.get(name.trim())?;
    // raw は trimmed の末尾の部分で、trimmed は line の中にある。実行先の位置を line の位置に直す。
    let start =
        (line.len() - line.trim_start().len()) + (trimmed.len() - raw.len()) + target.start();
    let end = (line.len() - line.trim_start().len()) + trimmed.len();
    Some(format!(
        "{}workflow {to}{suffix}{}",
        &line[..start],
        &line[end..]
    ))
}

#[cfg(test)]
mod pattern_tests {
    use super::*;

    /// 組めないパターンは「一致しない」扱いになり黙って壊れるので、すべて組めることを確かめる。
    #[test]
    fn patterns_compile() {
        for r in [
            &FIELD,
            &BUTTON,
            &RANGE,
            &HALF_RANGE,
            &KEY,
            &REQUIRED,
            &MULTI,
            &OTHER_OPT,
            &VALUED,
            &HEADING,
            &QUOTE,
            &DATE_RANGE_WORD,
            &CONFIRM,
            &CHAT,
            &WORKFLOW,
            &BAD_NAME,
            &OTHER_VALUE,
            &KV,
            &RATING_MAX,
            &RANGE_SEP,
            &DATE,
            &MONTH,
            &DATE_PAIR,
            &ON,
        ] {
            assert!(r.is_some());
        }
    }

    #[test]
    fn retargets_only_matching_workflow_buttons() {
        let renames: std::collections::HashMap<String, String> =
            [("見積照会の受付".to_string(), "flow-abc".to_string())].into();
        let src = "app 受付\n品番 = text\nbutton 受付する -> workflow 見積照会の受付\n- ボタン 急ぎ → ワークフロー: 見積照会の受付 確認\nbutton 別 -> workflow ほかの受付\nbutton 相談 -> chat\nbutton 名前だけ => 見積照会の受付 ";
        let out = super::retarget_workflow_buttons(src, &renames);
        assert_eq!(
            out,
            "app 受付\n品番 = text\nbutton 受付する -> workflow flow-abc\n- ボタン 急ぎ → workflow flow-abc 確認\nbutton 別 -> workflow ほかの受付\nbutton 相談 -> chat\nbutton 名前だけ => workflow flow-abc "
        );
        // 書き換えた後も、解析した実行先は新しい名前になる（確認の指定も残る）。
        let parsed = crate::parse_block(&out, None);
        let fig = parsed.figure.expect("図");
        let targets: Vec<(String, bool)> = crate::figure_actions(&fig)
            .into_iter()
            .map(|a| {
                (
                    match a.target {
                        crate::ActionTarget::Workflow { name } => name,
                        crate::ActionTarget::Chat => "chat".into(),
                    },
                    a.confirm,
                )
            })
            .collect();
        assert_eq!(targets[0].0, "flow-abc");
        assert_eq!(targets[1], ("flow-abc".to_string(), true));
        assert_eq!(targets[2].0, "ほかの受付");
        assert_eq!(
            super::retarget_workflow_buttons(
                src,
                &std::collections::HashMap::<String, String>::default()
            ),
            src
        );
    }
}
