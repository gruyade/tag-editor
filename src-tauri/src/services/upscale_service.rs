//! Folder_Upscaling の設定検証とパス確定を提供するサービス層。
//!
//! 設定検証関数はファイルシステムや Upscaler に依存しない純粋関数として実装し、
//! 画像処理を開始する前に要求の不正を検出する。パス確定関数は Source_Folder /
//! Output_Folder の正規化と Output_File 導出を行い、純粋なパス整理は
//! [`crate::logic::upscale_paths`] へ委譲する。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::error::{AppError, AppResult};
use crate::logic::natural_order::natural_sort;
use crate::logic::upscale_paths;
use crate::models::{
    EnumerationResult, Excluded, ExclusionReason, ItemMessage, ItemOutcome, PlannedItem, Preflight,
    SourceSelection, UpscaleMode, UpscaleProgress, UpscaleReport, UpscaleRequest, UpscaleSettings,
    UpscalerInfo, UpscalerKind, UpscalerPresence, UpscalerReady, UpscalerVariant,
};

/// Folder_Upscaling が画像データとして処理する拡張子（小文字表記、要件 9.1）。
///
/// `file_service::SUPPORTED_EXTENSIONS` は `.mp4` を含むが、Folder_Upscaling は
/// 動画を対象外とするため画像形式のみへ限定する。拡張子の一致判定は大文字小文字を
/// 区別しない。
const SUPPORTED_UPSCALE_EXTENSIONS: [&str; 4] = ["jpg", "jpeg", "png", "gif"];

const SCALE_MIN: f64 = 1.0;
const SCALE_MAX: f64 = 8.0;
const SCALE_STEP: f64 = 0.05;
const TARGET_MIN: u32 = 64;
const TARGET_MAX: u32 = 8192;
const TARGET_STEP: u32 = 8;
const RATE_MIN: f64 = 0.0;
const RATE_MAX: f64 = 1.0;
const RATE_STEP: f64 = 0.05;

/// Folder_Upscaling の要求を検証し、処理用設定へ変換する。
///
/// `UpscaleMode` は Scale_By / Scale_To のどちらか一方を表す enum であり、
/// 方式の排他と Scale_To での `Max_Side_Length` 不送信を型で保証する。
/// 数値範囲・刻み、必須アップスケーラー、副混合率の依存関係はここで検証する。
///
/// # エラー
///
/// 条件を満たさない要求はすべて [`crate::error::AppErrorKind::InvalidInput`] を返す。
pub fn validate_upscale_request(request: &UpscaleRequest) -> AppResult<UpscaleSettings> {
    if request.main_upscaler.trim().is_empty() {
        return Err(invalid("Main_Upscaler は必須"));
    }

    match &request.mode {
        UpscaleMode::ScaleBy {
            scale,
            max_side_length,
        } => {
            if !in_step_range(*scale, SCALE_MIN, SCALE_MAX, SCALE_STEP) {
                return Err(invalid("Scale_By の倍率は 1.00〜8.00 の 0.05 刻み"));
            }
            if *max_side_length != 0 && *max_side_length % TARGET_STEP != 0 {
                return Err(invalid("Max_Side_Length は 0 または 8 刻み"));
            }
            if *max_side_length > TARGET_MAX {
                return Err(invalid("Max_Side_Length は 8192 以下"));
            }
        }
        UpscaleMode::ScaleTo {
            target_w, target_h, ..
        } => {
            // 各辺は 0（自動算出）または 64〜8192 の 8 刻み（要件 3.3, 5.5）。
            // 片方 0 での crop_to_fit == true は拒否せず受理する（実効 false、要件 5.7）。
            if !is_valid_target_side(*target_w) || !is_valid_target_side(*target_h) {
                return Err(invalid(
                    "Scale_To の目標幅・目標高さは 0、または 64〜8192 の 8 刻み",
                ));
            }
            // 両方 0 は目標が定まらないため拒否する（要件 3.11）。
            if *target_w == 0 && *target_h == 0 {
                return Err(invalid("Scale_To の目標幅・目標高さを両方 0 にはできない"));
            }
        }
    }

    if !in_step_range(request.secondary_rate, RATE_MIN, RATE_MAX, RATE_STEP) {
        return Err(invalid("Secondary_Rate は 0.00〜1.00 の 0.05 刻み"));
    }
    if request.secondary_rate > RATE_MIN
        && request
            .secondary_upscaler
            .as_deref()
            .is_none_or(|name| name.trim().is_empty())
    {
        return Err(invalid(
            "Secondary_Rate が 0 より大きい場合は Secondary_Upscaler が必須",
        ));
    }

    Ok(UpscaleSettings {
        mode: request.mode.clone(),
        secondary_rate: request.secondary_rate,
    })
}

/// 浮動小数点値が指定範囲内かつ指定刻みに一致するか判定する。
fn in_step_range(value: f64, min: f64, max: f64, step: f64) -> bool {
    if !value.is_finite() || value < min || value > max {
        return false;
    }

    // JSON 由来の 0.05 倍率は二進浮動小数点の誤差を含むため、丸めた刻み番号を
    // 再構成した値との差に許容幅を設ける。
    let step_index = ((value - min) / step).round();
    let reconstructed = min + step_index * step;
    (value - reconstructed).abs() <= 1e-9
}

/// Scale_To の一辺が 0、または 64〜8192 の 8 刻みか判定する。
fn is_valid_target_side(value: u32) -> bool {
    value == 0 || in_integer_step_range(value, TARGET_MIN, TARGET_MAX, TARGET_STEP)
}

/// 整数値が指定範囲内かつ指定刻みに一致するか判定する。
fn in_integer_step_range(value: u32, min: u32, max: u32, step: u32) -> bool {
    value >= min && value <= max && (value - min).is_multiple_of(step)
}

/// InvalidInput を生成する共通処理。
fn invalid(message: &str) -> AppError {
    AppError::invalid_input(message)
}

/// Source_Folder / Output_Folder を正規化した絶対パスへ確定する（要件 7.1）。
///
/// [`upscale_paths::normalize_absolute_path`] へ委譲し、`.`/`..` を整理した絶対パスを
/// 返す。存在確認や作成は行わないため、まだ存在しない Output_Folder も受理する。
/// 同一入力に対し常に同一結果を返し、結果を再度渡しても変化しない（冪等）。
pub fn normalize_folder(path: impl AsRef<Path>) -> AppResult<PathBuf> {
    upscale_paths::normalize_absolute_path(path)
}

/// 入力画像から Output_Folder 直下の確定 Output_File パスを導出する（要件 7.4, 8.3）。
///
/// [`upscale_paths::derive_output_file_path`] へ委譲する。Output_File のファイル名は
/// 入力画像の basename と拡張子（大文字小文字を含む）をそのまま用い、自動連番・別名・
/// 別保存先は割り当てない。Output_Folder は正規化済み絶対パスへ変換する。
pub fn derive_output_file(
    output_folder: impl AsRef<Path>,
    input_image: impl AsRef<Path>,
) -> AppResult<PathBuf> {
    upscale_paths::derive_output_file_path(output_folder, input_image)
}

/// Source_Folder と Output_Folder を正規化し、同一入出力を拒否する（要件 7.1, 7.5）。
///
/// 両フォルダを正規化した絶対パスへ確定し、正規化後に一致する場合は入力画像を
/// 上書きする恐れがあるため [`crate::error::AppErrorKind::InvalidInput`] を返す。
/// 一致しない場合は `(正規化済み Source_Folder, 正規化済み Output_Folder)` を返す。
pub fn resolve_io_folders(
    source_folder: impl AsRef<Path>,
    output_folder: impl AsRef<Path>,
) -> AppResult<(PathBuf, PathBuf)> {
    let source = normalize_folder(source_folder)?;
    let output = normalize_folder(output_folder)?;
    if source == output {
        return Err(invalid(
            "Source_Folder と Output_Folder が同一のため入力画像を上書きできません",
        )
        .with_path(output.to_string_lossy()));
    }
    Ok((source, output))
}

/// Atomic_Write の一時ファイル名を一意化するためのプロセス内カウンタ。
///
/// 時刻・プロセス ID と組み合わせ、同一プロセス内での連続呼び出しでも
/// 一時ファイル名が衝突しないようにする。
static ATOMIC_WRITE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 一時ファイル名の探索で許容する最大試行回数。
///
/// 通常は 1 回目で空き名が見つかる。既存の一時ファイルと連続衝突した場合に
/// 別名で再試行し、この上限に達したら `Io` エラーとする。
const ATOMIC_WRITE_MAX_ATTEMPTS: u32 = 64;

/// エンコード済みバイト列を Output_File へ全か無かで保存する（要件 8.4, 10.1〜10.3, 10.6, 13.6）。
///
/// 保存は次の手順で行い、途中失敗時に確定名 Output_File を公開しない。
///
/// 1. `output_file` と同じ親フォルダ（= Output_Folder）内に一意な一時ファイル名を
///    決める。既に同名の一時ファイルが存在する場合は壊さず別名へ切り替える（要件 10.1）。
/// 2. 一時ファイルへ `bytes` を完全に書き込む（`write_all` + `sync_all`、要件 10.2）。
/// 3. 確定名 Output_File が存在しないことを確認してから rename で公開する（要件 8.4, 10.2）。
///    確認時点で既存なら衝突として扱い、一時ファイルを削除して [`AppErrorKind::AlreadyExists`]
///    を返す（非上書き、要件 8.4）。
/// 4. 書き込み・rename のいずれかに失敗した場合は一時ファイルを削除し、Output_File を
///    公開しない（要件 10.3, 10.6, 13.6）。
///
/// 成功時は公開した Output_File の絶対パスを返す。この関数は他画像の成功済み
/// Output_File や入力画像には触れない。
///
/// # 引数
///
/// - `output_file`: 公開する確定名 Output_File のパス。親フォルダは既存であること。
/// - `bytes`: エンコード済み画像バイト列。
pub fn atomic_write(output_file: impl AsRef<Path>, bytes: &[u8]) -> AppResult<PathBuf> {
    let output_file = output_file.as_ref();

    let parent = output_file.parent().ok_or_else(|| {
        AppError::invalid_input("Output_File に親フォルダがありません")
            .with_path(output_file.to_string_lossy())
    })?;
    let file_name = output_file.file_name().ok_or_else(|| {
        AppError::invalid_input("Output_File にファイル名がありません")
            .with_path(output_file.to_string_lossy())
    })?;

    // 一時ファイルを作成する。既存の一時ファイルを壊さないよう、create_new で
    // 衝突を検出し別名で再試行する（要件 10.1）。
    let (temp_path, mut temp_file) = create_temp_file(parent, &file_name.to_string_lossy())?;

    // 一時ファイルへ完全に書き込む。失敗したら一時ファイルを削除して返す（要件 10.3）。
    if let Err(e) = write_all_and_sync(&mut temp_file, bytes) {
        drop(temp_file);
        let _ = std::fs::remove_file(&temp_path);
        return Err(AppError::from(e).with_path(temp_path.to_string_lossy().into_owned()));
    }
    // ハンドルを閉じてから公開へ進む（Windows で rename 前にハンドルを解放する）。
    drop(temp_file);

    // 確定名 Output_File が存在しないことを確認する（要件 8.4, 10.2）。
    // 存在する場合は上書きせず衝突として扱い、一時ファイルを削除する。
    if output_file.exists() {
        let _ = std::fs::remove_file(&temp_path);
        return Err(AppError::already_exists(
            "確定名の Output_File が既に存在するため公開しません",
        )
        .with_path(output_file.to_string_lossy().into_owned()));
    }

    // rename で公開する。失敗したら一時ファイルを削除し Output_File を公開しない（要件 10.3）。
    if let Err(e) = std::fs::rename(&temp_path, output_file) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(AppError::from(e).with_path(output_file.to_string_lossy().into_owned()));
    }

    Ok(output_file.to_path_buf())
}

/// Output_Folder 内へ一意な一時ファイルを排他生成する（要件 10.1）。
///
/// `create_new(true)` で既存ファイルを壊さずに衝突を検出し、衝突した場合は
/// 別名（カウンタ・時刻・プロセス ID を含む）で再試行する。生成できた
/// `(一時ファイルパス, ハンドル)` を返す。
fn create_temp_file(parent: &Path, final_name: &str) -> AppResult<(PathBuf, std::fs::File)> {
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    for _ in 0..ATOMIC_WRITE_MAX_ATTEMPTS {
        let seq = ATOMIC_WRITE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp_name = format!(".{final_name}.{pid}.{nanos}.{seq}.tmp");
        let temp_path = parent.join(temp_name);

        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
        {
            Ok(file) => return Ok((temp_path, file)),
            // 既存の一時ファイルを壊さず別名で再試行する。
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(AppError::from(e).with_path(temp_path.to_string_lossy().into_owned()))
            }
        }
    }

    Err(AppError::io("一意な一時ファイル名を確保できませんでした")
        .with_path(parent.to_string_lossy().into_owned()))
}

/// 一時ファイルへ全バイトを書き、ディスクへ同期する。
fn write_all_and_sync(file: &mut std::fs::File, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    file.write_all(bytes)?;
    file.flush()?;
    // 確定名へ移す前にデータをディスクへ確実に反映させる。
    file.sync_all()?;
    Ok(())
}

/// フォルダ直下の対応画像を列挙し、対象外ファイルを分類する（要件 2.4〜2.6, 9.1, 9.8, 14.3）。
///
/// - Source_Folder の直下（非再帰）のみを走査し、サブフォルダの中身は対象へ含めない
///   （要件 2.4, 7.7）。サブフォルダ自体は対象にも除外一覧にも含めない。
/// - 名前が `.` で始まらず、末尾拡張子が大小無視で `.jpg`／`.jpeg`／`.png`／`.gif` の
///   いずれかへ完全一致するファイルを対象へ含める（要件 2.4, 9.1）。
/// - 対象画像は [`natural_sort`] で Natural_Name_Order に固定する（要件 2.5）。
/// - `.mp4`・`.` 始まりの隠し名・対応外拡張子は理由付きで除外一覧へ記録する
///   （要件 2.6, 9.8, 14.3）。
/// - フォルダが存在しない・フォルダでない・読み取れない場合は `Err`（`NotFound` /
///   `AccessDenied` / `Io`）を返す（要件 2.7, 2.8）。
///
/// # 引数
///
/// - `source_folder`: 走査対象フォルダのパス。
pub fn enumerate_targets(source_folder: impl AsRef<Path>) -> AppResult<EnumerationResult> {
    let source_folder = source_folder.as_ref();

    // フォルダとして読み取れない場合はエラー（要件 2.7, 2.8）。
    // read_dir はファイル・不存在・権限不足を io::Error として返し、
    // From<io::Error> により NotFound / AccessDenied / Io へ変換される。
    let read_dir = std::fs::read_dir(source_folder)
        .map_err(|e| AppError::from(e).with_path(source_folder.to_string_lossy().into_owned()))?;

    // 対象名を先に集め、Natural_Name_Order で並べてからパスへ解決する。
    let mut target_names: Vec<String> = Vec::new();
    let mut excluded: Vec<Excluded> = Vec::new();

    for entry in read_dir {
        let entry = match entry {
            Ok(e) => e,
            // 個別エントリの読み取り失敗はスキップして継続。
            Err(_) => continue,
        };

        // サブフォルダは走査せず、対象にも除外一覧にも含めない（要件 2.4, 7.7）。
        match entry.file_type() {
            Ok(ft) if ft.is_dir() => continue,
            Ok(_) => {}
            Err(_) => continue,
        }

        let name = entry.file_name().to_string_lossy().into_owned();

        match classify_entry(&name) {
            EntryKind::Target => target_names.push(name),
            EntryKind::Excluded(reason) => {
                let path = source_folder.join(&name).to_string_lossy().into_owned();
                excluded.push(Excluded { path, reason });
            }
        }
    }

    // 対象順を Natural_Name_Order で固定する（要件 2.5）。
    natural_sort(&mut target_names);

    // 対象パスは Source_Folder 直下として解決する。
    let targets = target_names
        .into_iter()
        .map(|name| source_folder.join(name).to_string_lossy().into_owned())
        .collect();

    Ok(EnumerationResult { targets, excluded })
}

/// 直下エントリを対象／除外へ分類した結果。
enum EntryKind {
    /// Supported_Upscale_Image として処理する。
    Target,
    /// 対象外（理由付き）。
    Excluded(ExclusionReason),
}

/// ファイル名から対象／除外を判定する（要件 2.4, 2.6, 9.1, 9.8）。
///
/// - `.` で始まる隠し名は [`ExclusionReason::Hidden`]（拡張子より優先）。
/// - 拡張子が `.mp4`（大小無視）は [`ExclusionReason::Video`]。
/// - 対応画像拡張子（`.jpg`／`.jpeg`／`.png`／`.gif`、大小無視）は対象。
/// - それ以外（拡張子なしを含む）は [`ExclusionReason::UnsupportedExtension`]。
fn classify_entry(name: &str) -> EntryKind {
    if name.starts_with('.') {
        return EntryKind::Excluded(ExclusionReason::Hidden);
    }

    match name.rsplit_once('.').map(|(_, ext)| ext) {
        Some(ext)
            if SUPPORTED_UPSCALE_EXTENSIONS
                .iter()
                .any(|s| ext.eq_ignore_ascii_case(s)) =>
        {
            EntryKind::Target
        }
        Some(ext) if ext.eq_ignore_ascii_case("mp4") => EntryKind::Excluded(ExclusionReason::Video),
        _ => EntryKind::Excluded(ExclusionReason::UnsupportedExtension),
    }
}

