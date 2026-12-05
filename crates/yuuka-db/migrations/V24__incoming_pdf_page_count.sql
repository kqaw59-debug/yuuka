-- V24: PWA 受信 PDF のページ数を永続化する。
-- 既存レコードは NULL とし、過去データとの互換性を保つ。
ALTER TABLE incoming_pdfs ADD COLUMN page_count INTEGER
  CHECK (page_count IS NULL OR page_count > 0);
