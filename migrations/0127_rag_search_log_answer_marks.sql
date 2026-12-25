-- 検索の記録（rag_search_log・0125）に、回答ごとの自動の信号を足す。
--
-- 回答（message_id）の生成が終わった時点で、その回答のための検索（doc_search・古典 RAG 注入）の行に
-- 印を付ける（crates/rag/src/search_log_marks.rs）。どちらも件数・真偽だけで、文言・本文は持たない。
--
-- started_at    検索を始めた時刻（並列の検索は終わる順が入れ替わるので、回の番号はこれで数える）。
-- search_round  その回答の中で何回目の検索か（1 始まり・検索を始めた順）。2 以上が「検索し直し」。
-- uncited       その検索が返したチャンクが、回答の本文の引用（[n]）に 1 つも入らなかった。
--               0 件の検索も true（返したものが無い）。生成が中断した回答は判定せず NULL のまま。
--
-- どちらも、回答のための検索でない行（POST /search 等）と、まだ回答が確定していない行は NULL。
-- 制約は NOT VALID で足す（既存の行を全走査しない）。既存の行は 3 列とも NULL なので制約を満たし、
-- 以後に書く行・更新する行は検査される。ADD COLUMN（NULL 可・既定値なし）は表を書き換えない。
SET LOCAL lock_timeout = '5s';
ALTER TABLE rag_search_log
    ADD COLUMN started_at timestamptz,
    ADD COLUMN search_round int,
    ADD COLUMN uncited boolean;
ALTER TABLE rag_search_log
    ADD CONSTRAINT rag_search_log_search_round_positive
        CHECK (search_round >= 1) NOT VALID,
    ADD CONSTRAINT rag_search_log_marks_need_answer
        CHECK ((search_round IS NULL AND uncited IS NULL) OR message_id IS NOT NULL) NOT VALID;
