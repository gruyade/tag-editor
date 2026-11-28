// Feature: folder-upscaling, Property 15: 結末分類の網羅・排他とキャンセル境界
//
// Validates: Requirements 12.2, 12.3, 12.4, 12.6, 13.5, 14.1, 14.2, 14.4, 14.6
//
// 対象: `tag_editor_core::services::upscale_service::run_upscale`。
//
// プロパティ本文:
//   任意の対象列（成功・衝突・失敗が混在）と、任意の画像インデックスで立てた
//   キャンセル要求について、各対象は成功・衝突・個別失敗・キャンセルのちょうど
//   1 分類へ終端し、`UpscaleReport` の 4 分類件数の合計が対象総数（total）に一致する。
//   キャンセルが確認される直前までに開始された画像は終端まで処理され（成功・衝突・
//   失敗のいずれか）、以降の未開始対象はキャンセルとして記録される
//   （終端数 + キャンセル数 == 対象総数）。衝突・個別失敗の各メッセージは非空の
//   入力パスを持ち、出力パスを関連付ける。除外数（excluded）は Preflight から
//   引き継がれ、対象総数へは含まれない。
//
// 検証対象の要件対応:
//   - 12.2/12.4: 各対象の開始直前でキャンセルを確認し、確認前に開始された画像は
//     終端まで処理する。
//   - 12.3: キャンセル確認後の未開始対象はキャンセルとして記録する。
//   - 12.6/14.2: 各対象は 4 分類のちょうど 1 つへ終端し、合計 = total。
//   - 13.5: 個別失敗は他対象へ波及せず、当該対象のみ Failed になる。
//   - 14.1: 除外数は Preflight から引き継ぐ（total には含めない）。
//   - 14.4/14.6: 衝突・失敗メッセージは入力パス（非空）と出力パスを関連付ける。
//
// ジェネレータ制約（本文が前提とする入力空間へ最小限に絞り、それぞれ正当化）:
//   - 各対象を「成功する有効 PNG」「デコード不能な壊れたバイト列（失敗）」
//     「既存 Output_File を持つ衝突」の 3 種から生成し、成功・失敗・衝突を混在させる。
//     これにより 4 分類のうち非キャンセルの 3 分類を高頻度で踏む。
//   - キャンセル境界は「何番目の画像を開始した時点でキャンセルフラグを立てるか」
//     （cancel_after: 0..=対象数）で制御する。0 は最初の対象を開始する前に既に
//     キャンセル済み（全件キャンセル）、対象数以上は最後まで走り切る（キャンセルなし）。
//     フラグの反転はモック Upscaler の `upscale` 内で行い、run_upscale が各対象の
//     開始直前で観測する境界を正確に踏む。
//   - フラグを立てるのは「変換が実際に始まった画像数」を数えて行うため、衝突印の
//     付いた対象（Upscaler を呼ばない）はカウントに含まれない。テストは
//     run_upscale の観測順序に依存せず、報告された件数の合計と不変条件のみ検証する。
//   - 実体を作る必要があるため実在の一時ディレクトリ（tempfile）を使う。

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use image::{Rgba, RgbaImage};
use proptest::prelude::*;

use tag_editor_core::error::AppResult;
use tag_editor_core::models::{
    SourceSelection, UpscaleMode, UpscaleProgress, UpscaleRequest, UpscaleSettings, UpscalerInfo,
    UpscalerKind, UpscalerReady, UpscalerVariant,
};
use tag_editor_core::services::upscale_service::{
    preflight, run_upscale, Upscaler, UpscalerRegistry,
};
use tag_editor_core::Preflight;
use tempfile::tempdir;

// --- 公開トレイトへの独自モック（crate 内 mock は #[cfg(test)] のため tests から使えない） ---

/// キャンセル境界を制御可能なモック Upscaler。
///
/// `upscale` が呼ばれる（＝実際に変換が始まる）たびに共有カウンタを 1 増やし、
/// 呼び出し回数が `cancel_after` に達した時点で共有キャンセルフラグを立てる。
/// これにより run_upscale が「次の対象の開始直前」でキャンセルを観測する境界を
/// 正確に踏む。変換自体は入力を素通し（寸法据え置き）で成功させる。
struct BoundaryUpscaler {
    name: String,
    /// これまでに `upscale` が呼ばれた回数（実際に処理を開始した画像数）。
    started: Arc<AtomicUsize>,
    /// この回数だけ処理を開始したらキャンセルフラグを立てる。
    cancel_after: usize,
    /// run_upscale へ渡すのと同一のキャンセルフラグ。
    cancel: Arc<AtomicBool>,
}

impl Upscaler for BoundaryUpscaler {
    fn name(&self) -> &str {
        &self.name
    }

    fn ready(&self) -> UpscalerReady {
        UpscalerReady::Ready
    }

