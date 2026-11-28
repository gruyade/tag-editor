# Implementation Plan: Upscaler_Model_Management

> 注記（onnx-gpu-inference spec による更新）: 実変換エンジンは onnx-gpu-inference spec で実装された。カタログの取得元は ONNX 版（固定リビジョン、SHA-256 検証）に変わり、`esrgan-4x` は除外された。保存名の変更により旧 `.pth` は未取得扱いになる。本文書の `.pth` 前提のタスクは経緯として残す。

## Overview

design.md の構成（固定カタログ `services::upscaler_catalog` → 取得 `services::upscaler_download` → `upscale_service` 変更 → コマンドアダプタ → フロントエンド）に沿って、依存順に段階実装する。各タスクは前タスクの成果へ積み上げ、最後に UI・コマンド境界へ結線して孤立コードを残さない。

実装言語は既存 Core と同じ Rust（`src-tauri/src` 配下の `models.rs` / `services/` / `commands/`）と静的 JavaScript UI（`frontend/`）。design.md の Data Models・Components を DTO・トレイト・関数として写す。実変換エンジン（Conversion_Engine）は実装しない（要件 7）。`UpscalerRegistry` へ登録する継ぎ目のみ残す。

PBT は `proptest` を採用し、既存慣習どおり `src-tauri/tests/pbt_*.rs` へ配置する。1 プロパティ = 1 テスト（1 つの `proptest!`）とし、ファイルは design.md「プロパティテスト」の表に従う。各テストにはタグ `Feature: upscaler-model-management, Property {N}: {タイトル}` を付し、最低 100 反復（`ProptestConfig::with_cases(100)` 以上）で実行する。UI 表示は Playwright、実ネットワーク取得はローカル `TcpListener` 上の統合テスト（1〜2 例）で確認する（design.md「PBT の適用範囲」）。

実装順は design.md「実装順の指針」（型とカタログ → 取得 → サービス/コマンド → フロントエンド → URL 確認・追記・整理）を基本とする。ただし URL 到達性確認はカタログ定数確定の前提となるため最初に置く。既存テストへの影響は design.md「既存テストへの影響（同期ルール）」に従い、シグネチャ変更と同じ波で更新する。

コメント・docstring は日本語で記述する。

## Tasks

- [x] 1. URL 到達性確認・DTO 定義・依存追加
  - [x] 1.1 カタログ取得元 URL の到達性確認（HEAD）
    - design.md「固定カタログ」表の Downloadable 7 件の URL へ HEAD リクエスト（PowerShell `Invoke-WebRequest -Method Head` 等、リダイレクト追従あり）を送り、ステータス・`Content-Length` を確認する
    - 到達不能または URL 差異があれば、正しい URL を調査して 2.1 のカタログ定数へ反映する値を確定し、確認結果（URL・ステータス・サイズ）を design.md の URL 検証状況の注記へ追記する
    - ESRGAN 以外（R-ESRGAN 5 件・SwinIR）は未検証である点を解消する
    - _Requirements: 1.8, 1.11_
  - [x] 1.2 アップスケーラー管理の DTO を `models.rs` へ追加
    - design.md「Data Models」の型（`UpscalerKind` / `UpscalerSource` / `UpscalerVariant` / `UpscalerPresence` / `UpscalerEntry` / `UpscalerListing` / `UpscalerDownloadStatus` / `UpscalerDownloadProgress`）を `serde`（`snake_case`）派生付きで定義する
    - `UpscaleReport` へ `#[serde(default)] pub unsupported: usize` を追加し、`failed` の部分集合であることをコメントで明示する。`UpscaleReport` を構造体リテラルで生成する既存コード・テストを `unsupported: 0` または `..Default::default()` で更新する
    - `UpscalerEntry` / `UpscalerListing` には取得元 URL を含めない
    - _Requirements: 1.4, 1.11, 2.2, 3.1, 5.4, 7.4, 7.5_
  - [x] 1.3 `ureq` を直接依存へ昇格
    - `src-tauri/Cargo.toml` へ `ureq = { version = "2.12", default-features = false, features = ["tls"] }` を追加する（設計どおり既存の推移的依存と同一版）
    - `cargo tree -i ureq` と `Cargo.lock` の差分が空（版不変・新規クレートなし）であることを確認する
    - _Requirements: 5.3_

