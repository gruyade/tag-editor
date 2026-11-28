//! ドメインモデル。
//!
//! UI へは JSON DTO として公開するため、原則 serde 対応とする。
//! 例外は実行時セッションを保持する [`LoadedModel`]（`ort::Session` は
//! シリアライズ不可のため serde を導出しない）。

use std::collections::HashSet;

use regex::Regex;
use serde::{Deserialize, Serialize};

/// 画像エントリ（要件 1）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageEntry {
    /// 画像ファイルの絶対パス。
    pub path: String,
    /// ファイル名（拡張子込み）。
    pub file_name: String,
    /// 同名の Tag_File が存在するか。
    pub has_tag_file: bool,
    /// サムネイル生成が可能か（破損等で不可なら false、要件 1.6）。
    pub thumbnail_available: bool,
}

/// タグ。信頼度は任意（要件 5.3）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tag {
    /// 正規化本体（前後トリム済み）。
    pub body: String,
    /// 信頼度 0.0〜1.0。無い場合は `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f32>,
}

impl Tag {
    /// 信頼度なしのタグを生成。
    pub fn new(body: impl Into<String>) -> Self {
        Self {
            body: body.into(),
            confidence: None,
        }
    }

    /// 信頼度付きのタグを生成。
    pub fn with_confidence(body: impl Into<String>, confidence: f32) -> Self {
        Self {
            body: body.into(),
            confidence: Some(confidence),
        }
    }
}

/// タグ集計結果の 1 件（要件 6.1）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagCount {
    /// タグ名。
    pub tag: String,
    /// 出現回数。
    pub count: usize,
}

/// 仕訳種別（要件 7.1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortingOperation {
    /// サブフォルダ名を接頭辞にして単一宛先へ集約。
    Gather,
    /// 接頭辞/元名に分解して接頭辞名サブフォルダへ配置。
    Distribute,
    /// 移動。
    Move,
    /// コピー。
    Copy,
}

/// 各種一括/仕訳の共通結果（要件 3.7, 7.8, 9, 10）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationReport {
    /// 成功件数。
    pub succeeded: usize,
    /// 名前衝突で除外した件数。
    pub conflicted: usize,
    /// 失敗/対象外で除外した件数。
    pub skipped: usize,
    /// 付随メッセージ。
    pub messages: Vec<String>,
}

/// モデルの系統。
///
/// 【移行】`Local` バリアントを廃止（ローカル検出モデルの概念を廃止し、
/// リモート取得 → ローカル保存 → ローカル読込に一本化）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelFamily {
    /// WD14 系（SmilingWolf 系）。
    Wd14,
    /// ML-Danbooru 系。
    MlDanbooru,
}

/// モデルの取得元（Model_Source、要件 7.2）。
///
/// 取得（Download_Operation）専用で推論には用いない。
/// 【移行】既存 `ModelLocation { Local, Remote }` を置き換える。
/// Remote を推論経路へ混ぜる余地を型レベルで排除する。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSource {
    /// HuggingFace repo_id（例 `"SmilingWolf/wd-vit-tagger-v3"`）。
    pub repo: String,
    /// リポジトリ内の `.onnx` パス（1 リポジトリ複数 onnx を区別、要件 1.6）。
    pub onnx_file: String,
    /// タグ定義候補（先頭優先、例 `["selected_tags.csv"]`）。
    pub tag_files: Vec<String>,
}

/// モデルバリアント（カタログ登録の個別モデル定義、要件 1.3）。
///
/// 【移行】`location` / `onnx_available` を廃止し `source` を導入。
/// 推論は常に `variant_dir` に対して行うため（要件 7.1）、この定義は
/// 取得と表示のためだけに用いる。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelVariant {
    /// 一意な識別子（非空、要件 1.3/1.7）。
    pub id: String,
    /// 表示名（非空、要件 1.3）。
    pub display_name: String,
    /// 系統（要件 1.3）。
    pub family: ModelFamily,
    /// 取得元（推論では未使用、要件 7.2）。
    pub source: ModelSource,
}

