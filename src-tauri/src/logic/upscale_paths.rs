//! Folder_Upscaling のパス正規化と Output_File 導出。
//!
//! フォルダがまだ存在しない場合も扱えるよう、ファイルシステムへ問い合わせず
//! パス構成要素を整理する。入力・出力の存在確認や作成はサービス層の責務とする。

use std::path::{Component, Path, PathBuf};

use crate::error::{AppError, AppResult};

/// パスを正規化した絶対パスへ変換する。
///
/// `.` と `..` を構成要素として整理し、相対パスは現在の作業ディレクトリを
/// 基準にする。存在しないパスも受理するため、`canonicalize` は使用しない。
/// そのためシンボリックリンクの解決は行わず、実体確認は呼び出し側で行う。
///
/// この関数の結果を再度渡しても同じ値になる（冪等性）。
pub fn normalize_absolute_path(path: impl AsRef<Path>) -> AppResult<PathBuf> {
    let input = path.as_ref();
    let absolute = if input.is_absolute() {
        input.to_path_buf()
    } else {
        std::env::current_dir()?.join(input)
    };

    let normalized = normalize_components(&absolute);
    if normalized.is_absolute() {
        Ok(normalized)
    } else {
        Err(AppError::invalid_input("絶対パスへ変換できないパスです")
            .with_path(input.to_string_lossy()))
    }
}

/// Output_Folder 直下の確定 Output_File パスを導出する。
///
/// 入力画像のファイル名をそのまま使用するため、basename・拡張子の大文字小文字を
/// 保持する。自動連番・別名・サブフォルダは追加しない。Output_Folder 自体は
/// 正規化済み絶対パスへ変換するが、存在確認や作成は行わない。
pub fn derive_output_file_path(
    output_folder: impl AsRef<Path>,
    input_image: impl AsRef<Path>,
) -> AppResult<PathBuf> {
    let input_image = input_image.as_ref();
    let file_name = input_image.file_name().ok_or_else(|| {
        AppError::invalid_input("入力画像パスにファイル名がありません")
            .with_path(input_image.to_string_lossy())
    })?;
    let output_folder = normalize_absolute_path(output_folder)?;

    Ok(output_folder.join(file_name))
}

/// パス構成要素だけを整理する。
fn normalize_components(path: &Path) -> PathBuf {
    let mut components = Vec::new();

    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(components.last(), Some(Component::Normal(_))) {
                    components.pop();
                } else if !components
                    .iter()
                    .any(|item| matches!(item, Component::RootDir | Component::Prefix(_)))
                {
                    components.push(component);
                }
            }
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                components.push(component)
            }
        }
    }

    let mut normalized = PathBuf::new();
    for component in components {
        normalized.push(component.as_os_str());
    }
    normalized
}

#[cfg(test)]
mod tests {
    use super::{derive_output_file_path, normalize_absolute_path};
    use std::path::Path;
    use tempfile::tempdir;

    #[test]
    fn normalizes_dot_segments_without_requiring_path_to_exist() {
        let dir = tempdir().unwrap();
        let path = dir
            .path()
            .join("missing")
            .join(".")
            .join("..")
            .join("output");

        let normalized = normalize_absolute_path(&path).unwrap();

        assert!(normalized.is_absolute());
        assert_eq!(normalized, dir.path().join("output"));
        assert!(!normalized.exists());
    }

    #[test]
    fn normalization_is_idempotent() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("nested").join("..").join("output");

        let once = normalize_absolute_path(&path).unwrap();
        let twice = normalize_absolute_path(&once).unwrap();

        assert_eq!(once, twice);
    }

    #[test]
    fn derives_output_path_with_original_filename_and_extension() {
        let dir = tempdir().unwrap();
        let output = dir.path().join("results").join(".");
        let input = Path::new("source/photo.2024.JpG");

        let derived = derive_output_file_path(&output, input).unwrap();

        assert_eq!(derived, dir.path().join("results").join("photo.2024.JpG"));
    }

    #[test]
    fn does_not_add_numbering_or_alternate_name() {
        let dir = tempdir().unwrap();
        let input = Path::new("image01.PNG");

        let derived = derive_output_file_path(dir.path(), input).unwrap();

        assert_eq!(derived.file_name().unwrap(), "image01.PNG");
    }

    #[test]
    fn rejects_input_without_a_filename() {
        let dir = tempdir().unwrap();

        let error = derive_output_file_path(dir.path(), Path::new(".")).unwrap_err();

        assert_eq!(error.kind, crate::error::AppErrorKind::InvalidInput);
    }
}