- [x] 2. 固定カタログ・取得状態判定（upscaler_catalog）
  - [x] 2.1 固定カタログと検証関数を実装
    - 新規 `src-tauri/src/services/upscaler_catalog.rs` を作成し `services/mod.rs` へ `pub mod upscaler_catalog;` を追加する
    - `builtin_upscaler_catalog()`（Builtin 3 件 → Downloadable 7 件の定義順。URL は 1.1 の確定値）と `validate_upscaler_catalog`（id/表示名の空・倍率規則違反・非 https・保存名の区切り文字を除外し、重複 id を `-2` `-3` の接尾辞で一意化。`model_service::validate_catalog` と同方式）を実装する
    - 型は `models.rs` の `UpscalerVariant` を使い、既存 `ModelVariant` / `Model_Catalog` へ依存しない
    - _Requirements: 1.3, 1.4, 1.5, 1.6, 1.7, 1.8, 1.9, 1.10, 1.11_
  - [x] 2.2 カタログ検証の健全性のプロパティテスト
    - `src-tauri/tests/pbt_upscaler_catalog.rs`
    - **Property 1: カタログ検証の健全性**
    - **Validates: Requirements 1.4, 1.5, 1.6, 1.11**
  - [x] 2.3 識別子の一意化と分割のプロパティテスト
    - `src-tauri/tests/pbt_upscaler_catalog.rs`
    - **Property 2: 識別子の一意化と分割**
    - **Validates: Requirements 1.9, 1.10**
  - [x] 2.4 重み保存先・取得状態判定・選択順を実装
    - `upscaler_weight_path`（`<Model_Dir>/upscaler/<id>/<file_name>`、Builtin は `None`。`resolve_model_dir` を流用）、`classify_weight`（`io::Result<WeightMeta>` を純粋関数で分類）、`upscaler_catalog_presence`（Builtin は常に Present、Model_Dir 不在は全 Downloadable NotPresent）、`selection_order`（`natural_cmp` による自然順、同順位は id）を実装する
    - 空カタログは呼び出し側が「利用可能なアップスケーラーが無い」表示へ倒せるよう空のまま返す
    - _Requirements: 1.2, 1.12, 2.1, 2.3, 3.1, 3.2, 3.3, 3.4, 3.5, 3.6, 3.7_
  - [x] 2.5 取得状態の判定のプロパティテスト
    - `src-tauri/tests/pbt_upscaler_presence.rs`
    - **Property 3: 取得状態の判定**
    - **Validates: Requirements 2.3, 3.1, 3.2, 3.3, 3.4, 3.5**
  - [x] 2.6 IO エラー分類のプロパティテスト
    - `src-tauri/tests/pbt_upscaler_presence.rs`
    - **Property 4: IO エラーの分類**
    - **Validates: Requirements 3.7**
  - [x] 2.7 重み保存先の一意性のプロパティテスト
    - `src-tauri/tests/pbt_upscaler_presence.rs`
    - **Property 5: 重み保存先の一意性**
    - **Validates: Requirements 3.6**
  - [x] 2.8 固定カタログ内容のユニットテスト
    - id の完全な並び、Builtin が先頭、Downloadable 7 件の表示名・倍率、全 URL が https、`classify_weight` の具体例（1 バイト・0 バイト・ディレクトリ）
    - _Requirements: 1.2, 1.7, 1.8, 3.3, 3.4_