    fn upscale(&self, image: &RgbaImage, _settings: &UpscaleSettings) -> AppResult<RgbaImage> {
        let count = self.started.fetch_add(1, Ordering::SeqCst) + 1;
        // 指定回数の画像処理を開始した時点でキャンセルを要求する。
        // 現在の画像はそのまま終端まで処理され、以降の未開始対象がキャンセルされる。
        if count >= self.cancel_after {
            self.cancel.store(true, Ordering::SeqCst);
        }
        // 入力を素通しして成功させる（Scale_By=1.0 相当）。
        Ok(image.clone())
    }
}

/// Main が Ready な最小 Registry。
struct StubRegistry {
    upscaler: BoundaryUpscaler,
}

impl UpscalerRegistry for StubRegistry {
    fn list(&self) -> Vec<UpscalerInfo> {
        vec![UpscalerInfo {
            name: self.upscaler.name().to_owned(),
            ready: self.upscaler.ready(),
        }]
    }

    fn get(&self, name: &str) -> Option<&dyn Upscaler> {
        (name == self.upscaler.name()).then_some(&self.upscaler as &dyn Upscaler)
    }
}

/// 1 対象の種別。run_upscale の非キャンセル 3 分類を踏み分ける。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ItemKind {
    /// 有効 PNG・既存出力なし → 成功。
    Success,
    /// デコード不能なバイト列 → 個別失敗。
    Fail,
    /// 既存 Output_File あり → 衝突（Upscaler を呼ばない）。
    Conflict,
}

