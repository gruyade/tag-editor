//! アプリ層の配線（タスク 21）。
//!
//! Tauri ランタイムを起動し、コマンド境界（[`crate::commands`]）とフロントエンド
//! （静的アセット、`../frontend`）を結線する入口。ここは実行時にシステム WebView を
//! 必要とするため、ユニット/プロパティテスト（lib）からは呼び出さない。lib の
//! テストはコマンドアダプタ・サービス・純粋ロジックを直接検証する。
//!
//! 本モジュールが担う配線:
//!
//! 1. [`crate::commands::CancelRegistry`] を `tauri::State` として `manage` する
//!    （要件 17.7）。長時間コマンドは State を通じてキャンセルを観測する。
//! 2. [`TauriProgressEmitter`]（`AppHandle` を包み `emit` でフロントエンドへ
//!    進捗イベントを送出、要件 16.7, 17.6）を提供する。
//! 3. [`crate::commands::adapters`] のコマンドを [`tauri::generate_handler!`] に
//!    登録する（要件 16.1, 16.2）。
//! 4. フォルダ選択のため tauri-plugin-dialog を初期化する（要件 1.3）。

use std::sync::{Arc, Mutex};

use crate::commands::progress::{ProgressEmitter, UpscaleProgressEmitter, UpscalerDownloadEmitter};
use crate::commands::CancelRegistry;
use crate::models::{LoadedModel, Progress};
use crate::services::onnx_upscaler::CatalogUpscalerRegistry;
use crate::services::upscale_service::UpscalerRegistry;
use crate::services::upscaler_catalog::builtin_upscaler_catalog;
use crate::services::upscaler_download::{ActiveDownloads, UreqWeightFetcher, WeightFetcher};

/// 進捗イベントをフロントエンドへ送出するイベント名。
///
/// フロントエンドは `window.__TAURI__.event.listen("inference://progress", ...)`
/// でこのイベントを購読する（タスク 21.2 のバッチ推論パネルで使用）。
pub const PROGRESS_EVENT: &str = "inference://progress";

/// バッチ推論完了時に [`crate::models::InferBatchResult`]（`overview` を含む）を
/// フロントエンドへ送出するイベント名（要件 11.1）。
///
/// `start_inference` はバックグラウンドスレッドで推論するため戻り値では
/// `overview` を返せない。推論完了時にこのイベントで `InferBatchResult` を
/// emit し、フロントエンドは `window.__TAURI__.event.listen("inference://complete",
/// ...)` で購読して Tag_Overview を描画する（タスク 18.1）。
pub const COMPLETE_EVENT: &str = "inference://complete";

/// バッチ推論完了時に `InferBatchResult` をフロントエンドへ送出する。
///
/// 送出失敗は握りつぶす（完了通知の欠落は処理そのものを止めない）。
/// [`crate::commands::adapters::start_inference`] のバックグラウンドスレッドが
/// 推論完了後にこの関数を呼ぶ経路を注入する。
pub fn emit_inference_complete(app: &tauri::AppHandle, result: &crate::models::InferBatchResult) {
    use tauri::Emitter;
    let _ = app.emit(COMPLETE_EVENT, result);
}

/// Folder_Upscaling の進捗イベント名（要件 11.2）。
///
/// フロントエンドは `window.__TAURI__.event.listen("upscale://progress", ...)` で
/// [`crate::models::UpscaleProgress`] を購読する（現在ファイルパスを含む）。既存の
/// 推論進捗（[`PROGRESS_EVENT`]）とはイベント名・ペイロード DTO を分ける
/// （設計判断: 既存 `Progress`／推論イベントを不変に保つ）。
pub const UPSCALE_PROGRESS_EVENT: &str = "upscale://progress";

/// Folder_Upscaling の完了イベント名（要件 11.10, 14.7）。
///
/// [`crate::commands::adapters::start_upscale`] はバックグラウンドスレッドで
/// 実行するため戻り値で [`crate::models::UpscaleReport`] を返せない。処理完了時に
/// このイベントで結果を emit し、フロントエンドは
/// `window.__TAURI__.event.listen("upscale://complete", ...)` で購読する。
/// Preflight 拒否時は Running へ遷移させず、同じイベントでエラー情報を届ける。
pub const UPSCALE_COMPLETE_EVENT: &str = "upscale://complete";

/// Folder_Upscaling の完了結果をフロントエンドへ送出する（要件 11.10, 14.7）。
///
/// Preflight 拒否など全体エラーの場合は [`crate::error::AppError`] を、
/// それ以外は [`crate::models::UpscaleReport`]（対象 0 件の総数 0 Report を含む）を
/// emit する。送出失敗は握りつぶす（完了通知の欠落は処理そのものを止めない）。
pub fn emit_upscale_complete(
    app: &tauri::AppHandle,
    result: &crate::AppResult<crate::models::UpscaleReport>,
) {
    use tauri::Emitter;
    match result {
        Ok(report) => {
            let _ = app.emit(UPSCALE_COMPLETE_EVENT, report);
        }
        Err(err) => {
            let _ = app.emit(UPSCALE_COMPLETE_EVENT, err);
        }
    }
}

