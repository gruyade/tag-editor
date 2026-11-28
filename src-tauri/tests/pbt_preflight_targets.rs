// Feature: folder-upscaling, Property 11: Preflight の対象確定（生成物を入力へ足さない）
//
// Validates: Requirements 7.6（タスク 7.2 では併せて 7.2, 7.3, 7.4 の観点も確認）
//
// 対象: `tag_editor_core::services::upscale_service::preflight`。
//
// プロパティ本文:
//   任意の Source_Folder 直下の画像集合について、Preflight が確定した対象一覧は、
//   その後に Output_Folder（Source_Folder の子フォルダである場合を含む）へファイルが
//   追加されても変化しない。処理フェーズは Preflight が確定した対象のみを処理し、
//   生成中の Output_File を入力対象へ追加しない。
//
//   本テストでは preflight を「対象確定フェーズ」として次を検証する。
//     (1) Output_Folder へ生成物を模したファイルを追加した後に preflight を再実行しても、
//         planned の input_path 集合が変化しない（生成物を入力へ足さない、Req 7.6）。
//     (2) planned の各 output_path の親ディレクトリが正規化済み Output_Folder に一致し、
//         ファイル名は入力の basename と一致する（Output_File は Output_Folder 直下、
//         元 basename + 元拡張子、Req 7.4）。
//     (3) Output_Folder が Source_Folder の子フォルダであっても、その中の生成物は
//         入力対象（planned の input_path）に含まれない（非再帰列挙、Req 7.6）。
//
// ジェネレータ制約（本文が前提とする入力空間へ最小限に絞り、正当化）:
//   - Source_Folder 直下へ、対応画像（`.jpg`/`.png`/`.gif`）・非対応・隠し名を混ぜて
//     生成し、対象集合が空〜複数件になるよう変化させる。
//   - Output_Folder は 2 通り: Source とは無関係な別フォルダ、Source の子フォルダ。
//     子フォルダの場合、その中へ置く生成物が非再帰列挙で入力に混ざらないことを検証する。
//   - 「後から追加する生成物」は、planned の output_path（= 元 basename）と同名にして
//     再列挙時に入力へ混ざり得る最悪ケースを踏む。
//   - 同名衝突を避けるため、生成する画像 basename は大小無視で一意化する（OS のケース
//     非依存 FS に合わせる）。区切り・末尾ドット/空白を含む名前は OS 依存の正規化を
//     招くため除外する。

use proptest::prelude::*;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use tag_editor_core::models::{
    SourceSelection, UpscaleMode, UpscaleRequest, UpscalerKind, UpscalerVariant,
};
use tag_editor_core::services::upscale_service::preflight;
use tempfile::tempdir;

/// preflight に渡すカタログ。要求の main_upscaler "main" を指す Builtin 定義 1 件。
fn catalog_main() -> Vec<UpscalerVariant> {
    vec![UpscalerVariant {
        id: "main".to_owned(),
        display_name: "main".to_owned(),
        scale: 2,
        kind: UpscalerKind::Builtin,
    }]
}

/// InputFolder 経路の Scale_By・Main のみの要求を組み立てる。
fn input_folder_request(source: &Path, output: &Path) -> UpscaleRequest {
    UpscaleRequest {
        source: SourceSelection::InputFolder {
            folder: source.to_string_lossy().into_owned(),
        },
        output_folder: output.to_string_lossy().into_owned(),
        mode: UpscaleMode::ScaleBy {
            scale: 2.0,
            max_side_length: 0,
        },
        main_upscaler: "main".to_owned(),
        secondary_upscaler: None,
        secondary_rate: 0.0,
    }
}

/// パスから basename を取り出す。
fn basename(path: &str) -> String {
    Path::new(path)
        .file_name()
        .expect("列挙結果のパスは basename を持つ")
        .to_string_lossy()
        .into_owned()
}

/// 対応画像に見える basename（拡張子込み）のジェネレータ。
fn image_name_strategy() -> impl Strategy<Value = String> {
    let base = prop::sample::select(vec!["a", "B", "img1", "img10", "photo", "scene2"]);
    let ext = prop::sample::select(vec!["jpg", "png", "gif", "JPG", "Png"]);
    (base, ext).prop_map(|(b, e)| format!("{b}.{e}"))
}

/// 対象外に見える basename のジェネレータ（非対応拡張子・隠し名・mp4）。
fn non_target_name_strategy() -> impl Strategy<Value = String> {
    prop::sample::select(vec![
        "note.txt".to_owned(),
        "movie.mp4".to_owned(),
        ".hidden.png".to_owned(),
        "data.bin".to_owned(),
        "readme".to_owned(),
    ])
}

/// 生成する画像名を大小無視で一意化する（OS のケース非依存 FS 対策）。
fn dedup_ci(names: Vec<String>) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for n in names {
        if seen.insert(n.to_lowercase()) {
            out.push(n);
        }
    }
    out
}