- [x] 3. 重みダウンロード（upscaler_download）
  - [x] 3.1 トランスポート抽象・モック・排他を実装
    - 新規 `src-tauri/src/services/upscaler_download.rs` を作成し `services/mod.rs` へ登録する
    - `FetchError`、`trait WeightFetcher`、`DownloadStats`、`ActiveDownloads` / `DownloadGuard`（id 単位の `try_acquire`、Drop で解放）を定義する
    - `#[cfg(test)] pub(crate)` で `MockWeightFetcher`（チャンク列・総量・失敗地点・キャンセル地点を設定可能）を提供する
    - `ModelDownloader` / `download_variant` には依存しない
    - _Requirements: 5.3, 5.7_
  - [x] 3.2 download_upscaler_weight を実装
    - Downloadable 以外は `InvalidInput`、既キャンセルは `Cancelled`。`<file_name>.download.tmp` へ最大 3 試行（各試行で先頭から再取得、`Cancelled` は即中断）で書き込み、1 バイト以上かつ `Content-Length` 一致を確認、`sync_all` 後に `rename` で確定する
    - 既存重みは rename 直前まで変更しない。失敗・キャンセル時は一時ファイルを削除し、新規作成して空のディレクトリも削除する
    - 進捗は 200ms 間隔または完了時に通知し、`percent` は 0〜100 に丸め、総量不明は `None` とする。エラーは `AppError::download` / `cancelled` / `From<io::Error>` へ写像する
    - _Requirements: 4.1, 4.5, 5.3, 5.4, 5.5, 5.6, 5.7, 5.8, 5.9_
  - [x] 3.3 ダウンロード成功の結果のプロパティテスト
    - `src-tauri/tests/pbt_upscaler_download.rs`
    - **Property 9: ダウンロード成功の結果（新規・上書き）**
    - **Validates: Requirements 5.6, 5.8**
  - [x] 3.4 ダウンロード失敗・キャンセルの原子性のプロパティテスト
    - `src-tauri/tests/pbt_upscaler_download.rs`
    - **Property 10: ダウンロード失敗・キャンセルの原子性**
    - **Validates: Requirements 4.5, 5.5, 5.7, 5.9**
  - [x] 3.5 進捗の範囲のプロパティテスト
    - `src-tauri/tests/pbt_upscaler_download.rs`
    - **Property 11: 進捗の範囲**
    - **Validates: Requirements 5.4**
  - [x] 3.6 UreqWeightFetcher を実装
    - `ureq::AgentBuilder`（`timeout_connect` 10s・`timeout_read` 30s・`redirects(5)`）による同期ストリーム取得。64 KiB 単位で読み、チャンクごとに `cancel` を確認、`Content-Length` があれば `bytes_total` を通知する
    - `http://` は拒否。ステータス異常・接続失敗・読み取りエラーは `Other`、無通信超過は `Timeout` とする
    - _Requirements: 4.1, 5.3, 5.7_
  - [x] 3.7 取得処理のユニット・統合テスト
    - `download_upscaler_weight` の 3 回再試行・`Content-Length` 不一致・`Cancelled` は再試行しない・0 バイト拒否、`ActiveDownloads` の排他と Drop 解放
    - ローカル `std::net::TcpListener` の簡易 HTTP サーバに対する `UreqWeightFetcher` の統合テスト（200 + `Content-Length`、302 リダイレクト、各 1〜2 例）。GitHub への実接続は含めない
    - _Requirements: 5.3, 5.5, 5.7_

- [x] 4. Checkpoint - Ensure all tests pass
  - Ensure all tests pass, ask the user if questions arise.

- [x] 5. upscale_service の変更（選択可否・変換未対応・DL 計画）
  - [x] 5.1 preflight をカタログ基準へ変更
    - シグネチャを `preflight(catalog: &[UpscalerVariant], request, ...)` へ変更し、`verify_upscalers_ready` / `ensure_ready` を `verify_upscalers_selectable` へ置き換える（カタログ空・未知 id は `ModelLoad`。NotPresent・変換未対応は拒否しない）
    - `main_upscaler` / `secondary_upscaler` の意味が「カタログの id」に変わる点を docstring へ明記する。副作用ゼロ（Model_Dir 非変更）を維持する
    - _Requirements: 2.4, 2.5, 4.1, 4.3, 4.4_
  - [x] 5.2 run_upscale を変換未対応の個別失敗へ変更
    - 早期 `fail_all` を廃止し、画像ごとに判定する。`preexisting` は従来どおり `Conflicted`、それ以外で Main（および `rate > 0` の Secondary）が `registry.get` で解決できなければ `Failed`（理由 `UNSUPPORTED_REASON` = 「変換未対応」）とし `report.unsupported` を加算する。Output_File は作らず入力は変更しない
    - 他画像の処理・キャンセル確認・進捗通知は継続する。不要になった `fail_all` とその単体テストを削除する
    - _Requirements: 7.1, 7.3, 7.4_
  - [x] 5.3 plan_downloads を実装
    - Main → Secondary の順に、Builtin・Present・同一 id の重複・`secondary_rate == 0` の Secondary を除いた必要ダウンロード列を返す純粋関数を実装する
    - _Requirements: 4.1, 4.3, 4.4, 4.7_
  - [x] 5.4 既存テストを新シグネチャ・新挙動へ更新（同期ルール）
    - `pbt_preflight_collision.rs` / `pbt_preflight_no_side_effect.rs` / `pbt_preflight_targets.rs` を `preflight(catalog, ...)` 形へ更新する
    - `pbt_run_upscale_outcomes.rs` の「Upscaler 解決不能」系ケースを、衝突は `Conflicted`・他は `Failed` + `unsupported` の挙動へ更新する
    - _Requirements: 7.3, 7.4_
  - [x] 5.5 未取得でも選択は拒否されないプロパティテスト
    - `src-tauri/tests/pbt_upscaler_listing.rs`
    - **Property 7: 未取得でも選択は拒否されない**
    - **Validates: Requirements 2.4**
  - [x] 5.6 ダウンロード計画のプロパティテスト
    - `src-tauri/tests/pbt_upscaler_plan.rs`
    - **Property 8: ダウンロード計画**
    - **Validates: Requirements 4.1, 4.3, 4.4, 4.7**
  - [x] 5.7 変換未対応の個別失敗と継続のプロパティテスト
    - `src-tauri/tests/pbt_upscale_unsupported.rs`
    - **Property 13: 変換未対応の個別失敗と継続**
    - **Validates: Requirements 7.3, 7.4**