/// Model_Present / Not_Present の動的判定結果（要件 3.1）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VariantPresence {
    /// 対象バリアント。
    pub variant: ModelVariant,
    /// `true`=Model_Present、`false`=Not_Present（要件 3.2）。
    pub present: bool,
}

/// `list_catalog` の戻り値（要件 1.1/1.2/3.5）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogListing {
    /// カタログ各バリアントと取得状態。
    pub variants: Vec<VariantPresence>,
    /// 必須フィールド欠落で除外した情報（要件 1.4）。
    pub excluded: Vec<ModelVariant>,
    /// Model_Dir が存在するか（要件 3.5）。
    pub model_dir_present: bool,
}

/// タグのカテゴリ（selected_tags.csv/json 由来）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TagCategory {
    /// レーティング。
    Rating,
    /// 一般タグ。
    General,
    /// キャラクタ。
    Character,
}

/// ラベル定義（要件 14, 15）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LabelDef {
    /// タグ名。
    pub name: String,
    /// カテゴリ。
    pub category: TagCategory,
}

/// 入力チャンネル順（モデルメタから解決）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelOrder {
    /// RGB 順。
    Rgb,
    /// BGR 順（WD14 系の既定）。
    Bgr,
}

/// 推論 1 画像の結果（要件 14）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImageTagResult {
    /// 画像パス。
    pub image_path: String,
    /// 閾値適用前の全確信度。採用は呼び出し側で判定。
    pub tags: Vec<Tag>,
}

/// 進捗イベントペイロード（要件 16.7, 17.6）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    /// 対象処理の識別子。
    pub operation_id: String,
    /// 処理済み件数。
    pub done: usize,
    /// 総件数。
    pub total: usize,
}

/// 読み込み済みモデル。
///
/// 実行時セッション（`ort::Session`）を保持するため serde は導出しない。
/// UI へはこのモデル自体を返さず、[`ModelVariant`] などの DTO を返す。
pub struct LoadedModel {
    /// ONNX 推論セッション。
    pub session: ort::session::Session,
    /// セッションが実際に使うバックエンド（GPU / CPU とフォールバック理由）。
    pub backend: crate::services::ort_runtime::BackendInfo,
    /// 入力の一辺サイズ（例 448）。
    pub input_size: u32,
    /// 入力チャンネル順。
    pub channel_order: ChannelOrder,
    /// ラベル定義（selected_tags.csv/json 由来）。
    pub labels: Vec<LabelDef>,
}

impl std::fmt::Debug for LoadedModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadedModel")
            .field("backend", &self.backend)
            .field("input_size", &self.input_size)
            .field("channel_order", &self.channel_order)
            .field("labels", &self.labels.len())
            .finish_non_exhaustive()
    }
}

// --- Tag_Filter（新規、要件 9, 10） ---

/// UI から受け取る生のフィルタ設定（DTO 境界、正規表現は未コンパイル）。
///
/// `TagFilter` は `regex::Regex` を保持し serde 非導出のため、UI との
/// 受け渡しはこの `RawTagFilter` を用いる。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RawTagFilter {
    /// Keep_Tags（正規化キー、要件 9.3）。
    pub keep: Vec<String>,
    /// Exclude_Rules の検索パターン（要件 9.4）。
    pub exclude: Vec<String>,
    /// Replace_Rules（検索パターン, 置換）（要件 9.5）。
    pub replace: Vec<(String, String)>,
    /// Additional_Tags（要件 9.6）。
    pub additional: Vec<String>,
    /// Confidence_Threshold 0.0〜1.0（要件 9.2）。
    pub confidence_threshold: f32,
    /// Fraction_Threshold 0.0〜1.0（要件 10.1、0 で無効 10.3）。
    pub fraction_threshold: f32,
    /// 書込時に Booru_Format へ正規化する（`_`→空白、未エスケープ括弧をエスケープ）。
    #[serde(default)]
    pub normalize_booru: bool,
}