/// planned の input_path の basename 集合を返す。
fn input_basenames(preflight_result: &tag_editor_core::models::Preflight) -> HashSet<String> {
    preflight_result
        .planned
        .iter()
        .map(|item| basename(&item.input_path))
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(120))]

    /// Output_Folder が Source と別フォルダの場合:
    /// 生成物を後から Output_Folder へ追加しても planned の入力集合は不変で、
    /// output_path は Output_Folder 直下・元 basename に確定する。
    #[test]
    fn planned_targets_are_stable_and_outputs_are_under_output_folder(
        images in prop::collection::vec(image_name_strategy(), 0..8),
        non_targets in prop::collection::vec(non_target_name_strategy(), 0..4),
    ) {
        let images = dedup_ci(images);
        let non_targets = dedup_ci(non_targets);

        let source_dir = tempdir().expect("source 作成");
        let output_dir = tempdir().expect("output 作成");
        let source = source_dir.path();
        let output = output_dir.path();

        // Source_Folder 直下へ対応画像と対象外を配置する。
        // 画像名と非対象名が偶然衝突しないよう、非対象は画像集合と大小無視で重複排除。
        let image_lc: HashSet<String> = images.iter().map(|n| n.to_lowercase()).collect();
        for name in &images {
            fs::write(source.join(name), b"").expect("画像作成");
        }
        for name in &non_targets {
            if !image_lc.contains(&name.to_lowercase()) {
                fs::write(source.join(name), b"").expect("非対象作成");
            }
        }

        let request = input_folder_request(source, output);

        // 1 回目の preflight で対象を確定する。
        let first = preflight(&catalog_main(), &request).expect("preflight 成功");
        let first_inputs = input_basenames(&first);

        // (2) 各 output_path は正規化済み Output_Folder 直下・元 basename。
        let normalized_output = PathBuf::from(&first.output_folder);
        for item in &first.planned {
            let out = Path::new(&item.output_path);
            prop_assert_eq!(
                out.parent(),
                Some(normalized_output.as_path()),
                "output_path が Output_Folder 直下でない: {:?}", item.output_path
            );
            // ファイル名は入力 basename と一致する（連番・別名なし）。
            prop_assert_eq!(
                basename(&item.output_path),
                basename(&item.input_path),
                "output_path のファイル名が入力と不一致"
            );
        }

        // 生成物を模したファイルを Output_Folder へ追加する。
        // planned の各 output basename と同名にして、再列挙で入力へ混ざり得る最悪ケースを踏む。
        for item in &first.planned {
            let generated = Path::new(&item.output_path);
            fs::write(generated, b"GENERATED").expect("生成物作成");
        }
        // さらに新規の生成物名も追加する。
        fs::write(output.join("brand_new.png"), b"GENERATED").expect("新規生成物作成");

        // 2 回目の preflight（対象を再確定）。
        let second = preflight(&catalog_main(), &request).expect("再 preflight 成功");
        let second_inputs = input_basenames(&second);

        // (1) 入力対象集合は不変（生成物を入力へ足さない）。
        prop_assert_eq!(
            &first_inputs,
            &second_inputs,
            "生成物追加後に入力対象集合が変化した"
        );

        // 生成物の basename が入力対象に混ざっていないこと（別フォルダなので当然だが明示検証）。
        prop_assert!(
            !second_inputs.contains("brand_new.png"),
            "新規生成物が入力対象へ混入した"
        );

        // 入力対象数は Source 直下の対応画像数に一致する。
        prop_assert_eq!(
            first_inputs.len(),
            images.len(),
            "対象数が Source 直下の対応画像数と不一致"
        );
    }

    /// Output_Folder が Source_Folder の子フォルダの場合:
    /// 子フォルダ内へ生成物を置いても、非再帰列挙により入力対象へ混ざらない。
    #[test]
    fn output_as_source_child_does_not_leak_generated_into_inputs(
        images in prop::collection::vec(image_name_strategy(), 1..8),
    ) {
        let images = dedup_ci(images);

        let source_dir = tempdir().expect("source 作成");
        let source = source_dir.path();
        // Output は Source の子フォルダ。
        let output = source.join("upscaled");
        fs::create_dir(&output).expect("子 Output 作成");

        for name in &images {
            fs::write(source.join(name), b"").expect("画像作成");
        }

        let request = input_folder_request(source, &output);

        let first = preflight(&catalog_main(), &request).expect("preflight 成功");
        let first_inputs = input_basenames(&first);

        // 子 Output_Folder 内へ対応画像名の生成物を置く（再帰列挙なら誤検出する位置）。
        for item in &first.planned {
            let name = basename(&item.output_path);
            fs::write(output.join(&name), b"GENERATED").expect("生成物作成");
        }
        fs::write(output.join("leak_me.png"), b"GENERATED").expect("追加生成物作成");

        let second = preflight(&catalog_main(), &request).expect("再 preflight 成功");
        let second_inputs = input_basenames(&second);

        // 対象集合は不変。生成物（子フォルダ内）は入力に混ざらない。
        prop_assert_eq!(
            &first_inputs,
            &second_inputs,
            "子 Output への生成物追加で入力対象が変化した"
        );
        prop_assert!(
            !second_inputs.contains("leak_me.png"),
            "子 Output_Folder の生成物が入力対象へ漏れた"
        );

        // 入力対象は Source 直下の画像のみ（子フォルダの中身を含まない）。
        let expected: HashSet<String> = images.iter().cloned().collect();
        prop_assert_eq!(
            &second_inputs,
            &expected,
            "入力対象が Source 直下の画像集合と一致しない"
        );
    }
}
