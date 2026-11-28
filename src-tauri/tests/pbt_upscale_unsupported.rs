// Feature: upscaler-model-management, Property 13: 変換未対応の個別失敗と継続
//
// Validates: Requirements 7.3, 7.4
//
// 対象: `tag_editor_core::services::upscale_service::{preflight, run_upscale,
// EmptyUpscalerRegistry, UNSUPPORTED_REASON}`。
//
// プロパティ本文:
//   任意の画像の集合（既存 Output_File による衝突を含む）に対し、Main（または
//   secondary_rate > 0 で指定された Secondary）が UpscalerRegistry で解決できない
//   （EmptyUpscalerRegistry）とき、run_upscale は衝突以外の全画像を変換せず
//   Failed（変換未対応）として記録し、Output_File を作らず、入力画像を変更せず、
//   全画像を処理し終え（キャンセルなし）、
//   succeeded + conflicted + failed + cancelled == total かつ
//   unsupported == failed かつ conflicted == 事前に衝突させた件数 を満たす。
//
// ジェネレータ制約:
//   - 画像数 1..8、各画像に「事前衝突の有無」を割り当てる（衝突と未対応の混在）。
//   - Secondary 指定の有無（secondary_rate > 0）を切り替え、Main 未解決・
//     Secondary 未解決の両経路を踏む。
//   - Output_Folder には衝突用ファイルのみを置き、実行後に増えていないことを確認する。

use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;

use image::{Rgba, RgbaImage};
use proptest::prelude::*;

use tag_editor_core::models::{
    SourceSelection, UpscaleMode, UpscaleProgress, UpscaleRequest, UpscaleSettings, UpscalerKind,
    UpscalerVariant,
};
use tag_editor_core::services::upscale_service::{
    preflight, run_upscale, EmptyUpscalerRegistry, UNSUPPORTED_REASON,
};
use tag_editor_core::Preflight;
use tempfile::tempdir;

fn builtin(id: &str) -> UpscalerVariant {
    UpscalerVariant {
        id: id.to_owned(),
        display_name: id.to_owned(),
        scale: 2,
        kind: UpscalerKind::Builtin,
    }
}

fn dir_names(dir: &std::path::Path) -> BTreeSet<String> {
    std::fs::read_dir(dir)
        .expect("ディレクトリ列挙")
        .map(|e| {
            e.expect("エントリ")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    // Feature: upscaler-model-management, Property 13: 変換未対応の個別失敗と継続
    #[test]
    fn unsupported_images_fail_individually_and_processing_continues(
        conflicts in prop::collection::vec(any::<bool>(), 1..8),
        use_secondary in any::<bool>(),
        rate_steps in 1u32..=20,
    ) {
        // Secondary_Rate は 0.05 刻み（> 0）。
        let rate = f64::from(rate_steps) * 0.05;
        let source = tempdir().expect("source 一時ディレクトリ作成");
        let output = tempdir().expect("output 一時ディレクトリ作成");

        let mut inputs: Vec<(String, Vec<u8>)> = Vec::new();
        for (i, conflict) in conflicts.iter().enumerate() {
            let name = format!("img{i:03}.png");
            let path = source.path().join(&name);
            RgbaImage::from_pixel(4, 4, Rgba([i as u8, 20, 30, 255]))
                .save(&path)
                .expect("PNG 書き出し");
            inputs.push((name.clone(), std::fs::read(&path).expect("入力読み取り")));
            if *conflict {
                std::fs::write(output.path().join(&name), format!("EXISTING-{i}"))
                    .expect("既存 Output_File 作成");
            }
        }
        let expected_conflicts = conflicts.iter().filter(|c| **c).count();
        let output_before = dir_names(output.path());

        let secondary = use_secondary.then(|| "sub".to_owned());
        let secondary_rate = if use_secondary { rate } else { 0.0 };
        let mode = UpscaleMode::ScaleBy { scale: 1.0, max_side_length: 0 };
        let request = UpscaleRequest {
            source: SourceSelection::InputFolder {
                folder: source.path().to_string_lossy().into_owned(),
            },
            output_folder: output.path().to_string_lossy().into_owned(),
            mode: mode.clone(),
            main_upscaler: "main".to_owned(),
            secondary_upscaler: secondary.clone(),
            secondary_rate,
        };
        let catalog = vec![builtin("main"), builtin("sub")];
        let pf: Preflight = preflight(&catalog, &request).expect("preflight 成功");

        let settings = UpscaleSettings { mode, secondary_rate };
        let cancel = AtomicBool::new(false);
        let mut events: Vec<UpscaleProgress> = Vec::new();
        let report = run_upscale(
            &EmptyUpscalerRegistry,
            &settings,
            &pf,
            "main",
            secondary.as_deref(),
            "op-unsupported",
            &cancel,
            &mut |p: UpscaleProgress| events.push(p),
        );

        let total = conflicts.len();
        prop_assert_eq!(report.total, total);
        prop_assert_eq!(report.cancelled, 0, "キャンセルなしなのに cancelled > 0");
        prop_assert_eq!(report.succeeded, 0);
        prop_assert_eq!(
            report.succeeded + report.conflicted + report.failed + report.cancelled,
            total
        );
        prop_assert_eq!(report.conflicted, expected_conflicts);
        prop_assert_eq!(report.failed, total - expected_conflicts);
        prop_assert_eq!(report.unsupported, report.failed);

        // 未対応の Failed メッセージは reason に UNSUPPORTED_REASON を含む。
        let unsupported_msgs = report
            .messages
            .iter()
            .filter(|m| m.reason.contains(UNSUPPORTED_REASON))
            .count();
        prop_assert_eq!(unsupported_msgs, report.failed);
        prop_assert_eq!(report.messages.len(), report.conflicted + report.failed);

        // 全画像を処理し終えた（終端イベントの done が total）。
        prop_assert_eq!(events.last().map(|e| e.done), Some(total));

        // Output_Folder は事前の衝突ファイルのみ（一時ファイル含め増えていない）。
        prop_assert_eq!(dir_names(output.path()), output_before);
        for (i, conflict) in conflicts.iter().enumerate() {
            if *conflict {
                let name = format!("img{i:03}.png");
                let content = std::fs::read(output.path().join(&name)).expect("既存出力");
                prop_assert_eq!(content, format!("EXISTING-{i}").into_bytes());
            }
        }

        // 入力画像のバイト列は不変。
        for (name, bytes) in &inputs {
            let now = std::fs::read(source.path().join(name)).expect("入力読み取り");
            prop_assert_eq!(&now, bytes, "入力画像が変更された: {}", name);
        }
    }
}
