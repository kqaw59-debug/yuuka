//! PWA PDF の抽出・状態取得 API。
//!
//! PDF の所有者を必ず認証ユーザーに限定し、同期的な解析は blocking thread で実行する。

use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::Extension;
use axum::Json;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use yuuka_db::incoming_pdfs::{self, PdfStatus};
use yuuka_orchestrator::ChatEngine;
use yuuka_web::{AppState, AuthenticatedUser};

use crate::error::ClientApiError;
use crate::pdf_extract::{extract_pdf_text, ExtractedPdf};

#[derive(Serialize)]
pub struct PdfView {
    pub id: String,
    pub original_name: String,
    pub status: &'static str,
    pub page_count: Option<usize>,
    pub extracted_text: Option<String>,
    pub analysis_result: Option<String>,
    pub expires_at: String,
}

fn status_name(status: PdfStatus) -> &'static str {
    match status {
        PdfStatus::Uploaded => "uploaded",
        PdfStatus::Extracting => "extracting",
        PdfStatus::Extracted => "extracted",
        PdfStatus::Analyzing => "analyzing",
        PdfStatus::Completed => "completed",
        PdfStatus::Failed => "failed",
    }
}

fn view(
    id: String,
    original_name: String,
    status: PdfStatus,
    page_count: Option<usize>,
    extracted_text: Option<String>,
    analysis_result: Option<String>,
    expires_at: String,
) -> PdfView {
    PdfView {
        id,
        original_name,
        status: status_name(status),
        page_count,
        extracted_text,
        analysis_result,
        expires_at,
    }
}

