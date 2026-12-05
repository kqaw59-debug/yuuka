//! PWA 受信 PDF のメタデータ操作。
//!
//! PDF 本体はファイルシステムに置き、このモジュールではメタデータと
//! 抽出テキスト・解析結果だけを管理する。通常のチャット履歴とは分離する。

use rusqlite::{params, Connection, OptionalExtension, Row};
use yuuka_core::DbError;

use crate::{map_sqlite, ReadPool, WriterHandle};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PdfStatus {
    Uploaded,
    Extracting,
    Extracted,
    Analyzing,
    Completed,
    Failed,
}

impl PdfStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Uploaded => "uploaded",
            Self::Extracting => "extracting",
            Self::Extracted => "extracted",
            Self::Analyzing => "analyzing",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }

    fn parse(value: &str) -> Result<Self, DbError> {
        match value {
            "uploaded" => Ok(Self::Uploaded),
            "extracting" => Ok(Self::Extracting),
            "extracted" => Ok(Self::Extracted),
            "analyzing" => Ok(Self::Analyzing),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            other => Err(DbError::Operation(format!(
                "unknown incoming PDF status: {other}"
            ))),
        }
    }

    fn can_transition_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Uploaded, Self::Extracting)
                | (Self::Extracting, Self::Extracted)
                | (Self::Extracting, Self::Failed)
                | (Self::Extracted, Self::Analyzing)
                | (Self::Extracted, Self::Failed)
                | (Self::Analyzing, Self::Completed)
                | (Self::Analyzing, Self::Failed)
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewIncomingPdf {
    pub id: String,
    pub user_id: String,
    pub original_name: String,
    pub storage_key: String,
    pub expires_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncomingPdf {
    pub id: String,
    pub user_id: String,
    pub original_name: String,
    pub storage_key: String,
    pub status: PdfStatus,
    pub extracted_text: Option<String>,
    pub analysis_result: Option<String>,
    pub page_count: Option<usize>,
    pub created_at: String,
    pub updated_at: String,
    pub expires_at: String,
}

/// PDF メタデータを登録する。PDF 本体の保存は呼び出し側が別途行う。
pub async fn create(writer: &WriterHandle, pdf: NewIncomingPdf) -> Result<(), DbError> {
    writer
        .transaction(move |tx| {
            tx.execute(
                "INSERT INTO incoming_pdfs
                 (id, user_id, original_name, storage_key, status, expires_at)
                 VALUES (?1, ?2, ?3, ?4, 'uploaded', ?5)",
                params![
                    pdf.id,
                    pdf.user_id,
                    pdf.original_name,
                    pdf.storage_key,
                    pdf.expires_at
                ],
            )
            .map_err(map_sqlite)?;
            Ok(())
        })
        .await
}

/// 所有者を必須条件にして PDF を取得する。
pub async fn get_for_user(
    read: &ReadPool,
    id: String,
    user_id: String,
) -> Result<Option<IncomingPdf>, DbError> {
    read.read(move |conn| get_for_user_on(conn, &id, &user_id))
        .await
}

/// 期待する現在状態と所有者が一致した場合だけ状態を進める。
///
/// `false` は対象なし・所有者不一致・状態不一致・許可されない遷移を表す。
/// `Some` のテキスト値だけを更新し、`None` は既存値を保持する。
pub async fn transition(
    writer: &WriterHandle,
    id: String,
    user_id: String,
    expected: PdfStatus,
    next: PdfStatus,
    extracted_text: Option<String>,
    analysis_result: Option<String>,
) -> Result<bool, DbError> {
    if !expected.can_transition_to(next) {
        return Ok(false);
    }

    writer
        .transaction(move |tx| {
            let changed = tx
                .execute(
                    "UPDATE incoming_pdfs
                     SET status = ?1,
                         extracted_text = COALESCE(?2, extracted_text),
                         analysis_result = COALESCE(?3, analysis_result),
                         updated_at = datetime('now', 'localtime')
                     WHERE id = ?4 AND user_id = ?5 AND status = ?6",
                    params![
                        next.as_str(),
                        extracted_text,
                        analysis_result,
                        id,
                        user_id,
                        expected.as_str()
                    ],
                )
                .map_err(map_sqlite)?;
            Ok(changed == 1)
        })
        .await
}

/// 抽出完了時にテキストとページ数を同時に保存する。
pub async fn mark_extracted(
    writer: &WriterHandle,
    id: String,
    user_id: String,
    extracted_text: String,
    page_count: usize,
) -> Result<bool, DbError> {
    let page_count = i64::try_from(page_count)
        .map_err(|_| DbError::Operation("invalid PDF page count".to_owned()))?;
    if page_count == 0 {
        return Err(DbError::Operation("invalid PDF page count".to_owned()));
    }

    writer
        .transaction(move |tx| {
            let changed = tx
                .execute(
                    "UPDATE incoming_pdfs
                     SET status = 'extracted',
                         extracted_text = ?1,
                         page_count = ?2,
                         updated_at = datetime('now', 'localtime')
                     WHERE id = ?3 AND user_id = ?4 AND status = 'extracting'",
                    params![extracted_text, page_count, id, user_id],
                )
                .map_err(map_sqlite)?;
            Ok(changed == 1)
        })
        .await
}

/// 指定時刻までに期限切れとなったレコードを取得する。
/// 呼び出し側は storage_key を使ってファイルを削除した後、DB行も削除する。
pub async fn list_expired(read: &ReadPool, now: String) -> Result<Vec<IncomingPdf>, DbError> {
    read.read(move |conn| {
        let mut stmt = conn
            .prepare(
                "SELECT id, user_id, original_name, storage_key, status,
                        extracted_text, analysis_result, created_at, updated_at, expires_at, page_count
                 FROM incoming_pdfs
                 WHERE expires_at <= ?1
                 ORDER BY expires_at ASC",
            )
            .map_err(map_sqlite)?;
        let rows = stmt.query_map([now], row_to_pdf).map_err(map_sqlite)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(map_sqlite)
    })
    .await
}

/// ファイル削除に成功した後で、所有者と ID を指定してレコードを削除する。
pub async fn delete(writer: &WriterHandle, id: String, user_id: String) -> Result<bool, DbError> {
    writer
        .transaction(move |tx| {
            let changed = tx
                .execute(
                    "DELETE FROM incoming_pdfs WHERE id = ?1 AND user_id = ?2",
                    params![id, user_id],
                )
                .map_err(map_sqlite)?;
            Ok(changed == 1)
        })
        .await
}

fn get_for_user_on(
    conn: &Connection,
    id: &str,
    user_id: &str,
) -> Result<Option<IncomingPdf>, DbError> {
    conn.query_row(
        "SELECT id, user_id, original_name, storage_key, status,
                extracted_text, analysis_result, created_at, updated_at, expires_at, page_count
         FROM incoming_pdfs WHERE id = ?1 AND user_id = ?2",
        params![id, user_id],
        row_to_pdf,
    )
    .optional()
    .map_err(map_sqlite)
}

fn row_to_pdf(row: &Row<'_>) -> rusqlite::Result<IncomingPdf> {
    let status: String = row.get(4)?;
    let status = PdfStatus::parse(&status).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            4,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::other(error.to_string())),
        )
    })?;

    Ok(IncomingPdf {
        id: row.get(0)?,
        user_id: row.get(1)?,
        original_name: row.get(2)?,
        storage_key: row.get(3)?,
        status,
        extracted_text: row.get(5)?,
        analysis_result: row.get(6)?,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
        expires_at: row.get(9)?,
        page_count: row
            .get::<_, Option<i64>>(10)?
            .and_then(|n| usize::try_from(n).ok()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run_migrations;
    use tempfile::tempdir;

    fn migrated_connection() -> (tempfile::TempDir, Connection) {
        let dir = tempdir().unwrap();
        let path = dir.path().join("pdf.sqlite");
        let mut conn = Connection::open(path).unwrap();
        run_migrations(&mut conn).unwrap();
        (dir, conn)
    }

    fn seed(conn: &Connection, id: &str, user: &str, expires_at: &str) {
        conn.execute(
            "INSERT INTO incoming_pdfs
             (id, user_id, original_name, storage_key, status, expires_at)
             VALUES (?1, ?2, 'sample.pdf', ?3, 'uploaded', ?4)",
            params![id, user, format!("storage-{id}"), expires_at],
        )
        .unwrap();
    }

    #[test]
    fn lookup_requires_matching_owner() {
        let (_dir, conn) = migrated_connection();
        seed(&conn, "pdf-1", "user-a", "2099-01-01 00:00:00");

        assert!(get_for_user_on(&conn, "pdf-1", "user-a").unwrap().is_some());
        assert!(get_for_user_on(&conn, "pdf-1", "user-b").unwrap().is_none());
    }

    #[test]
    fn transition_requires_expected_state_and_owner() {
        let (_dir, conn) = migrated_connection();
        seed(&conn, "pdf-1", "user-a", "2099-01-01 00:00:00");

        assert!(!transition_on(
            &conn,
            "pdf-1",
            "user-b",
            PdfStatus::Uploaded,
            PdfStatus::Extracting,
            None,
            None
        )
        .unwrap());

        assert!(!transition_on(
            &conn,
            "pdf-1",
            "user-a",
            PdfStatus::Extracted,
            PdfStatus::Analyzing,
            None,
            None
        )
        .unwrap());

        assert!(transition_on(
            &conn,
            "pdf-1",
            "user-a",
            PdfStatus::Uploaded,
            PdfStatus::Extracting,
            None,
            None
        )
        .unwrap());

        assert!(!transition_on(
            &conn,
            "pdf-1",
            "user-a",
            PdfStatus::Uploaded,
            PdfStatus::Extracting,
            None,
            None
        )
        .unwrap());

        let status: String = conn
            .query_row(
                "SELECT status FROM incoming_pdfs WHERE id='pdf-1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(status, "extracting");
    }

    #[test]
    fn expired_query_uses_expiry_timestamp() {
        let (_dir, conn) = migrated_connection();
        seed(&conn, "old", "user-a", "2020-01-01 00:00:00");
        seed(&conn, "new", "user-a", "2099-01-01 00:00:00");

        let mut stmt = conn
            .prepare(
                "SELECT id FROM incoming_pdfs
             WHERE expires_at <= ?1 ORDER BY expires_at ASC",
            )
            .unwrap();
        let ids = stmt
            .query_map(["2025-01-01 00:00:00"], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();

        assert_eq!(ids, vec!["old"]);
    }

    fn transition_on(
        conn: &Connection,
        id: &str,
        user_id: &str,
        expected: PdfStatus,
        next: PdfStatus,
        extracted_text: Option<&str>,
        analysis_result: Option<&str>,
    ) -> Result<bool, DbError> {
        if !expected.can_transition_to(next) {
            return Ok(false);
        }
        let changed = conn
            .execute(
                "UPDATE incoming_pdfs
             SET status = ?1,
                 extracted_text = COALESCE(?2, extracted_text),
                 analysis_result = COALESCE(?3, analysis_result),
                 updated_at = datetime('now', 'localtime')
             WHERE id = ?4 AND user_id = ?5 AND status = ?6",
                params![
                    next.as_str(),
                    extracted_text,
                    analysis_result,
                    id,
                    user_id,
                    expected.as_str()
                ],
            )
            .map_err(map_sqlite)?;
        Ok(changed == 1)
    }
}

#[cfg(test)]
mod public_api_tests {
    use super::*;
    use crate::{ReadPool, WriterHandle};
    use tempfile::tempdir;

    #[tokio::test]
    async fn public_api_works_through_writer_and_read_pool() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("incoming-pdfs.sqlite");

        let writer = WriterHandle::spawn_bootstrapping(path.clone()).unwrap();
        let read = ReadPool::open(&path).unwrap();

        let pdf = NewIncomingPdf {
            id: "pdf-integration-1".into(),
            user_id: "user-1".into(),
            original_name: "sample.pdf".into(),
            storage_key: "random-storage-key".into(),
            expires_at: "2000-01-01 00:00:00".into(),
        };

        create(&writer, pdf).await.unwrap();

        let found = get_for_user(&read, "pdf-integration-1".into(), "user-1".into())
            .await
            .unwrap()
            .expect("登録した PDF が取得できること");

        assert_eq!(found.status, PdfStatus::Uploaded);

        assert!(
            get_for_user(&read, "pdf-integration-1".into(), "another-user".into(),)
                .await
                .unwrap()
                .is_none()
        );

        assert!(transition(
            &writer,
            "pdf-integration-1".into(),
            "user-1".into(),
            PdfStatus::Uploaded,
            PdfStatus::Extracting,
            None,
            None,
        )
        .await
        .unwrap());

        assert!(mark_extracted(
            &writer,
            "pdf-integration-1".into(),
            "user-1".into(),
            "抽出テキスト".into(),
            3,
        )
        .await
        .unwrap());

        let extracted = get_for_user(&read, "pdf-integration-1".into(), "user-1".into())
            .await
            .unwrap()
            .unwrap();

        assert_eq!(extracted.status, PdfStatus::Extracted);
        assert_eq!(extracted.extracted_text.as_deref(), Some("抽出テキスト"));
        assert_eq!(extracted.page_count, Some(3));

        let expired = list_expired(&read, "2099-01-01 00:00:00".into())
            .await
            .unwrap();
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].id, "pdf-integration-1");
        assert_eq!(expired[0].page_count, Some(3));

        assert!(
            !delete(&writer, "pdf-integration-1".into(), "another-user".into(),)
                .await
                .unwrap()
        );

        assert!(
            delete(&writer, "pdf-integration-1".into(), "user-1".into(),)
                .await
                .unwrap()
        );
    }
}