/// コンパイル済みフィルタ（無効パターンを除外済み）。
///
/// `regex::Regex` を保持するため serde を導出しない。DTO 境界では
/// [`RawTagFilter`] を用いる。
#[derive(Debug, Clone)]
pub struct TagFilter {
    /// 正規化キー集合。
    pub keep: HashSet<String>,
    /// `^...$`・大小無視でコンパイル済みの除外パターン。
    pub exclude: Vec<Regex>,
    /// `^...$`・大小無視でコンパイル済みの置換パターンと置換文字列。
    pub replace: Vec<(Regex, String)>,
    /// Additional_Tags。
    pub additional: Vec<String>,
    /// Confidence_Threshold 0.0〜1.0。
    pub confidence_threshold: f32,
    /// Fraction_Threshold 0.0〜1.0。
    pub fraction_threshold: f32,
    /// 書込時に Booru_Format へ正規化する。
    pub normalize_booru: bool,
}

/// 無効パターン通知（要件 9.7、UI へ `InvalidInput` として提示）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvalidPattern {
    /// 無効だった検索パターン。
    pub pattern: String,
    /// 無効と判定した理由。
    pub reason: String,
}

/// 単一画像のフィルタ結果（要件 9）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FilterOutcome {
    /// Adopted_Tags（確信度保持、代表確信度算出に使う）。
    pub adopted: Vec<Tag>,
    /// Discarded_Tags。
    pub discarded: Vec<Tag>,
}

/// バッチ集計後の結果（Fraction_Threshold 適用後、要件 10）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatchOutcome {
    /// 画像ごとの最終採用/不採用（書込対象）。
    pub per_image: Vec<FilterOutcome>,
    /// 一覧提示用の集計。
    pub overview: TagOverview,
}

/// Tag_Overview: バッチ後のタグ一覧（要件 11.1/11.2）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TagOverview {
    /// 採用タグ。
    pub adopted: Vec<TagStat>,
    /// 不採用タグ。
    pub discarded: Vec<TagStat>,
}

/// 一覧の 1 タグ（代表確信度付き、要件 11.2）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TagStat {
    /// タグ名。
    pub name: String,
    /// 出現画像の確信度平均。
    pub representative_confidence: f32,
    /// 出現画像数（割合算出の根拠）。
    pub image_count: usize,
}

/// バッチ推論の結果（既存 `InferResult` を拡張）。
///
/// 【移行】既存 `InferResult` の succeeded/failed/excluded/cancelled/messages は
/// 不変。`overview` を追加する（要件 11.1）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InferBatchResult {
    /// Tag_File 書込まで成功した件数。
    pub succeeded: usize,
    /// 読込不可・推論失敗・書込失敗でスキップした件数。
    pub failed: usize,
    /// mp4 除外により推論対象から外した件数。
    pub excluded: usize,
    /// キャンセルにより未処理のまま中止した件数。
    pub cancelled: usize,
    /// 付随メッセージ（失敗理由など）。
    pub messages: Vec<String>,
    /// バッチ後のタグ一覧（要件 11.1）。
    pub overview: TagOverview,
    /// 推論に使ったデバイス情報（要件 3.2）。実セッションを持たない場合は None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<InferenceDevice>,
}

/// 推論バックエンド種別（シリアライズは snake_case）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InferenceBackend {
    /// GPU（DirectML）。snake_case 変換では `gpu_direct_ml` になるため明示する。
    #[serde(rename = "gpu_directml")]
    GpuDirectMl,
    /// CPU。
    Cpu,
}

/// UI へ返す推論デバイスの情報（要件 3.2, 3.3）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InferenceDevice {
    /// バックエンド種別。
    pub backend: InferenceBackend,
    /// 表示用ラベル（"GPU (DirectML)" / "CPU"）。
    pub label: String,
    /// 成功した候補より前に失敗した EP の理由。
    pub fallback_reasons: Vec<String>,
}

/// アップスケーラーごとの使用デバイス（要件 3.6）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpscalerDevice {
    /// アップスケーラー ID。
    pub upscaler: String,
    /// 使用したデバイス。
    pub device: InferenceDevice,
}

// --- Folder_Upscaling DTO（新規、要件 2, 3, 6, 7, 8, 11, 14） ---