/// `tauri::AppHandle` を包み、[`ProgressEmitter::emit`] で進捗をフロントエンドへ
/// 送出するエミッタ（要件 16.7, 17.6）。
///
/// 実 `AppHandle::emit` は実行中のアプリを要するため、この実装はアプリ層に置く。
/// 送出に失敗しても処理は継続させる（`emit` の戻り値は無視し、内部でエラーを
/// 握りつぶす）方針。これは進捗通知の失敗が長時間処理そのものを止めないため。
pub struct TauriProgressEmitter {
    app: tauri::AppHandle,
}

impl TauriProgressEmitter {
    /// `AppHandle` からエミッタを生成する。
    pub fn new(app: tauri::AppHandle) -> Self {
        Self { app }
    }
}

impl ProgressEmitter for TauriProgressEmitter {
    fn emit(&mut self, progress: Progress) {
        use tauri::Emitter;
        // 送出失敗は握りつぶす（進捗の欠落は処理継続を妨げない）。
        let _ = self.app.emit(PROGRESS_EVENT, progress);
    }
}

/// `tauri::AppHandle` を包み、[`UpscaleProgressEmitter::emit`] で Folder_Upscaling の
/// 進捗を `upscale://progress` へ送出するエミッタ（要件 11.2）。
///
/// [`TauriProgressEmitter`] と同方針で、実 `AppHandle::emit` を要するためアプリ層に
/// 置く。送出失敗は握りつぶす（進捗の欠落は処理継続を妨げない）。
pub struct TauriUpscaleProgressEmitter {
    app: tauri::AppHandle,
}

impl TauriUpscaleProgressEmitter {
    /// `AppHandle` からエミッタを生成する。
    pub fn new(app: tauri::AppHandle) -> Self {
        Self { app }
    }
}

impl UpscaleProgressEmitter for TauriUpscaleProgressEmitter {
    fn emit(&mut self, progress: crate::models::UpscaleProgress) {
        use tauri::Emitter;
        let _ = self.app.emit(UPSCALE_PROGRESS_EVENT, progress);
    }
}

/// アップスケーラー重み取得の進捗イベント名（要件 4.1, 5.4）。
///
/// ペイロードは [`crate::models::UpscalerDownloadProgress`]。`upscale://progress`
/// とはイベント名・DTO を分ける。
pub const UPSCALER_DOWNLOAD_EVENT: &str = "upscaler://download-progress";

/// `tauri::AppHandle` を包み、[`UpscalerDownloadEmitter::emit`] で重み取得の進捗を
/// `upscaler://download-progress` へ送出するエミッタ（要件 4.1, 5.4）。
///
/// 送出失敗は握りつぶす（進捗の欠落は処理継続を妨げない）。
pub struct TauriUpscalerDownloadEmitter {
    app: tauri::AppHandle,
}

impl TauriUpscalerDownloadEmitter {
    /// `AppHandle` からエミッタを生成する。
    pub fn new(app: tauri::AppHandle) -> Self {
        Self { app }
    }
}

impl UpscalerDownloadEmitter for TauriUpscalerDownloadEmitter {
    fn emit(&mut self, progress: crate::models::UpscalerDownloadProgress) {
        use tauri::Emitter;
        let _ = self.app.emit(UPSCALER_DOWNLOAD_EVENT, progress);
    }
}

/// ロード済みモデルセッションを保持するアプリ層状態管理（要件 2.4, 2.5）。
///
/// [`crate::models::LoadedModel`] は `ort::Session` を保持し非 serde・非 `Sync`
/// （`ort::Session::run` が `&mut` 前提のため内部可変性を持つ）ため、`Mutex` で
/// 包んで `tauri::State` として `manage` する。現状は選択中モデル単一保持で
/// 最小結線し、複数モデルの同時保持が必要になれば `Mutex<HashMap<String,
/// LoadedModel>>` へ拡張する。
///
/// `current` は `Arc<Mutex<...>>` で保持する。`tauri::State<'_, T>` は
/// ライフタイム付きでバックグラウンドスレッドへ move できないため、
/// [`start_inference`](crate::commands::adapters::start_inference) は
/// [`ModelSessionState::current_slot`] で共有ハンドル（`Arc`）を取得し、
/// スレッド内から `AppHandle` を経由せずに直接参照する
/// （`AppHandle` 非依存の内部ロジックを単体テスト可能にするため）。
#[derive(Default)]
pub struct ModelSessionState {
    /// 選択中モデルの実セッション。未ロード時は `None`。
    pub current: Arc<Mutex<Option<LoadedModel>>>,
}

