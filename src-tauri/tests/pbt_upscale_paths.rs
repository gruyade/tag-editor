// Feature: folder-upscaling, Property 9: パス正規化の冪等性と同一入出力の拒否
//
// Validates: Requirements 7.1, 7.5
//
// 対象:
//   - `tag_editor_core::logic::upscale_paths::normalize_absolute_path`
//   - `tag_editor_core::services::upscale_service::{normalize_folder, resolve_io_folders}`
//
// プロパティ本文:
//   任意のフォルダパスについて、
//     - normalize_folder（= normalize_absolute_path）は常に絶対パスを返し、
//       その結果を再度渡しても値が変化しない（冪等性）。
//     - resolve_io_folders は Source/Output を正規化した上で、正規化後に一致する
//       ペアを InvalidInput で拒否し、非一致なら正規化済みペア
//       `(normalize_folder(source), normalize_folder(output))` を返す。
//
// ジェネレータ制約（本文が前提とする入力空間へ最小限に絞り、それぞれ正当化）:
//   - パスは共通の実在テンポラリ基底ディレクトリの下に、`.`／`..`／通常名を
//     混ぜた相対セグメント列を連結して構成する。これにより「正規化前は表記が
//     異なるが正規化後に一致する」ケース（同一入出力の拒否経路）と「明確に
//     異なる」ケースの双方を高頻度で踏む。存在確認は行わないため実在しない
//     サブフォルダも許す。
//   - 通常名は衝突（正規化後一致）を誘発するため小さなプール（"a"/"b"/"c"）に
//     限定する。`..` は基底より上へ抜けないよう、常に基底ディレクトリ直下の
//     セグメントに前置する形で使う。

use proptest::prelude::*;
use std::path::{Path, PathBuf};
use tag_editor_core::error::AppErrorKind;
use tag_editor_core::logic::upscale_paths::normalize_absolute_path;
use tag_editor_core::services::upscale_service::{normalize_folder, resolve_io_folders};
use tempfile::{tempdir, TempDir};

/// 相対パスセグメント列の生成器。
///
/// `.`（現在位置）・`..`（親）・通常名を混ぜ、表記の異なる等価パスを作り出す。
/// 通常名プールを小さく保つことで正規化後に一致するペアを高頻度で発生させ、
/// 同一入出力の拒否経路を確実に踏む。
fn segments_strategy() -> impl Strategy<Value = Vec<String>> {
    let segment = prop_oneof![
        Just(".".to_string()),
        Just("..".to_string()),
        prop::sample::select(vec!["a", "b", "c"]).prop_map(|s| s.to_string()),
    ];
    prop::collection::vec(segment, 0..6)
}

/// 基底ディレクトリの下に、まず通常名を 1 つ置いてからセグメント列を連結する。
///
/// 先頭に通常名を 1 つ挟むことで `..` が基底ディレクトリより上へ抜けないよう
/// にする（生成されるパスは常に基底の配下、または基底自身へ落ち着く）。
fn build_path(base: &Path, anchor: &str, segments: &[String]) -> PathBuf {
    let mut path = base.join(anchor);
    for segment in segments {
        path.push(segment);
    }
    path
}

/// テンポラリ基底ディレクトリを 1 つ確保する。
fn base_dir() -> TempDir {
    tempdir().expect("一時ディレクトリ作成")
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    /// normalize_folder は常に絶対パスを返す（要件 7.1）。
    #[test]
    fn normalize_returns_absolute_path(
        anchor in prop::sample::select(vec!["a", "b", "c"]),
        segments in segments_strategy(),
    ) {
        let base = base_dir();
        let path = build_path(base.path(), anchor, &segments);

        let normalized = normalize_folder(&path).expect("正規化に成功する");

        prop_assert!(
            normalized.is_absolute(),
            "正規化結果が絶対パスでない: {:?}",
            normalized
        );
    }

    /// normalize_folder は冪等（結果を再度渡しても変化しない）（要件 7.1）。
    ///
    /// normalize_folder と normalize_absolute_path は同一経路であることも
    /// 併せて確認する（サービス層が純粋ロジックへ委譲していること）。
    #[test]
    fn normalize_is_idempotent(
        anchor in prop::sample::select(vec!["a", "b", "c"]),
        segments in segments_strategy(),
    ) {
        let base = base_dir();
        let path = build_path(base.path(), anchor, &segments);

        let once = normalize_folder(&path).expect("正規化に成功する");
        let twice = normalize_folder(&once).expect("再正規化に成功する");
        prop_assert_eq!(&once, &twice, "冪等性違反: 再正規化で値が変化した");

        // サービス層は純粋ロジックへ委譲する（同一結果）。
        let via_logic = normalize_absolute_path(&path).expect("純粋ロジックでも正規化に成功する");
        prop_assert_eq!(&once, &via_logic, "normalize_folder と normalize_absolute_path が不一致");
    }

    /// resolve_io_folders は正規化後に一致する Source/Output を拒否する（要件 7.5）。
    ///
    /// 同一の基底パスを異なる表記（`.`／`..` 交じり）で与えても、正規化後に
    /// 一致すれば InvalidInput として拒否する。
    #[test]
    fn resolve_rejects_paths_equal_after_normalization(
        anchor in prop::sample::select(vec!["a", "b", "c"]),
        source_noise in segments_strategy(),
        output_noise in segments_strategy(),
    ) {
        let base = base_dir();
        // 同じ実体を指す共通ターゲット。両者へ異なる冗長セグメントを付す。
        let target = base.path().join(anchor).join("shared");

        let mut source = target.clone();
        for _ in &source_noise {
            source = source.join(".");
        }
        let mut output = target.clone();
        for _ in &output_noise {
            // `x/..` を挟んでも実体は target のまま。
            output = output.join("x").join("..");
        }

        // 正規化後は必ず一致することを前提として、拒否されることを確認する。
        prop_assume!(
            normalize_folder(&source).unwrap() == normalize_folder(&output).unwrap()
        );

        let error = resolve_io_folders(&source, &output)
            .expect_err("同一入出力は拒否される");
        prop_assert_eq!(
            error.kind,
            AppErrorKind::InvalidInput,
            "同一入出力の拒否は InvalidInput であるべき"
        );
    }

    /// resolve_io_folders は非一致なら正規化済みペアを返す（要件 7.1, 7.5）。
    #[test]
    fn resolve_returns_normalized_pair_when_distinct(
        source_seg in prop::sample::select(vec!["a", "b", "c"]),
        output_seg in prop::sample::select(vec!["d", "e", "f"]),
        source_noise in segments_strategy(),
        output_noise in segments_strategy(),
    ) {
        let base = base_dir();
        // 異なる先頭セグメントを与え、正規化後も必ず異なるようにする。
        let source = build_path(base.path(), source_seg, &source_noise);
        let output = build_path(base.path(), output_seg, &output_noise);

        let expected_source = normalize_folder(&source).unwrap();
        let expected_output = normalize_folder(&output).unwrap();
        // 生成上は必ず異なるが、万一一致した場合はこのケースを飛ばす。
        prop_assume!(expected_source != expected_output);

        let (resolved_source, resolved_output) =
            resolve_io_folders(&source, &output).expect("非一致ペアは受理される");

        prop_assert_eq!(
            resolved_source,
            expected_source,
            "Source が正規化済みで返らない"
        );
        prop_assert_eq!(
            resolved_output,
            expected_output,
            "Output が正規化済みで返らない"
        );
    }
}
