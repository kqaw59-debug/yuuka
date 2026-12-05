-- V23: PWA 受信 PDF の一時管理。
--
-- PDF 本体は WebConfig::pdf_dir 配下に保存し、DB には保存しない。
-- storage_key はアプリケーションが生成するランダムなファイル識別子であり、
-- クライアントから渡されたパスをそのまま使用してはならない。
--
-- 抽出テキストと Gemini 解析結果は通常のチャット履歴とは分離して保持する。
-- Gemini への送信は、ユーザーが内容を確認して明示的に実行した場合に限る。
CREATE TABLE incoming_pdfs (
  id TEXT PRIMARY KEY,
  user_id TEXT NOT NULL,
  original_name TEXT NOT NULL,
  storage_key TEXT NOT NULL UNIQUE,
  status TEXT NOT NULL
    CHECK (status IN (
      'uploaded',
      'extracting',
      'extracted',
      'analyzing',
      'completed',
      'failed'
    )),
  extracted_text TEXT,
  analysis_result TEXT,
  created_at TEXT NOT NULL DEFAULT (datetime('now', 'localtime')),
  updated_at TEXT NOT NULL DEFAULT (datetime('now', 'localtime')),
  expires_at TEXT NOT NULL
);

-- ユーザーごとの PDF 一覧取得。
CREATE INDEX idx_incoming_pdfs_user_created
  ON incoming_pdfs (user_id, created_at DESC);

-- 期限切れファイル・レコードの定期削除。
CREATE INDEX idx_incoming_pdfs_expires_at
  ON incoming_pdfs (expires_at);
