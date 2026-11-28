// Feature: folder-upscaling, Property 12: 既存 Output_File の衝突固定（非上書き・再実行安全）
//
// Validates: Requirements 8.1, 8.2, 8.3, 8.5, 8.6, 15.3, 15.4
//
// 対象: `tag_editor_core::services::upscale_service::preflight`。
//
// プロパティ本文:
//   任意の Output_Folder 内の既存 Output_File 集合について、Preflight の各
//   `PlannedItem` の衝突印（preexisting）は「その確定 Output_File が既に存在する」
//   ことと同値であり、衝突印の付いた対象は Upscaler へ渡されず、既存 Output_File と
//   入力画像は変更されない。同一入力・出力・設定で再実行した場合、前回の成功／失敗／
//   キャンセルに関わらず存在する Output_File はすべて衝突として扱われ、返る planned
//   （順序・出力パス・衝突印）は一致する（再実行安全・決定性）。
//
// 検証対象の要件対応:
//   - 8.1/8.2: 既存 Output_File を衝突として固定記録し、上書きしない（入力・既存出力
//     を変更しない）。
//   - 8.3: 自動連番・別名・別保存先を割り当てず、Output_File は元 basename・元拡張子で
//     Output_Folder 直下へ導出される。
//   - 8.5: 同一入力・出力・設定の再実行で、存在する Output_File はすべて衝突として扱う。
//   - 8.6: Output_File が存在しない対象は衝突印が付かず（再処理可能状態）。
//   - 15.3/15.4: 再実行が決定的（同じ planned を返す）で、既存出力を再生成しない。
//
// ジェネレータ制約（本文が前提とする入力空間へ最小限に絞り、それぞれ正当化）:
//   - Source_Folder 直下に対応画像（`.jpg`/`.png` 等）を複数作成し、そのうち任意の
//     部分集合について Output_Folder に同名の既存 Output_File を作っておく。これにより
//     「一部既存」「全件既存（再実行相当）」「既存なし」を高頻度で踏む。既存出力には
//     識別可能なバイト列を書き込み、preflight 後に変更されないことを確認する。
//   - preflight は画像を変換せず、Output_File の存在確認（is_file）だけを副作用とする。
//     カタログは main_upscaler "main" を指す Builtin 定義 1 件をテスト側で用意する。

use proptest::prelude::*;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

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

/// 対応画像 1 件の生成仕様。
#[derive(Debug, Clone)]
struct ImageSpec {
    /// basename + 拡張子（大小混在を含む）。
    name: String,
    /// Output_Folder に同名の既存 Output_File を用意するか。
    preexisting: bool,
}

/// 対応拡張子（大小混在を含む）。preflight は Output_File 名を元拡張子のまま導出する。
fn ext_strategy() -> impl Strategy<Value = &'static str> {
    prop::sample::select(vec!["jpg", "JPG", "jpeg", "png", "PNG", "gif"])
}

/// 画像仕様の生成器。basename プールを小さく保ち、拡張子・既存フラグを振る。
fn image_spec_strategy() -> impl Strategy<Value = ImageSpec> {
    let base = prop::sample::select(vec!["a", "b", "img1", "img2", "img10", "photo"]);
    (base, ext_strategy(), any::<bool>()).prop_map(|(base, ext, preexisting)| ImageSpec {
        name: format!("{base}.{ext}"),
        preexisting,
    })
}

/// 生成仕様を basename（大小無視）で一意化する。
///
/// Windows / macOS の既定ファイルシステムは大文字小文字を区別しないため、`a.jpg` と
/// `A.JPG` を別名として作ると片方しか作られず、生成集合と実体が食い違う。OS 依存の
/// ケース非依存挙動は本プロパティの対象外なので、大小無視で一意化して衝突を避ける。
fn dedup(specs: Vec<ImageSpec>) -> Vec<ImageSpec> {
    let mut seen: BTreeMap<String, ImageSpec> = BTreeMap::new();
    for s in specs {
        seen.entry(s.name.to_lowercase()).or_insert(s);
    }
    seen.into_values().collect()
}

