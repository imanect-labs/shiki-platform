社内研修の案内を、会社の見本どおりの A4 横の紙で作る。

## 使うもの
- 見本: [研修の案内の見本.pptx](shiki://drive/file/{{template_id}})
- 資料: [研修の進行.csv](shiki://drive/file/{{data_id}})（1 行が 1 つのコマ。研修名が複数ある）

## 作り方
1. どの研修の案内かを確かめる。分からなければ利用者に聞く
2. csv.query で、その研修の行を見る（`SELECT * FROM data WHERE "研修名" = '…' ORDER BY "開始"` の形）
3. pptx.template_read で見本の枠を見る
4. pptx.create で作る。研修名の所だけ、頼まれた研修に替えて次の SQL を使う
   - values_sql: `SELECT "研修名", strftime("開催日", '%-m月%-d日') AS "開催日", count(*) AS "コマ数", sum("分") AS "合計時間" FROM data WHERE "研修名" = '…' GROUP BY "研修名", "開催日"`
   - 表「進行」: `SELECT left(CAST("開始" AS VARCHAR), 5), "内容", "進め方", "分" FROM data WHERE "研修名" = '…' ORDER BY "開始"`
   - 「部屋」は資料に無い。利用者が言った部屋を inputs に入れる

## 書き方
- 社員に向けて、ですます調で短く書く
- 対象と持ち物は、資料の「対象」「持ち物」の欄のとおりに書く。欄に無い準備や条件を足さない
- 「必ず参加」「全員必須」のような強い言い方は使わない
