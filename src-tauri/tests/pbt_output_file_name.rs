// Feature: folder-upscaling, Property 10: Output_File 名の導出
//
// Validates: Requirements 7.4, 8.3
//
// 対象: `tag_editor_core::logic::upscale_paths::derive_output_file_path`
//       （公開経路 `tag_editor_core::services::upscale_service::derive_output_file`）。
//
// プロパティ本文:
//   任意の Output_Folder パスと、ファイル名を持つ任意の入力画像パスについて、
//   `derive_output_file_path` は次を満たす。
//     - 導出パスの親（parent）は、Output_Folder を正規化した絶対パスと一致する
//       （`normalize_absolute_path(output_folder)` に等しい）（Req 7.4）。
//     - 導出パスのファイル名は、入力画像の basename + 拡張子と完全一致し、
//       大文字小文字を保持する。自動連番・別名・サブフォルダは付けない（Req 7.4, 8.3）。
//   また、ファイル名を持たない入力（末尾が `.` や `..`、ルートのみ等）に対しては
//   `InvalidInput` を返す。
//   サービス層 `derive_output_file` は同じ入力に対して同じ結果を返す（委譲の一致）。
//
// ジェネレータ制約（本文が前提とする入力空間へ最小限に絞り、正当化）:
//   - Output_Folder は絶対パスと相対パスの双方を生成する。相対パスは
//     `normalize_absolute_path` が現在の作業ディレクトリ基準へ確定するため、
//     期待値も同じ関数で算出して照合する。`.`/`..` セグメントを混ぜ、正規化の
//     経路を踏む。
//   - 入力画像のファイル名は、大小英字・数字・ドット（多重拡張子・大小混在拡張子）を
//     含むプールから 1 文字以上で生成する。空・`.`・`..` はファイル名として扱われない
//     ため basename 部からは除外し、代わりに専用の「ファイル名なし」ケースで検証する。
//   - パス区切りやドライブ接頭辞を basename 部へ混入させないため、セグメントは
//     単一の安全な文字集合から構成する。

use proptest::prelude::*;
use std::path::{Path, PathBuf};

use tag_editor_core::error::AppErrorKind;
use tag_editor_core::logic::upscale_paths::{derive_output_file_path, normalize_absolute_path};
use tag_editor_core::services::upscale_service::derive_output_file;

/// パスセグメントに使える安全な文字（区切り・接頭辞・空白を含まない）。
fn segment_char() -> impl Strategy<Value = char> {
    prop::sample::select(vec![
        'a', 'B', 'c', 'D', 'z', 'Z', // 大小英字（大小保持の確認）
        '0', '1', '7', '9', // 数字
        '_', '-', // 一般的な区切り記号
    ])
}

/// 1 文字以上の単一セグメント（ファイル名にも使える）。
fn segment() -> impl Strategy<Value = String> {
    prop::collection::vec(segment_char(), 1..8).prop_map(|v| v.into_iter().collect())
}

/// ファイル名ジェネレータ。
///
/// `stem`（1 文字以上）に、任意個の拡張子（`.ext`）を大小混在で付す。
/// `photo.2024.JpG` のような多重・大小混在拡張子や、拡張子なしの単純名を踏む。
fn file_name_strategy() -> impl Strategy<Value = String> {
    let ext = prop::sample::select(vec![
        "jpg", "JPG", "Png", "PNG", "JpG", "gif", "GIF", "2024", "tar",
    ]);
    (segment(), prop::collection::vec(ext, 0..3)).prop_map(|(stem, exts)| {
        let mut name = stem;
        for e in exts {
            name.push('.');
            name.push_str(e);
        }
        name
    })
}

/// Output_Folder ジェネレータ（絶対・相対・`.`/`..` 混在）。
fn output_folder_strategy() -> impl Strategy<Value = PathBuf> {
    let segments = prop::collection::vec(
        prop_oneof![segment(), Just(".".to_string()), Just("..".to_string()),],
        1..4,
    );
    (any::<bool>(), segments).prop_map(|(absolute, segs)| {
        let mut path = PathBuf::new();
        if absolute {
            // プラットフォーム非依存に絶対起点を作る。Windows でも `\seg` は
            // ルート相対として絶対扱いになり、normalize 後に current dir の
            // prefix が補われる。相対と同様に期待値は normalize 経由で算出する。
            path.push(std::path::MAIN_SEPARATOR.to_string());
        }
        for s in segs {
            path.push(s);
        }
        path
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    /// 導出パスの親は正規化済み Output_Folder、ファイル名は入力 basename+拡張子。
    #[test]
    fn parent_is_normalized_folder_and_filename_preserved(
        output in output_folder_strategy(),
        // 入力の先頭に付ける任意のディレクトリ部（basename 抽出が親に影響しないこと）。
        input_dir in prop::collection::vec(segment(), 0..3),
        file_name in file_name_strategy(),
    ) {
        // 入力画像パスを組み立てる（dir/.../file_name）。
        let mut input = PathBuf::new();
        for d in &input_dir {
            input.push(d);
        }
        input.push(&file_name);

        let derived = derive_output_file_path(&output, &input).unwrap();

        // 親は Output_Folder を正規化した絶対パスと一致する（Req 7.4）。
        let expected_parent = normalize_absolute_path(&output).unwrap();
        prop_assert_eq!(
            derived.parent().map(Path::to_path_buf),
            Some(expected_parent),
            "親が正規化済み Output_Folder と不一致: output={:?}, input={:?}, derived={:?}",
            output, input, derived
        );

        // ファイル名は入力 basename+拡張子と完全一致し、大小を保持する（Req 7.4, 8.3）。
        prop_assert_eq!(
            derived.file_name().and_then(|n| n.to_str()),
            Some(file_name.as_str()),
            "ファイル名が入力 basename と不一致: input={:?}, derived={:?}",
            input, derived
        );

        // 連番・別名を付けない: 導出名は入力ファイル名と文字列として同一。
        prop_assert!(
            derived.file_name().and_then(|n| n.to_str()) == Some(file_name.as_str()),
            "連番・別名が付与された可能性: {:?}",
            derived
        );

        // 導出は末尾 1 セグメントのみ追加する（サブフォルダを作らない）。
        // 親 + ファイル名 == 導出パス。
        prop_assert_eq!(
            expected_parent_join(&output, &file_name),
            derived.clone(),
            "親へ 1 セグメント連結した結果と不一致: {:?}",
            derived
        );

        // サービス層 `derive_output_file` は同じ結果を返す（委譲の一致）。
        let via_service = derive_output_file(&output, &input).unwrap();
        prop_assert_eq!(
            via_service,
            derived,
            "サービス層委譲がロジック層と不一致"
        );
    }

    /// ファイル名を持たない入力は InvalidInput を返す。
    #[test]
    fn rejects_input_without_filename(
        output in output_folder_strategy(),
        no_name in prop::sample::select(vec![".", "..", "/", "\\"]),
    ) {
        let error = derive_output_file_path(&output, Path::new(no_name)).unwrap_err();
        prop_assert_eq!(
            error.kind,
            AppErrorKind::InvalidInput,
            "ファイル名なし入力 {:?} で InvalidInput を返さない",
            no_name
        );
    }
}

/// 期待値: 正規化済み Output_Folder へファイル名を 1 セグメント連結したパス。
fn expected_parent_join(output: &Path, file_name: &str) -> PathBuf {
    normalize_absolute_path(output).unwrap().join(file_name)
}