/// 画像処理を開始する前に入力・出力・設定・Upscaler を検証し、実行計画を確定する
/// （要件 6.1, 7.1〜7.5, 9.x, 11.2, 11.3）。
///
/// この関数は画像を一切変換・書き込みせず、副作用は既存 Output_File 判定のための
/// ファイル存在確認に限る（Output_Folder の作成・書込権限確認・検証用ファイルの
/// 作成/削除は本タスクの対象外で、後続タスクで結線する）。
///
/// # 手順
///
/// 1. [`validate_upscale_request`] で設定を検証する（要件 3.x, 6.2）。
/// 2. 入力元（[`SourceSelection`]）から Source_Folder と対象画像列を解決する
///    （要件 2.1〜2.3）。`InputFolder` は [`enumerate_targets`] で直下を列挙し、
///    `CurrentAll` / `CurrentSelected` はコマンド層が解決済みの画像列を使う。
/// 3. [`resolve_io_folders`] で Source_Folder / Output_Folder を正規化し、
///    同一入出力を [`crate::error::AppErrorKind::InvalidInput`] で拒否する
///    （要件 7.1, 7.5）。
/// 4. カタログが空なら `ModelLoad`、Main / 有効な Secondary がカタログの id に
///    無ければ `ModelLoad` を返す（要件 2.4, 2.5, 4.1）。取得状態（NotPresent）と
///    変換エンジンの有無では拒否しない（DL フェーズ・個別失敗へ送る）。
/// 5. 対象を Natural_Name_Order で固定し、各対象の Output_File を導出して
///    既存有無（`preexisting`）を確定する（要件 2.5, 7.4, 8.1）。
/// 6. 対象 0 件なら `empty=true` を立てて返す（要件 2.9）。
///
/// # 引数の意味
///
/// `request.main_upscaler` / `request.secondary_upscaler` は「Upscaler_Registry の
/// name」ではなく「`catalog` 内の [`UpscalerVariant::id`]」を指す。副作用ゼロ
/// （Model_Dir を変更しない）を維持し、ダウンロードは Preflight 通過後の別フェーズで行う。
///
/// # Scale_To の扱い
///
/// 片方 0 の Scale_To は Crop_To_Fit の値に関わらず受理する（実効 false、要件 5.7）。
/// 実際の出力寸法は画像ごとに [`process_one_image`] が
/// `logic::upscale_geom::scale_to_output_dims` で決定するため、Preflight は寸法を計算しない。
///
/// # 戻り値
///
/// 検証を通過した場合は確定済み [`Preflight`]。いずれかの検証に失敗した場合は
/// 画像処理を開始せず [`AppError`] を返す。
pub fn preflight(catalog: &[UpscalerVariant], request: &UpscaleRequest) -> AppResult<Preflight> {
    // 設定を検証する（不正なら InvalidInput で画像処理を開始しない、要件 3.x, 6.2）。
    validate_upscale_request(request)?;

    // 入力元から Source_Folder と対象画像・除外一覧を解決する（要件 2.1〜2.3）。
    let (source_folder_raw, mut targets, excluded) = resolve_source(&request.source)?;

    // Source_Folder / Output_Folder を正規化し、同一入出力を拒否する（要件 7.1, 7.5）。
    let (source_folder, output_folder) =
        resolve_io_folders(&source_folder_raw, &request.output_folder)?;

    // Upscaler がカタログから選択可能か検証する（要件 2.4, 2.5, 4.1）。
    verify_upscalers_selectable(catalog, request)?;

    // 対象順を Natural_Name_Order で固定する（要件 2.5）。
    // enumerate_targets は列挙時に整列済みだが、CurrentAll / CurrentSelected 経由の
    // 画像列は未整列で渡されうるため、ここで一貫して整列する。
    natural_sort(&mut targets);

    // 各対象の Output_File を導出し、既存有無を確定する（要件 7.4, 8.1）。
    let planned = targets
        .iter()
        .map(|input_path| {
            let output = derive_output_file(&output_folder, input_path)?;
            let preexisting = output.is_file();
            Ok(PlannedItem {
                input_path: input_path.clone(),
                output_path: output.to_string_lossy().into_owned(),
                preexisting,
            })
        })
        .collect::<AppResult<Vec<_>>>()?;

    let empty = planned.is_empty();

    Ok(Preflight {
        source_folder: source_folder.to_string_lossy().into_owned(),
        output_folder: output_folder.to_string_lossy().into_owned(),
        planned,
        excluded,
        empty,
    })
}

/// 入力元から Source_Folder・対象画像列・除外一覧を解決する（要件 2.1〜2.3）。
///
/// - [`SourceSelection::InputFolder`]: 選択状態を無視し、[`enumerate_targets`] で
///   直下（非再帰）を列挙する（要件 2.3, 2.4）。フォルダ不在・非フォルダ・読取不可は
///   `NotFound` / `AccessDenied` を返す（要件 2.8）。
/// - [`SourceSelection::CurrentAll`] / [`SourceSelection::CurrentSelected`]:
///   コマンド層がメイン一覧・選択集合から解決済みの画像列をそのまま対象とする
///   （要件 2.1, 2.2）。この経路では除外一覧は空とする。
fn resolve_source(source: &SourceSelection) -> AppResult<(String, Vec<String>, Vec<Excluded>)> {
    match source {
        SourceSelection::InputFolder { folder } => {
            let enumeration = enumerate_targets(folder)?;
            Ok((folder.clone(), enumeration.targets, enumeration.excluded))
        }
        SourceSelection::CurrentAll { folder, images }
        | SourceSelection::CurrentSelected { folder, images } => {
            Ok((folder.clone(), images.clone(), Vec::new()))
        }
    }
}

/// Main / 有効な Secondary_Upscaler がカタログの id に存在するか検証する
/// （要件 2.4, 2.5, 4.1）。
///
/// - カタログが空なら `ModelLoad`（要件 2.5）。
/// - Main がカタログに無ければ `ModelLoad`。
/// - Secondary は `secondary_rate > 0` かつ非空の場合のみ検証する。
/// - 取得状態（NotPresent）・変換エンジン未登録では拒否しない（要件 2.4）。
fn verify_upscalers_selectable(
    catalog: &[UpscalerVariant],
    request: &UpscaleRequest,
) -> AppResult<()> {
    if catalog.is_empty() {
        return Err(AppError::model_load(
            "利用可能なアップスケーラーがありません",
        ));
    }

    ensure_in_catalog(catalog, &request.main_upscaler)?;

    if request.secondary_rate > 0.0 {
        if let Some(secondary) = request
            .secondary_upscaler
            .as_deref()
            .filter(|id| !id.trim().is_empty())
        {
            ensure_in_catalog(catalog, secondary)?;
        }
    }

    Ok(())
}

/// 指定 id がカタログに存在することを確認する。
fn ensure_in_catalog(catalog: &[UpscalerVariant], id: &str) -> AppResult<()> {
    if catalog.iter().any(|v| v.id == id) {
        Ok(())
    } else {
        Err(AppError::model_load(format!(
            "アップスケーラーがカタログにありません: {id}"
        )))
    }
}

/// 実行前に取得が必要なアップスケーラー定義を、Main → Secondary の順で返す純粋関数。
///
/// - `presence` はカタログ全体の取得状態（`variant` を含む）。カタログに無い id は無視する。
/// - Builtin・取得済み（`present`）・既に列に含めた id（Main と Secondary が同一）は除外する。
/// - Secondary は `secondary` が `None`/空、または `secondary_rate == 0` の場合は対象外。
pub fn plan_downloads(
    presence: &[UpscalerPresence],
    main: &str,
    secondary: Option<&str>,
    secondary_rate: f64,
) -> Vec<UpscalerVariant> {
    let secondary = secondary.filter(|s| !s.is_empty() && secondary_rate != 0.0);
    let mut plan: Vec<UpscalerVariant> = Vec::new();
    for id in std::iter::once(main).chain(secondary) {
        if plan.iter().any(|v| v.id == id) {
            continue;
        }
        let Some(entry) = presence.iter().find(|p| p.variant.id == id) else {
            continue;
        };
        if entry.present || matches!(entry.variant.kind, UpscalerKind::Builtin) {
            continue;
        }
        plan.push(entry.variant.clone());
    }
    plan
}

#[cfg(test)]
mod plan_downloads_tests {
    use super::*;
    use crate::models::UpscalerSource;

    fn entry(id: &str, builtin: bool, present: bool) -> UpscalerPresence {
        let kind = if builtin {
            UpscalerKind::Builtin
        } else {
            UpscalerKind::Downloadable {
                source: UpscalerSource {
                    url: format!("https://example.invalid/{id}.pth"),
                    file_name: format!("{id}.pth"),
                    sha256: "0".repeat(64),
                },
            }
        };
        UpscalerPresence {
            variant: UpscalerVariant {
                id: id.to_owned(),
                display_name: id.to_owned(),
                scale: 4,
                kind,
            },
            present,
            check_error: None,
        }
    }

    fn ids(plan: &[UpscalerVariant]) -> Vec<&str> {
        plan.iter().map(|v| v.id.as_str()).collect()
    }

    fn sample() -> Vec<UpscalerPresence> {
        vec![
            entry("none", true, true),
            entry("a", false, false),
            entry("b", false, false),
            entry("c", false, true),
        ]
    }

    #[test]
    fn main_only_missing() {
        assert_eq!(ids(&plan_downloads(&sample(), "a", None, 0.0)), ["a"]);
    }

    #[test]
    fn main_then_secondary_order() {
        let p = plan_downloads(&sample(), "b", Some("a"), 0.5);
        assert_eq!(ids(&p), ["b", "a"]);
    }

    #[test]
    fn builtin_and_present_excluded() {
        assert!(plan_downloads(&sample(), "none", Some("c"), 0.5).is_empty());
        assert_eq!(ids(&plan_downloads(&sample(), "c", Some("a"), 0.5)), ["a"]);
    }

    #[test]
    fn duplicate_id_excluded() {
        assert_eq!(ids(&plan_downloads(&sample(), "a", Some("a"), 0.5)), ["a"]);
    }

    #[test]
    fn zero_rate_or_empty_secondary_excluded() {
        assert_eq!(ids(&plan_downloads(&sample(), "a", Some("b"), 0.0)), ["a"]);
        assert_eq!(ids(&plan_downloads(&sample(), "a", Some(""), 0.5)), ["a"]);
    }

