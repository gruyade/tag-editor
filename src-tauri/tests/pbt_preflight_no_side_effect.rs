// Feature: folder-upscaling, Property 14: Preflight 失敗の副作用ゼロ
//
// Validates: Requirements 10.5, 13.4
//
// 対象: `tag_editor_core::services::upscale_service::preflight`。
//
// プロパティ本文:
//   Preflight を失敗させる任意の要求（同一入出力・不正設定・カタログ空・
//   未知 Upscaler id・入力フォルダ不在）について、preflight は新規の
//   Output_File も一時ファイルも作成せず、Output_Folder 内の既存ファイルと
//   入力画像を変更しない。すなわち Output_Folder 直下および Source_Folder 直下の
//   「ファイル名 → 内容」スナップショットは preflight 呼び出しの前後で完全一致し、
//   preflight は必ず Err を返す（Preflight は Running へ遷移せず処理を開始しない）。
//
// ジェネレータ制約（本文が前提とする入力空間へ最小限に絞り、それぞれ正当化）:
//   - 失敗要因は 5 種（同一入出力／不正設定／カタログ空／未知 Main id／
//     入力フォルダ不在）を列挙し、それぞれが Preflight の異なる失敗経路
//     （InvalidInput / InvalidInput / ModelLoad / ModelLoad / NotFound）を踏む。
//   - Source_Folder / Output_Folder には対象画像・既存 Output_File・除外対象
//     （`.mp4`・隠し名・対応外）を混在させ、preflight が「触れうる」対象が
//     存在する状況で副作用ゼロを検証する。既存 Output_File の内容も変化しない
//     ことを確認するため、確定名と衝突する Output_File を高頻度で置く。
//   - ファイル内容はエントリごとに一意なバイト列にし、名前だけでなく内容改変も
//     検出できるようにする。実体を作る必要があるため実在の一時ディレクトリを使う。

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use proptest::prelude::*;
use tag_editor_core::error::AppErrorKind;
use tag_editor_core::models::{
    SourceSelection, UpscaleMode, UpscaleRequest, UpscalerKind, UpscalerVariant,
};
use tag_editor_core::services::upscale_service::preflight;
use tempfile::tempdir;

// --- カタログ補助 ---

/// "main" を指す Builtin 定義 1 件のカタログ。
fn catalog_main() -> Vec<UpscalerVariant> {
    vec![UpscalerVariant {
        id: "main".to_owned(),
        display_name: "main".to_owned(),
        scale: 2,
        kind: UpscalerKind::Builtin,
    }]
}

// --- ディレクトリスナップショット補助 ---

/// フォルダ直下の「ファイル名 → 内容」スナップショットを取る。
///
/// サブフォルダは名前のみ記録し、内容は空バイト列で表す（本テストはサブフォルダ配下を
/// 変更しない前提。直下の増減・改変の検出が目的）。フォルダが存在しない場合は空の
/// スナップショットを返す（入力フォルダ不在ケースで Source が無い状況を許容する）。
fn snapshot(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut map = BTreeMap::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return map;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        if path.is_dir() {
            map.insert(name, Vec::new());
        } else {
            let bytes = fs::read(&path).unwrap_or_default();
            map.insert(name, bytes);
        }
    }
    map
}

// --- 生成器 ---

/// 直下へ作るエントリ（名前・内容）。名前で分類（対象／既存 Output／除外）が変わる。
#[derive(Debug, Clone)]
struct FileSpec {
    name: String,
    content: Vec<u8>,
}

/// エントリ名の生成器。対象画像・除外対象を高頻度で踏むよう小さなプールで構成する。
fn name_strategy() -> impl Strategy<Value = String> {
    prop::sample::select(vec![
        "image1.png",
        "image2.jpg",
        "photo.jpeg",
        "anim.gif",
        "UPPER.PNG",
        "movie.mp4",
        ".hidden.png",
        "note.txt",
        "noext",
    ])
    .prop_map(|s| s.to_owned())
}

/// エントリ生成器。内容は名前ごとに決定的な一意バイト列にする。
fn file_spec_strategy() -> impl Strategy<Value = FileSpec> {
    name_strategy().prop_map(|name| {
        let content = format!("content-of::{name}").into_bytes();
        FileSpec { name, content }
    })
}

/// 直下エントリ集合の生成器（名前で重複除去）。
fn files_strategy() -> impl Strategy<Value = Vec<FileSpec>> {
    prop::collection::vec(file_spec_strategy(), 0..8).prop_map(|specs| {
        let mut seen = std::collections::HashSet::new();
        specs
            .into_iter()
            .filter(|s| seen.insert(s.name.clone()))
            .collect()
    })
}

/// Preflight を失敗させる要因。
#[derive(Debug, Clone)]
enum FailureCase {
    /// Source_Folder と Output_Folder が同一（InvalidInput）。
    IdenticalIo,
    /// 範囲外の倍率で設定検証を失敗（InvalidInput）。
    InvalidSettings,
    /// カタログが空（ModelLoad）。
    EmptyCatalog,
    /// Main_Upscaler の id がカタログに存在しない（ModelLoad）。
    UnknownMain,
    /// 入力フォルダが存在しない（NotFound）。
    MissingInput,
}

fn failure_case_strategy() -> impl Strategy<Value = FailureCase> {
    prop_oneof![
        Just(FailureCase::IdenticalIo),
        Just(FailureCase::InvalidSettings),
        Just(FailureCase::EmptyCatalog),
        Just(FailureCase::UnknownMain),
        Just(FailureCase::MissingInput),
    ]
}