/// 所有者本人の PDF 状態と抽出テキストを取得する。
pub async fn get(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<PdfView>, ClientApiError> {
    let uid = user.0.discord_id.to_string();
    let Some(pdf) = incoming_pdfs::get_for_user(&state.db.read, id, uid).await? else {
        return Err(ClientApiError::not_found("Not found"));
    };

    Ok(Json(view(
        pdf.id,
        pdf.original_name,
        pdf.status,
        pdf.page_count,
        pdf.extracted_text,
        pdf.analysis_result,
        pdf.expires_at,
    )))
}

/// 所有者本人のアップロード済み PDF をローカルで抽出する。
pub async fn extract(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<PdfView>, ClientApiError> {
    let uid = user.0.discord_id.to_string();
    let Some(pdf) = incoming_pdfs::get_for_user(&state.db.read, id.clone(), uid.clone()).await?
    else {
        return Err(ClientApiError::not_found("Not found"));
    };

    if pdf.status != PdfStatus::Uploaded {
        return Err(ClientApiError::conflict("PDF is not awaiting extraction"));
    }

    if !valid_storage_key(&pdf.storage_key) {
        let _ = incoming_pdfs::transition(
            &state.db.writer,
            id,
            uid,
            PdfStatus::Uploaded,
            PdfStatus::Failed,
            None,
            None,
        )
        .await?;
        return Err(ClientApiError::bad_request("PDF could not be extracted"));
    }

    let changed = incoming_pdfs::transition(
        &state.db.writer,
        id.clone(),
        uid.clone(),
        PdfStatus::Uploaded,
        PdfStatus::Extracting,
        None,
        None,
    )
    .await?;

    if !changed {
        return Err(ClientApiError::conflict(
            "PDF extraction is already in progress",
        ));
    }

    let path = state.config.pdf_dir.join(&pdf.storage_key);
    let result = tokio::task::spawn_blocking(move || {
        let bytes = std::fs::read(path).map_err(|_| ())?;
        extract_pdf_text(&bytes).map_err(|_| ())
    })
    .await;

    let extracted: ExtractedPdf = match result {
        Ok(Ok(extracted)) => extracted,
        Ok(Err(())) => {
            incoming_pdfs::transition(
                &state.db.writer,
                id,
                uid,
                PdfStatus::Extracting,
                PdfStatus::Failed,
                None,
                None,
            )
            .await?;
            return Err(ClientApiError::bad_request("PDF could not be extracted"));
        }
        Err(error) => {
            tracing::error!(error = %error, "PDF extraction worker failed");
            incoming_pdfs::transition(
                &state.db.writer,
                id,
                uid,
                PdfStatus::Extracting,
                PdfStatus::Failed,
                None,
                None,
            )
            .await?;
            return Err(ClientApiError {
                status: StatusCode::INTERNAL_SERVER_ERROR,
                message: "internal".to_owned(),
            });
        }
    };

    let changed = incoming_pdfs::mark_extracted(
        &state.db.writer,
        id.clone(),
        uid,
        extracted.text.clone(),
        extracted.page_count,
    )
    .await?;

    if !changed {
        return Err(ClientApiError::conflict("PDF extraction state changed"));
    }

    Ok(Json(PdfView {
        id,
        original_name: pdf.original_name,
        status: "extracted",
        page_count: Some(extracted.page_count),
        extracted_text: Some(extracted.text),
        analysis_result: None,
        expires_at: pdf.expires_at,
    }))
}

#[derive(Deserialize)]
pub struct AnalyzePdfRequest {
    /// 抽出テキストを Gemini に送ることへのユーザーの明示的な同意。
    pub consent: bool,
}

/// ユーザーが明示的に同意した場合だけ、抽出済みテキストを Gemini で分析する。
pub async fn analyze(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Extension(engine): Extension<Arc<ChatEngine>>,
    AxumPath(id): AxumPath<String>,
    Json(request): Json<AnalyzePdfRequest>,
) -> Result<Json<PdfView>, ClientApiError> {
    if !request.consent {
        return Err(ClientApiError::bad_request(
            "Consent is required before sending PDF text to Gemini",
        ));
    }

    let uid = user.0.discord_id.to_string();
    let Some(pdf) = incoming_pdfs::get_for_user(&state.db.read, id.clone(), uid.clone()).await?
    else {
        return Err(ClientApiError::not_found("Not found"));
    };

    if pdf.status != PdfStatus::Extracted {
        return Err(ClientApiError::conflict("PDF is not ready for analysis"));
    }

    let Some(extracted_text) = pdf.extracted_text.clone() else {
        return Err(ClientApiError::conflict("PDF has no extracted text"));
    };

    let changed = incoming_pdfs::transition(
        &state.db.writer,
        id.clone(),
        uid.clone(),
        PdfStatus::Extracted,
        PdfStatus::Analyzing,
        None,
        None,
    )
    .await?;

    if !changed {
        return Err(ClientApiError::conflict(
            "PDF analysis is already in progress",
        ));
    }

    let analysis = match engine.analyze_pdf_text(&uid, &extracted_text).await {
        Ok(result) if !result.trim().is_empty() => result,
        Ok(_) => {
            incoming_pdfs::transition(
                &state.db.writer,
                id,
                uid,
                PdfStatus::Analyzing,
                PdfStatus::Failed,
                None,
                None,
            )
            .await?;
            return Err(ClientApiError {
                status: StatusCode::BAD_GATEWAY,
                message: "Gemini returned an empty analysis".to_owned(),
            });
        }
        Err(error) => {
            // エラー文字列に内部情報が含まれる可能性があるため、詳細は返さず本文もログに出さない。
            tracing::warn!(error = %error, "PDF Gemini analysis failed");
            incoming_pdfs::transition(
                &state.db.writer,
                id,
                uid,
                PdfStatus::Analyzing,
                PdfStatus::Failed,
                None,
                None,
            )
            .await?;
            return Err(ClientApiError {
                status: StatusCode::BAD_GATEWAY,
                message: "PDF analysis failed".to_owned(),
            });
        }
    };

    let changed = incoming_pdfs::transition(
        &state.db.writer,
        id.clone(),
        uid,
        PdfStatus::Analyzing,
        PdfStatus::Completed,
        None,
        Some(analysis.clone()),
    )
    .await?;

    if !changed {
        return Err(ClientApiError::conflict("PDF analysis state changed"));
    }

    Ok(Json(PdfView {
        id,
        original_name: pdf.original_name,
        status: "completed",
        page_count: pdf.page_count,
        extracted_text: Some(extracted_text),
        analysis_result: Some(analysis),
        expires_at: pdf.expires_at,
    }))
}

fn valid_storage_key(key: &str) -> bool {
    let Some(stem) = key.strip_suffix(".pdf") else {
        return false;
    };
    stem.len() == 32 && stem.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::valid_storage_key;

    #[test]
    fn storage_key_must_be_a_generated_hex_name() {
        assert!(valid_storage_key("0123456789abcdef0123456789abcdef.pdf"));
        assert!(!valid_storage_key("../secret.pdf"));
        assert!(!valid_storage_key("short.pdf"));
        assert!(!valid_storage_key("0123456789abcdef0123456789abcdef.PDF"));
    }
}
