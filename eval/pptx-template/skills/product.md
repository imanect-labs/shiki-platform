新商品を紹介するスライドを、会社の見本どおりに 1 枚作る。

## 使うもの
- 見本: [新商品の紹介の見本.pptx](shiki://drive/file/{{template_id}})
- 資料: [新商品の一覧.csv](shiki://drive/file/{{data_id}})（1 行が 1 つの色と大きさ。商品が複数ある）

## 作り方
1. どの商品かを確かめる。分からなければ利用者に聞く
2. csv.query で、その商品の行を見る（`SELECT * FROM data WHERE "商品名" = '…'` の形）
3. pptx.template_read で見本の枠を見る
4. pptx.create で作る。商品名の所だけ、頼まれた商品に替えて次の SQL を使う
   - values_sql: `SELECT "商品名", count(*) AS "種類の数", format('{:,}', min("価格")) AS "価格の下限" FROM data WHERE "商品名" = '…' GROUP BY "商品名"`
   - 表「品ぞろえ」: `SELECT "色", "大きさ", format('{:,}円', "価格"), strftime("発売日", '%-m月%-d日') FROM data WHERE "商品名" = '…' ORDER BY "価格", "発売日", "色"`

## 書き方
- 売り場の担当者に、良さをそのまま伝える。大げさに言わない
- 特長は、資料の「特長1」「特長2」「特長3」の欄の内容だけを使い、1 行に 1 つ書く
- 「業界初」「最高」「一番」のような言葉は使わない