- [x] 6. コマンド境界・イベント・配線
  - [x] 6.1 ダウンロード進捗イベントとエミッタを追加
    - `app.rs` へ `UPSCALER_DOWNLOAD_EVENT = "upscaler://download-progress"` を追加し、`commands::progress` に `UpscalerDownloadEmitter` トレイトと `RecordingUpscalerDownloadEmitter`、`app.rs` に `TauriUpscalerDownloadEmitter` を追加する（既存 `UpscaleProgressEmitter` と同形）
    - 終端イベントは各ダウンロードにつき 1 回だけ送る。`upscale://progress` の DTO は変更しない
    - _Requirements: 4.1, 5.4_
  - [x] 6.2 list_upscalers を UpscalerListing へ変更
    - 戻り値を `UpscalerListing` に置き換える。`builtin_upscaler_catalog()` + `upscaler_catalog_presence` + `registry.get(id).is_some()` で `entries`（定義順）を組み、`selection_order` と `model_dir_present` を返す。取得元 URL は含めない
    - `UpscalerRegistry::list` / `UpscalerInfo` は変換エンジン用として残す
    - _Requirements: 1.1, 1.2, 1.12, 2.1, 2.2, 3.1, 3.5, 7.2, 7.5_
  - [x] 6.3 spawn_upscaler_download コマンドを実装
    - カタログから id を解決（未知 → `NotFound`、Builtin → `InvalidInput`）し、`ensure_model_dir` 後に `ActiveDownloads` を取得（失敗は同期的に `InvalidInput`）して別スレッドで `download_upscaler_weight` を実行し即戻る。`CancelRegistry` へ登録して `cancel_operation` で中止可能にし、終端で必ず解除する
    - Upscale_Run とは独立に動作し、既存重みがあれば再取得して上書きする
    - _Requirements: 5.1, 5.2, 5.3, 5.4, 5.5, 5.6, 5.7, 5.8, 5.9_
  - [x] 6.4 run_upscale_job へダウンロードフェーズを追加
    - 手順: `cancel_registry.register` を最初に 1 回 → `preflight(catalog)`（拒否ならエラー完了）→ `preflight.empty` なら DL せず総数 0 の Report → `plan_downloads` → 各 DL を Main → Secondary の順に実行（最初の失敗/キャンセルで打ち切り、`run_upscale` を呼ばずエラーを `upscale://complete` で通知）→ 取得後に `classify_weight` で Present を再確認（不可なら `ModelLoad`）→ `run_upscale` → 完了時に必ず `clear`
    - DL 進捗は `upscaler://download-progress` へ `index/count` 付きで通知し、変換と DL は同一フラグでキャンセルできるようにする。DL 失敗時は Output_Folder にファイルを作らない
    - _Requirements: 4.1, 4.2, 4.3, 4.4, 4.5, 4.6, 4.7, 4.8_
  - [x] 6.5 app.rs の配線とスモークテスト
    - `invoke_handler` へ `spawn_upscaler_download` を登録し、`Arc<dyn WeightFetcher>`（`UreqWeightFetcher`）・`ActiveDownloads`・`TauriUpscalerDownloadEmitter` を管理状態へ追加して `start_upscale` / `spawn_upscaler_download` へ渡す。`cancel_operation` は不変のまま流用する
    - `smoke_app.rs` へ `spawn_upscaler_download` のハンドラ登録確認を追加する
    - _Requirements: 4.1, 5.3_
  - [x] 6.6 一覧の完全性と選択順のプロパティテスト
    - `src-tauri/tests/pbt_upscaler_listing.rs`
    - **Property 6: 一覧の完全性と選択順**
    - **Validates: Requirements 2.1, 7.2**
  - [x] 6.7 ダウンロード失敗は変換を阻止するプロパティテスト
    - `src-tauri/tests/pbt_upscaler_job_flow.rs`（`run_upscale` の呼び出し回数はモックで記録）
    - **Property 12: ダウンロード失敗は変換を阻止する**
    - **Validates: Requirements 4.2, 4.5, 4.8**
  - [x] 6.8 アダプタの既存テスト更新と追加ユニットテスト
    - `adapters.rs` 内の `list_upscalers_core` / `run_upscale_job` テストを `UpscalerListing`・新 `preflight` 前提へ更新する（同期ルール）
    - `UpscalerListing` / `UpscalerEntry` のシリアライズに取得元 URL が含まれないこと、`UpscaleReport` の `unsupported` が旧 JSON（フィールドなし）で 0 として読めること、`preflight` の空カタログ・未知 id・NotPresent 受理、遅延 DL 失敗時に Output_Folder が空であること
    - _Requirements: 4.5, 4.8, 7.4, 7.5_

