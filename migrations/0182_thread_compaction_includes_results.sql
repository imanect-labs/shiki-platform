-- 会話の要約に、ツールの結果を含めて作ったかの印を足す（PIT-84）。
--
-- true = 含む（結果の本文を載せてよい状態で作った。実際に結果があったかは問わない）か、「含む」要約を引き継いだ /
-- false = 含まない / NULL = 不明（印を足す前の行か、それを引き継いだもの）。要約を使うときに、そのときの共有の
-- 状態と合わせて選ぶ。既定値は付けない（印を書かない旧版のサーバが足した行も「不明」になる）。
SET LOCAL lock_timeout = '5s';
ALTER TABLE thread_compaction ADD COLUMN includes_results boolean;