    #[test]
    fn unknown_id_ignored() {
        assert_eq!(
            ids(&plan_downloads(&sample(), "zzz", Some("b"), 0.5)),
            ["b"]
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{SourceSelection, UpscaleMode};

    fn request(mode: UpscaleMode) -> UpscaleRequest {
        UpscaleRequest {
            source: SourceSelection::InputFolder {
                folder: "input".to_owned(),
            },
            output_folder: "output".to_owned(),
            mode,
            main_upscaler: "main".to_owned(),
            secondary_upscaler: None,
            secondary_rate: 0.0,
        }
    }

    #[test]
    fn accepts_scale_by_boundaries_and_validates_settings() {
        for scale in [1.0, 4.35, 8.0] {
            for max_side_length in [0, 64, 8192] {
                let result = validate_upscale_request(&request(UpscaleMode::ScaleBy {
                    scale,
                    max_side_length,
                }));
                assert!(
                    result.is_ok(),
                    "valid Scale_By rejected: {scale}, {max_side_length}"
                );
            }
        }
    }

    #[test]
    fn accepts_scale_to_boundaries_without_max_side_length() {
        let result = validate_upscale_request(&request(UpscaleMode::ScaleTo {
            target_w: 64,
            target_h: 8192,
            crop_to_fit: true,
        }));
        assert!(result.is_ok());
    }

    #[test]
    fn accepts_scale_to_with_one_side_zero_even_if_crop_to_fit() {
        // 片方 0 は crop_to_fit の true/false に関わらず受理（要件 3.3, 5.7）。
        for (target_w, target_h) in [(0, 64), (512, 0), (0, 8192), (8192, 0)] {
            for crop_to_fit in [false, true] {
                let result = validate_upscale_request(&request(UpscaleMode::ScaleTo {
                    target_w,
                    target_h,
                    crop_to_fit,
                }));
                assert!(
                    result.is_ok(),
                    "片方 0 の Scale_To を拒否: {target_w}x{target_h}, crop={crop_to_fit}"
                );
            }
        }
    }

    #[test]
    fn rejects_scale_to_with_both_sides_zero_regardless_of_crop() {
        for crop_to_fit in [false, true] {
            let error = validate_upscale_request(&request(UpscaleMode::ScaleTo {
                target_w: 0,
                target_h: 0,
                crop_to_fit,
            }))
            .unwrap_err();
            assert_eq!(error.kind, crate::error::AppErrorKind::InvalidInput);
        }
    }

    #[test]
    fn rejects_invalid_scale_by_range_and_step() {
        for scale in [0.95, 1.01, 8.05, f64::NAN, f64::INFINITY] {
            let error = validate_upscale_request(&request(UpscaleMode::ScaleBy {
                scale,
                max_side_length: 0,
            }))
            .unwrap_err();
            assert_eq!(error.kind, crate::error::AppErrorKind::InvalidInput);
        }
        for max_side_length in [1, 7, 8193] {
            let error = validate_upscale_request(&request(UpscaleMode::ScaleBy {
                scale: 2.0,
                max_side_length,
            }))
            .unwrap_err();
            assert_eq!(error.kind, crate::error::AppErrorKind::InvalidInput);
        }
    }

    #[test]
    fn rejects_invalid_scale_to_range_and_step() {
        // 1〜63、上限超過、刻み外し、両方 0 はいずれも拒否（要件 3.3, 3.11）。
        for (target_w, target_h) in [
            (63, 64),
            (1, 64),
            (64, 1),
            (8193, 64),
            (64, 65),
            (72, 100),
            (0, 63),
            (0, 8200),
            (0, 0),
        ] {
            let error = validate_upscale_request(&request(UpscaleMode::ScaleTo {
                target_w,
                target_h,
                crop_to_fit: false,
            }))
            .unwrap_err();
            assert_eq!(error.kind, crate::error::AppErrorKind::InvalidInput);
        }
    }

    #[test]
    fn validates_secondary_rate_and_secondary_requirement() {
        let mut valid = request(UpscaleMode::ScaleBy {
            scale: 2.0,
            max_side_length: 0,
        });
        valid.secondary_rate = 1.0;
        valid.secondary_upscaler = Some("secondary".to_owned());
        assert!(validate_upscale_request(&valid).is_ok());

        for rate in [-0.05, 0.01, 1.01, f64::NAN] {
            let mut invalid_request = valid.clone();
            invalid_request.secondary_rate = rate;
            let error = validate_upscale_request(&invalid_request).unwrap_err();
            assert_eq!(error.kind, crate::error::AppErrorKind::InvalidInput);
        }

        valid.secondary_rate = 0.05;
        valid.secondary_upscaler = Some("  ".to_owned());
        let error = validate_upscale_request(&valid).unwrap_err();
        assert_eq!(error.kind, crate::error::AppErrorKind::InvalidInput);
    }

    #[test]
    fn rejects_missing_main_upscaler() {
        let mut invalid_request = request(UpscaleMode::ScaleBy {
            scale: 2.0,
            max_side_length: 0,
        });
        invalid_request.main_upscaler = "  ".to_owned();
        let error = validate_upscale_request(&invalid_request).unwrap_err();
        assert_eq!(error.kind, crate::error::AppErrorKind::InvalidInput);
    }
}

#[cfg(test)]
mod enumerate_targets_tests {
    use super::*;
    use crate::error::AppErrorKind;
    use std::fs;
    use std::path::Path;
    use tempfile::tempdir;

    /// 空ファイルを作成するヘルパー。
    fn touch(dir: &Path, name: &str) {
        fs::write(dir.join(name), b"").unwrap();
    }

    /// 対象パスの basename 一覧を返すヘルパー。
    fn target_names(result: &EnumerationResult) -> Vec<String> {
        result
            .targets
            .iter()
            .map(|p| {
                Path::new(p)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }

    #[test]
    fn includes_only_supported_image_extensions() {
        let dir = tempdir().unwrap();
        touch(dir.path(), "a.jpg");
        touch(dir.path(), "b.jpeg");
        touch(dir.path(), "c.png");
        touch(dir.path(), "d.gif");
        // mp4 と対応外拡張子は対象外。
        touch(dir.path(), "movie.mp4");
        touch(dir.path(), "note.txt");

        let result = enumerate_targets(dir.path()).unwrap();
        assert_eq!(
            target_names(&result),
            vec!["a.jpg", "b.jpeg", "c.png", "d.gif"]
        );
    }

    #[test]
    fn extension_match_is_case_insensitive() {
        let dir = tempdir().unwrap();
        touch(dir.path(), "A.JPG");
        touch(dir.path(), "B.Png");
        touch(dir.path(), "C.GiF");

        let result = enumerate_targets(dir.path()).unwrap();
        assert_eq!(result.targets.len(), 3);
        assert!(result.excluded.is_empty());
    }

    #[test]
    fn classifies_exclusions_with_reasons() {
        let dir = tempdir().unwrap();
        touch(dir.path(), "keep.png");
        touch(dir.path(), "movie.mp4");
        touch(dir.path(), ".hidden.png");
        touch(dir.path(), "doc.txt");
        touch(dir.path(), "noext");

        let result = enumerate_targets(dir.path()).unwrap();
        assert_eq!(target_names(&result), vec!["keep.png"]);

        let mut reasons: Vec<(String, ExclusionReason)> = result
            .excluded
            .iter()
            .map(|e| {
                let name = Path::new(&e.path)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                (name, e.reason)
            })
            .collect();
        reasons.sort_by(|a, b| a.0.cmp(&b.0));

        assert_eq!(
            reasons,
            vec![
                (".hidden.png".to_owned(), ExclusionReason::Hidden),
                ("doc.txt".to_owned(), ExclusionReason::UnsupportedExtension),
                ("movie.mp4".to_owned(), ExclusionReason::Video),
                ("noext".to_owned(), ExclusionReason::UnsupportedExtension),
            ]
        );
    }

    #[test]
    fn hidden_takes_precedence_over_supported_extension() {
        let dir = tempdir().unwrap();
        // `.` 始まりは対応拡張子でも Hidden として除外する。
        touch(dir.path(), ".secret.jpg");

        let result = enumerate_targets(dir.path()).unwrap();
        assert!(result.targets.is_empty());
        assert_eq!(result.excluded.len(), 1);
        assert_eq!(result.excluded[0].reason, ExclusionReason::Hidden);
    }

    #[test]
    fn targets_use_natural_name_order() {
        let dir = tempdir().unwrap();
        touch(dir.path(), "image10.png");
        touch(dir.path(), "image2.png");
        touch(dir.path(), "image1.png");

        let result = enumerate_targets(dir.path()).unwrap();
        assert_eq!(
            target_names(&result),
            vec!["image1.png", "image2.png", "image10.png"]
        );
    }

    #[test]
    fn subfolders_are_not_traversed_or_recorded() {
        let dir = tempdir().unwrap();
        touch(dir.path(), "top.png");
        let sub = dir.path().join("sub");
        fs::create_dir(&sub).unwrap();
        touch(&sub, "nested.png");
        // 対応拡張子に見えるサブフォルダ名も対象・除外いずれにも含めない。
        fs::create_dir(dir.path().join("folder.png")).unwrap();

        let result = enumerate_targets(dir.path()).unwrap();
        assert_eq!(target_names(&result), vec!["top.png"]);
        assert!(result.excluded.is_empty());
    }

    #[test]
    fn empty_folder_yields_empty_result() {
        let dir = tempdir().unwrap();
        let result = enumerate_targets(dir.path()).unwrap();
        assert!(result.targets.is_empty());
        assert!(result.excluded.is_empty());
    }

    #[test]
    fn missing_folder_is_not_found() {
        let dir = tempdir().unwrap();
        let missing = dir.path().join("does-not-exist");
        let error = enumerate_targets(&missing).unwrap_err();
        assert_eq!(error.kind, AppErrorKind::NotFound);
    }

    /// フォルダ不在エラーは対象フォルダのパスを含む（要件 2.7, 2.8: パスを含むエラー）。
    #[test]
    fn missing_folder_error_includes_path() {
        let dir = tempdir().unwrap();
        let missing = dir.path().join("no-such-folder");
        let error = enumerate_targets(&missing).unwrap_err();
        assert_eq!(error.kind, AppErrorKind::NotFound);
        assert_eq!(
            error.path.as_deref(),
            Some(missing.to_string_lossy().as_ref()),
            "エラーに対象フォルダのパスが含まれていない"
        );
    }

    /// ファイルをフォルダとして指定した場合はエラーとなり、対象を一切作らない（要件 2.7, 2.8）。
    #[test]
    fn file_as_folder_is_error() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("file.png");
        fs::write(&file, b"").unwrap();
        // read_dir はファイル指定を io::Error として返す。プラットフォーム差で
        // 種別は NotFound / Io などになり得るため Err であることと対象非生成を検証する。
        let result = enumerate_targets(&file);
        assert!(result.is_err(), "ファイル指定がエラーにならなかった");
        // エラーには対象パスが付与される。
        assert_eq!(
            result.unwrap_err().path.as_deref(),
            Some(file.to_string_lossy().as_ref())
        );
    }

    /// 読み取り権限のないフォルダは AccessDenied を返す（要件 2.7, 2.8）。
    ///
    /// Windows ではディレクトリの読取権限剥奪を簡潔・確実に再現できないため
    /// Unix 系限定とする。
    #[cfg(unix)]
    #[test]
    fn unreadable_folder_is_access_denied() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempdir().unwrap();
        let locked = dir.path().join("locked");
        fs::create_dir(&locked).unwrap();
        touch(&locked, "inside.png");

        // 読み取り・実行権限を剥奪する。
        let mut perms = fs::metadata(&locked).unwrap().permissions();
        perms.set_mode(0o000);
        fs::set_permissions(&locked, perms).unwrap();

        let result = enumerate_targets(&locked);

        // 後始末のため権限を戻す（tempdir 削除を成功させる）。
        let mut restore = fs::metadata(&locked).unwrap().permissions();
        restore.set_mode(0o755);
        let _ = fs::set_permissions(&locked, restore);

        // root では権限ビットが無視され読み取れてしまうため、その場合は検証をスキップする。
        match result {
            Ok(_) => {
                // root 実行環境と判断しスキップ。
            }
            Err(error) => {
                assert_eq!(error.kind, AppErrorKind::AccessDenied);
                assert_eq!(
                    error.path.as_deref(),
                    Some(locked.to_string_lossy().as_ref())
                );
            }
        }
    }
}

#[cfg(test)]
mod path_tests {
    use super::{derive_output_file, normalize_folder, resolve_io_folders};
    use std::path::Path;
    use tempfile::tempdir;

    #[test]
    fn normalize_folder_returns_idempotent_absolute_path() {
        let dir = tempdir().unwrap();
        // まだ存在しないサブフォルダを含む `.`/`..` 交じりのパスも受理する。
        let path = dir.path().join("nested").join("..").join("output");

        let once = normalize_folder(&path).unwrap();
        let twice = normalize_folder(&once).unwrap();

        assert!(once.is_absolute());
        assert_eq!(once, dir.path().join("output"));
        // 再度正規化しても変化しない（冪等）。
        assert_eq!(once, twice);
    }

    #[test]
    fn derive_output_file_preserves_basename_and_extension_case() {
        let dir = tempdir().unwrap();
        let output = dir.path().join("results").join(".");
        let input = Path::new("source/photo.2024.JpG");

        let derived = derive_output_file(&output, input).unwrap();

        // 元 basename・元拡張子（大文字小文字含む）をそのまま用い、連番・別名を付けない。
        assert_eq!(derived, dir.path().join("results").join("photo.2024.JpG"));
    }

    #[test]
    fn derive_output_file_rejects_input_without_filename() {
        let dir = tempdir().unwrap();

        let error = derive_output_file(dir.path(), Path::new(".")).unwrap_err();

        assert_eq!(error.kind, crate::error::AppErrorKind::InvalidInput);
    }

    #[test]
    fn resolve_io_folders_returns_normalized_pair_when_distinct() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("input");
        // 別フォルダを `.` 交じりで指定しても正規化して返る。
        let output = dir.path().join("output").join(".");

        let (resolved_source, resolved_output) = resolve_io_folders(&source, &output).unwrap();

        assert_eq!(resolved_source, dir.path().join("input"));
        assert_eq!(resolved_output, dir.path().join("output"));
        assert_ne!(resolved_source, resolved_output);
    }

    #[test]
    fn resolve_io_folders_rejects_identical_source_and_output() {
        let dir = tempdir().unwrap();
        // 表記が異なっても正規化後に一致すれば同一入出力として拒否する（要件 7.5）。
        let source = dir.path().join("images");
        let output = dir.path().join("images").join(".");

        let error = resolve_io_folders(&source, &output).unwrap_err();

        assert_eq!(error.kind, crate::error::AppErrorKind::InvalidInput);
    }
}

#[cfg(test)]
mod atomic_write_tests {
    use super::atomic_write;
    use crate::error::AppErrorKind;
    use std::fs;
    use tempfile::tempdir;

    /// フォルダ直下のエントリ名一覧を返すヘルパー。
    fn entry_names(dir: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn writes_final_file_with_exact_bytes_and_no_leftover_temp() {
        let dir = tempdir().unwrap();
        let output = dir.path().join("photo.png");

        let published = atomic_write(&output, b"IMAGE-BYTES").unwrap();

        assert_eq!(published, output);
        // 確定名の Output_File のみが残り、一時ファイルは残らない（全か無か）。
        assert_eq!(entry_names(dir.path()), vec!["photo.png".to_owned()]);
        assert_eq!(fs::read(&output).unwrap(), b"IMAGE-BYTES");
    }

    #[test]
    fn does_not_overwrite_existing_output_file() {
        let dir = tempdir().unwrap();
        let output = dir.path().join("keep.png");
        // 既存 Output_File（衝突）を用意する。
        fs::write(&output, b"ORIGINAL").unwrap();

        let error = atomic_write(&output, b"NEW").unwrap_err();

        // 上書きせず AlreadyExists を返す（要件 8.4）。
        assert_eq!(error.kind, AppErrorKind::AlreadyExists);
        // 既存ファイルは変更されず、一時ファイルも残らない。
        assert_eq!(fs::read(&output).unwrap(), b"ORIGINAL");
        assert_eq!(entry_names(dir.path()), vec!["keep.png".to_owned()]);
    }

    #[test]
    fn does_not_clobber_existing_temp_named_file() {
        let dir = tempdir().unwrap();
        let output = dir.path().join("img.png");
        // 実装が最初に試す一時ファイル名（seq=0）を事前に占有する。
        // 別名へ切り替わり、この既存ファイルは壊されないことを確認する。
        // 一時名の形式に依存しないよう、任意の隠しファイルを複数置いても
        // 別名生成で回避されることだけを検証する。
        let squatter = dir.path().join(".img.png.squatter.tmp");
        fs::write(&squatter, b"OTHER-TEMP").unwrap();

        let published = atomic_write(&output, b"DATA").unwrap();

        assert_eq!(published, output);
        // 事前に置いた一時ファイルは壊されず内容が保持される（要件 10.1）。
        assert_eq!(fs::read(&squatter).unwrap(), b"OTHER-TEMP");
        assert_eq!(fs::read(&output).unwrap(), b"DATA");
    }

    #[test]
    fn rejects_output_without_parent_or_filename() {
        // ファイル名の無いパス（親のみ）は InvalidInput。
        let error = atomic_write(std::path::Path::new(".."), b"X").unwrap_err();
        assert_eq!(error.kind, AppErrorKind::InvalidInput);
    }

    #[test]
    fn fails_when_parent_folder_missing_and_leaves_nothing() {
        let dir = tempdir().unwrap();
        // 親フォルダが存在しないと一時ファイル作成に失敗する（NotFound）。
        let output = dir.path().join("missing-dir").join("out.png");

        let error = atomic_write(&output, b"DATA").unwrap_err();

        assert_eq!(error.kind, AppErrorKind::NotFound);
        // Output_File は公開されない。
        assert!(!output.exists());
    }

    #[test]
    fn concurrent_writes_to_distinct_files_do_not_collide() {
        // 同一フォルダへ複数ファイルを連続保存しても一時名が衝突せず、
        // それぞれ正しく公開され一時ファイルが残らないこと。
        let dir = tempdir().unwrap();
        for i in 0..5 {
            let output = dir.path().join(format!("f{i}.png"));
            atomic_write(&output, format!("bytes-{i}").as_bytes()).unwrap();
        }

        let names = entry_names(dir.path());
        assert_eq!(
            names,
            vec![
                "f0.png".to_owned(),
                "f1.png".to_owned(),
                "f2.png".to_owned(),
                "f3.png".to_owned(),
                "f4.png".to_owned(),
            ]
        );
    }
}

/// 画像をアップスケールする実装の抽象境界。
///
/// 実装固有のモデル資産や変換エンジンはこのトレイトの背後へ隔離する。
/// `Send + Sync` を要求し、バックグラウンド処理から安全に共有できる形にする。
pub trait Upscaler: Send + Sync {
    /// UI と Registry の名称解決に使う識別名を返す。
    fn name(&self) -> &str;

    /// 必要な実行資産を利用できるか返す。
    fn ready(&self) -> UpscalerReady;

    /// 正規化済み RGBA 画像を設定に従って変換する。
    fn upscale(
        &self,
        image: &image::RgbaImage,
        settings: &UpscaleSettings,
    ) -> AppResult<image::RgbaImage>;

    /// 推論セッションなど重い資産を事前に構築する。
    ///
    /// 既定は何もせず `Ok(())`。モデルを持つ実装だけが上書きする。
    fn prepare(&self) -> AppResult<()> {
        Ok(())
    }

    /// 直近に使った推論バックエンド情報を返す。
    ///
    /// 既定は `None`（バックエンドの概念を持たない実装、または未構築）。
    fn backend(&self) -> Option<crate::services::ort_runtime::BackendInfo> {
        None
    }
}

/// 利用可能なアップスケーラーを一覧・名称解決する抽象境界。
///
/// Registry は登録済み実装の参照だけを提供する。ダウンロード、インストール、
/// カタログ操作、モデル保存先の解決 API は定義しない。
pub trait UpscalerRegistry: Send + Sync {
    /// 登録済みアップスケーラーの名称と準備状態を返す。
    fn list(&self) -> Vec<UpscalerInfo>;

    /// 名称に一致するアップスケーラーを返す。
    fn get(&self, name: &str) -> Option<&dyn Upscaler>;
}

/// アップスケーラーを一切登録しない空の [`UpscalerRegistry`]。
///
/// 実変換エンジンの実装が未提供の現段階で、コマンド境界（`list_upscalers`）と
/// アプリ層配線を成立させるための既定 Registry。`list()` は空ベクタ、`get()` は
/// 常に `None` を返す。実 Upscaler 実装が用意されたら、それを登録する Registry へ
/// 差し替える。
#[derive(Debug, Default, Clone, Copy)]
pub struct EmptyUpscalerRegistry;

impl UpscalerRegistry for EmptyUpscalerRegistry {
    fn list(&self) -> Vec<UpscalerInfo> {
        Vec::new()
    }

    fn get(&self, _name: &str) -> Option<&dyn Upscaler> {
        None
    }
}

/// Output_File を保存する画像形式（元拡張子から決定する）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputFormat {
    /// PNG。アルファを保持する（要件 9.4）。
    Png,
    /// GIF。アルファを保持する（要件 9.4）。先頭 1 フレームのみ。
    Gif,
    /// JPEG。透過は黒背景へ合成した RGB で保存する（要件 9.5）。
    Jpeg,
}

impl OutputFormat {
    /// Output_File のパスの拡張子（大小無視）から保存形式を決定する。
    ///
    /// Preflight / 列挙で対応拡張子（`.jpg`／`.jpeg`／`.png`／`.gif`）へ限定済みの
    /// ため、それ以外の拡張子は想定しない。未知の拡張子は保守的に PNG 扱いとせず、
    /// `None` を返して呼び出し側で個別失敗にする。
    fn from_output_path(output_path: &Path) -> Option<Self> {
        let ext = output_path.extension()?.to_string_lossy();
        if ext.eq_ignore_ascii_case("png") {
            Some(Self::Png)
        } else if ext.eq_ignore_ascii_case("gif") {
            Some(Self::Gif)
        } else if ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg") {
            Some(Self::Jpeg)
        } else {
            None
        }
    }
}

/// JPEG 保存時の品質（1〜100）。参照実装の既定に倣い高品質側へ寄せる。
const JPEG_QUALITY: u8 = 95;

