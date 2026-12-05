//! ローカルPDFテキスト抽出。
//!
//! PDFバイナリを外部サービスへ送らず、このモジュール内でテキスト化する。
//! ページ単位の展開制限と文書全体のテキスト量制限を別々に適用する。

use lopdf::{Document, LoadOptions};
use thiserror::Error;

const MAX_PAGES: usize = 50;
const MAX_DOCUMENT_STREAM_BYTES: usize = 16 * 1024 * 1024;
const MAX_PAGE_DECOMPRESSED_BYTES: usize = 2 * 1024 * 1024;
const MAX_EXTRACTED_CHARS: usize = 100_000;

#[derive(Debug, Error)]
pub enum PdfExtractError {
    #[error("PDF could not be parsed")]
    InvalidPdf,
    #[error("encrypted PDFs are not supported")]
    Encrypted,
    #[error("PDF has too many pages (maximum {MAX_PAGES})")]
    TooManyPages,
    #[error("PDF decompressed content exceeds the allowed limit")]
    DecompressionLimit,
    #[error("PDF extracted text exceeds the allowed limit")]
    TextLimit,
    #[error("PDF contains no extractable text")]
    NoText,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedPdf {
    pub page_count: usize,
    pub text: String,
}

/// PDFをローカルで読み込み、ページごとにテキストを抽出する。
///
/// この関数は同期処理であり、HTTPハンドラのasync executor上で直接実行しないこと。
pub fn extract_pdf_text(bytes: &[u8]) -> Result<ExtractedPdf, PdfExtractError> {
    if !bytes.starts_with(b"%PDF-") {
        return Err(PdfExtractError::InvalidPdf);
    }

    let options = LoadOptions {
        strict: true,
        max_decompressed_size: Some(MAX_DOCUMENT_STREAM_BYTES),
        ..LoadOptions::default()
    };

    let document = Document::load_mem_with_options(bytes, options).map_err(|error| {
        if matches!(
            error,
            lopdf::Error::Decompress(lopdf::DecompressError::MemoryLimitExceeded { .. })
        ) {
            PdfExtractError::DecompressionLimit
        } else if matches!(
            error,
            lopdf::Error::AlreadyEncrypted
                | lopdf::Error::InvalidPassword
                | lopdf::Error::Decryption(_)
        ) {
            PdfExtractError::Encrypted
        } else {
            PdfExtractError::InvalidPdf
        }
    })?;

    if document.is_encrypted() {
        return Err(PdfExtractError::Encrypted);
    }

    let pages = document.get_pages();
    if pages.is_empty() {
        return Err(PdfExtractError::InvalidPdf);
    }
    if pages.len() > MAX_PAGES {
        return Err(PdfExtractError::TooManyPages);
    }

    let mut text = String::new();
    let mut extracted_chars = 0usize;
    for page_number in pages.keys().copied() {
        let chunks =
            document.extract_text_chunks_with_limit(&[page_number], MAX_PAGE_DECOMPRESSED_BYTES);

        for chunk in chunks {
            let fragment = chunk.map_err(|error| {
                if matches!(
                    error,
                    lopdf::Error::Decompress(lopdf::DecompressError::MemoryLimitExceeded { .. })
                ) {
                    PdfExtractError::DecompressionLimit
                } else {
                    PdfExtractError::InvalidPdf
                }
            })?;

            extracted_chars = extracted_chars.saturating_add(fragment.chars().count());
            if extracted_chars > MAX_EXTRACTED_CHARS {
                return Err(PdfExtractError::TextLimit);
            }
            text.push_str(&fragment);
        }
    }

    if text.trim().is_empty() {
        return Err(PdfExtractError::NoText);
    }

    Ok(ExtractedPdf {
        page_count: pages.len(),
        text,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{dictionary, Object, Stream};

    fn make_pdf(page_texts: &[&str]) -> Vec<u8> {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });

        let kids: Vec<Object> = page_texts
            .iter()
            .map(|text| {
                let content = format!("BT\n/F1 12 Tf\n100 700 Td\n({text}) Tj\nET\n");
                let contents_id = doc.add_object(Stream::new(dictionary! {}, content.into_bytes()));
                Object::Reference(doc.add_object(dictionary! {
                    "Type" => "Page",
                    "Parent" => pages_id,
                    "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                    "Resources" => dictionary! {
                        "Font" => dictionary! { "F1" => font_id }
                    },
                    "Contents" => contents_id,
                }))
            })
            .collect();

        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => kids,
                "Count" => page_texts.len() as i64,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);

        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).expect("test PDF should serialize");
        bytes
    }

    #[test]
    fn extracts_text_from_a_valid_pdf() {
        let bytes = make_pdf(&["Hello PDF"]);
        let extracted = extract_pdf_text(&bytes).expect("PDF extraction should succeed");

        assert_eq!(extracted.page_count, 1);
        assert!(extracted.text.contains("Hello PDF"));
    }

    #[test]
    fn rejects_non_pdf_input() {
        assert!(matches!(
            extract_pdf_text(b"not a PDF"),
            Err(PdfExtractError::InvalidPdf)
        ));
    }

    #[test]
    fn rejects_more_than_maximum_pages() {
        let texts = vec!["page"; MAX_PAGES + 1];
        let refs: Vec<&str> = texts.iter().copied().collect();
        let bytes = make_pdf(&refs);

        assert!(matches!(
            extract_pdf_text(&bytes),
            Err(PdfExtractError::TooManyPages)
        ));
    }

    #[test]
    fn rejects_extracted_text_over_limit() {
        let large_text = "x".repeat(MAX_EXTRACTED_CHARS + 1);
        let bytes = make_pdf(&[&large_text]);

        assert!(matches!(
            extract_pdf_text(&bytes),
            Err(PdfExtractError::TextLimit)
        ));
    }
}
