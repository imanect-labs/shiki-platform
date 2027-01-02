-- 実行履歴の保持期間の掃除（engine.md §12.2）で、消したがまだ監査に残していない件数の控え。
--
-- 掃除は行ロックを短くするため、バッチごとにコミットする。監査は掃除の終わりにテナントごとに 1 行へまとめるので、
-- その前に落ちると件数が失われる。削除と同じトランザクションでここに種類ごとの件数を足し、監査を書く
-- トランザクションで null に戻す。残っていれば、次の掃除が拾って監査に残す。
-- 中身は {"runs": n, "journal": n, "decision_cache": n, "webhook_deliveries": n}（無い項目は 0）。
alter table tenant
    add column if not exists workflow_gc_unaudited jsonb;