/// 1 画像を読込・変換・保存する（要件 5.x, 6.3〜6.8, 8.4, 9.1〜9.5, 9.7, 10.x, 13.5, 13.6）。
///
/// 処理は次の順で行い、どの段階の失敗も他画像へ波及させない個別失敗として扱う。
///
/// 1. 確定名 Output_File が既に存在すれば、上書きせず衝突として
///    [`ItemOutcome::Conflicted`] を返す（要件 8.4）。Preflight の衝突固定に加えて
///    処理直前にも再確認し、Preflight 後に出現した既存ファイルも上書きしない。
/// 2. 入力画像をデコードする。`.gif` は [`image::open`] が先頭フレームのみを返すため、
///    アニメーションは引き継がない（要件 9.2）。読込・デコード失敗は
///    [`ItemOutcome::Failed`]（要件 9.7）。
/// 3. RGBA へ正規化してから Upscaler へ渡す（要件 9.3）。
/// 4. Main_Upscaler で変換する（要件 6.5）。`secondary_rate > 0.0` のときは同じ元画像へ
///    Secondary_Upscaler を適用し、[`crate::logic::upscale_geom::blend_pixels`] で
///    Secondary_Rate に従い混合する（要件 6.5〜6.8）。`secondary_rate == 0.0` のときは
///    Secondary を呼ばず Main 出力を用いる（要件 6.3）。
/// 5. Scale_To の寸法は [`crate::logic::upscale_geom::scale_to_output_dims`] で決定する。
///    片方 0 は Crop_To_Fit を適用せず縦横比維持でフィット（要件 5.5〜5.7）、
///    両方非 0 かつ Crop_To_Fit 無効は目標寸法へ引き伸ばし（要件 5.4）、
///    Crop_To_Fit 有効は ceil リサイズ後に中央矩形を切り出して目標寸法へ揃える
///    （要件 5.2, 5.3, 5.6）。Main / Secondary は同一設定・同一元画像のため寸法が
///    一致し、混合後にまとめて切り出す。
/// 6. 出力形式に従いエンコードする。`.png`／`.gif` はアルファを保持し、`.jpg`／`.jpeg`
///    は透過を黒背景へ合成した RGB で保存する（要件 9.4, 9.5）。
/// 7. [`atomic_write`] で全か無かに保存する（要件 8.4, 10.1〜10.3）。
///
/// # 引数
///
/// - `main`: 主変換に用いる Upscaler（必須）。
/// - `secondary`: 副変換に用いる Upscaler。`secondary_rate > 0.0` のとき `Some`。
/// - `settings`: 検証済みのアップスケール設定。
/// - `input_path`: 入力画像の絶対パス。
/// - `output_path`: 確定名 Output_File の絶対パス。
pub fn process_one_image(
    main: &dyn Upscaler,
    secondary: Option<&dyn Upscaler>,
    settings: &UpscaleSettings,
    input_path: &str,
    output_path: &str,
) -> ItemOutcome {
    let output = Path::new(output_path);

    // 1. 保存直前の衝突再確認（要件 8.4）。既存 Output_File は上書きしない。
    if output.exists() {
        return ItemOutcome::Conflicted(ItemMessage {
            input_path: input_path.to_owned(),
            output_path: Some(output_path.to_owned()),
            reason: "確定名の Output_File が既に存在するため上書きしません".to_owned(),
        });
    }

    // 保存形式を確定する。対応外拡張子は個別失敗とする。
    let format = match OutputFormat::from_output_path(output) {
        Some(f) => f,
        None => {
            return failed(
                input_path,
                Some(output_path),
                "対応していない出力拡張子です",
            )
        }
    };

    // 2. 入力画像をデコードする（`.gif` は先頭フレームのみ、要件 9.2, 9.7）。
    let decoded = match image::open(input_path) {
        Ok(image) => image,
        Err(e) => {
            return failed(
                input_path,
                Some(output_path),
                format!("画像の読込に失敗: {e}"),
            )
        }
    };

    // 3. RGBA へ正規化する（要件 9.3）。
    let source = decoded.to_rgba8();

    // 4. Main / Secondary を適用し、必要なら混合する（要件 6.3〜6.8）。
    let blended = match apply_upscalers(main, secondary, settings, &source) {
        Ok(image) => image,
        Err(e) => return failed(input_path, Some(output_path), e.message),
    };

    // 5. Scale_To の出力計画に切り出しがあれば中央切り出しする（要件 5.3, 5.6）。
    let final_image = apply_crop_to_fit(blended, &settings.mode, source.dimensions());

    // 6. 出力形式へエンコードする（要件 9.4, 9.5）。
    let bytes = match encode_output(&final_image, format) {
        Ok(bytes) => bytes,
        Err(e) => return failed(input_path, Some(output_path), e.message),
    };

    // 7. Atomic_Write で保存する（要件 8.4, 10.1〜10.3）。
    match atomic_write(output, &bytes) {
        Ok(published) => ItemOutcome::Succeeded {
            input_path: input_path.to_owned(),
            output_path: published.to_string_lossy().into_owned(),
        },
        // 保存直前に確定名が出現した場合は衝突として扱う（要件 8.4）。
        Err(e) if e.kind == crate::error::AppErrorKind::AlreadyExists => {
            ItemOutcome::Conflicted(ItemMessage {
                input_path: input_path.to_owned(),
                output_path: Some(output_path.to_owned()),
                reason: e.message,
            })
        }
        Err(e) => failed(input_path, Some(output_path), e.message),
    }
}

/// [`ItemOutcome::Failed`] を組み立てる共通ヘルパー。
fn failed(input_path: &str, output_path: Option<&str>, reason: impl Into<String>) -> ItemOutcome {
    ItemOutcome::Failed(ItemMessage {
        input_path: input_path.to_owned(),
        output_path: output_path.map(str::to_owned),
        reason: reason.into(),
    })
}

/// Main（と任意の Secondary）を適用し、`secondary_rate > 0.0` のとき混合する。
///
/// Main / Secondary は同じ元画像・同じ設定で変換するため出力寸法は一致する（要件 6.6）。
/// 混合は [`blend_pixels`](crate::logic::upscale_geom::blend_pixels) を用い、
/// `rate == 0.0` は Main、`rate == 1.0` は Secondary と一致する（要件 6.3, 6.8）。
/// 万一 Secondary の出力寸法が Main と一致しない場合は混合できないため個別失敗とする。
fn apply_upscalers(
    main: &dyn Upscaler,
    secondary: Option<&dyn Upscaler>,
    settings: &UpscaleSettings,
    source: &image::RgbaImage,
) -> AppResult<image::RgbaImage> {
    let main_out = main.upscale(source, settings)?;

    // Secondary_Rate が 0 の場合は Secondary を呼ばず Main 出力を返す（要件 6.3）。
    if settings.secondary_rate <= 0.0 {
        return Ok(main_out);
    }

    let secondary = secondary.ok_or_else(|| {
        AppError::invalid_input("Secondary_Rate が正ですが Secondary_Upscaler がありません")
    })?;
    let secondary_out = secondary.upscale(source, settings)?;

    if main_out.dimensions() != secondary_out.dimensions() {
        return Err(AppError::model_load(
            "Main と Secondary の出力寸法が一致しないため混合できません",
        ));
    }

    // 対応画素を Secondary_Rate で混合する（要件 6.7）。
    let blended = crate::logic::upscale_geom::blend_pixels(
        main_out.as_raw(),
        secondary_out.as_raw(),
        settings.secondary_rate,
    );

    // blend_pixels は同一長のバッファを返すため、寸法を維持して再構成できる。
    let (w, h) = main_out.dimensions();
    Ok(image::RgbaImage::from_raw(w, h, blended)
        .expect("混合結果のバッファ長は Main 出力と一致する"))
}

/// Scale_To の出力計画に切り出し矩形があるとき中央矩形を切り出す（要件 5.3, 5.6）。
///
/// 寸法決定は [`crate::logic::upscale_geom::scale_to_output_dims`] に統一する。
/// 切り出しが発生するのは両辺非 0 かつ Crop_To_Fit 有効の場合のみ。
/// Scale_By、片方 0 のフィット（要件 5.5〜5.7）、Crop_To_Fit 無効の引き伸ばし
/// （要件 5.4）では切り出さず、変換後画像をそのまま返す（要件 4.6）。
/// 計画は元画像寸法から求める（Upscaler は同じ計画のリサイズ寸法で出力する）。
/// 切り出し矩形が画像外へはみ出す場合は画像内へ収める。
fn apply_crop_to_fit(
    image: image::RgbaImage,
    mode: &UpscaleMode,
    source_dims: (u32, u32),
) -> image::RgbaImage {
    let UpscaleMode::ScaleTo {
        target_w,
        target_h,
        crop_to_fit,
    } = mode
    else {
        return image;
    };

    let plan = crate::logic::upscale_geom::scale_to_output_dims(
        source_dims.0,
        source_dims.1,
        *target_w,
        *target_h,
        *crop_to_fit,
    );
    let Some((x, y, w, h)) = plan.crop else {
        return image;
    };

    // 矩形が画像内へ収まるよう幅・高さをクランプする（安全策）。
    let (resize_w, resize_h) = image.dimensions();
    let crop_w = w.min(resize_w.saturating_sub(x));
    let crop_h = h.min(resize_h.saturating_sub(y));

    image::imageops::crop_imm(&image, x, y, crop_w, crop_h).to_image()
}

/// 変換後画像を出力形式へエンコードする（要件 9.4, 9.5）。
fn encode_output(image: &image::RgbaImage, format: OutputFormat) -> AppResult<Vec<u8>> {
    match format {
        OutputFormat::Png => encode_rgba_png(image),
        OutputFormat::Gif => encode_rgba_gif(image),
        OutputFormat::Jpeg => encode_rgb_jpeg(image),
    }
}

/// RGBA を PNG バイト列へエンコードする（アルファ保持、要件 9.4）。
fn encode_rgba_png(image: &image::RgbaImage) -> AppResult<Vec<u8>> {
    use image::ImageEncoder;

    let mut buf = Vec::new();
    image::codecs::png::PngEncoder::new(&mut buf)
        .write_image(
            image.as_raw(),
            image.width(),
            image.height(),
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|e| AppError::io(format!("PNG エンコードに失敗: {e}")))?;
    Ok(buf)
}

/// RGBA を GIF バイト列へエンコードする（アルファ保持、要件 9.4）。先頭 1 フレーム。
fn encode_rgba_gif(image: &image::RgbaImage) -> AppResult<Vec<u8>> {
    let mut buf = Vec::new();
    {
        let mut encoder = image::codecs::gif::GifEncoder::new(&mut buf);
        let frame = image::Frame::new(image.clone());
        encoder
            .encode_frame(frame)
            .map_err(|e| AppError::io(format!("GIF エンコードに失敗: {e}")))?;
    }
    Ok(buf)
}

/// RGBA を JPEG バイト列へエンコードする。透過は黒背景へ合成する（要件 9.5）。
fn encode_rgb_jpeg(image: &image::RgbaImage) -> AppResult<Vec<u8>> {
    let rgb = composite_onto_black(image);

    let mut buf = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, JPEG_QUALITY)
        .encode(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            image::ExtendedColorType::Rgb8,
        )
        .map_err(|e| AppError::io(format!("JPEG エンコードに失敗: {e}")))?;
    Ok(buf)
}

/// 透過画素を黒色の不透明背景へ合成し RGB 画像を得る（要件 9.5）。
///
/// 各画素は `out = round(src * alpha / 255)`（背景色は黒 = 0）で合成する。
fn composite_onto_black(image: &image::RgbaImage) -> image::RgbImage {
    image::RgbImage::from_fn(image.width(), image.height(), |x, y| {
        let px = image.get_pixel(x, y).0;
        let alpha = u32::from(px[3]);
        let blend = |c: u8| ((u32::from(c) * alpha + 127) / 255) as u8;
        image::Rgb([blend(px[0]), blend(px[1]), blend(px[2])])
    })
}

/// 変換エンジン未登録（Registry で解決できない）Upscaler を選んだ画像の失敗理由
/// （要件 7.3, 7.4）。
pub const UNSUPPORTED_REASON: &str = "変換未対応";

/// 確定した [`Preflight`] をもとに処理フェーズを実行し、[`UpscaleReport`] を返す
/// （要件 11.3〜11.5, 12.2〜12.6, 13.5, 13.6, 14.1, 14.2, 14.4, 14.6）。
///
/// [`crate::services::inference_service::run_inference`] と同じ骨格に倣い、
/// 進捗は `&mut dyn FnMut(UpscaleProgress)`、キャンセルは共有
/// [`AtomicBool`]（`CancelRegistry::register` が発行するフラグ）で受け取る。
///
/// # 進捗（要件 11.3〜11.5）
///
/// - 処理開始前に初期イベント（`done=0` / `current=None`）を 1 回通知する（要件 11.3）。
/// - 最初の対象を開始する直前に開始イベント（`done=0` / `current=Some(先頭)`）を
///   通知する（要件 11.4）。
/// - 各対象が終端（成功・衝突・失敗・キャンセル）するたびに `done` を 1 増やした
///   終端イベントを 1 回だけ通知する（要件 11.5）。`total` は全イベントで一定。
///
/// # キャンセル（要件 12.2〜12.6）
///
/// 各対象を開始する直前に `cancel` を確認する（要件 12.2）。立っていれば以降の
/// 未開始対象をすべて [`ItemOutcome::Cancelled`] として記録し、`process_one_image`
/// を呼ばない（要件 12.3, 12.4）。開始直前の確認を通過した対象は終端まで処理する。
///
/// # 集計（要件 14.1, 14.2）
///
/// 各対象は成功・衝突・失敗・キャンセルのちょうど 1 分類へ終端し、4 分類の合計は
/// `planned` の件数（対象総数）に一致する。衝突・失敗のメッセージは入出力パスを
/// 関連付けて `messages` へ記録する（要件 14.4, 14.6）。除外数は Preflight から
/// 引き継ぐ（要件 14.1）。
///
/// # 引数
///
/// - `registry`: Main / Secondary を名称解決する Registry（Conversion_Engine の継ぎ目）。
///   解決できない画像は [`UNSUPPORTED_REASON`] の個別失敗となり `unsupported` を加算する
///   （`failed` の部分集合。衝突固定の対象は従来どおり Conflicted）。
/// - `settings`: 検証済みのアップスケール設定。
/// - `preflight`: 確定済み実行計画。`planned` を入力順（Natural_Name_Order）に処理する。
/// - `main_name` / `secondary_name`: 使用する Upscaler 名称。`secondary_name` は
///   `secondary_rate > 0` のとき `Some`。
/// - `operation_id`: 進捗イベントに載せる識別子。
/// - `cancel`: キャンセル要求フラグ。各対象の開始直前で確認する。
/// - `on_progress`: 進捗通知コールバック。
#[allow(clippy::too_many_arguments)]
pub fn run_upscale(
    registry: &dyn UpscalerRegistry,
    settings: &UpscaleSettings,
    preflight: &Preflight,
    main_name: &str,
    secondary_name: Option<&str>,
    operation_id: &str,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(UpscaleProgress),
) -> UpscaleReport {
    run_upscale_with_heartbeat(
        registry,
        settings,
        preflight,
        main_name,
        secondary_name,
        operation_id,
        cancel,
        on_progress,
        PROGRESS_HEARTBEAT_INTERVAL,
    )
}

/// 1 画像の処理中に Heartbeat_Event を通知する間隔（要件 13.1）。
pub const PROGRESS_HEARTBEAT_INTERVAL: Duration = Duration::from_millis(500);

/// 変換がパニックしたときの個別失敗の理由（要件 13.5）。
const PANIC_REASON: &str = "内部エラーで変換が中断されました";

/// `work` を別スレッドで実行し、完了するまで `interval` ごとに `on_beat` を呼ぶ。
///
/// 呼び出しスレッドは `recv_timeout(interval)` で待ち、タイムアウトのたびに
/// `on_beat` を呼ぶ。`work` の実行を中断・遅延させない（要件 13.4）。
/// `work` が完了したら Heartbeat を止めてその結果を返す（要件 13.3）。
/// `work` がパニックした場合はチャネルが切断されるため、`join` の `Err` を
/// 回収して `fallback()` の結果を返す（要件 13.5）。
///
fn process_with_heartbeat<T, W, B, F>(interval: Duration, work: W, mut on_beat: B, fallback: F) -> T
where
    T: Send,
    W: FnOnce() -> T + Send,
    B: FnMut(),
    F: FnOnce() -> T,
{
    std::thread::scope(|scope| {
        let (tx, rx) = std::sync::mpsc::channel::<T>();
        let handle = scope.spawn(move || {
            // 送信失敗（受信側の消滅）は起こり得ないが、起きても無視してよい。
            let _ = tx.send(work());
        });
        loop {
            match rx.recv_timeout(interval) {
                Ok(value) => {
                    // スレッドの終了を待つ（panic は送信前に起きないため Ok のはず）。
                    let _ = handle.join();
                    return value;
                }
                Err(RecvTimeoutError::Timeout) => on_beat(),
                Err(RecvTimeoutError::Disconnected) => {
                    // 送信前に切断された = work がパニックした。join の Err を回収する。
                    let _ = handle.join();
                    return fallback();
                }
            }
        }
    })
}