/// Folder_Upscaling のアップスケール方式。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpscaleMode {
    /// 倍率指定。最大辺の上限を伴う。
    ScaleBy {
        /// 入力画像へ適用する倍率。
        scale: f64,
        /// 出力長辺の上限。0 は上限なし。
        max_side_length: u32,
    },
    /// 目標寸法指定。最大辺の上限は持たない。
    ///
    /// 出力寸法は `logic::upscale_geom::scale_to_output_dims` で決定する。
    /// - 片方が 0: 0 側を縦横比から自動算出してフィットする。`crop_to_fit` は
    ///   無視（実効 false）され、切り出しは行わない（要件 5.5〜5.7）。
    /// - 両方非 0 かつ `crop_to_fit` 無効: 縦横比を保たず目標寸法へ引き伸ばす（要件 5.4）。
    /// - 両方非 0 かつ `crop_to_fit` 有効: ceil でリサイズ後、中央を目標寸法で切り出す
    ///   （要件 5.2, 5.3）。
    ScaleTo {
        /// 目標幅。0 は自動算出（片方のみ 0 可）。
        target_w: u32,
        /// 目標高さ。0 は自動算出（片方のみ 0 可）。
        target_h: u32,
        /// 目標矩形へ中央切り出しするか（両辺非 0 のときのみ有効）。
        crop_to_fit: bool,
    },
}

/// Folder_Upscaling の入力元指定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceSelection {
    /// Current_Folder のメイン一覧にある画像を全件処理する指定。
    CurrentAll {
        /// 現在のフォルダ。
        folder: String,
        /// メイン一覧から解決済みの対象画像。
        images: Vec<String>,
    },
    /// Current_Folder の選択集合だけを処理する指定。
    CurrentSelected {
        /// 現在のフォルダ。
        folder: String,
        /// 選択済み画像。
        images: Vec<String>,
    },
    /// 指定フォルダを直下走査する指定。選択状態は無視する。
    InputFolder {
        /// 入力フォルダ。
        folder: String,
    },
}

/// Folder_Upscaling の実行要求。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpscaleRequest {
    /// 入力元。
    pub source: SourceSelection,
    /// 出力先フォルダ。
    pub output_folder: String,
    /// アップスケール方式。
    pub mode: UpscaleMode,
    /// 主アップスケーラー名。必須入力。
    pub main_upscaler: String,
    /// 副アップスケーラー名。副適用率が正の場合に必須。
    pub secondary_upscaler: Option<String>,
    /// 副アップスケーラーの混合率。
    pub secondary_rate: f64,
}

/// 検証・正規化済みのアップスケール設定。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpscaleSettings {
    /// アップスケール方式。
    pub mode: UpscaleMode,
    /// 副アップスケーラーの混合率。
    pub secondary_rate: f64,
}

/// 直下列挙で対象外となった理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExclusionReason {
    /// 動画ファイル。
    Video,
    /// `.` から始まる隠し名。
    Hidden,
    /// 対応していない拡張子。
    UnsupportedExtension,
}

/// 直下列挙で対象外となったファイル。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Excluded {
    /// 対象外ファイルのパス。
    pub path: String,
    /// 対象外となった理由。
    pub reason: ExclusionReason,
}

/// フォルダ直下列挙の結果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnumerationResult {
    /// Natural_Name_Order で並べた対象画像。
    pub targets: Vec<String>,
    /// 対象外ファイル一覧。
    pub excluded: Vec<Excluded>,
}

/// Preflight で確定した 1 件の入出力対応。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedItem {
    /// 入力画像の絶対パス。
    pub input_path: String,
    /// Output_Folder 直下の確定出力パス。
    pub output_path: String,
    /// Preflight 時点で出力ファイルが存在するか。
    pub preexisting: bool,
}

/// 画像処理前に検証・確定した実行計画。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preflight {
    /// 正規化済み入力フォルダの絶対パス。
    pub source_folder: String,
    /// 正規化済み出力フォルダの絶対パス。
    pub output_folder: String,
    /// Natural_Name_Order で固定した処理計画。
    pub planned: Vec<PlannedItem>,
    /// 対象外ファイル一覧。
    pub excluded: Vec<Excluded>,
    /// 対象画像が 0 件かどうか。
    pub empty: bool,
}

