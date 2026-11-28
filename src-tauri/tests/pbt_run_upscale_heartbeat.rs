// Feature: onnx-gpu-inference, Property 20: Heartbeat 導入後の進捗イベントの不変条件
// Feature: onnx-gpu-inference, Property 21: 変換のパニックは個別失敗になる
//
// Validates: Requirements 13.2, 13.3, 13.5, 13.6
//
// 対象: `tag_editor_core::services::upscale_service::run_upscale_with_heartbeat`
// （`run_upscale` の本体。Heartbeat 間隔を注入できる）。
//
// Property 20: 任意の画像集合（衝突を含む）と任意の短い注入間隔に対し、
//   - done は単調非減少、全イベントで done <= total
//   - done が増加するイベントはちょうど画像数
//   - 最後のイベントは done == total
//   - operation_id と total は全イベントで一定
//   - done が増加したイベントの直後に、同じ画像の Heartbeat は現れない
// Property 21: 任意の位置でパニックする Upscaler でも run_upscale はパニックせず、
//   パニックした画像は個別失敗、他の画像は処理され、4 分類の合計は total に一致する。
//
// ジェネレータ制約:
//   - 反復を遅くしないため、変換の遅延は 0〜4 ms、注入間隔は 1〜3 ms に絞る。
//   - 画像は 2x2 の PNG（成功）または既存 Output_File あり（衝突）。

use image::{Rgba, RgbaImage};
use proptest::prelude::*;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use tag_editor_core::error::AppResult;
use tag_editor_core::models::{
    SourceSelection, UpscaleMode, UpscaleProgress, UpscaleRequest, UpscaleSettings, UpscalerInfo,
    UpscalerKind, UpscalerReady, UpscalerVariant,
};
use tag_editor_core::services::upscale_service::{
    preflight, run_upscale_with_heartbeat, Upscaler, UpscalerRegistry,
};
use tempfile::tempdir;

/// 遅延付きで、指定番目（0 始まりの呼び出し順）の呼び出しでパニックする Upscaler。
struct SlowPanicUpscaler {
    delay: Duration,
    panic_at: Option<usize>,
    calls: AtomicUsize,
}

impl Upscaler for SlowPanicUpscaler {
    fn name(&self) -> &str {
        "main"
    }

    fn ready(&self) -> UpscalerReady {
        UpscalerReady::Ready
    }

    fn upscale(&self, image: &RgbaImage, _settings: &UpscaleSettings) -> AppResult<RgbaImage> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(self.delay);
        if self.panic_at == Some(n) {
            panic!("テスト用の意図的なパニック");
        }
        Ok(image.clone())
    }
}

struct OneRegistry(SlowPanicUpscaler);

impl UpscalerRegistry for OneRegistry {
    fn list(&self) -> Vec<UpscalerInfo> {
        vec![UpscalerInfo {
            name: "main".to_owned(),
            ready: UpscalerReady::Ready,
        }]
    }

    fn get(&self, name: &str) -> Option<&dyn Upscaler> {
        (name == "main").then_some(&self.0 as &dyn Upscaler)
    }
}

fn settings() -> UpscaleSettings {
    UpscaleSettings {
        mode: UpscaleMode::ScaleBy {
            scale: 1.0,
            max_side_length: 0,
        },
        secondary_rate: 0.0,
    }
}

fn write_png(dir: &Path, name: &str) {
    RgbaImage::from_pixel(2, 2, Rgba([10, 20, 30, 255]))
        .save(dir.join(name))
        .expect("入力 PNG の書き出しに失敗");
}

