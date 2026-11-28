// Heartbeat の単体テスト（onnx-gpu-inference 要件 13.1, 13.2, 13.3, 13.5, 13.6）。
//
// `run_upscale_with_heartbeat` に短い間隔を注入し、遅延付きモックで検証する。

use image::{Rgba, RgbaImage};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use tag_editor_core::error::AppResult;
use tag_editor_core::models::{
    SourceSelection, UpscaleMode, UpscaleProgress, UpscaleReport, UpscaleRequest, UpscaleSettings,
    UpscalerInfo, UpscalerKind, UpscalerReady, UpscalerVariant,
};
use tag_editor_core::services::upscale_service::{
    preflight, run_upscale_with_heartbeat, Upscaler, UpscalerRegistry,
};
use tempfile::tempdir;

/// 遅延付きの恒等 Upscaler。`cancel_on_first` が Some なら初回呼び出し中にフラグを立てる。
struct SlowUpscaler<'a> {
    delay: Duration,
    calls: AtomicUsize,
    cancel_on_first: Option<&'a AtomicBool>,
}

impl Upscaler for SlowUpscaler<'_> {
    fn name(&self) -> &str {
        "main"
    }

    fn ready(&self) -> UpscalerReady {
        UpscalerReady::Ready
    }

    fn upscale(&self, image: &RgbaImage, _settings: &UpscaleSettings) -> AppResult<RgbaImage> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            if let Some(flag) = self.cancel_on_first {
                flag.store(true, Ordering::SeqCst);
            }
        }
        std::thread::sleep(self.delay);
        Ok(image.clone())
    }
}

struct OneRegistry<'a>(SlowUpscaler<'a>);

impl UpscalerRegistry for OneRegistry<'_> {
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

/// 画像 `count` 件で実行する。(イベント列, 報告, Upscaler 呼び出し回数, 出力フォルダ内ファイル数)。
fn run(
    count: usize,
    delay: Duration,
    interval: Duration,
    cancel_during_first: bool,
) -> (Vec<UpscaleProgress>, UpscaleReport, usize, usize) {
    let source = tempdir().expect("source 作成");
    let output = tempdir().expect("output 作成");
    for i in 0..count {
        write_png(source.path(), &format!("img{i:04}.png"));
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
    let cancel = AtomicBool::new(false);
    let registry = OneRegistry(SlowUpscaler {
        delay,
        calls: AtomicUsize::new(0),
        cancel_on_first: cancel_during_first.then_some(&cancel),
    });
    let mut events = Vec::new();
    let report = run_upscale_with_heartbeat(
        &registry,
        &settings(),
        &pf,
        "main",
        None,
        "op-unit",
        &cancel,
        &mut |p| events.push(p),
        interval,
    );
    let calls = registry.0.calls.load(Ordering::SeqCst);
    let outputs = std::fs::read_dir(output.path()).map_or(0, |d| d.count());
    (events, report, calls, outputs)
}

/// 間隔 50 ms・遅延 400 ms で Heartbeat が 3 回以上通知され、内容が開始イベントと同一（13.1, 13.2）。
#[test]
fn heartbeat_fires_repeatedly_with_start_event_content() {
    let (events, report, _, _) = run(
        1,
        Duration::from_millis(400),
        Duration::from_millis(50),
        false,
    );
    assert_eq!(report.succeeded, 1);

    // events: 初期, 開始, Heartbeat..., 終端
    assert!(
        events.len() >= 2 + 3 + 1 - 1,
        "イベント数: {}",
        events.len()
    );
    let start = &events[1];
    assert_eq!(start.done, 0);
    assert!(start.current.is_some());

    let beats: Vec<&UpscaleProgress> = events[2..events.len() - 1].iter().collect();
    assert!(beats.len() >= 3, "Heartbeat が 3 回未満: {}", beats.len());
    for beat in beats {
        assert_eq!(beat, start, "Heartbeat の内容が開始イベントと異なる");
    }
    let last = events.last().unwrap();
    assert_eq!(last.done, 1);
}

/// 変換中にキャンセルしても現在の画像は終端まで処理され、後続は開始されない（13.6）。
#[test]
fn cancel_during_conversion_finishes_current_image_only() {
    let (events, report, calls, outputs) = run(
        3,
        Duration::from_millis(120),
        Duration::from_millis(50),
        true,
    );
    assert_eq!(report.total, 3);
    assert_eq!(report.succeeded, 1, "現在の画像は終端まで処理される");
    assert_eq!(report.cancelled, 2, "以降の画像はキャンセル");
    assert_eq!(calls, 1, "後続の画像で変換が開始されてはならない");
    assert_eq!(outputs, 1, "出力は現在の画像の 1 件のみ");
    assert_eq!(events.last().unwrap().done, 3);
}
