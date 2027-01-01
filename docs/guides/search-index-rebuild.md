# 検索の索引の作り直しと突き合わせ（shiki-admin search-index）

社内文書の検索は、Qdrant（意味で探す）と Tantivy（言葉で探す）の 2 つの索引を使う。どちらも Postgres の `rag_chunk`
（取り込んだ本文）から作れるので、バックアップの対象にしない（[design-caveats.md](../design-caveats.md) PIT-38）。
Postgres を戻した後や、索引を失ったときは、この手順で作り直す。

索引が空でも、文書は「取り込み済み」と表示される。取り込みの状態は `rag_chunk` だけで決まるためで、画面からの
取り込み直しでは戻らない。

## いつ使うか

- バックアップから Postgres を戻し、索引が空か、古い時点のもの
- 索引を置いたボリュームを失った・壊れたので消した
- 検索に出るはずの文書が出ない（まず `verify` で確かめる）

埋め込みのモデルを替えるときには使わない。本文を取り込んだときと違うモデルが設定されていると、失敗に数えて書かない。

## 手順

`shiki-admin` はサーバーのイメージに入っている。サーバーと同じ設定（環境変数）で動かす。

```bash
# Kubernetes なら、動いているサーバーの Pod の中で
kubectl exec -it deploy/<shiki-server の Deployment> -- shiki-admin search-index rebuild --all
# compose なら
docker compose exec shiki-server shiki-admin search-index rebuild --all
```

1. Postgres・本体（オブジェクトストレージ）・OpenFGA を戻し、**shiki-server を起動する。** 索引に書けるのは動いている
   サーバーだけで、コマンドはサーバーに頼んで進み具合を見る。検索と取り込みは止めなくてよい。
2. 件数を見る（何も書かない）。

   ```bash
   shiki-admin search-index rebuild --all                # 全テナント
   shiki-admin search-index rebuild --tenant <tenant_id> # 1 テナントだけ
   ```
3. 作り直す。終わると突き合わせまで続けて行う。

   ```bash
   shiki-admin search-index rebuild --all --execute
   ```
4. 「すべて終わり、食い違いはありません」と出れば終わり。足りないもの・余り・失敗があれば、コマンドは 0 以外で終わる。

本文が残っていないファイルは、ふつうの取り込みに回る（取り込みの記録が無いものだけ。前に失敗したファイルは、画面から
ファイルごとに取り込み直す）。コマンドが終わった後も、この取り込みは続く。

## 途中で止まったとき

- **Ctrl-C・接続の切断・サーバーの再起動:** 作り直しは続く（再起動の後は続きから）。様子は `status` で見る。

  ```bash
  shiki-admin search-index status --all
  ```
- **やめる:** `shiki-admin search-index cancel --all`（または `--tenant`）。作り直した分は残る。もう一度始めると最初から
  やり直すが、結果は同じになる。
- **失敗があった:** 埋め込みのワーカーや Qdrant につながらないときは、間をあけて 5 回まで試し、だめなら失敗に数えて次へ
  進む。原因を直してから、失敗した文書だけをやり直す。

  ```bash
  shiki-admin search-index rebuild --tenant <tenant_id> --failed --execute
  ```

  やり直しを途中で止めても、次の `--failed` が残りを引き継ぐ。失敗が 1 テナントで 10,000 件を超えたときは、超えた分を
  覚えていないので、全部を作り直す。
- **「突き合わせに失敗」と出た:** 索引を読めなかった。作り直した分は残っているので、原因を直してから `verify` を動かす。

## 突き合わせだけを動かす

```bash
shiki-admin search-index verify --all
```

| 出るもの | 意味 | すること |
| --- | --- | --- |
| 足りない | 本文はあるのに索引に無い。検索に出ない | `rebuild` で作り直す |
| 余り | 索引にあるのに文書が無い（消した文書・二重の文書・システム領域のファイル） | 下を読む |
| 取り込み中で判定せず | 突き合わせの間に取り込みや削除が動いていた | 落ち着いてからもう一度 `verify` |

余りは検索の結果に出ない（結果を返す前に、文書があることと閲覧の権限を Postgres と OpenFGA で確かめる）。このコマンドは
余りを数えるだけで、消さない。フォルダごと消した直後は一時的に余りに見えるので、時間をおいてもう一度確かめる。

`--all` は、Postgres に文書が無く索引にだけ残っているテナントも確かめる。

## かかる時間

ほとんどは埋め込みの計算で、本文の長さとワーカーの CPU で決まる。ふだんの検索と取り込みに余力を残すため、1 文書ずつ
進める。原本の解析（PDF の読み取りなど）はやり直さない。