/// Folder_Upscaling 専用の進捗イベント。
///
/// 既存の [`Progress`] と [`OperationReport`] は推論・既存一括処理で使用中のため
/// 変更せず、現在ファイルを持つ専用 DTO を新設する。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpscaleProgress {
    /// Upscale_Operation の識別子。
    pub operation_id: String,
    /// 終端した画像数。
    pub done: usize,
    /// 対象画像の総数。
    pub total: usize,
    /// 現在処理中の入力パス。初期イベントでは None。
    pub current: Option<String>,
}

/// 画像単位の衝突・失敗メッセージ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemMessage {
    /// 入力画像のパス。
    pub input_path: String,
    /// 出力画像のパス。確定前の失敗では None。
    pub output_path: Option<String>,
    /// 衝突または失敗の理由。
    pub reason: String,
}

/// 画像 1 件の終端結果。各画像は必ずいずれか 1 分類となる。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemOutcome {
    /// 出力公開まで成功。
    Succeeded {
        /// 入力画像のパス。
        input_path: String,
        /// 公開した出力画像のパス。
        output_path: String,
    },
    /// 既存出力との衝突で未処理。
    Conflicted(ItemMessage),
    /// 読込・変換・保存などの個別失敗。
    Failed(ItemMessage),
    /// 未処理のままキャンセル。
    Cancelled {
        /// 未処理となった入力画像のパス。
        input_path: String,
    },
}

/// Folder_Upscaling の処理結果。
///
/// 既存の [`OperationReport`] は他機能で使用中で要件の件数分類を満たさないため、
/// 本機能では専用 DTO として保持する。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpscaleReport {
    /// 処理対象画像の総数。
    pub total: usize,
    /// 列挙時に除外したファイル数。
    pub excluded: usize,
    /// 成功件数。
    pub succeeded: usize,
    /// 衝突件数。
    pub conflicted: usize,
    /// 個別失敗件数。
    pub failed: usize,
    /// 変換未対応（Converter 未登録）で失敗した件数。
    ///
    /// `failed` の部分集合であり、`succeeded + conflicted + failed + cancelled = total`
    /// の不変条件には影響しない。
    #[serde(default)]
    pub unsupported: usize,
    /// キャンセル件数。
    pub cancelled: usize,
    /// 衝突・失敗などの画像単位メッセージ。
    pub messages: Vec<ItemMessage>,
    /// 使用したアップスケーラーごとのデバイス（要件 3.6）。Builtin のみなら空。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub devices: Vec<UpscalerDevice>,
}

/// アップスケーラー定義の種別。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpscalerKind {
    /// 重みの取得を要しない内蔵（None / Lanczos 等）。
    Builtin,
    /// 重みを取得して利用する。
    Downloadable {
        /// 取得元。
        source: UpscalerSource,
    },
}

/// 重みの取得元。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct UpscalerSource {
    /// 取得元 URL（https のみ）。
    pub url: String,
    /// 保存名。パス区切りを含まない。
    pub file_name: String,
    /// 取得物の SHA-256（64 桁の小文字 16 進）。取得後の検証に使う。
    pub sha256: String,
}

/// カタログに登録するアップスケーラー 1 件の定義。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct UpscalerVariant {
    /// 非空・全体で一意・ファイルシステム安全な識別子。
    pub id: String,
    /// 非空の表示名。
    pub display_name: String,
    /// 倍率。1（None のみ）または 2..=4。
    pub scale: u32,
    /// 種別。
    pub kind: UpscalerKind,
}

/// Core 内部用の取得状態付き定義。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct UpscalerPresence {
    /// 対象の定義。
    pub variant: UpscalerVariant,
    /// 重みが利用可能か。
    pub present: bool,
    /// 取得状態の確認に失敗した場合の理由。
    pub check_error: Option<String>,
}