/// PlannedItem を (入力 basename, 出力パス, 衝突印) のタプル列へ写す（比較用）。
fn planned_tuples(preflight_result: &tag_editor_core::Preflight) -> Vec<(String, String, bool)> {
    preflight_result
        .planned
        .iter()
        .map(|item| {
            let input_name = Path::new(&item.input_path)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            (input_name, item.output_path.clone(), item.preexisting)
        })
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    /// 衝突印は「確定 Output_File が既存」と同値であり、preflight の再実行は同じ
    /// planned（順序・出力パス・衝突印）を返し、既存 Output_File と入力画像を変更しない。
    #[test]
    fn preexisting_flag_is_fixed_and_preflight_is_rerun_safe(
        specs in prop::collection::vec(image_spec_strategy(), 1..8)
    ) {
        let specs = dedup(specs);

        let source = tempdir().expect("source 一時ディレクトリ作成");
        let output = tempdir().expect("output 一時ディレクトリ作成");

        // 入力画像（実データは不要。preflight はデコードしない）と、既存 Output_File を用意する。
        for spec in &specs {
            let input_path = source.path().join(&spec.name);
            fs::write(&input_path, b"INPUT-IMAGE-BYTES").expect("入力画像作成");
            if spec.preexisting {
                let output_path = output.path().join(&spec.name);
                fs::write(&output_path, b"EXISTING-OUTPUT").expect("既存 Output_File 作成");
            }
        }

        let request = UpscaleRequest {
            source: SourceSelection::InputFolder {
                folder: source.path().to_string_lossy().into_owned(),
            },
            output_folder: output.path().to_string_lossy().into_owned(),
            mode: UpscaleMode::ScaleBy {
                scale: 2.0,
                max_side_length: 0,
            },
            main_upscaler: "main".to_owned(),
            secondary_upscaler: None,
            secondary_rate: 0.0,
        };

        let first = preflight(&catalog_main(), &request).expect("1 回目の preflight 成功");

        // planned は対象数と一致し、空でない（要件どおり列挙されている）。
        prop_assert_eq!(first.planned.len(), specs.len());
        prop_assert!(!first.empty);

        for item in &first.planned {
            let input_name = Path::new(&item.input_path)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let output_path = Path::new(&item.output_path);

            // (8.3) Output_File は元 basename・元拡張子で Output_Folder 直下へ導出される
            //       （自動連番・別名・別保存先なし）。
            let output_name = output_path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            prop_assert_eq!(
                &output_name,
                &input_name,
                "Output_File 名が入力 basename と不一致"
            );
            prop_assert_eq!(
                output_path.parent().unwrap(),
                output.path(),
                "Output_File の親が Output_Folder 直下でない"
            );

            // (8.1/8.6) 衝突印 ⇔ 確定 Output_File が実在する。
            let exists = output_path.is_file();
            prop_assert_eq!(
                item.preexisting,
                exists,
                "衝突印が Output_File 実在と不一致: {:?} preexisting={} exists={}",
                output_path, item.preexisting, exists
            );
        }

        // (8.1/8.2) 既存 Output_File は上書きされず内容不変、入力画像も不変。
        for spec in &specs {
            let input_path = source.path().join(&spec.name);
            prop_assert_eq!(
                fs::read(&input_path).expect("入力画像を読める"),
                b"INPUT-IMAGE-BYTES".to_vec(),
                "入力画像が変更された: {:?}", input_path
            );
            if spec.preexisting {
                let output_path = output.path().join(&spec.name);
                prop_assert_eq!(
                    fs::read(&output_path).expect("既存 Output_File を読める"),
                    b"EXISTING-OUTPUT".to_vec(),
                    "既存 Output_File が上書きされた: {:?}", output_path
                );
            }
        }

        // (8.5/15.3/15.4) 同一入力・出力・設定で再実行しても planned は一致（決定性・再実行安全）。
        let second = preflight(&catalog_main(), &request).expect("2 回目の preflight 成功");
        prop_assert_eq!(
            planned_tuples(&first),
            planned_tuples(&second),
            "再実行で planned（順序・出力パス・衝突印）が変化した"
        );
        // 除外一覧・empty 印も不変。
        prop_assert_eq!(first.excluded.len(), second.excluded.len());
        prop_assert_eq!(first.empty, second.empty);
    }
}
