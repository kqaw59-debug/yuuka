//! 全ドメインの Native ツールを 1 つの [`ToolRegistry`] へ組み上げる assembly 点（§9.3/§9.4）。
//!
//! Phase 2 の合流点: 各ドメインクレートが公開する `tools(db)` を集約し、`NativeProvider` に
//! 登録して `ToolRegistry` を作る。bot（Phase 3）/WS はこの registry を `snapshot(ctx)` して
//! gemini の function-calling ループへ `&dyn ToolProvider` として渡す。MCP/WASM provider は
//! 後続で `registry.register(Arc<dyn ToolProvider>)` を足すだけで透過的に合流する。

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{Days, Local, NaiveDate, TimeZone};
use serde_json::{json, Value};
use yuuka_core::tool::FunctionDeclaration;
use yuuka_core::{ActionRecorder, Tool, ToolContext, ToolError, ToolName, ToolOutcome};
use yuuka_google::{BotGoogleMode, CalendarPort};

use yuuka_crypto::SystemCrypto;
use yuuka_tools::{NativeProvider, ToolRegistry};
use yuuka_web::Db;

/// 全ドメインの Native ツールを登録した [`NativeProvider`] を作る。
///
/// `recorder` は操作履歴レコーダー（`getRecentActionHistory` が読む）。FC ループにも同じ Arc を渡す。
///
/// # Errors
/// ドメインの `tools(db)` 構築失敗、または名前重複時に [`ToolError`]。
pub fn build_native_provider(
    db: &Db,
    crypto: Option<Arc<SystemCrypto>>,
    recorder: Option<Arc<ActionRecorder>>,
) -> Result<NativeProvider, ToolError> {
    build_native_provider_inner(db, crypto, recorder, None)
}

/// Google Calendar 読み取りツールを含む NativeProvider を作る。
pub fn build_native_provider_with_calendar(
    db: &Db,
    crypto: Option<Arc<SystemCrypto>>,
    recorder: Option<Arc<ActionRecorder>>,
    calendar: Arc<dyn CalendarPort>,
) -> Result<NativeProvider, ToolError> {
    build_native_provider_inner(db, crypto, recorder, Some(calendar))
}

fn build_native_provider_inner(
    db: &Db,
    crypto: Option<Arc<SystemCrypto>>,
    recorder: Option<Arc<ActionRecorder>>,
    calendar: Option<Arc<dyn CalendarPort>>,
) -> Result<NativeProvider, ToolError> {
    let mut provider = NativeProvider::new();
    for tool in all_domain_tools(db, crypto, recorder, calendar)? {
        provider.register(tool)?;
    }
    Ok(provider)
}

/// 全ドメインの Native ツールを登録した [`ToolRegistry`]（gemini ループへ snapshot して渡す）。
///
/// # Errors
/// [`build_native_provider`] と同じ。
pub fn build_tool_registry(
    db: &Db,
    crypto: Option<Arc<SystemCrypto>>,
    recorder: Option<Arc<ActionRecorder>>,
) -> Result<ToolRegistry, ToolError> {
    let provider = build_native_provider(db, crypto, recorder)?;
    Ok(ToolRegistry::new().with_provider(Arc::new(provider)))
}

/// Google Calendar 読み取りツールを含む ToolRegistry を作る。
pub fn build_tool_registry_with_calendar(
    db: &Db,
    crypto: Option<Arc<SystemCrypto>>,
    recorder: Option<Arc<ActionRecorder>>,
    calendar: Arc<dyn CalendarPort>,
) -> Result<ToolRegistry, ToolError> {
    let provider = build_native_provider_with_calendar(db, crypto, recorder, calendar)?;
    Ok(ToolRegistry::new().with_provider(Arc::new(provider)))
}