- [x] 7. Checkpoint - Ensure all tests pass
  - Ensure all tests pass, ask the user if questions arise.

- [x] 8. フロントエンド UI（frontend/）
  - [x] 8.1 モデル管理タブのサブタブ構造を追加
    - `frontend/index.html` の `data-panel="model"` 直下に `role="tablist"` と `#model-subtab-tagger` / `#model-subtab-upscaler`、`role="tabpanel"` の `#model-subpanel-tagger` / `#model-subpanel-upscaler` を追加する
    - 既存 Tagger 用要素（`#model-refresh` / `#model-catalog` / `#model-excluded` / `#model-result`）は ID を変えずに Tagger サブパネルへ移し、`#model-dir-path` は tablist の上に残す。Upscaler サブパネルに `#upscaler-refresh` / `#upscaler-catalog` / `#upscaler-result` を追加し、`frontend/styles.css` を更新する
    - _Requirements: 6.1, 6.2, 6.3_
  - [x] 8.2 サブタブ切替と Upscaler 一覧・ダウンロード操作を実装
    - `frontend/main.js` に `modelSubTab`（初期 `"tagger"`）と `selectModelSubTab(name)`（`aria-selected` / `tabindex` / `hidden` を一括更新、常にちょうど 1 つ選択、左右矢印キー対応、DOM は破棄しない）を実装する
    - `list_upscalers` で一覧を定義順に描画する（表示名・倍率・取得状態バッジ・`check_error` の「判定不能」併記）。Builtin は「組み込み（取得不要）」でダウンロード要素なし、Downloadable はダウンロード/再ダウンロード/キャンセルと進捗バー。`entries` 空は「利用可能なアップスケーラーがありません」を表示する
    - `spawn_upscaler_download` と `upscaler://download-progress` の購読で進捗（`percent` 不明時は不確定表示 + 取得バイト数）・完了・失敗・キャンセルを反映し、進行状態は `upscalerDownloads[id]` に保持してサブタブ切替・一覧再描画後も復元する
    - _Requirements: 1.1, 1.2, 1.12, 3.1, 3.7, 5.1, 5.2, 5.3, 5.4, 5.5, 5.6, 5.7, 5.8, 5.9, 6.4, 6.5, 6.6_
  - [x] 8.3 アップスケールパネルの選択肢・進捗・Report を更新
    - `populateUpscalerSelects` を `selection_order` 順で全 `entries` を option 化（`disabled` にしない）、ラベルは Builtin が表示名、Downloadable が「（取得済み）」/「（未取得）」、エンジン未登録は「・変換未対応」を付す。空なら「選択可能なアップスケーラーがありません」のみ。Main の既定は直前選択 → 復元値 → 最初の Present → 先頭、Secondary は先頭に「（なし）」
    - 実行中は自 `operation_id` の `upscaler://download-progress` を購読し `#upscale-progress-text` に「モデル取得中: 名前 N% (i/n)」を表示、最初の `upscale://progress` で変換進捗へ切替え、終端で購読解除する。完了後に一覧を再取得し、Report に「変換未対応 N 件」を表示する
    - _Requirements: 2.1, 2.2, 2.3, 2.4, 2.5, 4.1, 4.5, 7.2, 7.3, 7.4_
  - [x] 8.4 Playwright GUI テストを追加
    - `tests/gui` に、Tauri の `invoke` / `listen` をスタブ化して以下を検証する: モデル管理タブ初期は Tagger 選択済み、サブタブを任意順で切り替えても `aria-selected="true"` がちょうど 1 つ、Upscaler サブタブにカタログ全件が定義順で並び Builtin に DL ボタンなし・Downloadable にあり、DL 中にサブタブを切替えて戻っても進捗が残る、Main select に未取得 Downloadable が `disabled` でなく「（未取得）」付きで並ぶ
    - _Requirements: 1.1, 1.2, 2.1, 2.2, 5.1, 5.2, 6.1, 6.4, 6.5, 6.6_