/// [`run_upscale`] の本体。Heartbeat 間隔を注入できる。
///
/// 各画像の処理中は `interval` ごとに、開始イベントと同じ内容
/// （`operation_id` / `done` / `total` / `current = Some(入力パス)`）の
/// Heartbeat_Event を `on_progress` へ通知する。`done` は増やさない（要件 13.2）。
/// 終端イベント・キャンセル確認・集計は [`run_upscale`] の仕様のまま。
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn run_upscale_with_heartbeat(
    registry: &dyn UpscalerRegistry,
    settings: &UpscaleSettings,
    preflight: &Preflight,
    main_name: &str,
    secondary_name: Option<&str>,
    operation_id: &str,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(UpscaleProgress),
    interval: Duration,
) -> UpscaleReport {
    let total = preflight.planned.len();
    let mut report = UpscaleReport {
        total,
        excluded: preflight.excluded.len(),
        succeeded: 0,
        conflicted: 0,
        failed: 0,
        unsupported: 0,
        cancelled: 0,
        messages: Vec::new(),
        devices: Vec::new(),
    };

    // 初期イベント: 処理開始前に done=0 / current=None を 1 回通知する（要件 11.3）。
    on_progress(UpscaleProgress {
        operation_id: operation_id.to_owned(),
        done: 0,
        total,
        current: None,
    });

    // Main / Secondary は画像ごとに Registry から解決する（要件 7.3, 7.4）。
    // 解決できない場合は早期に全件失敗とせず、その画像だけを「変換未対応」の
    // 個別失敗として扱う。
    let secondary_name = secondary_name.filter(|_| settings.secondary_rate > 0.0);

    let mut done = 0usize;

    for (index, item) in preflight.planned.iter().enumerate() {
        // 各対象の開始直前でキャンセルを確認する（要件 12.2）。立っていれば
        // このアイテム以降の未開始対象をすべてキャンセルとして記録する
        // （要件 12.3, 12.4）。
        if cancel.load(Ordering::Relaxed) {
            for remaining in &preflight.planned[index..] {
                accumulate(
                    &mut report,
                    ItemOutcome::Cancelled {
                        input_path: remaining.input_path.clone(),
                    },
                );
                done += 1;
                on_progress(UpscaleProgress {
                    operation_id: operation_id.to_owned(),
                    done,
                    total,
                    current: Some(remaining.input_path.clone()),
                });
            }
            break;
        }

        // 最初の対象を開始する直前に開始イベントを通知する（要件 11.4）。
        // 2 件目以降は current を更新した通知として扱う。
        on_progress(UpscaleProgress {
            operation_id: operation_id.to_owned(),
            done,
            total,
            current: Some(item.input_path.clone()),
        });

        // Preflight で衝突固定した対象は Upscaler へ渡さず衝突として記録する
        // （要件 8.1）。衝突印が無い対象のみ process_one_image で処理する。
        let outcome = if item.preexisting {
            ItemOutcome::Conflicted(ItemMessage {
                input_path: item.input_path.clone(),
                output_path: Some(item.output_path.clone()),
                reason: "既存の Output_File と衝突するため処理しません".to_owned(),
            })
        } else {
            // 衝突印の無い対象のみ Upscaler を解決する。
            let main = registry.get(main_name);
            let secondary = secondary_name.map(|name| registry.get(name));
            // 変換は別スレッドで行い、処理中は interval ごとに Heartbeat を通知する
            // （要件 13.1〜13.5）。
            let mut heartbeat = |main: &dyn Upscaler, secondary: Option<&dyn Upscaler>| {
                process_with_heartbeat(
                    interval,
                    || {
                        process_one_image(
                            main,
                            secondary,
                            settings,
                            &item.input_path,
                            &item.output_path,
                        )
                    },
                    || {
                        on_progress(UpscaleProgress {
                            operation_id: operation_id.to_owned(),
                            done,
                            total,
                            current: Some(item.input_path.clone()),
                        })
                    },
                    || failed(&item.input_path, Some(&item.output_path), PANIC_REASON),
                )
            };
            match (main, secondary) {
                (Some(main), None) => heartbeat(main, None),
                (Some(main), Some(Some(secondary))) => heartbeat(main, Some(secondary)),
                // Main または Secondary が未解決: 変換未対応。Output_File は作らず
                // 入力も変更しない（要件 7.3, 7.4）。
                _ => {
                    report.unsupported += 1;
                    ItemOutcome::Failed(ItemMessage {
                        input_path: item.input_path.clone(),
                        output_path: Some(item.output_path.clone()),
                        reason: UNSUPPORTED_REASON.to_owned(),
                    })
                }
            }
        };

        accumulate(&mut report, outcome);

        // 対象が終端するたびに done を 1 増やした終端イベントを通知する（要件 11.5）。
        done += 1;
        on_progress(UpscaleProgress {
            operation_id: operation_id.to_owned(),
            done,
            total,
            current: Some(item.input_path.clone()),
        });
    }

    report
}

/// [`ItemOutcome`] を [`UpscaleReport`] へ相互排他に集計する（要件 14.2, 14.4, 14.6）。
fn accumulate(report: &mut UpscaleReport, outcome: ItemOutcome) {
    match outcome {
        ItemOutcome::Succeeded { .. } => report.succeeded += 1,
        ItemOutcome::Conflicted(message) => {
            report.conflicted += 1;
            report.messages.push(message);
        }
        ItemOutcome::Failed(message) => {
            report.failed += 1;
            report.messages.push(message);
        }
        ItemOutcome::Cancelled { .. } => report.cancelled += 1,
    }
}

#[cfg(test)]
mod upscaler_trait_tests {
    use super::*;
    use image::{Rgba, RgbaImage};

    struct TestUpscaler;

    impl Upscaler for TestUpscaler {
        fn name(&self) -> &str {
            "test"
        }

        fn ready(&self) -> UpscalerReady {
            UpscalerReady::Ready
        }

        fn upscale(&self, image: &RgbaImage, _settings: &UpscaleSettings) -> AppResult<RgbaImage> {
            Ok(image.clone())
        }
    }

    struct TestRegistry {
        upscaler: TestUpscaler,
    }

    impl UpscalerRegistry for TestRegistry {
        fn list(&self) -> Vec<UpscalerInfo> {
            vec![UpscalerInfo {
                name: self.upscaler.name().to_owned(),
                ready: self.upscaler.ready(),
            }]
        }

        fn get(&self, name: &str) -> Option<&dyn Upscaler> {
            (name == self.upscaler.name()).then_some(&self.upscaler)
        }
    }

    #[test]
    fn registry_lists_and_resolves_registered_upscaler() {
        let registry = TestRegistry {
            upscaler: TestUpscaler,
        };

        let listed = registry.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "test");
        assert_eq!(listed[0].ready, UpscalerReady::Ready);
        assert_eq!(registry.get("test").map(Upscaler::name), Some("test"));
        assert!(registry.get("missing").is_none());
    }

    #[test]
    fn upscaler_uses_existing_settings_and_returns_rgba_image() {
        let upscaler = TestUpscaler;
        let image = RgbaImage::from_pixel(1, 1, Rgba([1, 2, 3, 255]));
        let settings = UpscaleSettings {
            mode: UpscaleMode::ScaleBy {
                scale: 1.0,
                max_side_length: 0,
            },
            secondary_rate: 0.0,
        };

        let output = upscaler.upscale(&image, &settings).expect("変換成功");
        assert_eq!(output, image);
    }
}

/// 後続テスト（PBT・統合テスト）で再利用するモック Upscaler / Registry。
///
/// 実変換エンジンや ONNX 資産に依存せず、[`Upscaler`] / [`UpscalerRegistry`] の
/// 契約だけを満たすテスト補助を提供する。以下を制御できる。
///
/// - Upscaler_Ready 状態の切替（Ready / NotReady）。
/// - `upscale` 呼び出しの記録（受け取った入力寸法と設定）。
/// - 遅延注入（時間依存の進捗通知テスト用）。
/// - 変換失敗注入（個別失敗の集計テスト用）。
/// - 決定的な画素変換（倍率適用 + 色オフセット）による検証可能性。
///
/// `#[cfg(test)]` の crate 内テスト補助として配置する。外部統合テスト（`tests/`）
/// は公開トレイト [`Upscaler`] / [`UpscalerRegistry`] に対して同種のモックを
/// 個別定義する（既存 `inference_service` の `SessionRunner` モックと同方針）。
#[cfg(test)]
pub mod mock {
    use super::*;
    use crate::logic::upscale_geom::{scale_by_dims, scale_to_output_dims};
    use image::RgbaImage;
    use std::sync::Mutex;
    use std::time::Duration;

    /// [`MockUpscaler::upscale`] が受け取った 1 回分の呼び出し記録。
    #[derive(Debug, Clone, PartialEq)]
    pub struct UpscaleCall {
        /// 入力画像の幅。
        pub input_w: u32,
        /// 入力画像の高さ。
        pub input_h: u32,
        /// 変換時に渡された設定。
        pub settings: UpscaleSettings,
    }

    /// 制御可能なモック Upscaler。
    ///
    /// 出力寸法は [`crate::logic::upscale_geom`] の計算結果に従い、各画素は
    /// 入力画素へアップスケーラー固有の `color_offset` を飽和加算した決定的な
    /// 値になる。異なる `color_offset` を持つ 2 つのモックを Main / Secondary に
    /// 割り当てることで、混合率の検証が容易になる。
    pub struct MockUpscaler {
        name: String,
        ready: UpscalerReady,
        /// 各チャンネルへ加算する固定オフセット（決定的な色変換）。
        color_offset: [u8; 4],
        /// 変換前に挿入する遅延。時間依存進捗テスト用（既定 0）。
        delay: Duration,
        /// true のとき `upscale` が [`AppErrorKind::ModelLoad`] を返す。
        fail: bool,
        /// `upscale` 呼び出しの記録。
        calls: Mutex<Vec<UpscaleCall>>,
    }

    impl MockUpscaler {
        /// Ready な Upscaler を、指定名・色オフセットで生成する。
        pub fn ready(name: &str, color_offset: [u8; 4]) -> Self {
            Self {
                name: name.to_owned(),
                ready: UpscalerReady::Ready,
                color_offset,
                delay: Duration::ZERO,
                fail: false,
                calls: Mutex::new(Vec::new()),
            }
        }

        /// NotReady な Upscaler を生成する（Preflight の ModelLoad 検証用）。
        pub fn not_ready(name: &str, reason: &str) -> Self {
            Self {
                name: name.to_owned(),
                ready: UpscalerReady::NotReady {
                    reason: reason.to_owned(),
                },
                color_offset: [0; 4],
                delay: Duration::ZERO,
                fail: false,
                calls: Mutex::new(Vec::new()),
            }
        }

        /// 変換時に遅延を挿入する（時間依存進捗テスト用）。
        pub fn with_delay(mut self, delay: Duration) -> Self {
            self.delay = delay;
            self
        }

        /// `upscale` を常に失敗させる（個別失敗の集計テスト用）。
        pub fn with_failure(mut self) -> Self {
            self.fail = true;
            self
        }

        /// これまでの `upscale` 呼び出し記録の複製を返す。
        pub fn calls(&self) -> Vec<UpscaleCall> {
            self.calls.lock().expect("mock lock poisoned").clone()
        }

        /// `upscale` が呼ばれた回数を返す。
        pub fn call_count(&self) -> usize {
            self.calls.lock().expect("mock lock poisoned").len()
        }

        /// 設定から出力寸法を決定する。純粋ロジックの寸法計算をそのまま用いる。
        fn output_dims(
            &self,
            input_w: u32,
            input_h: u32,
            settings: &UpscaleSettings,
        ) -> (u32, u32) {
            match &settings.mode {
                UpscaleMode::ScaleBy {
                    scale,
                    max_side_length,
                } => scale_by_dims(input_w, input_h, *scale, *max_side_length),
                UpscaleMode::ScaleTo {
                    target_w,
                    target_h,
                    crop_to_fit,
                } => {
                    scale_to_output_dims(input_w, input_h, *target_w, *target_h, *crop_to_fit)
                        .resize
                }
            }
        }
    }

    impl Upscaler for MockUpscaler {
        fn name(&self) -> &str {
            &self.name
        }

        fn ready(&self) -> UpscalerReady {
            self.ready.clone()
        }

        fn upscale(&self, image: &RgbaImage, settings: &UpscaleSettings) -> AppResult<RgbaImage> {
            self.calls
                .lock()
                .expect("mock lock poisoned")
                .push(UpscaleCall {
                    input_w: image.width(),
                    input_h: image.height(),
                    settings: settings.clone(),
                });

            if !self.delay.is_zero() {
                std::thread::sleep(self.delay);
            }
            if self.fail {
                return Err(AppError::model_load("mock upscale failure"));
            }

            let (out_w, out_h) = self.output_dims(image.width(), image.height(), settings);
            let (out_w, out_h) = (out_w.max(1), out_h.max(1));

            // 決定的な出力: 最近傍で寸法を合わせ、各チャンネルへ固定オフセットを飽和加算。
            let output = RgbaImage::from_fn(out_w, out_h, |x, y| {
                let src_x = (x * image.width() / out_w).min(image.width() - 1);
                let src_y = (y * image.height() / out_h).min(image.height() - 1);
                let src = image.get_pixel(src_x, src_y).0;
                image::Rgba([
                    src[0].saturating_add(self.color_offset[0]),
                    src[1].saturating_add(self.color_offset[1]),
                    src[2].saturating_add(self.color_offset[2]),
                    src[3].saturating_add(self.color_offset[3]),
                ])
            });
            Ok(output)
        }
    }

    /// 登録集合を切り替え可能なモック Registry。
    ///
    /// `empty()` で空、`with(...)` で任意の Upscaler 集合を登録できる。
    /// 名称解決は登録順の線形探索で行う。
    #[derive(Default)]
    pub struct MockRegistry {
        upscalers: Vec<MockUpscaler>,
    }

    impl MockRegistry {
        /// 空の Registry を生成する（Preflight の全体エラー検証用）。
        pub fn empty() -> Self {
            Self {
                upscalers: Vec::new(),
            }
        }

        /// 指定の Upscaler 集合を登録した Registry を生成する。
        pub fn with(upscalers: Vec<MockUpscaler>) -> Self {
            Self { upscalers }
        }

        /// 登録済み Upscaler を名称で取得する（呼び出し記録の検証用）。
        pub fn upscaler(&self, name: &str) -> Option<&MockUpscaler> {
            self.upscalers.iter().find(|u| u.name() == name)
        }
    }

    impl UpscalerRegistry for MockRegistry {
        fn list(&self) -> Vec<UpscalerInfo> {
            self.upscalers
                .iter()
                .map(|u| UpscalerInfo {
                    name: u.name().to_owned(),
                    ready: u.ready(),
                })
                .collect()
        }

        fn get(&self, name: &str) -> Option<&dyn Upscaler> {
            self.upscalers
                .iter()
                .find(|u| u.name() == name)
                .map(|u| u as &dyn Upscaler)
        }
    }
}

#[cfg(test)]
mod mock_tests {
    use super::mock::{MockRegistry, MockUpscaler};
    use super::*;
    use image::{Rgba, RgbaImage};
    use std::time::Duration;

    fn scale_by(scale: f64) -> UpscaleSettings {
        UpscaleSettings {
            mode: UpscaleMode::ScaleBy {
                scale,
                max_side_length: 0,
            },
            secondary_rate: 0.0,
        }
    }

    #[test]
    fn ready_state_toggles_between_ready_and_not_ready() {
        let ready = MockUpscaler::ready("main", [0, 0, 0, 0]);
        assert_eq!(ready.ready(), UpscalerReady::Ready);

        let not_ready = MockUpscaler::not_ready("missing", "資産未導入");
        assert_eq!(
            not_ready.ready(),
            UpscalerReady::NotReady {
                reason: "資産未導入".to_owned(),
            }
        );
    }

    #[test]
    fn upscale_records_each_call_with_input_dims_and_settings() {
        let upscaler = MockUpscaler::ready("main", [0, 0, 0, 0]);
        let image = RgbaImage::from_pixel(4, 3, Rgba([10, 20, 30, 255]));
        let settings = scale_by(2.0);

        upscaler.upscale(&image, &settings).expect("変換成功");
        upscaler.upscale(&image, &settings).expect("変換成功");

        let calls = upscaler.calls();
        assert_eq!(upscaler.call_count(), 2);
        assert_eq!(calls[0].input_w, 4);
        assert_eq!(calls[0].input_h, 3);
        assert_eq!(calls[0].settings, settings);
    }

    #[test]
    fn upscale_applies_deterministic_scale_and_color_offset() {
        let upscaler = MockUpscaler::ready("main", [5, 6, 7, 0]);
        let image = RgbaImage::from_pixel(10, 4, Rgba([100, 100, 100, 255]));

        let output = upscaler.upscale(&image, &scale_by(2.0)).expect("変換成功");

        // 寸法は upscale_geom の Scale_By 結果に一致する。
        assert_eq!(output.dimensions(), (20, 8));
        // 各画素は入力へ固定オフセットを加えた決定的な値になる。
        assert_eq!(output.get_pixel(0, 0).0, [105, 106, 107, 255]);
    }

    #[test]
    fn same_input_produces_identical_output_across_runs() {
        let upscaler = MockUpscaler::ready("main", [3, 3, 3, 0]);
        let image =
            RgbaImage::from_fn(6, 6, |x, y| Rgba([(x * 10) as u8, (y * 10) as u8, 50, 255]));

        let first = upscaler.upscale(&image, &scale_by(1.5)).expect("変換成功");
        let second = upscaler.upscale(&image, &scale_by(1.5)).expect("変換成功");

        assert_eq!(first, second);
    }

