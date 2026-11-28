-- 検索の記録（rag_search_log・0124）に、回答ごとの自動の信号を足す。
--
-- 回答（message_id）の生成が終わった時点で、その回答のための検索（doc_search・古典 RAG 注入）の行に
-- 印を付ける（crates/rag/src/search_log_marks.rs）。どちらも件数・真偽だけで、文言・本文は持たない。
--
-- search_round  その回答の中で何回目の検索か（1 始まり・検索した順）。2 以上が「検索し直し」。
-- uncited       その検索が返したチャンクが、回答の本文の引用（[n]）に 1 つも入らなかった。
--               0 件の検索も true（返したものが無い）。生成が中断した回答は判定せず NULL のまま。
--
-- どちらも、回答のための検索でない行（POST /search 等）と、まだ回答が確定していない行は NULL。
SET LOCAL lock_timeout = '5s';
ALTER TABLE rag_search_log
    ADD COLUMN search_round int CHECK (search_round >= 1),
    ADD COLUMN uncited boolean,
    ADD CONSTRAINT rag_search_log_marks_need_answer
        CHECK ((search_round IS NULL AND uncited IS NULL) OR message_id IS NOT NULL);