/// 各ドメインクレートの `tools(db)` を 1 本のリストへ集約する。
///
/// 新ドメイン/新ツールはここに 1 行足す（依存の向きは supervisor → domains のまま）。
///
/// # Errors
/// いずれかのドメインの `tools(db)` が失敗した場合 [`ToolError`]。
fn all_domain_tools(
    db: &Db,
    crypto: Option<Arc<SystemCrypto>>,
    recorder: Option<Arc<ActionRecorder>>,
    calendar: Option<Arc<dyn CalendarPort>>,
) -> Result<Vec<Arc<dyn Tool>>, ToolError> {
    // 対話ブラウザの共有マネージャ。browser 対話 6 ツールと credential の browserFillCredential が
    // **同一 chromium セッション**を共有するため、ここで 1 つ作って両方へ注入する。
    let browser_manager = Arc::new(yuuka_browser::BrowserManager::new());

    let mut all: Vec<Arc<dyn Tool>> = Vec::new();
    all.extend(yuuka_todo::tools(db.clone())?);
    all.extend(yuuka_finance::tools(db.clone())?);
    all.extend(yuuka_schedule::tools(db.clone())?);
    all.extend(yuuka_timeline::tools(db.clone())?);
    all.extend(yuuka_reminder::tools(db.clone())?);
    all.extend(yuuka_personal::tools(db.clone())?);
    // credential: browserFillCredential が復号値を対話ブラウザへ入力するため manager を注入。
    all.extend(yuuka_credential::tools(
        db.clone(),
        crypto,
        Some(Arc::clone(&browser_manager)),
    )?);
    all.extend(yuuka_playbook::tools(db.clone(), recorder)?);
    // guild-assistant（汎用モード）ツール。露出は Tool::exposure（guild_assistant + memory 能力）で
    // 選別されるため、秘書経路のスナップショットには現れない。
    all.extend(yuuka_botassistant::tools(db.clone())?);
    all.extend(yuuka_briefing::tools(db.clone())?);
    // 会話ログ要約（秘書経路・memory 能力）。
    all.extend(yuuka_conversation::tools(db.clone())?);
    // リッチ返信 Embed（core・秘書/汎用モード両経路で常時露出・db 非依存）。
    all.extend(yuuka_richcontent::tools()?);
    // sendChart（secretary・image+ab_glyph でローカル PNG 生成・db 非依存）。
    all.extend(yuuka_chart::tools()?);
    // browser 系（secretary・chromium）。batch1（CLI）+ batch2（対話 6・CDP）。共有 manager 注入。
    all.extend(yuuka_browser::tools(browser_manager)?);
    // Google Calendar は読み取り専用。既存の listSchedules（ローカル DB）とは別ツール。
    if let Some(calendar) = calendar {
        all.push(Arc::new(ListCalendarEventsTool {
            name: ToolName::checked("listCalendarEvents".to_owned())?,
            db: db.clone(),
            calendar,
        }));
    }
    // persona はツール関数を持たない（web 管理）。
    Ok(all)
}

/// Google Calendar の予定を読み取る Native Tool（書き込み操作は持たない）。
struct ListCalendarEventsTool {
    name: ToolName,
    db: Db,
    calendar: Arc<dyn CalendarPort>,
}

fn calendar_tool_error(message: impl Into<String>) -> ToolError {
    ToolError::Execution(message.into())
}

fn parse_calendar_date(
    value: Option<String>,
    default: NaiveDate,
    label: &str,
) -> Result<NaiveDate, ToolError> {
    match value {
        None => Ok(default),
        Some(value) => NaiveDate::parse_from_str(&value, "%Y-%m-%d").map_err(|_| {
            ToolError::InvalidArguments(format!("{label} は YYYY-MM-DD 形式で指定してください。"))
        }),
    }
}

fn calendar_date_argument(
    args: &Value,
    key: &str,
    label: &str,
) -> Result<Option<String>, ToolError> {
    match args.get(key) {
        None => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(ToolError::InvalidArguments(format!(
            "{label} は YYYY-MM-DD 形式の文字列で指定してください。"
        ))),
    }
}