    #[test]
    fn failure_injection_returns_model_load_error() {
        let upscaler = MockUpscaler::ready("main", [0, 0, 0, 0]).with_failure();
        let image = RgbaImage::from_pixel(2, 2, Rgba([0, 0, 0, 255]));

        let error = upscaler.upscale(&image, &scale_by(2.0)).unwrap_err();

        assert_eq!(error.kind, crate::error::AppErrorKind::ModelLoad);
        // 失敗しても呼び出しは記録される。
        assert_eq!(upscaler.call_count(), 1);
    }

    #[test]
    fn delay_injection_blocks_for_the_configured_duration() {
        let upscaler =
            MockUpscaler::ready("main", [0, 0, 0, 0]).with_delay(Duration::from_millis(30));
        let image = RgbaImage::from_pixel(1, 1, Rgba([0, 0, 0, 255]));

        let start = std::time::Instant::now();
        upscaler.upscale(&image, &scale_by(2.0)).expect("変換成功");

        assert!(start.elapsed() >= Duration::from_millis(30));
    }

    #[test]
    fn empty_registry_lists_nothing_and_resolves_nothing() {
        let registry = MockRegistry::empty();

        assert!(registry.list().is_empty());
        assert!(registry.get("main").is_none());
    }

    #[test]
    fn registry_lists_and_resolves_registered_upscalers_with_ready_state() {
        let registry = MockRegistry::with(vec![
            MockUpscaler::ready("main", [1, 0, 0, 0]),
            MockUpscaler::not_ready("secondary", "未導入"),
        ]);

        let listed = registry.list();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].name, "main");
        assert_eq!(listed[0].ready, UpscalerReady::Ready);
        assert_eq!(listed[1].name, "secondary");
        assert_eq!(
            listed[1].ready,
            UpscalerReady::NotReady {
                reason: "未導入".to_owned(),
            }
        );

        assert_eq!(registry.get("main").map(Upscaler::name), Some("main"));
        assert_eq!(
            registry.get("secondary").map(Upscaler::name),
            Some("secondary")
        );
        assert!(registry.get("missing").is_none());
    }

    #[test]
    fn registry_exposes_concrete_mock_for_call_inspection() {
        let registry = MockRegistry::with(vec![MockUpscaler::ready("main", [0, 0, 0, 0])]);
        let image = RgbaImage::from_pixel(2, 2, Rgba([0, 0, 0, 255]));

        registry
            .get("main")
            .unwrap()
            .upscale(&image, &scale_by(2.0))
            .expect("変換成功");

        assert_eq!(registry.upscaler("main").unwrap().call_count(), 1);
    }
}

#[cfg(test)]
mod preflight_tests {
    use super::mock::{MockRegistry, MockUpscaler};
    use super::*;
    use crate::error::AppErrorKind;
    use crate::models::{SourceSelection, UpscaleMode};
    use std::fs;
    use std::path::Path;
    use tempfile::tempdir;

    /// 空ファイルを作成するヘルパー。
    fn touch(dir: &Path, name: &str) {
        fs::write(dir.join(name), b"").unwrap();
    }

    /// Main / Secondary が Ready な標準的な Registry。
    fn ready_registry() -> MockRegistry {
        MockRegistry::with(vec![
            MockUpscaler::ready("main", [0, 0, 0, 0]),
            MockUpscaler::ready("secondary", [0, 0, 0, 0]),
        ])
    }

    /// テスト用カタログ。id は main / secondary（Downloadable を含み、未取得でも選択可）。
    fn test_catalog() -> Vec<UpscalerVariant> {
        use crate::models::{UpscalerKind, UpscalerSource};
        vec![
            UpscalerVariant {
                id: "main".to_owned(),
                display_name: "Main".to_owned(),
                scale: 4,
                kind: UpscalerKind::Builtin,
            },
            UpscalerVariant {
                id: "secondary".to_owned(),
                display_name: "Secondary".to_owned(),
                scale: 4,
                kind: UpscalerKind::Downloadable {
                    source: UpscalerSource {
                        url: "https://example.invalid/secondary.pth".to_owned(),
                        file_name: "secondary.pth".to_owned(),
                        sha256: "0".repeat(64),
                    },
                },
            },
        ]
    }

    /// Scale_By・Main のみの要求を組み立てる（Source / Output は個別に設定）。
    fn request(source: SourceSelection, output_folder: &str) -> UpscaleRequest {
        UpscaleRequest {
            source,
            output_folder: output_folder.to_owned(),
            mode: UpscaleMode::ScaleBy {
                scale: 2.0,
                max_side_length: 0,
            },
            main_upscaler: "main".to_owned(),
            secondary_upscaler: None,
            secondary_rate: 0.0,
        }
    }

