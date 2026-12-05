//! PWA PDF の受信・一時保存 API。
//!
//! PDF 本体は専用ディレクトリに保存し、DB にはメタデータだけを登録する。
//! このハンドラでは PDF の解析や Gemini への送信は行わない。

use std::path::Path;

use axum::extract::{Multipart, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Serialize;
use tokio::io::AsyncWriteExt;
use yuuka_db::incoming_pdfs::{self, NewIncomingPdf};
use yuuka_web::{AppState, AuthenticatedUser};

use crate::error::ClientApiError;

const MAX_PDF_BYTES: usize = 10 * 1024 * 1024;
const PDF_RETENTION_HOURS: i64 = 24;

#[derive(Serialize)]
pub struct PdfUploadResponse {
    pub id: String,
    pub original_name: String,
    pub status: &'static str,
    pub expires_at: String,
}

/// 認証済みユーザーの PDF を一時保存する。
///
/// Multipart の `file` フィールドを1つだけ受け付ける。
/// クライアントのファイル名は保存パスに使用しない。
pub async fn upload(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    mut multipart: Multipart,
) -> Result<(StatusCode, Json<PdfUploadResponse>), ClientApiError> {
    let mut pdf_bytes: Option<Vec<u8>> = None;
    let mut submitted_name = None;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|_| ClientApiError::bad_request("invalid multipart body"))?
    {
        if field.name() != Some("file") {
            return Err(ClientApiError::bad_request("unexpected multipart field"));
        }

        if pdf_bytes.is_some() {
            return Err(ClientApiError::bad_request("only one PDF is allowed"));
        }

        submitted_name = field.file_name().map(str::to_owned);
        let mut field_bytes = Vec::new();
        let mut field = field;

        while let Some(chunk) = field
            .chunk()
            .await
            .map_err(|_| ClientApiError::bad_request("could not read uploaded file"))?
        {
            if field_bytes.len().saturating_add(chunk.len()) > MAX_PDF_BYTES {
                return Err(ClientApiError::bad_request("PDF exceeds the 10 MiB limit"));
            }
            field_bytes.extend_from_slice(&chunk);
        }

        if field_bytes.is_empty() {
            return Err(ClientApiError::bad_request("PDF is empty"));
        }
        if !field_bytes.starts_with(b"%PDF-") {
            return Err(ClientApiError::bad_request("file is not a valid PDF"));
        }

        pdf_bytes = Some(field_bytes);
    }

    let bytes = pdf_bytes.ok_or_else(|| ClientApiError::bad_request("file field is required"))?;

    let original_name = safe_original_name(submitted_name.as_deref());
    let (id, storage_key) = new_storage_id()?;

    let pdf_dir = &state.config.pdf_dir;
    tokio::fs::create_dir_all(pdf_dir).await.map_err(|error| {
        tracing::error!(error = %error, "PDF upload: could not create storage directory");
        internal_error()
    })?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(pdf_dir, std::fs::Permissions::from_mode(0o700))
            .await
            .map_err(|error| {
                tracing::error!(error = %error, "PDF upload: could not secure storage directory");
                internal_error()
            })?;
    }

    let path = pdf_dir.join(&storage_key);
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .await
        .map_err(|error| {
            tracing::error!(error = %error, "PDF upload: could not create file");
            internal_error()
        })?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(error) = file
            .set_permissions(std::fs::Permissions::from_mode(0o600))
            .await
        {
            tracing::error!(error = %error, "PDF upload: could not secure file");
            drop(file);
            let _ = tokio::fs::remove_file(&path).await;
            return Err(internal_error());
        }
    }

    if let Err(error) = file.write_all(&bytes).await {
        tracing::error!(error = %error, "PDF upload: file write failed");
        drop(file);
        let _ = tokio::fs::remove_file(&path).await;
        return Err(internal_error());
    }
    if let Err(error) = file.sync_all().await {
        tracing::error!(error = %error, "PDF upload: file sync failed");
        drop(file);
        let _ = tokio::fs::remove_file(&path).await;
        return Err(internal_error());
    }
    drop(file);

    let expires_at = (chrono::Local::now() + chrono::Duration::hours(PDF_RETENTION_HOURS))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();

    let record = NewIncomingPdf {
        id: id.clone(),
        user_id: user.0.discord_id.to_string(),
        original_name: original_name.clone(),
        storage_key,
        expires_at: expires_at.clone(),
    };

    if let Err(error) = incoming_pdfs::create(&state.db.writer, record).await {
        let _ = tokio::fs::remove_file(&path).await;
        return Err(error.into());
    }

    Ok((
        StatusCode::CREATED,
        Json(PdfUploadResponse {
            id,
            original_name,
            status: "uploaded",
            expires_at,
        }),
    ))
}

fn safe_original_name(name: Option<&str>) -> String {
    let normalized = name.unwrap_or("upload.pdf").replace('\\', "/");
    let basename = Path::new(&normalized)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("upload.pdf");

    let cleaned: String = basename
        .chars()
        .filter(|ch| !ch.is_control())
        .take(200)
        .collect();

    if cleaned.trim().is_empty() {
        "upload.pdf".to_owned()
    } else {
        cleaned
    }
}

fn new_storage_id() -> Result<(String, String), ClientApiError> {
    let mut random = [0u8; 16];
    getrandom::getrandom(&mut random).map_err(|error| {
        tracing::error!(error = %error, "PDF upload: secure random generation failed");
        internal_error()
    })?;

    let mut hex = String::with_capacity(32);
    for byte in random {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }

    let id = format!("pdf_{hex}");
    let storage_key = format!("{hex}.pdf");
    Ok((id, storage_key))
}

fn internal_error() -> ClientApiError {
    ClientApiError {
        status: StatusCode::INTERNAL_SERVER_ERROR,
        message: "internal".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::{new_storage_id, safe_original_name};

    #[test]
    fn filename_is_reduced_to_a_safe_basename() {
        assert_eq!(
            safe_original_name(Some("../../private/report.pdf")),
            "report.pdf"
        );
        assert_eq!(
            safe_original_name(Some(r"C:\Users\test\report.pdf")),
            "report.pdf"
        );
    }

    #[test]
    fn filename_falls_back_when_empty() {
        assert_eq!(safe_original_name(None), "upload.pdf");
        assert_eq!(safe_original_name(Some(" \n ")), "upload.pdf");
        assert_eq!(safe_original_name(Some("")), "upload.pdf");
    }

    #[test]
    fn storage_ids_are_random_and_path_safe() {
        let (id1, key1) = new_storage_id().unwrap();
        let (id2, key2) = new_storage_id().unwrap();

        assert_ne!(id1, id2);
        assert_ne!(key1, key2);
        assert!(id1.starts_with("pdf_"));
        assert!(key1.ends_with(".pdf"));
        assert!(!key1.contains('/'));
        assert!(!key1.contains('\\'));
    }
}