impl ModelSessionState {
    /// `current` の共有ハンドル（`Arc`）を複製して返す。
    ///
    /// バックグラウンドスレッドへ move してモデルの take/書き戻しを行うために
    /// 用いる（`tauri::State` 自体はスレッドへ move できないため）。
    pub fn current_slot(&self) -> Arc<Mutex<Option<LoadedModel>>> {
        Arc::clone(&self.current)
    }
}

/// Tauri アプリを構築して起動する（実行時にシステム WebView を要する）。
///
/// - キャンセルレジストリを `manage` し、キャンセルコマンドから参照可能にする。
/// - フォルダ選択ダイアログプラグインを初期化する。
/// - 全コマンドアダプタを [`tauri::generate_handler!`] に登録する。
/// - `tauri.conf.json` の `frontendDist`（`../frontend`）配下の静的アセットを
///   メインウィンドウにロードする。
///
/// # パニック
///
/// アプリの起動に失敗した場合（WebView 初期化不可など）は panic する。
/// これはネイティブ起動の失敗を早期に検知するため（起動スモークはタスク 21.3）。
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(Arc::new(CancelRegistry::new()))
        .manage(ModelSessionState::default())
        // Folder_Upscaling の Registry は setup で実 Registry（CatalogUpscalerRegistry）を
        // 構築して manage する（list_upscalers / start_upscale が State として参照する）。
        .setup(|app| {
            use tauri::Manager;
            // データフォルダ基準で重み保存先を解決し、組み込みカタログ全体を登録する。
            // トレイトオブジェクトを Arc で共有し、長時間処理のスレッド move に備える。
            let base_dir = crate::commands::adapters::resolve_base_dir(app.handle());
            let registry: Arc<dyn UpscalerRegistry> = Arc::new(CatalogUpscalerRegistry::new(
                &base_dir,
                &builtin_upscaler_catalog(),
            ));
            app.manage(registry);
            Ok(())
        })
        // アップスケーラー重み取得（要件 4.1, 5.3）。実トランスポートと id 単位の排他を
        // start_upscale / spawn_upscaler_download が State として共有する。
        .manage::<Arc<dyn WeightFetcher>>(Arc::new(UreqWeightFetcher::new()))
        .manage(Arc::new(ActiveDownloads::new()))
        .invoke_handler(tauri::generate_handler![
            // FileService（要件 1, 2）
            crate::commands::adapters::list_images,
            crate::commands::adapters::get_thumbnail,
            crate::commands::adapters::get_preview,
            crate::commands::adapters::get_thumbnail_path,
            crate::commands::adapters::get_preview_path,
            crate::commands::adapters::read_tag_file,
            crate::commands::adapters::write_tag_file,
            crate::commands::adapters::load_inference_settings,
            crate::commands::adapters::save_inference_settings,
            // TagService（要件 3, 6, 12）
            crate::commands::adapters::bulk_add_tags,
            crate::commands::adapters::bulk_remove_tags,
            crate::commands::adapters::dedup_tags,
            crate::commands::adapters::normalize_booru_tags,
            crate::commands::adapters::aggregate_tags,
            crate::commands::adapters::filter_images,
            // SortService（要件 7, 9, 10）
            crate::commands::adapters::sort_files,
            crate::commands::adapters::sort_by_size,
            crate::commands::adapters::sort_by_tag,
            // RenameService（要件 4, 8）
            crate::commands::adapters::rename_regex,
            crate::commands::adapters::normalize_caption_filenames,
            // CaptionService（要件 11）
            crate::commands::adapters::find_orphan_captions,
            crate::commands::adapters::delete_orphan_captions,
            // ModelService: カタログ一覧・取得状態（要件 1.1, 1.2, 3.1, 3.5）
            crate::commands::adapters::list_catalog,
            // モデル保存フォルダのパス解決（UI に表示するテキスト用）
            crate::commands::adapters::get_model_dir_path,
            // バリアント取得の spawn（別スレッド・進捗・キャンセル、要件 5.1〜5.5）
            crate::commands::adapters::spawn_variant_download,
            // 推論起動（遅延 DL + load を内包、要件 4.1〜4.5, 7.1）
            crate::commands::adapters::start_inference,
            // Tag_Overview 変換コマンド群（要件 11.3〜11.6）
            crate::commands::adapters::overview_search,
            crate::commands::adapters::overview_send_keep,
            crate::commands::adapters::overview_send_exclude,
            crate::commands::adapters::rerun_inference,
            // PlatformService（要件 13, 16.6）
            crate::commands::adapters::capabilities,
            crate::commands::adapters::create_symlink,
            crate::commands::adapters::convert_path,
            // キャンセル（要件 17.7）
            crate::commands::adapters::cancel_operation,
            // Folder_Upscaling（要件 6.1, 11.1, 11.2）
            crate::commands::adapters::list_upscalers,
            crate::commands::adapters::start_upscale,
            // アップスケーラー重みの明示ダウンロード（要件 5.1〜5.9）
            crate::commands::adapters::spawn_upscaler_download,
        ])
        .run(tauri::generate_context!())
        .expect("error while running TagEditor application");
}