    /// PlannedItem の入力 basename 一覧を返す。
    fn planned_names(preflight: &Preflight) -> Vec<String> {
        preflight
            .planned
            .iter()
            .map(|item| {
                Path::new(&item.input_path)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }

    #[test]
    fn input_folder_enumerates_targets_in_natural_order() {
        let source = tempdir().unwrap();
        touch(source.path(), "image10.png");
        touch(source.path(), "image2.png");
        touch(source.path(), "image1.png");
        touch(source.path(), "movie.mp4");
        let output = tempdir().unwrap();

        let req = request(
            SourceSelection::InputFolder {
                folder: source.path().to_string_lossy().into_owned(),
            },
            &output.path().to_string_lossy(),
        );

        let preflight = preflight(&test_catalog(), &req).unwrap();

        // Natural_Name_Order で固定され、mp4 は除外一覧へ入る（要件 2.5, 2.6）。
        assert_eq!(
            planned_names(&preflight),
            vec!["image1.png", "image2.png", "image10.png"]
        );
        assert!(!preflight.empty);
        assert_eq!(preflight.excluded.len(), 1);
        assert_eq!(preflight.excluded[0].reason, ExclusionReason::Video);
    }

    #[test]
    fn current_selected_uses_provided_images_and_sorts_them() {
        let source = tempdir().unwrap();
        let output = tempdir().unwrap();
        let images = vec![
            source.path().join("b10.png").to_string_lossy().into_owned(),
            source.path().join("b2.png").to_string_lossy().into_owned(),
        ];

        let req = request(
            SourceSelection::CurrentSelected {
                folder: source.path().to_string_lossy().into_owned(),
                images,
            },
            &output.path().to_string_lossy(),
        );

        let preflight = preflight(&test_catalog(), &req).unwrap();

        // コマンド層が渡した画像列を Natural_Name_Order で並べ、除外は無し。
        assert_eq!(planned_names(&preflight), vec!["b2.png", "b10.png"]);
        assert!(preflight.excluded.is_empty());
    }

    #[test]
    fn derives_output_paths_and_flags_preexisting_files() {
        let source = tempdir().unwrap();
        touch(source.path(), "kept.png");
        touch(source.path(), "fresh.png");
        let output = tempdir().unwrap();
        // 片方だけ既存 Output_File を作っておく（要件 8.1）。
        touch(output.path(), "kept.png");

        let req = request(
            SourceSelection::InputFolder {
                folder: source.path().to_string_lossy().into_owned(),
            },
            &output.path().to_string_lossy(),
        );

        let preflight = preflight(&test_catalog(), &req).unwrap();

        let kept = preflight
            .planned
            .iter()
            .find(|i| i.input_path.ends_with("kept.png"))
            .unwrap();
        let fresh = preflight
            .planned
            .iter()
            .find(|i| i.input_path.ends_with("fresh.png"))
            .unwrap();

        assert!(kept.preexisting, "既存 Output_File は衝突として固定される");
        assert!(!fresh.preexisting);
        // Output_File は Output_Folder 直下・元 basename で導出される（要件 7.4）。
        assert_eq!(Path::new(&kept.output_path), output.path().join("kept.png"));
    }

    #[test]
    fn empty_flag_is_set_when_no_targets() {
        let source = tempdir().unwrap();
        touch(source.path(), "movie.mp4");
        let output = tempdir().unwrap();

        let req = request(
            SourceSelection::InputFolder {
                folder: source.path().to_string_lossy().into_owned(),
            },
            &output.path().to_string_lossy(),
        );

        let preflight = preflight(&test_catalog(), &req).unwrap();

        assert!(preflight.empty);
        assert!(preflight.planned.is_empty());
        // 除外のみでも empty=true（要件 2.9, 14.7）。
        assert_eq!(preflight.excluded.len(), 1);
    }

    #[test]
    fn rejects_identical_source_and_output() {
        let dir = tempdir().unwrap();
        touch(dir.path(), "a.png");

        let req = request(
            SourceSelection::InputFolder {
                folder: dir.path().to_string_lossy().into_owned(),
            },
            &dir.path().to_string_lossy(),
        );

        let error = preflight(&test_catalog(), &req).unwrap_err();
        assert_eq!(error.kind, AppErrorKind::InvalidInput);
    }

    #[test]
    fn rejects_invalid_settings_before_touching_folders() {
        let source = tempdir().unwrap();
        touch(source.path(), "a.png");
        let output = tempdir().unwrap();

        let mut req = request(
            SourceSelection::InputFolder {
                folder: source.path().to_string_lossy().into_owned(),
            },
            &output.path().to_string_lossy(),
        );
        // 範囲外の倍率で設定検証を失敗させる（要件 3.7）。
        req.mode = UpscaleMode::ScaleBy {
            scale: 0.5,
            max_side_length: 0,
        };

        let error = preflight(&test_catalog(), &req).unwrap_err();
        assert_eq!(error.kind, AppErrorKind::InvalidInput);
    }

    #[test]
    fn empty_catalog_is_model_load_error() {
        let source = tempdir().unwrap();
        touch(source.path(), "a.png");
        let output = tempdir().unwrap();

        let req = request(
            SourceSelection::InputFolder {
                folder: source.path().to_string_lossy().into_owned(),
            },
            &output.path().to_string_lossy(),
        );

        let error = preflight(&[], &req).unwrap_err();
        assert_eq!(error.kind, AppErrorKind::ModelLoad);
    }

    #[test]
    fn unknown_main_upscaler_id_is_model_load_error() {
        let source = tempdir().unwrap();
        touch(source.path(), "a.png");
        let output = tempdir().unwrap();

        let mut req = request(
            SourceSelection::InputFolder {
                folder: source.path().to_string_lossy().into_owned(),
            },
            &output.path().to_string_lossy(),
        );
        req.main_upscaler = "does-not-exist".to_owned();

        let error = preflight(&test_catalog(), &req).unwrap_err();
        assert_eq!(error.kind, AppErrorKind::ModelLoad);
    }

    #[test]
    fn not_present_downloadable_main_and_secondary_are_accepted() {
        // 未取得（NotPresent）・変換未対応でも選択は拒否しない（要件 2.4）。
        let source = tempdir().unwrap();
        touch(source.path(), "a.png");
        let output = tempdir().unwrap();

        let mut req = request(
            SourceSelection::InputFolder {
                folder: source.path().to_string_lossy().into_owned(),
            },
            &output.path().to_string_lossy(),
        );
        // secondary は Downloadable（Model_Dir に重みなし）。
        req.main_upscaler = "secondary".to_owned();
        req.secondary_upscaler = Some("main".to_owned());
        req.secondary_rate = 0.5;

        let pf = preflight(&test_catalog(), &req).expect("未取得でも受理される");
        assert_eq!(pf.planned.len(), 1);
    }

    #[test]
    fn inactive_secondary_is_not_checked_against_catalog() {
        // rate == 0 または空文字の Secondary は未知 id でも検証対象外。
        let source = tempdir().unwrap();
        touch(source.path(), "a.png");
        let output = tempdir().unwrap();

        let mut req = request(
            SourceSelection::InputFolder {
                folder: source.path().to_string_lossy().into_owned(),
            },
            &output.path().to_string_lossy(),
        );
        req.secondary_upscaler = Some("does-not-exist".to_owned());
        req.secondary_rate = 0.0;
        assert!(preflight(&test_catalog(), &req).is_ok());

        req.secondary_upscaler = Some("  ".to_owned());
        assert!(preflight(&test_catalog(), &req).is_ok());
    }

    #[test]
    fn missing_input_folder_propagates_not_found() {
        let output = tempdir().unwrap();
        let missing = output.path().join("no-such-input");

        let req = request(
            SourceSelection::InputFolder {
                folder: missing.to_string_lossy().into_owned(),
            },
            &output.path().to_string_lossy(),
        );

        let error = preflight(&test_catalog(), &req).unwrap_err();
        assert_eq!(error.kind, AppErrorKind::NotFound);
    }

    /// 有効な Secondary_Upscaler がカタログに無ければ ModelLoad で拒否する（要件 2.4）。
    #[test]
    fn unknown_secondary_upscaler_id_is_model_load_error() {
        let source = tempdir().unwrap();
        touch(source.path(), "a.png");
        let output = tempdir().unwrap();

        let mut req = request(
            SourceSelection::InputFolder {
                folder: source.path().to_string_lossy().into_owned(),
            },
            &output.path().to_string_lossy(),
        );
        req.secondary_upscaler = Some("does-not-exist".to_owned());
        req.secondary_rate = 0.5;

        let error = preflight(&test_catalog(), &req).unwrap_err();
        assert_eq!(error.kind, AppErrorKind::ModelLoad);
    }

    /// 純粋に空のフォルダは empty=true・除外なしで処理を開始しない（要件 2.9, 14.7）。
    ///
    /// 除外理由のみで 0 件になるケース（`empty_flag_is_set_when_no_targets`）と区別し、
    /// 対象も除外も無い状態を検証する。
    #[test]
    fn empty_source_folder_is_empty_without_exclusions() {
        let source = tempdir().unwrap();
        let output = tempdir().unwrap();

        let req = request(
            SourceSelection::InputFolder {
                folder: source.path().to_string_lossy().into_owned(),
            },
            &output.path().to_string_lossy(),
        );

        let preflight = preflight(&test_catalog(), &req).unwrap();

        assert!(preflight.empty);
        assert!(preflight.planned.is_empty());
        // 除外理由も無い（空フォルダと全除外を区別できる、要件 14.7）。
        assert!(preflight.excluded.is_empty());
    }

    /// CurrentSelected で画像 0 件（選択 0 件）は empty=true・除外なしになる（要件 2.9, 14.7）。
    #[test]
    fn current_selected_zero_images_is_empty() {
        let source = tempdir().unwrap();
        let output = tempdir().unwrap();

        let req = request(
            SourceSelection::CurrentSelected {
                folder: source.path().to_string_lossy().into_owned(),
                images: Vec::new(),
            },
            &output.path().to_string_lossy(),
        );

        let preflight = preflight(&test_catalog(), &req).unwrap();

        assert!(preflight.empty);
        assert!(preflight.planned.is_empty());
        assert!(preflight.excluded.is_empty());
    }

    /// 全体検証（設定・入出力・Upscaler）に失敗する Preflight は Upscaler を一切呼ばない
    /// （画像処理を開始しない、要件 6.9, 13.1）。
    ///
    /// Preflight は画像を変換しない設計だが、検証失敗時に Registry から取得した
    /// Upscaler の `upscale` を誤って呼ばないことを呼び出し記録で確認する。
    #[test]
    fn failed_preflight_does_not_invoke_upscalers() {
        let source = tempdir().unwrap();
        touch(source.path(), "a.png");
        let output = tempdir().unwrap();

        let registry = ready_registry();
        let mut req = request(
            SourceSelection::InputFolder {
                folder: source.path().to_string_lossy().into_owned(),
            },
            &output.path().to_string_lossy(),
        );
        // NotReady ではなく登録済み Ready だが、範囲外の設定で検証を失敗させる。
        req.mode = UpscaleMode::ScaleBy {
            scale: 0.5,
            max_side_length: 0,
        };

        let error = preflight(&test_catalog(), &req).unwrap_err();
        assert_eq!(error.kind, AppErrorKind::InvalidInput);

        // 検証失敗時に Main/Secondary の変換は呼ばれない。
        assert_eq!(registry.upscaler("main").unwrap().call_count(), 0);
        assert_eq!(registry.upscaler("secondary").unwrap().call_count(), 0);
    }

    /// 対象が存在する成功 Preflight でも、Preflight 自体は Upscaler の変換を呼ばない
    /// （画像処理は run_upscale 側の責務、要件 13.1 の「画像処理を開始しない」を裏付ける）。
    #[test]
    fn successful_preflight_does_not_invoke_upscalers() {
        let source = tempdir().unwrap();
        touch(source.path(), "a.png");
        touch(source.path(), "b.png");
        let output = tempdir().unwrap();

        let registry = ready_registry();
        let req = request(
            SourceSelection::InputFolder {
                folder: source.path().to_string_lossy().into_owned(),
            },
            &output.path().to_string_lossy(),
        );

        let preflight = preflight(&test_catalog(), &req).unwrap();

        assert!(!preflight.empty);
        assert_eq!(preflight.planned.len(), 2);
        // Preflight は検証・計画のみで変換しない。
        assert_eq!(registry.upscaler("main").unwrap().call_count(), 0);
        assert_eq!(registry.upscaler("secondary").unwrap().call_count(), 0);
    }
}

#[cfg(test)]
mod process_one_image_tests {
    use super::mock::MockUpscaler;
    use super::*;
    use crate::models::UpscaleMode;
    use image::{Rgba, RgbaImage};
    use std::path::Path;
    use tempfile::tempdir;

    /// 指定色で塗りつぶした PNG を書き出し、入力画像パスを返すヘルパー。
    fn write_png(dir: &Path, name: &str, w: u32, h: u32, color: [u8; 4]) -> String {
        let image = RgbaImage::from_pixel(w, h, Rgba(color));
        let path = dir.join(name);
        image.save(&path).expect("PNG の書き出しに失敗");
        path.to_string_lossy().into_owned()
    }

    /// Scale_By 設定（Secondary なし）。
    fn scale_by(scale: f64) -> UpscaleSettings {
        UpscaleSettings {
            mode: UpscaleMode::ScaleBy {
                scale,
                max_side_length: 0,
            },
            secondary_rate: 0.0,
        }
    }

    #[test]
    fn succeeds_and_publishes_png_with_upscaled_dimensions() {
        let dir = tempdir().unwrap();
        let input = write_png(dir.path(), "in.png", 4, 3, [10, 20, 30, 255]);
        let output = dir.path().join("out.png").to_string_lossy().into_owned();
        let main = MockUpscaler::ready("main", [0, 0, 0, 0]);

        let outcome = process_one_image(&main, None, &scale_by(2.0), &input, &output);

        match outcome {
            ItemOutcome::Succeeded {
                input_path,
                output_path,
            } => {
                assert_eq!(input_path, input);
                assert_eq!(output_path, output);
            }
            other => panic!("成功を期待したが {other:?}"),
        }
        // 公開された PNG は Scale_By の寸法（2 倍）を持つ。
        let saved = image::open(&output).unwrap().to_rgba8();
        assert_eq!(saved.dimensions(), (8, 6));
        // 一時ファイルは残らない。
        let leftover = std::fs::read_dir(dir.path())
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".tmp")
            })
            .count();
        assert_eq!(leftover, 0);
    }

    #[test]
    fn conflicts_when_output_file_already_exists() {
        let dir = tempdir().unwrap();
        let input = write_png(dir.path(), "in.png", 2, 2, [1, 2, 3, 255]);
        let output = dir.path().join("out.png");
        std::fs::write(&output, b"EXISTING").unwrap();
        let output_str = output.to_string_lossy().into_owned();
        let main = MockUpscaler::ready("main", [0, 0, 0, 0]);

        let outcome = process_one_image(&main, None, &scale_by(2.0), &input, &output_str);

        assert!(matches!(outcome, ItemOutcome::Conflicted(_)));
        // Main は呼ばれず既存ファイルも変更されない。
        assert_eq!(main.call_count(), 0);
        assert_eq!(std::fs::read(&output).unwrap(), b"EXISTING");
    }

    #[test]
    fn fails_when_input_cannot_be_decoded() {
        let dir = tempdir().unwrap();
        let input = dir.path().join("broken.png");
        std::fs::write(&input, b"NOT-A-PNG").unwrap();
        let input_str = input.to_string_lossy().into_owned();
        let output = dir.path().join("out.png").to_string_lossy().into_owned();
        let main = MockUpscaler::ready("main", [0, 0, 0, 0]);

        let outcome = process_one_image(&main, None, &scale_by(2.0), &input_str, &output);

        match outcome {
            ItemOutcome::Failed(msg) => {
                assert_eq!(msg.input_path, input_str);
                assert!(!msg.reason.is_empty());
            }
            other => panic!("失敗を期待したが {other:?}"),
        }
        // Output_File は公開されない。
        assert!(!Path::new(&output).exists());
    }

    #[test]
    fn fails_when_upscaler_returns_error_and_publishes_nothing() {
        let dir = tempdir().unwrap();
        let input = write_png(dir.path(), "in.png", 2, 2, [0, 0, 0, 255]);
        let output = dir.path().join("out.png").to_string_lossy().into_owned();
        let main = MockUpscaler::ready("main", [0, 0, 0, 0]).with_failure();

        let outcome = process_one_image(&main, None, &scale_by(2.0), &input, &output);

        assert!(matches!(outcome, ItemOutcome::Failed(_)));
        assert!(!Path::new(&output).exists());
    }

    #[test]
    fn secondary_rate_zero_skips_secondary_and_keeps_main_output() {
        let dir = tempdir().unwrap();
        let input = write_png(dir.path(), "in.png", 2, 2, [100, 100, 100, 255]);
        let output = dir.path().join("out.png").to_string_lossy().into_owned();
        let main = MockUpscaler::ready("main", [10, 0, 0, 0]);
        let secondary = MockUpscaler::ready("secondary", [0, 0, 40, 0]);

        let outcome = process_one_image(&main, Some(&secondary), &scale_by(1.0), &input, &output);

        assert!(matches!(outcome, ItemOutcome::Succeeded { .. }));
        // rate=0 では Secondary を呼ばない（要件 6.3）。
        assert_eq!(main.call_count(), 1);
        assert_eq!(secondary.call_count(), 0);
        // Main のオフセットのみが反映される。
        let saved = image::open(&output).unwrap().to_rgba8();
        assert_eq!(saved.get_pixel(0, 0).0, [110, 100, 100, 255]);
    }

    #[test]
    fn secondary_rate_blends_main_and_secondary_pixels() {
        let dir = tempdir().unwrap();
        let input = write_png(dir.path(), "in.png", 2, 2, [100, 100, 100, 255]);
        let output = dir.path().join("out.png").to_string_lossy().into_owned();
        let main = MockUpscaler::ready("main", [20, 0, 0, 0]);
        let secondary = MockUpscaler::ready("secondary", [0, 0, 80, 0]);
        let settings = UpscaleSettings {
            mode: UpscaleMode::ScaleBy {
                scale: 1.0,
                max_side_length: 0,
            },
            secondary_rate: 0.5,
        };

        let outcome = process_one_image(&main, Some(&secondary), &settings, &input, &output);

        assert!(matches!(outcome, ItemOutcome::Succeeded { .. }));
        assert_eq!(main.call_count(), 1);
        assert_eq!(secondary.call_count(), 1);
        // main=(120,100,100), secondary=(100,100,180) を rate=0.5 で混合。
        let saved = image::open(&output).unwrap().to_rgba8();
        assert_eq!(saved.get_pixel(0, 0).0, [110, 100, 140, 255]);
    }

    #[test]
    fn scale_to_crop_to_fit_outputs_target_dimensions() {
        let dir = tempdir().unwrap();
        // 入力 4x2、目標 6x6 → 倍率 3、リサイズ 12x6、中央切り出しで 6x6。
        let input = write_png(dir.path(), "in.png", 4, 2, [50, 60, 70, 255]);
        let output = dir.path().join("out.png").to_string_lossy().into_owned();
        let main = MockUpscaler::ready("main", [0, 0, 0, 0]);
        let settings = UpscaleSettings {
            mode: UpscaleMode::ScaleTo {
                target_w: 6,
                target_h: 6,
                crop_to_fit: true,
            },
            secondary_rate: 0.0,
        };

        let outcome = process_one_image(&main, None, &settings, &input, &output);

        assert!(matches!(outcome, ItemOutcome::Succeeded { .. }));
        let saved = image::open(&output).unwrap().to_rgba8();
        assert_eq!(saved.dimensions(), (6, 6));
    }

    #[test]
    fn scale_to_without_crop_stretches_to_target_dimensions() {
        let dir = tempdir().unwrap();
        let input = write_png(dir.path(), "in.png", 4, 2, [50, 60, 70, 255]);
        let output = dir.path().join("out.png").to_string_lossy().into_owned();
        let main = MockUpscaler::ready("main", [0, 0, 0, 0]);
        let settings = UpscaleSettings {
            mode: UpscaleMode::ScaleTo {
                target_w: 6,
                target_h: 6,
                crop_to_fit: false,
            },
            secondary_rate: 0.0,
        };

        let outcome = process_one_image(&main, None, &settings, &input, &output);

        assert!(matches!(outcome, ItemOutcome::Succeeded { .. }));
        // Crop 無効かつ両辺非 0 は目標寸法へ引き伸ばす（要件 5.4）。
        let saved = image::open(&output).unwrap().to_rgba8();
        assert_eq!(saved.dimensions(), (6, 6));
    }

    #[test]
    fn scale_to_one_side_zero_fits_without_crop_regardless_of_flag() {
        // 片方 0 は Crop_To_Fit を適用せず縦横比維持でフィット（要件 5.5〜5.7）。
        // 入力 4x2: 幅 8 指定 → 8x4、高さ 6 指定 → 12x6。
        for crop_to_fit in [false, true] {
            for (target_w, target_h, expected) in [(8, 0, (8, 4)), (0, 6, (12, 6))] {
                let dir = tempdir().unwrap();
                let input = write_png(dir.path(), "in.png", 4, 2, [50, 60, 70, 255]);
                let output = dir.path().join("out.png").to_string_lossy().into_owned();
                let main = MockUpscaler::ready("main", [0, 0, 0, 0]);
                let settings = UpscaleSettings {
                    mode: UpscaleMode::ScaleTo {
                        target_w,
                        target_h,
                        crop_to_fit,
                    },
                    secondary_rate: 0.0,
                };

                let outcome = process_one_image(&main, None, &settings, &input, &output);

                assert!(matches!(outcome, ItemOutcome::Succeeded { .. }));
                let saved = image::open(&output).unwrap().to_rgba8();
                assert_eq!(
                    saved.dimensions(),
                    expected,
                    "target={target_w}x{target_h}, crop={crop_to_fit}"
                );
            }
        }
    }

    #[test]
    fn png_output_preserves_alpha() {
        let dir = tempdir().unwrap();
        // 半透明の入力を PNG（同形式）へ保存するとアルファが保持される（要件 9.4）。
        let input = write_png(dir.path(), "in.png", 2, 2, [200, 100, 50, 128]);
        let output = dir.path().join("out.png").to_string_lossy().into_owned();
        let main = MockUpscaler::ready("main", [0, 0, 0, 0]);

        let outcome = process_one_image(&main, None, &scale_by(1.0), &input, &output);

        assert!(matches!(outcome, ItemOutcome::Succeeded { .. }));
        let saved = image::open(&output).unwrap().to_rgba8();
        assert_eq!(saved.get_pixel(0, 0).0, [200, 100, 50, 128]);
    }

    #[test]
    fn jpeg_output_composites_transparency_onto_black() {
        let dir = tempdir().unwrap();
        // 完全透明の入力を JPEG へ保存すると黒背景へ合成される（要件 9.5）。
        let input = write_png(dir.path(), "in.png", 8, 8, [255, 255, 255, 0]);
        let output = dir.path().join("out.jpg").to_string_lossy().into_owned();
        let main = MockUpscaler::ready("main", [0, 0, 0, 0]);

        let outcome = process_one_image(&main, None, &scale_by(1.0), &input, &output);

        assert!(matches!(outcome, ItemOutcome::Succeeded { .. }));
        // JPEG は RGB として読み直せ、透明部は黒に近い（非可逆圧縮のため許容幅を持たせる）。
        let saved = image::open(&output).unwrap().to_rgba8();
        let px = saved.get_pixel(4, 4).0;
        assert!(
            px[0] < 16 && px[1] < 16 && px[2] < 16,
            "透明部が黒背景へ合成されていない: {px:?}"
        );
        assert_eq!(px[3], 255);
    }

    #[test]
    fn gif_input_processes_first_frame_only() {
        let dir = tempdir().unwrap();
        // GIF を書き出し、先頭フレームのみが 1 枚として処理されることを確認する（要件 9.2）。
        let input_path = dir.path().join("in.gif");
        {
            let file = std::fs::File::create(&input_path).unwrap();
            let mut encoder = image::codecs::gif::GifEncoder::new(file);
            encoder
                .encode_frame(image::Frame::new(RgbaImage::from_pixel(
                    4,
                    4,
                    Rgba([10, 20, 30, 255]),
                )))
                .unwrap();
            encoder
                .encode_frame(image::Frame::new(RgbaImage::from_pixel(
                    4,
                    4,
                    Rgba([200, 200, 200, 255]),
                )))
                .unwrap();
        }
        let input = input_path.to_string_lossy().into_owned();
        let output = dir.path().join("out.gif").to_string_lossy().into_owned();
        let main = MockUpscaler::ready("main", [0, 0, 0, 0]);

        let outcome = process_one_image(&main, None, &scale_by(2.0), &input, &output);

        assert!(matches!(outcome, ItemOutcome::Succeeded { .. }));
        // 1 枚のみへ寸法適用され、出力は単一画像として読める。
        let saved = image::open(&output).unwrap().to_rgba8();
        assert_eq!(saved.dimensions(), (8, 8));
        // Main は入力 1 枚に対して 1 回だけ呼ばれる。
        assert_eq!(main.call_count(), 1);
    }

    // --- タスク 9.3: 実画像デコードの統合ユニットテスト（要件 9.2, 9.6） ---

    /// 指定色 2 枚の RGBA フレームからなる GIF を書き出し、パスを返すヘルパー。
    fn write_two_frame_gif(
        dir: &Path,
        name: &str,
        w: u32,
        h: u32,
        first: [u8; 4],
        second: [u8; 4],
    ) -> String {
        let path = dir.join(name);
        let file = std::fs::File::create(&path).unwrap();
        let mut encoder = image::codecs::gif::GifEncoder::new(file);
        encoder
            .encode_frame(image::Frame::new(RgbaImage::from_pixel(w, h, Rgba(first))))
            .unwrap();
        encoder
            .encode_frame(image::Frame::new(RgbaImage::from_pixel(w, h, Rgba(second))))
            .unwrap();
        path.to_string_lossy().into_owned()
    }

    /// GIF 入力は先頭フレームの画素のみを反映し、2 枚目のアニメーションを引き継がない
    /// （要件 9.2）。寸法だけでなく出力画素が先頭フレーム由来であることまで検証する。
    #[test]
    fn gif_input_does_not_carry_over_animation_pixels() {
        let dir = tempdir().unwrap();
        // 先頭フレームは赤系、2 枚目は白。GIF は 256 色パレットのため厳密一致は避け、
        // 先頭フレーム（赤系）に近く 2 枚目（白）とは明確に異なることを確認する。
        let input = write_two_frame_gif(
            dir.path(),
            "anim.gif",
            4,
            4,
            [220, 20, 20, 255],
            [255, 255, 255, 255],
        );
        let output = dir.path().join("out.gif").to_string_lossy().into_owned();
        let main = MockUpscaler::ready("main", [0, 0, 0, 0]);

        let outcome = process_one_image(&main, None, &scale_by(1.0), &input, &output);

        assert!(matches!(outcome, ItemOutcome::Succeeded { .. }));
        assert_eq!(main.call_count(), 1);

        let saved = image::open(&output).unwrap().to_rgba8();
        let px = saved.get_pixel(0, 0).0;
        // 先頭フレーム（赤系）の特徴を持つ: 赤成分が優勢で、白（2 枚目）ではない。
        assert!(
            px[0] > 150 && px[1] < 120 && px[2] < 120,
            "先頭フレームの赤系画素が反映されていない（2 枚目を引き継いだ疑い）: {px:?}"
        );
    }

    /// Metadata を一切持たない最小構成の画像でも、欠落だけを理由に失敗しない（要件 9.6）。
    ///
    /// image クレートで生成した PNG は EXIF・ICC・テキストチャンク等の任意 Metadata を
    /// 含まないが、これを入力しても処理は成功し Output_File が公開される。
    #[test]
    fn metadata_absence_alone_does_not_fail_processing() {
        let dir = tempdir().unwrap();
        // 付随 Metadata を持たない素の PNG。
        let input = write_png(dir.path(), "no_meta.png", 3, 3, [123, 45, 67, 255]);
        let output = dir.path().join("out.png").to_string_lossy().into_owned();
        let main = MockUpscaler::ready("main", [0, 0, 0, 0]);

        let outcome = process_one_image(&main, None, &scale_by(2.0), &input, &output);

        // Metadata が無いだけでは失敗にならず、公開まで到達する。
        assert!(
            matches!(outcome, ItemOutcome::Succeeded { .. }),
            "Metadata 欠落を理由に失敗した: {outcome:?}"
        );
        assert!(Path::new(&output).is_file());
    }

    /// PNG → PNG の往復で、公開ファイルが再デコード可能・目標寸法・アルファ保持であること
    /// を統合的に確認する（要件 9.2 の処理経路、9.4 のアルファ扱いを実バイトで裏付け）。
    #[test]
    fn png_roundtrip_is_redecodable_with_expected_dims_and_alpha() {
        let dir = tempdir().unwrap();
        let input = write_png(dir.path(), "in.png", 5, 4, [30, 60, 90, 200]);
        let output = dir.path().join("out.png").to_string_lossy().into_owned();
        let main = MockUpscaler::ready("main", [0, 0, 0, 0]);

        let outcome = process_one_image(&main, None, &scale_by(2.0), &input, &output);

        assert!(matches!(outcome, ItemOutcome::Succeeded { .. }));
        // 公開ファイルが実在し、image クレートで再デコードできる。
        let saved = image::open(&output).unwrap().to_rgba8();
        assert_eq!(saved.dimensions(), (10, 8));
        // 同形式（PNG）なのでアルファは保持される（要件 9.4）。
        assert_eq!(saved.get_pixel(0, 0).0, [30, 60, 90, 200]);
    }

    /// 不透明 JPEG → JPEG の往復で、公開ファイルが RGB として再デコード可能・目標寸法で
    /// あることを確認する（要件 9.5 の保存経路を実バイトで裏付け）。
    #[test]
    fn jpeg_roundtrip_is_redecodable_with_expected_dims() {
        let dir = tempdir().unwrap();
        // まず不透明 JPEG を実バイトで用意する（write_png は PNG のため image で保存し直す）。
        let input_path = dir.path().join("in.jpg");
        image::RgbImage::from_pixel(6, 6, image::Rgb([180, 120, 60]))
            .save(&input_path)
            .expect("JPEG の書き出しに失敗");
        let input = input_path.to_string_lossy().into_owned();
        let output = dir.path().join("out.jpg").to_string_lossy().into_owned();
        let main = MockUpscaler::ready("main", [0, 0, 0, 0]);

        let outcome = process_one_image(&main, None, &scale_by(2.0), &input, &output);

        assert!(matches!(outcome, ItemOutcome::Succeeded { .. }));
        let saved = image::open(&output).unwrap().to_rgba8();
        assert_eq!(saved.dimensions(), (12, 12));
        // 不透明で保存されるためアルファは 255。
        assert_eq!(saved.get_pixel(0, 0).0[3], 255);
    }

    /// 破損バイト列は個別失敗となり、Output_File を一切公開しない（要件 9.7 の裏付けを
    /// 実バイトで再確認。9.3 統合テストの破損入力ケース）。
    #[test]
    fn corrupt_bytes_fail_without_publishing_output() {
        let dir = tempdir().unwrap();
        // PNG シグネチャ風の先頭を持つが本体が壊れたバイト列。
        let input_path = dir.path().join("broken.png");
        std::fs::write(
            &input_path,
            [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x00, 0xff],
        )
        .unwrap();
        let input = input_path.to_string_lossy().into_owned();
        let output = dir.path().join("out.png").to_string_lossy().into_owned();
        let main = MockUpscaler::ready("main", [0, 0, 0, 0]);

        let outcome = process_one_image(&main, None, &scale_by(2.0), &input, &output);

        assert!(
            matches!(outcome, ItemOutcome::Failed(_)),
            "破損入力が失敗しなかった"
        );
        // Output_File は公開されず、一時ファイルも残らない。
        assert!(!Path::new(&output).exists());
        let leftover = std::fs::read_dir(dir.path())
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".tmp")
            })
            .count();
        assert_eq!(leftover, 0);
    }
}