fn local_midnight_rfc3339(date: NaiveDate) -> Result<String, ToolError> {
    let naive = date
        .and_hms_opt(0, 0, 0)
        .ok_or_else(|| calendar_tool_error("日付を日時に変換できませんでした。"))?;
    Local
        .from_local_datetime(&naive)
        .single()
        .map(|value| value.to_rfc3339())
        .ok_or_else(|| calendar_tool_error("指定日のローカル時刻を解決できませんでした。"))
}

#[async_trait]
impl Tool for ListCalendarEventsTool {
    fn declaration(&self) -> FunctionDeclaration {
        FunctionDeclaration {
            name: self.name.clone(),
            description: "Google カレンダーに登録されている予定を読み取る。予定の確認・検索専用で、登録・変更・削除は行わない。日付省略時は今日から7日間。取得期間は最大31日、取得件数は最大100件。"
                .to_owned(),
            parameters_json_schema: json!({
                "type": "object",
                "properties": {
                    "start_date": {
                        "type": "string",
                        "description": "取得開始日（YYYY-MM-DD）。省略時は今日。文字列で指定する。"
                    },
                    "end_date": {
                        "type": "string",
                        "description": "取得終了日（YYYY-MM-DD、当日を含む）。省略時は開始日から6日後。文字列で指定する。"
                    }
                }
            }),
            requires_confirmation: false,
        }
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutcome, ToolError> {
        let today = Local::now().date_naive();
        let start_date = parse_calendar_date(
            calendar_date_argument(&args, "start_date", "start_date")?,
            today,
            "start_date",
        )?;
        let default_end = start_date
            .checked_add_days(Days::new(6))
            .ok_or_else(|| calendar_tool_error("終了日を計算できませんでした。"))?;
        let end_date = parse_calendar_date(
            calendar_date_argument(&args, "end_date", "end_date")?,
            default_end,
            "end_date",
        )?;

        if end_date < start_date {
            return Err(ToolError::InvalidArguments(
                "end_date は start_date 以降の日付にしてください。".to_owned(),
            ));
        }
        let span = (end_date - start_date).num_days();
        if span > 30 {
            return Err(ToolError::InvalidArguments(
                "一度に取得できる期間は最大31日間です。".to_owned(),
            ));
        }
        let exclusive_end = end_date
            .checked_add_days(Days::new(1))
            .ok_or_else(|| calendar_tool_error("終了日時を計算できませんでした。"))?;

        // Bot の選択設定を尊重しつつ、選択アカウントの所有者を必ず発話者と照合する。
        let mode = if ctx.bot_id.as_str() == yuuka_core::BotId::SYSTEM_DEFAULT {
            // 共有秘書は Bot 共通のアカウント設定を使わず、発話者本人の Primary を使う。
            BotGoogleMode::Primary
        } else {
            yuuka_google::repo::get_bot_google_mode(&self.db, ctx.bot_id.as_str())
                .await
                .map_err(|e| {
                    calendar_tool_error(format!("Google アカウント設定を取得できません: {e}"))
                })?
        };

        let (account_id, calendar_id) = match mode {
            BotGoogleMode::None => {
                return Err(calendar_tool_error(
                    "この Bot では Google カレンダー連携が無効です。",
                ));
            }
            BotGoogleMode::Primary => {
                let account =
                    yuuka_google::repo::get_primary_account(&self.db, ctx.user_id.as_str())
                        .await
                        .map_err(|e| {
                            calendar_tool_error(format!("Google アカウントを取得できません: {e}"))
                        })?
                        .ok_or_else(|| {
                            calendar_tool_error("Google アカウントが連携されていません。")
                        })?;
                (account.id, account.calendar_id)
            }
            BotGoogleMode::Account(id) => {
                let account = yuuka_google::repo::get_account(&self.db, id)
                    .await
                    .map_err(|e| {
                        calendar_tool_error(format!("Google アカウントを取得できません: {e}"))
                    })?
                    .ok_or_else(|| {
                        calendar_tool_error("選択された Google アカウントが見つかりません。")
                    })?;
                if account.user_id != ctx.user_id.as_str() {
                    return Err(calendar_tool_error(
                        "選択された Google アカウントは発話者本人のものではありません。",
                    ));
                }
                (account.id, account.calendar_id)
            }
        };

        let calendar_id = calendar_id
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "primary".to_owned());
        let time_min = local_midnight_rfc3339(start_date)?;
        let time_max = local_midnight_rfc3339(exclusive_end)?;

        let events = self
            .calendar
            .list_events_for_account(
                ctx.user_id.as_str(),
                account_id,
                &calendar_id,
                &time_min,
                &time_max,
            )
            .await
            .map_err(|e| {
                calendar_tool_error(match e {
                    yuuka_google::GoogleError::NotConfigured => {
                        "Google カレンダー連携が設定されていません。".to_owned()
                    }
                    yuuka_google::GoogleError::Upstream(message) => {
                        format!("Google カレンダーから予定を取得できませんでした: {message}")
                    }
                })
            })?;

        let count = events.events.len();
        let truncated_possible = events.has_more;
        let event_list = events.events;
        let message = if count == 0 && !truncated_possible {
            format!(
                "{} から {} までの Google カレンダーの予定はありません。",
                start_date, end_date
            )
        } else if truncated_possible {
            format!(
                "{} から {} までの予定を {} 件取得しました。次のページにも予定があります。",
                start_date, end_date, count
            )
        } else {
            format!(
                "{} から {} までの Google カレンダーの予定を {} 件取得しました。",
                start_date, end_date, count
            )
        };

        Ok(ToolOutcome::from_payload(json!({
            "success": true,
            "message": message,
            "start_date": start_date.to_string(),
            "end_date": end_date.to_string(),
            "truncated_possible": truncated_possible,
            "events": event_list
        })))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use rusqlite::Connection;
    use serde_json::json;
    use yuuka_core::{BotId, ToolContext, ToolName, ToolProvider, UserId};
    use yuuka_gemini::{run_function_calling_loop, Content, GenerateContentResponse, LoopOptions};

    use super::*;

    static SEQ: AtomicU64 = AtomicU64::new(0);

    // 参照系ツールの dispatch に必要な最小スキーマ（addTodo の縦スライス検証用に todos のみ）。
    const DDL: &str = "CREATE TABLE todos (
        id INTEGER PRIMARY KEY AUTOINCREMENT, user_id TEXT NOT NULL,
        bot_id TEXT NOT NULL DEFAULT 'system_default', title TEXT NOT NULL, description TEXT,
        due_date TEXT, start_date TEXT, priority TEXT, tags TEXT NOT NULL DEFAULT '[]',
        status TEXT NOT NULL DEFAULT 'open', progress INTEGER NOT NULL DEFAULT 0,
        parent_id INTEGER, linked_payment_id INTEGER, due_reminded INTEGER NOT NULL DEFAULT 0,
        repeat_rule TEXT, repeat_until TEXT, repeat_count INTEGER,
        created_at TEXT NOT NULL, updated_at TEXT NOT NULL);";

