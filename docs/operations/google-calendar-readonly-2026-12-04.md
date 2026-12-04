# Google Calendar 読み取り機能：実装・本番反映記録

## 1. 目的

Yuukaのアシスタントから、連携済みGoogleアカウントのGoogle Calendar予定を読み取りできるようにする。

この機能は読み取り専用とし、予定の作成・変更・削除は行わない。

## 2. 実装内容

- `listCalendarEvents` ツールを追加。
- Google Calendar API の `events.list` を使用。
- OAuthで `https://www.googleapis.com/auth/calendar.readonly` スコープを要求。
- 取得件数は最大100件。
- 取得期間は最大31日間に制限。
- 時刻指定の予定と終日予定に対応。
- キャンセル済み・必要情報が不足した予定などは除外。
- 次ページがある場合は追加取得が必要であることを通知。
- 読み取り専用のため、実行前の承認は不要。
- 既存のローカル予定管理機能 `listSchedules` は維持。
- 予定データをDBへ保存したり、システムプロンプトへ自動挿入したりしない。

## 3. 主な変更ファイル

- `crates/yuuka-google/src/http.rs`
- `crates/yuuka-google/src/lib.rs`
- `crates/yuuka-google/src/ports.rs`
- `crates/yuuka-orchestrator/src/calendar_prompt.rs`
- `crates/yuuka-supervisor/src/lib.rs`
- `crates/yuuka-supervisor/src/main.rs`
- `crates/yuuka-supervisor/src/tool_registry.rs`

## 4. 開発時の検証

以下を実施し、成功を確認した。

- `git diff --check`
- `cargo fmt --all -- --check`
- `env -u YUUKA_ENCRYPTION_SECRET cargo test --workspace`
- Google Calendar読み取りのライブテスト（隔離したテストDB・アカウント）

ライブテストではテスト用予定を取得できた。

## 5. GitHubへの反映

- 自分のFork：`kqaw59-debug/yuuka`
- 開発ブランチ：`feature/google-calendar-readonly`
- 機能コミット：`429aab3`
- Forkの `main` へ反映済み。

重要：元の公開リポジトリ `kawaii-music-moe/yuuka` には変更を加えていない。今後も元リポジトリへpushしないこと。

## 6. 本番環境へのデプロイ

実行コマンド：`./deploy/instance.sh prod update`

確認結果：

- 本番用Dockerイメージのビルド成功。
- 本番アプリコンテナ起動・healthy。
- Redisコンテナ healthy。
- HTTP応答 200。
- Discord Botログイン成功。
- DBマイグレーション処理成功。
- CSP / hashed asset / immutable の検証成功。
- デプロイスクリプトによる成功判定。

デプロイ後のコンテナ状態：
- `yuuka-prod-app-1`：healthy
- `yuuka-prod-redis-1`：healthy

補足：
- ログに `GSV 未注入（config 次第）` の警告があった。
- デプロイ自体は成功し、その後のGoogle Calendar読み取りテストも成功した。

## 7. 本番Googleアカウント再認証と動作確認

本番YuukaのGoogleアカウント連携画面で再ログインを実施。

確認結果：
- 連携アカウント：`kqaw59@gmail.com`
- `primary` 設定は維持。
- 同期対象は1件のまま維持。
- 再ログイン後も既存の連携設定が画面上で維持されていることを確認。

本番アシスタントに「Googleカレンダーから、今日から7日間の予定を読み取って一覧表示してください。予定の作成・変更・削除はしないでください。」と依頼。

結果：成功。今回追加したGoogle Calendar読み取り機能が、本番環境で実際に動作することを確認した。

## 8. 本番DBバックアップ

デプロイ前にSQLiteのオンラインバックアップを作成。

保存先：`/home/yuukauser/yuuka-backups/yuuka-prod-pre-calendar.sqlite`

SQLite `PRAGMA integrity_check` の結果：`ok`

注意：このバックアップにはユーザーデータが含まれる可能性がある。Gitへ追加したり、外部へ公開したりしないこと。

## 9. 今後の注意点

- 本番環境とテスト環境のDB・設定・秘密情報を混同しない。
- OAuthトークン、暗号鍵、パスワードなどの秘密情報を記録・公開しない。
- 元リポジトリ `origin` にはpushしない。
- 本番環境への変更前にはバックアップと影響範囲を確認する。
- Google Calendar機能は読み取り専用として維持する。
- 本番の予定読み取りが成功したことを今回の完了確認とする。

## 10. 保留事項・作業メモ

- 無関係なGeminiリトライ回数変更はstashに退避済み。
- stash名：`preserve unrelated Gemini retry change`
- 復元する場合は、stashの内容を確認してから慎重に行う。
- 今回のGoogle Calendar読み取り機能は、本番環境での動作確認まで完了。