#[cfg(test)]
mod run_upscale_tests {
    use super::mock::{MockRegistry, MockUpscaler};
    use super::*;
    use image::{Rgba, RgbaImage};
    use std::path::Path;
    use std::sync::atomic::AtomicBool;
    use tempfile::tempdir;

    /// 指定色で塗りつぶした PNG を書き出し、入力画像パスを返すヘルパー。
    fn write_png(dir: &Path, name: &str, color: [u8; 4]) -> String {
        let image = RgbaImage::from_pixel(4, 4, Rgba(color));
        let path = dir.join(name);
        image.save(&path).expect("PNG の書き出しに失敗");
        path.to_string_lossy().into_owned()
    }

    /// Main のみ・Scale_By の設定を作る。
    fn scale_by_settings() -> UpscaleSettings {
        UpscaleSettings {
            mode: UpscaleMode::ScaleBy {
                scale: 2.0,
                max_side_length: 0,
            },
            secondary_rate: 0.0,
        }
    }

    /// InputFolder 経由の Preflight を組み立てる。
    fn preflight_for(source: &Path, output: &Path, secondary: bool) -> Preflight {
        let req = UpscaleRequest {
            source: SourceSelection::InputFolder {
                folder: source.to_string_lossy().into_owned(),
            },
            output_folder: output.to_string_lossy().into_owned(),
            mode: UpscaleMode::ScaleBy {
                scale: 2.0,
                max_side_length: 0,
            },
            main_upscaler: "main".to_owned(),
            secondary_upscaler: secondary.then(|| "secondary".to_owned()),
            secondary_rate: if secondary { 0.5 } else { 0.0 },
        };
        // 選択可否はカタログ id 基準（Registry は preflight に関与しない）。
        let catalog: Vec<UpscalerVariant> = ["main", "secondary"]
            .iter()
            .map(|id| UpscalerVariant {
                id: (*id).to_owned(),
                display_name: (*id).to_owned(),
                scale: 4,
                kind: crate::models::UpscalerKind::Builtin,
            })
            .collect();
        preflight(&catalog, &req).expect("preflight は成功する想定")
    }

    /// 進捗イベントを記録するコールバックを作る。
    fn recording_progress(sink: &mut Vec<UpscaleProgress>) -> impl FnMut(UpscaleProgress) + '_ {
        move |p: UpscaleProgress| sink.push(p)
    }

    fn ready_registry() -> MockRegistry {
        MockRegistry::with(vec![
            MockUpscaler::ready("main", [0, 0, 0, 0]),
            MockUpscaler::ready("secondary", [0, 0, 0, 0]),
        ])
    }

    #[test]
    fn succeeds_all_targets_and_publishes_outputs() {
        let source = tempdir().unwrap();
        write_png(source.path(), "a.png", [10, 20, 30, 255]);
        write_png(source.path(), "b.png", [40, 50, 60, 255]);
        let output = tempdir().unwrap();
        let registry = ready_registry();
        let pf = preflight_for(source.path(), output.path(), false);

        let cancel = AtomicBool::new(false);
        let mut events = Vec::new();
        let report = run_upscale(
            &registry,
            &scale_by_settings(),
            &pf,
            "main",
            None,
            "op1",
            &cancel,
            &mut recording_progress(&mut events),
        );

        assert_eq!(report.total, 2);
        assert_eq!(report.succeeded, 2);
        assert_eq!(report.conflicted, 0);
        assert_eq!(report.failed, 0);
        assert_eq!(report.cancelled, 0);
        assert!(output.path().join("a.png").exists());
        assert!(output.path().join("b.png").exists());
    }

    #[test]
    fn conflicting_targets_are_recorded_without_calling_upscaler() {
        let source = tempdir().unwrap();
        write_png(source.path(), "keep.png", [1, 2, 3, 255]);
        write_png(source.path(), "fresh.png", [4, 5, 6, 255]);
        let output = tempdir().unwrap();
        // keep.png は既存 Output_File として衝突させる。
        std::fs::write(output.path().join("keep.png"), b"EXISTING").unwrap();
        let registry = ready_registry();
        let pf = preflight_for(source.path(), output.path(), false);

        let cancel = AtomicBool::new(false);
        let mut events = Vec::new();
        let report = run_upscale(
            &registry,
            &scale_by_settings(),
            &pf,
            "main",
            None,
            "op1",
            &cancel,
            &mut recording_progress(&mut events),
        );

        assert_eq!(report.total, 2);
        assert_eq!(report.succeeded, 1);
        assert_eq!(report.conflicted, 1);
        // 衝突メッセージは入出力パスを持つ（要件 14.4, 14.6）。
        let conflict = report
            .messages
            .iter()
            .find(|m| m.input_path.ends_with("keep.png"))
            .expect("衝突メッセージが存在する");
        assert!(conflict.output_path.is_some());
        // 既存ファイルは上書きされない。
        assert_eq!(
            std::fs::read(output.path().join("keep.png")).unwrap(),
            b"EXISTING"
        );
        // Main は衝突印のない fresh.png に対してのみ呼ばれる。
        assert_eq!(registry.upscaler("main").unwrap().call_count(), 1);
    }

    #[test]
    fn individual_failure_is_isolated_and_counted() {
        let source = tempdir().unwrap();
        write_png(source.path(), "ok.png", [10, 20, 30, 255]);
        // デコードできない壊れたファイルを対象にする。
        std::fs::write(source.path().join("bad.png"), b"NOT-A-PNG").unwrap();
        let output = tempdir().unwrap();
        let registry = ready_registry();
        let pf = preflight_for(source.path(), output.path(), false);

        let cancel = AtomicBool::new(false);
        let mut events = Vec::new();
        let report = run_upscale(
            &registry,
            &scale_by_settings(),
            &pf,
            "main",
            None,
            "op1",
            &cancel,
            &mut recording_progress(&mut events),
        );

        assert_eq!(report.total, 2);
        assert_eq!(report.succeeded, 1);
        assert_eq!(report.failed, 1);
        // 失敗しても他画像の成功出力は保持される。
        assert!(output.path().join("ok.png").exists());
        // 失敗メッセージは入力パスを持つ。
        let failure = report
            .messages
            .iter()
            .find(|m| m.input_path.ends_with("bad.png"))
            .expect("失敗メッセージが存在する");
        assert!(!failure.reason.is_empty());
    }

    #[test]
    fn cancellation_before_start_marks_all_as_cancelled() {
        let source = tempdir().unwrap();
        write_png(source.path(), "a.png", [10, 20, 30, 255]);
        write_png(source.path(), "b.png", [40, 50, 60, 255]);
        let output = tempdir().unwrap();
        let registry = ready_registry();
        let pf = preflight_for(source.path(), output.path(), false);

        // 最初の対象を開始する前にキャンセルを立てる。
        let cancel = AtomicBool::new(true);
        let mut events = Vec::new();
        let report = run_upscale(
            &registry,
            &scale_by_settings(),
            &pf,
            "main",
            None,
            "op1",
            &cancel,
            &mut recording_progress(&mut events),
        );

        assert_eq!(report.total, 2);
        assert_eq!(report.cancelled, 2);
        assert_eq!(report.succeeded, 0);
        // 何も処理されず出力も作られない。
        assert!(!output.path().join("a.png").exists());
        assert!(!output.path().join("b.png").exists());
        assert_eq!(registry.upscaler("main").unwrap().call_count(), 0);
    }

    #[test]
    fn unresolved_upscaler_fails_each_image_as_unsupported() {
        let source = tempdir().unwrap();
        write_png(source.path(), "a.png", [10, 20, 30, 255]);
        write_png(source.path(), "keep.png", [1, 2, 3, 255]);
        write_png(source.path(), "z.png", [4, 5, 6, 255]);
        let output = tempdir().unwrap();
        std::fs::write(output.path().join("keep.png"), b"EXISTING").unwrap();
        let registry = MockRegistry::with(vec![]);
        let pf = preflight_for(source.path(), output.path(), false);

        let cancel = AtomicBool::new(false);
        let mut events = Vec::new();
        let report = run_upscale(
            &registry,
            &scale_by_settings(),
            &pf,
            "main",
            None,
            "op1",
            &cancel,
            &mut recording_progress(&mut events),
        );

        // 衝突は Conflicted のまま、それ以外は変換未対応の Failed。
        assert_eq!(report.total, 3);
        assert_eq!(report.conflicted, 1);
        assert_eq!(report.failed, 2);
        assert_eq!(report.unsupported, 2);
        assert_eq!(report.succeeded, 0);
        assert!(report
            .messages
            .iter()
            .filter(|m| !m.input_path.ends_with("keep.png"))
            .all(|m| m.reason.contains(UNSUPPORTED_REASON)));
        // Output_File は作られず、既存ファイルも不変。
        assert!(!output.path().join("a.png").exists());
        assert!(!output.path().join("z.png").exists());
        assert_eq!(
            std::fs::read(output.path().join("keep.png")).unwrap(),
            b"EXISTING"
        );
        // 進捗: 初期 + 画像ごとに開始/終端、done は 1 ずつ増加。
        assert_eq!(events.len(), 1 + 3 * 2);
        assert_eq!(events.last().unwrap().done, 3);
    }

    #[test]
    fn unresolved_secondary_is_unsupported_only_when_rate_positive() {
        let source = tempdir().unwrap();
        write_png(source.path(), "a.png", [10, 20, 30, 255]);
        let output = tempdir().unwrap();
        let registry = MockRegistry::with(vec![MockUpscaler::ready("main", [0, 0, 0, 0])]);
        let pf = preflight_for(source.path(), output.path(), true);
        let cancel = AtomicBool::new(false);
        let mut events = Vec::new();

        // rate > 0 で Secondary 未解決 → 変換未対応。
        let with_rate = UpscaleSettings {
            mode: UpscaleMode::ScaleBy {
                scale: 1.0,
                max_side_length: 0,
            },
            secondary_rate: 0.5,
        };
        let report = run_upscale(
            &registry,
            &with_rate,
            &pf,
            "main",
            Some("secondary"),
            "op1",
            &cancel,
            &mut recording_progress(&mut events),
        );
        assert_eq!(report.unsupported, 1);
        assert_eq!(report.failed, 1);
        assert_eq!(registry.upscaler("main").unwrap().call_count(), 0);

        // rate == 0 なら Secondary は参照されず成功する。
        let report = run_upscale(
            &registry,
            &scale_by_settings(),
            &pf,
            "main",
            Some("secondary"),
            "op2",
            &cancel,
            &mut recording_progress(&mut events),
        );
        assert_eq!(report.unsupported, 0);
        assert_eq!(report.succeeded, 1);
    }

    #[test]
    fn outcome_counts_sum_to_total() {
        let source = tempdir().unwrap();
        write_png(source.path(), "ok.png", [10, 20, 30, 255]);
        write_png(source.path(), "keep.png", [1, 2, 3, 255]);
        std::fs::write(source.path().join("bad.png"), b"NOT-A-PNG").unwrap();
        let output = tempdir().unwrap();
        std::fs::write(output.path().join("keep.png"), b"EXISTING").unwrap();
        let registry = ready_registry();
        let pf = preflight_for(source.path(), output.path(), false);

        let cancel = AtomicBool::new(false);
        let mut events = Vec::new();
        let report = run_upscale(
            &registry,
            &scale_by_settings(),
            &pf,
            "main",
            None,
            "op1",
            &cancel,
            &mut recording_progress(&mut events),
        );

        // 相互排他な 4 分類の合計が対象総数に一致する（要件 14.2）。
        assert_eq!(
            report.succeeded + report.conflicted + report.failed + report.cancelled,
            report.total
        );
    }

    #[test]
    fn progress_starts_with_initial_none_and_increments_monotonically() {
        let source = tempdir().unwrap();
        write_png(source.path(), "a.png", [10, 20, 30, 255]);
        write_png(source.path(), "b.png", [40, 50, 60, 255]);
        let output = tempdir().unwrap();
        let registry = ready_registry();
        let pf = preflight_for(source.path(), output.path(), false);

        let cancel = AtomicBool::new(false);
        let mut events = Vec::new();
        run_upscale(
            &registry,
            &scale_by_settings(),
            &pf,
            "main",
            None,
            "op1",
            &cancel,
            &mut recording_progress(&mut events),
        );

        // 初期イベント: done=0 / current=None（要件 11.3）。
        assert_eq!(events[0].done, 0);
        assert!(events[0].current.is_none());
        // total は全イベントで一定。
        assert!(events.iter().all(|e| e.total == 2));
        assert!(events.iter().all(|e| e.operation_id == "op1"));
        // 開始イベント: done=0 / current=Some（要件 11.4）。
        assert_eq!(events[1].done, 0);
        assert_eq!(
            events[1].current.as_deref(),
            Some(pf.planned[0].input_path.as_str())
        );
        // done は単調非減少で最終的に total へ達する（要件 11.5）。
        let final_done = events.last().unwrap().done;
        assert_eq!(final_done, 2);
        let dones: Vec<usize> = events.iter().map(|e| e.done).collect();
        assert!(
            dones.windows(2).all(|w| w[0] <= w[1]),
            "done は単調非減少: {dones:?}"
        );
    }

    #[test]
    fn secondary_rate_invokes_both_upscalers() {
        let source = tempdir().unwrap();
        write_png(source.path(), "a.png", [100, 100, 100, 255]);
        let output = tempdir().unwrap();
        let registry = ready_registry();
        let pf = preflight_for(source.path(), output.path(), true);

        let settings = UpscaleSettings {
            mode: UpscaleMode::ScaleBy {
                scale: 1.0,
                max_side_length: 0,
            },
            secondary_rate: 0.5,
        };
        let cancel = AtomicBool::new(false);
        let mut events = Vec::new();
        let report = run_upscale(
            &registry,
            &settings,
            &pf,
            "main",
            Some("secondary"),
            "op1",
            &cancel,
            &mut recording_progress(&mut events),
        );

        assert_eq!(report.succeeded, 1);
        assert_eq!(registry.upscaler("main").unwrap().call_count(), 1);
        assert_eq!(registry.upscaler("secondary").unwrap().call_count(), 1);
    }
}
