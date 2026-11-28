//! フォルダ単位の推論設定の保存・読込。
//!
//! Tag_Filter（Keep / Exclude / Replace / Additional / Fraction_Threshold）と
//! 確信度閾値・Batch_Size・モデルを、対象フォルダ直下の
//! [`SETTINGS_FILE_NAME`] へ JSON として保存する。UI の入力欄の生テキストを
//! そのまま保持するため、読込時に入力欄へ同じ表記で復元できる。
//!
//! 設定ファイルは画像拡張子ではないため、画像列挙（`list_images`）の対象外。

use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{AppError, AppResult};

/// 対象フォルダ直下に置く設定ファイル名。
pub const SETTINGS_FILE_NAME: &str = ".tag_editor_inference.json";

/// フォルダ単位で保存する推論設定。
///
/// 欠落フィールドは既定値で補完する（旧版・手編集ファイルの読込を許容）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InferenceSettings {
    /// Keep_Tags 入力欄の生テキスト。
    pub keep_tags: String,
    /// Exclude_Rules 入力欄の生テキスト。
    pub exclude_rules: String,
    /// Replace_Rules 入力欄の生テキスト。
    pub replace_rules: String,
    /// Additional_Tags 入力欄の生テキスト。
    pub additional_tags: String,
    /// Fraction_Threshold（0 で無効）。
    pub fraction_threshold: f64,
    /// 確信度閾値。
    pub confidence_threshold: f64,
    /// Batch_Size（未指定は None）。
    pub batch_size: Option<u32>,
    /// 選択モデル ID（未指定は None）。
    pub model_id: Option<String>,
    /// 推論時に Booru_Format へ正規化して書き込むか。
    pub normalize_booru: bool,
}

impl Default for InferenceSettings {
    fn default() -> Self {
        Self {
            keep_tags: String::new(),
            exclude_rules: String::new(),
            replace_rules: String::new(),
            additional_tags: String::new(),
            fraction_threshold: 0.0,
            confidence_threshold: 0.35,
            batch_size: None,
            model_id: None,
            normalize_booru: false,
        }
    }
}

/// フォルダの設定ファイルを読み込む。ファイルが無ければ `Ok(None)`。
///
/// フォルダ自体が存在しない場合や JSON が不正な場合はエラー。
pub fn load_inference_settings(folder: impl AsRef<Path>) -> AppResult<Option<InferenceSettings>> {
    let folder = folder.as_ref();
    if !folder.is_dir() {
        return Err(AppError::not_found("フォルダが存在しない")
            .with_path(folder.to_string_lossy().into_owned()));
    }
    let path = folder.join(SETTINGS_FILE_NAME);
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(AppError::from(e).with_path(path.to_string_lossy().into_owned())),
    };
    serde_json::from_slice::<InferenceSettings>(&bytes)
        .map(Some)
        .map_err(|e| {
            AppError::invalid_input(format!("設定ファイルを解析できない: {e}"))
                .with_path(path.to_string_lossy().into_owned())
        })
}

/// フォルダへ設定ファイルを保存する（一時ファイル → リネームで部分書込を防ぐ）。
pub fn save_inference_settings(
    folder: impl AsRef<Path>,
    settings: &InferenceSettings,
) -> AppResult<()> {
    let folder = folder.as_ref();
    if !folder.is_dir() {
        return Err(AppError::not_found("フォルダが存在しない")
            .with_path(folder.to_string_lossy().into_owned()));
    }
    let path = folder.join(SETTINGS_FILE_NAME);
    let tmp_path = folder.join(format!("{}.{}.tmp", SETTINGS_FILE_NAME, std::process::id()));
    let json = serde_json::to_string_pretty(settings)
        .map_err(|e| AppError::io(format!("設定のシリアライズに失敗: {e}")))?;

    let write_tmp = || -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp_path)?;
        f.write_all(json.as_bytes())?;
        f.flush()?;
        f.sync_all()?;
        Ok(())
    };
    if let Err(e) = write_tmp() {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(AppError::from(e).with_path(tmp_path.to_string_lossy().into_owned()));
    }
    if let Err(e) = std::fs::rename(&tmp_path, &path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(AppError::from(e).with_path(path.to_string_lossy().into_owned()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::AppErrorKind;
    use tempfile::tempdir;

    fn sample() -> InferenceSettings {
        InferenceSettings {
            keep_tags: "1girl, solo".into(),
            exclude_rules: "watermark\n.*signature.*".into(),
            replace_rules: "girl,woman".into(),
            additional_tags: "masterpiece, 日本語タグ".into(),
            fraction_threshold: 0.25,
            confidence_threshold: 0.5,
            batch_size: Some(16),
            model_id: Some("wd14-v3".into()),
            normalize_booru: true,
        }
    }

    #[test]
    fn load_returns_none_when_file_missing() {
        let dir = tempdir().unwrap();
        assert_eq!(load_inference_settings(dir.path()).unwrap(), None);
    }

    #[test]
    fn save_then_load_roundtrips() {
        let dir = tempdir().unwrap();
        let s = sample();
        save_inference_settings(dir.path(), &s).unwrap();
        assert_eq!(load_inference_settings(dir.path()).unwrap(), Some(s));
    }

    #[test]
    fn save_overwrites_existing_and_leaves_no_tmp() {
        let dir = tempdir().unwrap();
        save_inference_settings(dir.path(), &sample()).unwrap();
        let second = InferenceSettings::default();
        save_inference_settings(dir.path(), &second).unwrap();
        assert_eq!(load_inference_settings(dir.path()).unwrap(), Some(second));
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec![SETTINGS_FILE_NAME.to_string()]);
    }

    #[test]
    fn load_fills_missing_fields_with_defaults() {
        let dir = tempdir().unwrap();
        std::fs::write(
            dir.path().join(SETTINGS_FILE_NAME),
            r#"{"additional_tags":"a, b"}"#,
        )
        .unwrap();
        let got = load_inference_settings(dir.path()).unwrap().unwrap();
        assert_eq!(got.additional_tags, "a, b");
        assert_eq!(got.confidence_threshold, 0.35);
        assert_eq!(got.batch_size, None);
    }

    #[test]
    fn load_rejects_invalid_json() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join(SETTINGS_FILE_NAME), "{not json").unwrap();
        let err = load_inference_settings(dir.path()).unwrap_err();
        assert_eq!(err.kind, AppErrorKind::InvalidInput);
    }

    #[test]
    fn missing_folder_is_not_found() {
        let dir = tempdir().unwrap();
        let missing = dir.path().join("nope");
        assert_eq!(
            load_inference_settings(&missing).unwrap_err().kind,
            AppErrorKind::NotFound
        );
        assert_eq!(
            save_inference_settings(&missing, &sample())
                .unwrap_err()
                .kind,
            AppErrorKind::NotFound
        );
    }
}