    fn seed_db() -> Db {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "yuuka_registry_test_{}_{seq}.sqlite",
            std::process::id()
        ));
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(DDL).unwrap();
        }
        Db::open(&path).unwrap()
    }

    fn ctx() -> ToolContext {
        // 秘書 Bot 相当（能力ゲートで secretary ツールが露出するように）。
        let mut c = ToolContext::new(BotId::system_default(), UserId::new("userA"));
        c.capabilities = yuuka_core::CapabilitySet::from_granted(vec!["secretary".to_owned()]);
        c
    }

    #[test]
    fn registry_aggregates_all_domains_without_name_collision() {
        let db = seed_db();
        // build_native_provider が Ok = 全ドメイン横断で重複ツール名が無いことの保証。
        let provider = build_native_provider(&db, None, None).unwrap();
        let decls = provider.list(&ctx());
        let names: Vec<String> = decls.iter().map(|d| d.name.to_string()).collect();

        // 代表的な各ドメインのツールが揃っている。
        for expected in [
            "addTodo",
            "addExpense",
            "addSchedule",
            "addTimelineRecord",
            "addReminder",
            "addContact",
            "listCredentialServices",
        ] {
            assert!(
                names.contains(&expected.to_owned()),
                "missing tool: {expected}"
            );
        }
        // native は bare 名（namespace 無し）。
        assert!(!names.iter().any(|n| n.contains(':')));
        assert!(
            decls.len() >= 14,
            "8 ドメイン分のツールが集約されている: {}",
            decls.len()
        );
    }

    /// canned レスポンスを返す fake backend（GenerateBackend は pub なので外部クレートで実装可）。
    struct FakeBackend {
        scripted: std::sync::Mutex<std::collections::VecDeque<GenerateContentResponse>>,
    }

    #[async_trait::async_trait]
    impl yuuka_gemini::GenerateBackend for FakeBackend {
        async fn generate(
            &self,
            _sys: Option<&str>,
            _decls: &[yuuka_gemini::FunctionDeclaration],
            _contents: &[Content],
            _tc: Option<yuuka_gemini::ToolConfig>,
        ) -> Result<GenerateContentResponse, yuuka_core::GeminiError> {
            self.scripted
                .lock()
                .unwrap()
                .pop_front()
                .ok_or(yuuka_core::GeminiError::MaxIterations)
        }
    }

    #[tokio::test]
    async fn end_to_end_gemini_loop_dispatches_real_domain_tool() {
        // ★Phase 2 全鎖の統合検証: gemini FC ループ → RegistrySnapshot → NativeProvider →
        //   yuuka-todo の addTodo ツール → TodoRepo → 実 SQLite。
        let db = seed_db();
        let registry = build_tool_registry(&db, None, None).unwrap();
        let snapshot = registry.snapshot(&ctx());

        let resp = |v: serde_json::Value| -> GenerateContentResponse {
            serde_json::from_value(v).unwrap()
        };
        let backend = FakeBackend {
            scripted: std::sync::Mutex::new(
                vec![
                    // モデルが addTodo を呼ぶ。
                    resp(json!({"candidates":[{"content":{"role":"model","parts":[
                        {"functionCall":{"name":"addTodo","args":{"title":"牛乳を買う"},"id":"c1"}}
                    ]}}]})),
                    // ツール結果を受けて最終テキスト。
                    resp(json!({"candidates":[{"content":{"role":"model","parts":[
                        {"text":"ToDo を追加しました。"}
                    ]}}]})),
                ]
                .into_iter()
                .collect(),
            ),
        };

        let mut contents = vec![Content::user_text("牛乳を買うのを忘れないで")];
        let result = run_function_calling_loop(
            &backend,
            &snapshot,
            "sys",
            &mut contents,
            &ctx(),
            &LoopOptions::default(),
        )
        .await
        .unwrap();

        assert_eq!(result.tool_calls, vec!["addTodo".to_owned()]);
        assert_eq!(result.text, "ToDo を追加しました。");

        // ★実 DB に todo が作られたことを直接確認（ツールが本当に repo を叩いた）。
        let scope = yuuka_core::UserScope::new(UserId::new("userA"), BotId::system_default());
        let todos = yuuka_todo::repo::TodoRepo::new(&db)
            .list_tree(&scope, None, None)
            .await
            .unwrap();
        assert_eq!(todos.len(), 1);
        assert_eq!(todos[0].title, "牛乳を買う");

        // snapshot は addTodo を解決できる。
        assert!(snapshot.has(&ToolName::checked("addTodo".to_owned()).unwrap()));
    }
}
