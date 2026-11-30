-- 回答ごとの検索の取りこぼし信号（answer_retrieval_signal）の searches[].reason の語彙を差し替える
-- （#40 の 3/3）。
--
-- 0130 では reason の語彙を rag_search_log.zero_reason（0125）に合わせていたが、実際に埋めるのは
-- 検索 1 回の結果分類（rag の search_outcome・`rag.search` span の `rag.search.reason` と同じ語彙）。
-- span と同じ語彙にして、回答の記録・回答 span・検索 span を同じ言葉で突き合わせられるようにする。
--
-- 0130 の時点では reason は常に null で書いていたので、既存の行は新しい CHECK を満たす。
-- all_denied は運用者向けの記録（このテーブル・span）にだけ入り、利用者には出さない。

SET LOCAL lock_timeout = '5s';

-- 0130 の名前なしの CHECK（旧語彙）を定義の中身で探して外す（自動で振られた名前に依らない）。
DO $$
DECLARE
    c text;
BEGIN
    FOR c IN
        SELECT conname FROM pg_constraint
         WHERE conrelid = 'answer_retrieval_signal'::regclass
           AND contype = 'c'
           AND pg_get_constraintdef(oid) LIKE '%narrow_empty%'
    LOOP
        EXECUTE format('ALTER TABLE answer_retrieval_signal DROP CONSTRAINT %I', c);
    END LOOP;
END $$;

ALTER TABLE answer_retrieval_signal
    ADD CONSTRAINT answer_retrieval_signal_search_reason
    CHECK (not jsonb_path_exists(searches,
        '$[*] ? (@.reason.type() == "string" && !(@.reason like_regex "^(no_readable|no_candidates|all_denied|stale_index|below_min_score|degraded)$"))'));