/// 指定フォルダへエントリ集合を実体化する。
fn materialize(dir: &Path, files: &[FileSpec]) {
    for f in files {
        fs::write(dir.join(&f.name), &f.content).expect("エントリ作成");
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    /// Preflight を失敗させる任意の要求で、Output_Folder / Source_Folder の
    /// 直下スナップショットが前後不変であり、preflight は必ず Err を返す。
    #[test]
    fn preflight_failure_has_no_side_effects(
        source_files in files_strategy(),
        output_files in files_strategy(),
        failure in failure_case_strategy(),
    ) {
        let source_dir = tempdir().expect("source 一時ディレクトリ");
        let output_dir = tempdir().expect("output 一時ディレクトリ");
        let source_path = source_dir.path();
        let output_path = output_dir.path();

        // Source_Folder と Output_Folder に画像・既存 Output・除外対象を混在させる。
        materialize(source_path, &source_files);
        materialize(output_path, &output_files);

        // 失敗要因ごとに要求・カタログ・入力フォルダを構成する。
        let catalog: Vec<UpscalerVariant>;
        let request: UpscaleRequest;

        // 既定の有効な Scale_By 設定（不正設定ケース以外で使う）。
        let valid_mode = UpscaleMode::ScaleBy {
            scale: 2.0,
            max_side_length: 0,
        };

        match failure {
            FailureCase::IdenticalIo => {
                // Source == Output（正規化後一致）で InvalidInput を誘発する。
                catalog = catalog_main();
                request = UpscaleRequest {
                    source: SourceSelection::InputFolder {
                        folder: source_path.to_string_lossy().into_owned(),
                    },
                    output_folder: source_path.to_string_lossy().into_owned(),
                    mode: valid_mode,
                    main_upscaler: "main".to_owned(),
                    secondary_upscaler: None,
                    secondary_rate: 0.0,
                };
            }
            FailureCase::InvalidSettings => {
                // 範囲外の倍率（0.5 < 1.0）で InvalidInput を誘発する。
                catalog = catalog_main();
                request = UpscaleRequest {
                    source: SourceSelection::InputFolder {
                        folder: source_path.to_string_lossy().into_owned(),
                    },
                    output_folder: output_path.to_string_lossy().into_owned(),
                    mode: UpscaleMode::ScaleBy {
                        scale: 0.5,
                        max_side_length: 0,
                    },
                    main_upscaler: "main".to_owned(),
                    secondary_upscaler: None,
                    secondary_rate: 0.0,
                };
            }
            FailureCase::EmptyCatalog => {
                // カタログ空で ModelLoad を誘発する。
                catalog = Vec::new();
                request = UpscaleRequest {
                    source: SourceSelection::InputFolder {
                        folder: source_path.to_string_lossy().into_owned(),
                    },
                    output_folder: output_path.to_string_lossy().into_owned(),
                    mode: valid_mode,
                    main_upscaler: "main".to_owned(),
                    secondary_upscaler: None,
                    secondary_rate: 0.0,
                };
            }
            FailureCase::UnknownMain => {
                // Main の id がカタログに無い（未知 id）で ModelLoad を誘発する。
                catalog = catalog_main();
                request = UpscaleRequest {
                    source: SourceSelection::InputFolder {
                        folder: source_path.to_string_lossy().into_owned(),
                    },
                    output_folder: output_path.to_string_lossy().into_owned(),
                    mode: valid_mode,
                    main_upscaler: "unknown".to_owned(),
                    secondary_upscaler: None,
                    secondary_rate: 0.0,
                };
            }
            FailureCase::MissingInput => {
                // 入力フォルダ不在で NotFound を誘発する。
                catalog = catalog_main();
                let missing = source_path.join("no-such-input");
                request = UpscaleRequest {
                    source: SourceSelection::InputFolder {
                        folder: missing.to_string_lossy().into_owned(),
                    },
                    output_folder: output_path.to_string_lossy().into_owned(),
                    mode: valid_mode,
                    main_upscaler: "main".to_owned(),
                    secondary_upscaler: None,
                    secondary_rate: 0.0,
                };
            }
        }

        // 呼び出し前のスナップショットを取る。
        let source_before = snapshot(source_path);
        let output_before = snapshot(output_path);

        let result = preflight(&catalog, &request);

        // (1) Preflight は失敗する（処理フェーズへ遷移しない）。
        let error = result.expect_err("Preflight は失敗するはず");

        // 失敗種別が失敗要因に対応することも確認する。
        let expected_kind = match failure {
            FailureCase::IdenticalIo | FailureCase::InvalidSettings => AppErrorKind::InvalidInput,
            FailureCase::EmptyCatalog | FailureCase::UnknownMain => AppErrorKind::ModelLoad,
            FailureCase::MissingInput => AppErrorKind::NotFound,
        };
        prop_assert!(
            error.kind == expected_kind,
            "失敗種別が想定と不一致: failure={:?}, expected={:?}, error={:?}",
            failure,
            expected_kind,
            error
        );

        // (2) Output_Folder / Source_Folder の直下スナップショットが前後で不変
        //     （新規作成・削除・内容改変のいずれも起きない）。
        let source_after = snapshot(source_path);
        let output_after = snapshot(output_path);

        prop_assert_eq!(
            &output_before,
            &output_after,
            "Output_Folder に副作用が発生した: failure={:?}",
            failure
        );
        prop_assert_eq!(
            &source_before,
            &source_after,
            "Source_Folder（入力画像）に副作用が発生した: failure={:?}",
            failure
        );
    }
}