/// 画像 `conflicts.len()` 件を用意して実行し、(イベント列, 報告, planned 入力パス列) を返す。
fn run(
    conflicts: &[bool],
    delay: Duration,
    panic_at: Option<usize>,
    interval: Duration,
) -> (
    Vec<UpscaleProgress>,
    tag_editor_core::models::UpscaleReport,
    Vec<String>,
) {
    let source = tempdir().expect("source 作成");
    let output = tempdir().expect("output 作成");
    for (i, conflict) in conflicts.iter().enumerate() {
        let name = format!("img{i:04}.png");
        write_png(source.path(), &name);
        if *conflict {
            std::fs::write(output.path().join(&name), b"EXISTING").expect("既存出力作成");
        }
    }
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
    let catalog = vec![UpscalerVariant {
        id: "main".to_owned(),
        display_name: "main".to_owned(),
        scale: 2,
        kind: UpscalerKind::Builtin,
    }];
    let pf = preflight(&catalog, &request).expect("preflight 成功");
    let planned: Vec<String> = pf.planned.iter().map(|p| p.input_path.clone()).collect();
    let registry = OneRegistry(SlowPanicUpscaler {
        delay,
        panic_at,
        calls: AtomicUsize::new(0),
    });
    let mut events = Vec::new();
    let cancel = AtomicBool::new(false);
    let report = run_upscale_with_heartbeat(
        &registry,
        &settings(),
        &pf,
        "main",
        None,
        "op-hb",
        &cancel,
        &mut |p| events.push(p),
        interval,
    );
    (events, report, planned)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    /// Property 20: Heartbeat 導入後の進捗イベントの不変条件。
    #[test]
    fn heartbeat_progress_invariants(
        conflicts in prop::collection::vec(any::<bool>(), 1..5),
        delay_ms in 0u64..5,
        interval_ms in 1u64..4,
    ) {
        let total = conflicts.len();
        let (events, report, _) = run(
            &conflicts,
            Duration::from_millis(delay_ms),
            None,
            Duration::from_millis(interval_ms),
        );
        prop_assert_eq!(report.total, total);

        let dones: Vec<usize> = events.iter().map(|e| e.done).collect();
        // done は単調非減少で、全イベントで total 以下。
        prop_assert!(dones.windows(2).all(|w| w[0] <= w[1]), "done 非単調: {:?}", dones);
        prop_assert!(dones.iter().all(|&d| d <= total), "done > total: {:?}", dones);
        // 増加するイベントはちょうど画像数（1 回に 1 ずつ）。
        let increases = dones.windows(2).filter(|w| w[1] > w[0]).count();
        prop_assert_eq!(increases, total, "増加イベント数が画像数と不一致: {:?}", dones);
        // 最後のイベントは done == total。
        prop_assert_eq!(*dones.last().unwrap(), total);
        // operation_id と total は一定。
        prop_assert!(events.iter().all(|e| e.operation_id == "op-hb" && e.total == total));

        // done が増加したイベントの直後に、同じ画像（同じ current）のイベントは現れない
        // （次は次の画像の開始イベント、または末尾）。
        for i in 1..events.len() {
            if events[i].done > events[i - 1].done {
                if let Some(next) = events.get(i + 1) {
                    prop_assert!(
                        next.current != events[i].current,
                        "終端イベント後に同じ画像のイベントが現れた: {:?}",
                        events
                    );
                }
            }
        }
    }

    /// Property 21: 変換のパニックは個別失敗になる。
    #[test]
    fn conversion_panic_becomes_item_failure(
        count in 1usize..5,
        panic_seed in 0usize..100,
        delay_ms in 0u64..5,
        interval_ms in 1u64..4,
    ) {
        let panic_at = panic_seed % count;
        // 衝突なし: すべての画像が変換器を呼ぶため、呼び出し順 = 画像順になる。
        let conflicts = vec![false; count];
        let (_events, report, _) = run(
            &conflicts,
            Duration::from_millis(delay_ms),
            Some(panic_at),
            Duration::from_millis(interval_ms),
        );
        prop_assert_eq!(report.total, count);
        prop_assert_eq!(report.failed, 1, "パニックした画像だけが失敗のはず");
        prop_assert_eq!(report.succeeded, count - 1, "他の画像は処理される");
        prop_assert_eq!(
            report.succeeded + report.conflicted + report.failed + report.cancelled,
            count
        );
        prop_assert!(report
            .messages
            .iter()
            .any(|m| m.reason.contains("内部エラーで変換が中断されました")));
    }
}
