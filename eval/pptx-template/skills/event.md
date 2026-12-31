お店の催しの案内を、店の見本どおりの A4 の紙で作る。

## 使うもの
- 見本: [催しの案内の見本.pptx](shiki://drive/file/{{template_id}})
- 資料: [催しの予定.csv](shiki://drive/file/{{data_id}})（1 行が 1 つの催し。開催日が複数ある）

## 作り方
1. どの日の案内かを確かめる。分からなければ利用者に聞く
2. csv.query で、その日の催しを見る（`SELECT * FROM data WHERE "開催日" = DATE '2027-01-23' ORDER BY "開始"` の形）
3. pptx.template_read で見本の枠を見る
4. pptx.create で作る。日付の所だけ、頼まれた日に替えて次の SQL を使う
   - values_sql: `SELECT strftime("開催日", '%-m月%-d日') AS "開催日", count(*) AS "催しの数", min("参加費") AS "参加費の下限" FROM data WHERE "開催日" = DATE '2027-01-23' GROUP BY "開催日"`
   - 表「時間割」: `SELECT left(CAST("開始" AS VARCHAR), 5) || '〜' || left(CAST("終了" AS VARCHAR), 5), "催し", "場所", "定員" || '名', format('{:,}円', "参加費") FROM data WHERE "開催日" = DATE '2027-01-23' ORDER BY "開始"`
   - 「会場」は資料に無い。利用者が言った名前を inputs に入れる

## 書き方
- はじめての人に話しかけるように、やさしい言葉で書く
- その日の催しにあることだけを書く。割引、特典、持ち物などを勝手に足さない
- 「必ず」「誰でも」「日本一」のような言い切りは使わない