- [x] 9. 既存 spec への追記
  - [x] 9.1 folder-upscaling 要件 6.11 と用語集へ「本 spec で置換」を追記
    - `.kiro/specs/folder-upscaling/requirements.md` の要件 6.11 と用語集の `Model_Catalog` / `Model_Dir` 注記に、「Upscaler 取得の Model_Dir・Download_Operation 流用禁止は upscaler-model-management spec により置換された（Model_Dir・`ensure_model_dir`・`CancelRegistry` は共有、`Model_Catalog` / `ModelDownloader` は Tagger 専用のまま）」旨を追記する
    - 元の規定文は削除せず、置換先を明示する注記として残す
    - _Requirements: 5.3, 7.1_

- [x] 10. マージ前整理
  - [x] 10.1 確定仕様に基づくコード・テストの整理
    - 未使用の変数・関数（廃止した `fail_all` 周辺、旧 `ensure_ready` 系の残骸）、定数名・コメント・docstring の実態との不一致、重複ヘルパーを整理する。動作は変えない
    - テストが整理後の実装構造を正しく参照していることを確認し、不要なインポート・暫定修正を削除する
    - _Requirements: 7.1_

- [x] 11. Final checkpoint - Ensure all tests pass
  - Ensure all tests pass, ask the user if questions arise.

## Notes

- 本 spec の PBT・テスト関連サブタスクは、folder-upscaling の tasks.md の流儀に合わせ、`*` を付けず通常タスクとして扱う（Notes の「任意」記載は旧 spec 同様の MVP 省略可の意味で、必須化はしない運用）。コア実装タスクは省略しない。
- Property 1〜13 は 1 プロパティ = 1 テストで実装し、タグ `Feature: upscaler-model-management, Property {N}: {タイトル}`・最低 100 反復とする。
- 実変換エンジン（Conversion_Engine）は本 spec のスコープ外。Builtin を含め `UpscalerRegistry` 未登録の変換は「変換未対応」の個別失敗として扱う。
- 1.1 の URL 確認で差異があった場合はカタログ定数のみを修正する。実ネットワークを使うテストは自動テストに含めない。
- 既存 `ModelVariant` / `ModelDownloader` / `download_variant` は変更しない。共有するのは Model_Dir・`ensure_model_dir`・`CancelRegistry`・原子的保存の流儀のみ。
- 同一ファイルを編集するタスクは依存グラフ上で別の波に置いている。

## Task Dependency Graph

```json
{
  "waves": [
    { "id": 0, "tasks": ["1.1", "1.2", "1.3", "9.1"] },
    { "id": 1, "tasks": ["2.1", "3.1", "5.1", "6.1"] },
    { "id": 2, "tasks": ["2.2", "2.4", "3.2", "5.2"] },
    { "id": 3, "tasks": ["2.3", "2.5", "2.8", "3.3", "3.6", "5.3", "5.4", "6.2"] },
    { "id": 4, "tasks": ["2.6", "3.4", "3.7", "5.5", "5.6", "5.7", "6.3"] },
    { "id": 5, "tasks": ["2.7", "3.5", "6.4"] },
    { "id": 6, "tasks": ["6.5", "6.6", "6.7", "6.8"] },
    { "id": 7, "tasks": ["8.1"] },
    { "id": 8, "tasks": ["8.2"] },
    { "id": 9, "tasks": ["8.3"] },
    { "id": 10, "tasks": ["8.4"] },
    { "id": 11, "tasks": ["10.1"] }
  ]
}
```