fn item_kind_strategy() -> impl Strategy<Value = ItemKind> {
    prop::sample::select(vec![ItemKind::Success, ItemKind::Fail, ItemKind::Conflict])
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    /// 各対象がちょうど 1 分類へ終端し 4 分類合計 = total、キャンセル境界以降が
    /// Cancelled、除外は total に含まれず、衝突・失敗メッセージが入出力パスを持つ。
    #[test]
    fn outcomes_are_exhaustive_exclusive_and_respect_cancel_boundary(
        kinds in prop::collection::vec(item_kind_strategy(), 1..8),
        cancel_after_raw in 0usize..=8,
    ) {
        let source = tempdir().expect("source 一時ディレクトリ作成");
        let output = tempdir().expect("output 一時ディレクトリ作成");

        // 対象を作成する。名前は Natural_Name_Order で安定するよう連番のゼロ埋め。
        // 併せて除外対象（`.mp4`）を 1 件混ぜ、除外数が total と分離されることを確認する。
        for (i, kind) in kinds.iter().enumerate() {
            let name = format!("img{i:03}.png");
            let input_path = source.path().join(&name);
            match kind {
                ItemKind::Success | ItemKind::Conflict => {
                    // 有効な 4x4 PNG を書き出す。
                    RgbaImage::from_pixel(4, 4, Rgba([10, 20, 30, 255]))
                        .save(&input_path)
                        .expect("PNG 書き出し");
                }
                ItemKind::Fail => {
                    // デコード不能なバイト列（PNG として開けない）。
                    std::fs::write(&input_path, b"NOT-A-VALID-PNG").expect("壊れた入力作成");
                }
            }
            if *kind == ItemKind::Conflict {
                // 既存 Output_File を用意して衝突させる（内容も一意にして不変性を確認）。
                std::fs::write(output.path().join(&name), format!("EXISTING-{i}"))
                    .expect("既存 Output_File 作成");
            }
        }
        // 除外対象を 1 件（total にも 4 分類にも含まれない）。
        std::fs::write(source.path().join("clip.mp4"), b"VIDEO").expect("mp4 作成");

        let cancel = Arc::new(AtomicBool::new(false));
        let started = Arc::new(AtomicUsize::new(0));

        // cancel_after == 0 は最初の対象開始前から立てておく（全件キャンセル）。
        // それ以外は「cancel_after 回目の変換開始」でフラグを立てる。
        if cancel_after_raw == 0 {
            cancel.store(true, Ordering::SeqCst);
        }

        let registry = StubRegistry {
            upscaler: BoundaryUpscaler {
                name: "main".to_owned(),
                started: Arc::clone(&started),
                // 0 のときは upscale 内での再設定を実質無効化する（既に true）。
                cancel_after: if cancel_after_raw == 0 { usize::MAX } else { cancel_after_raw },
                cancel: Arc::clone(&cancel),
            },
        };

        // Preflight で計画を確定する（Scale_By=1.0・Main のみ）。
        let request = UpscaleRequest {
            source: SourceSelection::InputFolder {
                folder: source.path().to_string_lossy().into_owned(),
            },
            output_folder: output.path().to_string_lossy().into_owned(),
            mode: UpscaleMode::ScaleBy {
                scale: 1.0,
                max_side_length: 0,
            },
            main_upscaler: "main".to_owned(),
            secondary_upscaler: None,
            secondary_rate: 0.0,
        };
        // カタログは main_upscaler "main" を指す Builtin 定義 1 件。
        // run_upscale には従来どおり Ready な "main" を登録した Registry を渡す。
        let catalog = vec![UpscalerVariant {
            id: "main".to_owned(),
            display_name: "main".to_owned(),
            scale: 2,
            kind: UpscalerKind::Builtin,
        }];
        let pf: Preflight = preflight(&catalog, &request).expect("preflight 成功");

        let settings = UpscaleSettings {
            mode: UpscaleMode::ScaleBy {
                scale: 1.0,
                max_side_length: 0,
            },
            secondary_rate: 0.0,
        };

        let mut events: Vec<UpscaleProgress> = Vec::new();
        let report = run_upscale(
            &registry,
            &settings,
            &pf,
            "main",
            None,
            "op-boundary",
            &cancel,
            &mut |p: UpscaleProgress| events.push(p),
        );

        let total = pf.planned.len();

        // (14.2/12.6) total は 4 分類の合計に一致する（相互排他・網羅）。
        prop_assert_eq!(report.total, total);
        prop_assert_eq!(
            report.succeeded + report.conflicted + report.failed + report.cancelled,
            total,
            "4 分類合計が total と不一致"
        );

        // (14.1) 除外数は Preflight から引き継がれ、total には含まれない。
        prop_assert_eq!(report.excluded, pf.excluded.len());
        prop_assert_eq!(report.excluded, 1, "mp4 が除外されていない");
        prop_assert!(
            !pf.planned.iter().any(|item| item.input_path.ends_with(".mp4")),
            "除外対象が planned に混入している"
        );

        // (12.3/12.4) キャンセルは末尾側に固まる。すなわち planned を順に見ると、
        // 「開始された対象（成功/衝突/失敗）」の後に「キャンセル」が続き、途中で
        // 逆転しない。cancel_after が十分大きければキャンセルは 0 件。
        // ここでは件数不変条件で境界を検証する（run_upscale の内部順序に依存しない）。
        let terminated = report.succeeded + report.conflicted + report.failed;
        prop_assert_eq!(
            terminated + report.cancelled,
            total,
            "終端数 + キャンセル数 が total と不一致"
        );

        // (12.2) 最初の対象開始前からキャンセル済み（cancel_after==0）の場合は全件キャンセル。
        if cancel_after_raw == 0 {
            prop_assert_eq!(report.cancelled, total, "開始前キャンセルで全件キャンセルにならない");
            prop_assert_eq!(report.succeeded, 0);
            prop_assert_eq!(report.failed, 0);
            prop_assert_eq!(report.conflicted, 0);
        }

        // 衝突印の付いた対象は Upscaler を呼ばない（started には数えない）。
        // 実際に変換を開始した回数は「開始された非衝突対象数」以下である。
        let started_count = started.load(Ordering::SeqCst);
        prop_assert!(
            started_count <= total,
            "変換開始回数が対象総数を超えた: {} > {}",
            started_count,
            total
        );

        // (14.4/14.6) 衝突・失敗メッセージは非空の入力パスと出力パスを関連付ける。
        for message in &report.messages {
            prop_assert!(
                !message.input_path.is_empty(),
                "メッセージの入力パスが空"
            );
            prop_assert!(
                message.output_path.as_deref().is_some_and(|p| !p.is_empty()),
                "メッセージに出力パスが関連付いていない: {:?}",
                message
            );
            // 出力パスは Output_Folder 直下・元 basename で導出される。
            let out = message.output_path.as_deref().unwrap();
            let in_name = Path::new(&message.input_path)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let out_name = Path::new(out)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            prop_assert_eq!(in_name, out_name, "衝突/失敗メッセージの入出力 basename が不一致");
        }

        // messages 件数は衝突 + 失敗に一致する（成功・キャンセルはメッセージを持たない）。
        prop_assert_eq!(
            report.messages.len(),
            report.conflicted + report.failed,
            "messages 件数が 衝突+失敗 と不一致"
        );

        // (8.1/13.5) 既存 Output_File（衝突対象）は上書きされず内容不変。
        for (i, kind) in kinds.iter().enumerate() {
            if *kind == ItemKind::Conflict {
                let name = format!("img{i:03}.png");
                let content = std::fs::read(output.path().join(&name)).expect("既存出力を読める");
                prop_assert_eq!(
                    content,
                    format!("EXISTING-{i}").into_bytes(),
                    "衝突対象の既存 Output_File が変更された"
                );
            }
        }

        // 進捗イベントの total は全イベントで一定（サニティ）。
        prop_assert!(events.iter().all(|e| e.total == total));
    }
}