/// UI へ返す 1 行分。取得元 URL は含めない。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct UpscalerEntry {
    /// 識別子。
    pub id: String,
    /// 表示名。
    pub display_name: String,
    /// 倍率。
    pub scale: u32,
    /// 取得可能（Downloadable）か。
    pub downloadable: bool,
    /// 取得済みか。
    pub present: bool,
    /// 取得状態の確認失敗理由。
    pub check_error: Option<String>,
    /// 変換エンジンが登録済みか（`registry.get(id).is_some()`）。
    pub converter_available: bool,
}

/// アップスケーラー一覧。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct UpscalerListing {
    /// 定義順の行。
    pub entries: Vec<UpscalerEntry>,
    /// 自然順の id 列。
    pub selection_order: Vec<String>,
    /// Model_Dir が存在するか。
    pub model_dir_present: bool,
}

/// 重み取得の状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpscalerDownloadStatus {
    /// 取得中。
    Downloading,
    /// 完了。
    Completed,
    /// 失敗。
    Failed,
    /// キャンセル。
    Cancelled,
}

/// 重み取得の進捗イベント。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct UpscalerDownloadProgress {
    /// 操作の識別子。
    pub operation_id: String,
    /// 対象アップスケーラーの id。
    pub upscaler_id: String,
    /// 対象アップスケーラーの表示名。
    pub upscaler_name: String,
    /// 1 始まりの通番（遅延 DL の何件目か。明示 DL は 1）。
    pub index: usize,
    /// 遅延 DL の総件数（明示 DL は 1）。
    pub count: usize,
    /// 取得済みバイト数。
    pub bytes_done: u64,
    /// 総バイト数。不明は None。
    pub bytes_total: Option<u64>,
    /// 0..=100。総量不明は None。
    pub percent: Option<u8>,
    /// 状態。
    pub status: UpscalerDownloadStatus,
    /// Failed のみ。
    pub error: Option<crate::error::AppError>,
}

/// Upscaler の利用可能状態。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpscalerReady {
    /// 必要資産を読み込め、変換可能。
    Ready,
    /// 資産未導入または読込失敗。
    NotReady {
        /// 利用できない理由。
        reason: String,
    },
}

/// UI へ返す Upscaler の名称と状態。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpscalerInfo {
    /// 表示・選択に使う名称。
    pub name: String,
    /// 利用可能状態。
    pub ready: UpscalerReady,
}

#[cfg(test)]
mod folder_upscaling_model_tests {
    use super::*;

    #[test]
    fn upscale_request_round_trips_through_json() {
        let request = UpscaleRequest {
            source: SourceSelection::InputFolder {
                folder: "C:/input".to_owned(),
            },
            output_folder: "C:/output".to_owned(),
            mode: UpscaleMode::ScaleTo {
                target_w: 1024,
                target_h: 768,
                crop_to_fit: true,
            },
            main_upscaler: "main".to_owned(),
            secondary_upscaler: Some("secondary".to_owned()),
            secondary_rate: 0.5,
        };

        let encoded = serde_json::to_string(&request).expect("request should serialize");
        let decoded: UpscaleRequest =
            serde_json::from_str(&encoded).expect("request should deserialize");

        assert_eq!(decoded, request);
        assert!(encoded.contains("\"scale_to\""));
    }

    /// InferenceBackend は snake_case で直列化され、空の devices は出力されない。
    #[test]
    fn inference_device_dto_serde_shape() {
        let json = serde_json::to_string(&InferenceBackend::GpuDirectMl).unwrap();
        assert_eq!(json, "\"gpu_directml\"");
        let json = serde_json::to_string(&UpscaleReport::default()).unwrap();
        assert!(!json.contains("devices"));
    }

    #[test]
    fn upscale_report_default_is_empty_and_serializable() {
        let report = UpscaleReport::default();
        let encoded = serde_json::to_string(&report).expect("report should serialize");
        let decoded: UpscaleReport =
            serde_json::from_str(&encoded).expect("report should deserialize");

        assert_eq!(decoded, report);
        assert_eq!(report.total, 0);
        assert_eq!(report.messages, Vec::<ItemMessage>::new());
    }
}
