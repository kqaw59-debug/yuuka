//! 受信 PDF の期限切れファイルとメタデータを削除する。

use async_trait::async_trait;
use chrono::Local;
use yuuka_db::incoming_pdfs;

use crate::context::ServiceContext;
use crate::schedule::{CronService, Schedule};

/// アップロード時に生成する保存キーだけを許可する。
fn valid_storage_key(key: &str) -> bool {
    let Some(stem) = key.strip_suffix(".pdf") else {
        return false;
    };
    stem.len() == 32 && stem.bytes().all(|byte| byte.is_ascii_hexdigit())
}

async fn cleanup_expired(ctx: &ServiceContext) -> Result<usize, String> {
    let Some(pdf_dir) = ctx.pdf_dir.as_ref() else {
        return Ok(0);
    };

    let now = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let expired = incoming_pdfs::list_expired(&ctx.db.read, now)
        .await
        .map_err(|error| error.to_string())?;

    let mut removed = 0;
    for pdf in expired {
        if !valid_storage_key(&pdf.storage_key) {
            tracing::warn!(pdf_id = %pdf.id, "不正な PDF 保存キーのため削除を保留しました");
            continue;
        }

        let path = pdf_dir.join(&pdf.storage_key);
        match tokio::fs::remove_file(&path).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                tracing::warn!(pdf_id = %pdf.id, error = %error, "期限切れ PDF ファイルの削除に失敗しました");
                continue;
            }
        }

        match incoming_pdfs::delete(&ctx.db.writer, pdf.id.clone(), pdf.user_id.clone()).await {
            Ok(true) => removed += 1,
            Ok(false) => {
                tracing::warn!(pdf_id = %pdf.id, "PDF ファイル削除後に DB レコードが見つかりませんでした")
            }
            Err(error) => {
                tracing::error!(pdf_id = %pdf.id, error = %error, "期限切れ PDF の DB レコード削除に失敗しました")
            }
        }
    }

    Ok(removed)
}

/// 期限切れの受信 PDF を毎時削除する。
pub struct PdfCleanupService;

#[async_trait]
impl CronService for PdfCleanupService {
    fn name(&self) -> &'static str {
        "pdf-cleanup"
    }

    fn schedule(&self) -> Schedule {
        Schedule::Hourly
    }

    async fn tick(&self, ctx: &ServiceContext) {
        match cleanup_expired(ctx).await {
            Ok(count) if count > 0 => {
                tracing::info!(removed = count, "期限切れ PDF を削除しました");
            }
            Ok(_) => {}
            Err(error) => tracing::error!(error = %error, "PDF クリーンアップに失敗しました"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{ctx_null, seeded_db};

    #[tokio::test]
    async fn removes_expired_file_and_database_record() {
        let (db, _db_dir) = seeded_db("");
        let pdf_dir = tempfile::tempdir().unwrap();
        let key = "0123456789abcdef0123456789abcdef.pdf";
        tokio::fs::write(pdf_dir.path().join(key), b"%PDF-test")
            .await
            .unwrap();

        db.writer.execute(move |conn| {
            conn.execute(
                "INSERT INTO incoming_pdfs (id, user_id, original_name, storage_key, status, expires_at)
                 VALUES ('pdf-1', 'user-1', 'sample.pdf', ?1, 'uploaded', '2000-01-01 00:00:00')",
                [key],
            ).map_err(yuuka_db::map_sqlite)?;
            Ok(())
        }).await.unwrap();

        let ctx = ctx_null(db).with_pdf_dir(pdf_dir.path().to_path_buf());
        assert_eq!(cleanup_expired(&ctx).await.unwrap(), 1);
        assert!(!pdf_dir.path().join(key).exists());

        let remaining: i64 = ctx
            .db
            .read
            .read(|conn| {
                conn.query_row("SELECT COUNT(*) FROM incoming_pdfs", [], |row| row.get(0))
                    .map_err(yuuka_db::map_sqlite)
            })
            .await
            .unwrap();
        assert_eq!(remaining, 0);
    }

    #[tokio::test]
    async fn invalid_storage_key_is_not_deleted() {
        let (db, _db_dir) = seeded_db("");
        db.writer.execute(|conn| {
            conn.execute(
                "INSERT INTO incoming_pdfs (id, user_id, original_name, storage_key, status, expires_at)
                 VALUES ('pdf-2', 'user-1', 'sample.pdf', '../outside.pdf', 'uploaded', '2000-01-01 00:00:00')",
                [],
            ).map_err(yuuka_db::map_sqlite)?;
            Ok(())
        }).await.unwrap();

        let pdf_dir = tempfile::tempdir().unwrap();
        let ctx = ctx_null(db).with_pdf_dir(pdf_dir.path().to_path_buf());
        assert_eq!(cleanup_expired(&ctx).await.unwrap(), 0);

        let remaining: i64 = ctx
            .db
            .read
            .read(|conn| {
                conn.query_row("SELECT COUNT(*) FROM incoming_pdfs", [], |row| row.get(0))
                    .map_err(yuuka_db::map_sqlite)
            })
            .await
            .unwrap();
        assert_eq!(remaining, 1);
    }
}
