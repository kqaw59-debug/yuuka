//! yuuka-web 実行時設定（Phase 1 増分1）。
//!
//! 現状は policy URL と HTTPS 判定のみ。後続で `yuuka_core::Config` から構築する。

use std::path::{Path, PathBuf};

/// web 層の実行時設定。
#[derive(Debug, Clone, Default)]
pub struct WebConfig {
    /// プライバシーポリシー URL（`/api/me` 等で常に返す。未設定は空文字＝Node と一致）。
    pub privacy_policy_url: String,
    /// 利用規約 URL（同上）。
    pub terms_url: String,
    /// HTTPS デプロイか（Cookie 名 `__Host-` の選択に使う・§11.3）。
    pub https: bool,
    /// CSRF の許可オリジン ホスト名（`config.base_url` のホスト名・Node `isAllowedHost`）。
    /// `None`（`BASE_URL` 未設定）は localhost 群を許可する開発既定。**クライアント供給の `Host`
    /// には依存しない**（Host 注入で allowlist を迂回されないための設定ベース信頼アンカー）。
    pub allowed_host: Option<String>,
    /// XFF 信頼判定に使う信頼プロキシ（レート制限のクライアント IP 解決・Node `getClientIp`）。
    /// 直前 peer がこのリストに含まれるときのみ `X-Forwarded-For` を信頼する。
    pub trusted_proxies: Vec<std::net::IpAddr>,
    /// タイムライン メディアの保存ディレクトリ（Node `MEDIA_DIR = cwd/data/media`）。
    /// `from_core` は `data/media`（cwd 相対）を設定する。`Default` は空（媒体経路を使わないテスト用）。
    pub media_dir: std::path::PathBuf,
    /// PWA 受信 PDF の一時保存ディレクトリ。通常のメディア・Google Drive バックアップとは分離する。
    /// `from_core` は SQLite DB と同じデータディレクトリ配下に設定する。
    pub pdf_dir: PathBuf,
    /// 公開ベース URL（`config.base_url`・Webhook 受信 URL の生成等に使う）。`None`（`BASE_URL` 未設定）は
    /// 相対 URL へフォールバックする（Node `buildHookUrl`）。
    pub base_url: Option<String>,
    /// SQLite DB パス（`config.db_path`・`/api/status` の設定表示に返す・Node `config.dbPath`）。
    pub db_path: String,
    /// リマインダー cron 式（`config.reminder_cron`・`/api/status` の設定表示に返す・Node `config.reminderCron`）。
    pub reminder_cron: String,
}

impl WebConfig {
    /// 検証済みの [`yuuka_core::Config`] から web 実行時設定を導出する。
    #[must_use]
    pub fn from_core(cfg: &yuuka_core::Config) -> Self {
        Self {
            privacy_policy_url: cfg.privacy_policy_url.clone(),
            terms_url: cfg.terms_url.clone(),
            https: cfg.is_https_deployment(),
            allowed_host: crate::csrf::allowed_host_from_base_url(cfg.base_url.as_deref()),
            trusted_proxies: cfg.trusted_proxies.clone(),
            media_dir: std::path::PathBuf::from("data/media"),
            pdf_dir: pdf_dir_from_db_path(&cfg.db_path),
            base_url: cfg.base_url.clone(),
            db_path: cfg.db_path.to_string_lossy().into_owned(),
            reminder_cron: cfg.reminder_cron.clone(),
        }
    }
}

/// DB ファイルの親ディレクトリ配下に PDF 専用領域を配置する。
/// DB パスがファイル名だけの場合は、既定の `data` を使用する。
fn pdf_dir_from_db_path(db_path: &Path) -> PathBuf {
    let data_dir = db_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("data"));
    data_dir.join("attachments").join("incoming")
}

#[cfg(test)]
mod tests {
    use super::{pdf_dir_from_db_path, WebConfig};
    use std::io::Write;
    use std::path::Path;

    #[test]
    fn from_core_derives_pdf_dir_from_configured_db_path() {
        let mut file = tempfile::NamedTempFile::new().expect("temp config");
        file.write_all(b"DB_PATH: \"./data/yuuka.db\"\n")
            .expect("write config");
        let core = yuuka_core::Config::load_and_validate(file.path()).expect("load core config");

        let web = WebConfig::from_core(&core);

        assert_eq!(web.db_path, "./data/yuuka.db");
        assert_eq!(web.pdf_dir, Path::new("./data/attachments/incoming"));
    }

    #[test]
    fn pdf_dir_uses_db_parent_directory() {
        assert_eq!(
            pdf_dir_from_db_path(Path::new("./data/yuuka.db")),
            Path::new("./data/attachments/incoming")
        );
        assert_eq!(
            pdf_dir_from_db_path(Path::new("/srv/yuuka/db/yuuka.db")),
            Path::new("/srv/yuuka/db/attachments/incoming")
        );
    }

    #[test]
    fn pdf_dir_uses_data_when_db_path_has_no_parent() {
        assert_eq!(
            pdf_dir_from_db_path(Path::new("yuuka.db")),
            Path::new("data/attachments/incoming")
        );
    }
}
