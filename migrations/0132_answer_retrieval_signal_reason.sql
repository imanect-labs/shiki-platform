-- 回答ごとの検索の取りこぼし信号（answer_retrieval_signal）の searches[].reason の語彙を差し替える
-- （#40 の 3/3）。
--
-- 0130 では reason の語彙を rag_search_log.zero_reason（0125）に合わせていたが、実際に埋めるのは
-- 検索 1 回の結果分類（rag の search_outcome・`rag.search` span の `rag.search.reason` と同じ語彙）。
-- span と同じ語彙にして、回答の記録・回答 span・検索 span を同じ言葉で突き合わせられるようにする。
--
-- 新しい CHECK は NOT VALID で足す（0127 と同じ）。既存の行を全走査しないので、表が大きくても
-- 排他ロックを短く保てる。また、旧 CHECK が許していた語彙の行が仮に残っていても追加は失敗しない
-- （0130 の書き込みは reason を常に null にしていたので、実際にはそういう行は無い）。以後に書く行・
-- 更新する行は検査される（この表は追記だけで、既存の行を更新する経路は無い）。
-- all_denied は運用者向けの記録（このテーブル・span）にだけ入り、利用者には出さない。

SET LOCAL lock_timeout = '5s';

-- 0130 の名前なしの CHECK（旧語彙）を定義の中身で探して外す（自動で振られた名前に依らない）。
-- 対象は「reason の語彙を照合する CHECK」1 本だけ: 旧語彙の 2 語（narrow_empty・
-- hydrate_dropped_all）と reason の照合（定義は正規化され `@."reason"` になる）を全部含むものに絞り、ちょうど 1 本でなければ止める
-- （別の検証規則を巻き込んで落とさない・想定外の形なら migration を失敗させる）。
DO $$
DECLARE
    names text[];
BEGIN
    SELECT array_agg(conname) INTO names FROM pg_constraint
     WHERE conrelid = 'answer_retrieval_signal'::regclass
       AND contype = 'c'
       AND pg_get_constraintdef(oid) LIKE '%@."reason" like_regex%'
       AND pg_get_constraintdef(oid) LIKE '%narrow_empty%'
       AND pg_get_constraintdef(oid) LIKE '%hydrate_dropped_all%';
    IF coalesce(cardinality(names), 0) <> 1 THEN
        RAISE EXCEPTION '0132: reason の旧語彙の CHECK がちょうど 1 本ではない: %', names;
    END IF;
    EXECUTE format('ALTER TABLE answer_retrieval_signal DROP CONSTRAINT %I', names[1]);
END $$;

ALTER TABLE answer_retrieval_signal
    ADD CONSTRAINT answer_retrieval_signal_search_reason
    CHECK (not jsonb_path_exists(searches,
        '$[*] ? (@.reason.type() == "string" && !(@.reason like_regex "^(no_readable|no_candidates|all_denied|stale_index|below_min_score|degraded)$"))'))
    NOT VALID;
