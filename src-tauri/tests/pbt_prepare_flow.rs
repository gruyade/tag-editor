// Feature: onnx-gpu-inference, Property 19: Prepare_Step の順序と失敗時の全体エラー
//
// Validates: Requirements 3.3, 11.2, 11.3, 11.4
//
// 対象: `tag_editor_core::commands::adapters::run_upscale_job` の Prepare_Step と
//       Report.devices の格納。
//
// プロパティ本文:
//   任意の Main / 任意の Secondary（Registry 登録の有無、prepare の成否と失敗種別を含む）に対し、
//     * prepare は Main → Secondary の順に、登録済みのものだけ最大 1 回ずつ呼ばれる
//     * 最初の失敗で打ち切り、後続の prepare は呼ばれない
//     * 失敗時はジョブ全体が Err（種別は原因の kind を保ち、メッセージに
//       「<名称> の読み込みに失敗しました」を含む）で、upscale は 1 度も呼ばれず、
//       進捗イベントも出ず、Output_Folder にファイルを作らない
//     * 全 prepare 成功時は、すべての prepare が最初の upscale より前に完了し、Report は Ok
//
// 設計上の補足:
//   - DL を発生させないよう、カタログは Builtin 種別だけで構成する
//     （Registry 側にはテスト内モックを登録する）。
//   - 呼び出し順は全モックが共有するログ（Mutex<Vec<String>>）で記録する。

use std::sync::{Arc, Mutex};

use image::{Rgba, RgbaImage};
use proptest::prelude::*;
use tempfile::tempdir;

use tag_editor_core::commands::adapters::run_upscale_job;
use tag_editor_core::commands::{
    CancelRegistry, RecordingUpscaleEmitter, RecordingUpscalerDownloadEmitter,
};
use tag_editor_core::models::{
    InferenceBackend, SourceSelection, UpscaleMode, UpscaleReport, UpscaleRequest, UpscaleSettings,
    UpscalerInfo, UpscalerKind, UpscalerReady, UpscalerVariant,
};
use tag_editor_core::services::ort_runtime::BackendInfo;
use tag_editor_core::services::upscale_service::{
    EmptyUpscalerRegistry, Upscaler, UpscalerRegistry,
};
use tag_editor_core::services::upscaler_download::{ActiveDownloads, FetchError, WeightFetcher};
use tag_editor_core::{AppError, AppErrorKind, AppResult};

/// 呼ばれると失敗するフェッチャ（Builtin のみのため呼ばれないはず）。
struct NeverFetcher;

impl WeightFetcher for NeverFetcher {
    fn fetch(
        &self,
        _url: &str,
        _timeout: std::time::Duration,
        _out: &mut dyn std::io::Write,
        _cancel: &std::sync::atomic::AtomicBool,
        _on_progress: &mut dyn FnMut(u64, Option<u64>),
    ) -> Result<u64, FetchError> {
        Err(FetchError::Other("DL は発生しないはず".into()))
    }
}

/// 呼び出し順を共有ログへ記録するモック。`prepare` の成否と `backend` を指定できる。
struct MockUpscaler {
    id: String,
    log: Arc<Mutex<Vec<String>>>,
    prepare_error: Option<AppErrorKind>,
    backend: Option<BackendInfo>,
}

impl Upscaler for MockUpscaler {
    fn name(&self) -> &str {
        &self.id
    }

    fn ready(&self) -> UpscalerReady {
        UpscalerReady::Ready
    }

    fn prepare(&self) -> AppResult<()> {
        self.log
            .lock()
            .unwrap()
            .push(format!("prepare:{}", self.id));
        match &self.prepare_error {
            Some(kind) => Err(AppError::new(kind.clone(), "原因（テスト）")),
            None => Ok(()),
        }
    }

    fn backend(&self) -> Option<BackendInfo> {
        self.backend.clone()
    }

    fn upscale(&self, image: &RgbaImage, _settings: &UpscaleSettings) -> AppResult<RgbaImage> {
        self.log
            .lock()
            .unwrap()
            .push(format!("upscale:{}", self.id));
        // 倍率 1.0 の ScaleBy では Target_Dims が入力寸法と等しいため複製を返す。
        Ok(image.clone())
    }
}

/// モックの一覧から名称で引く Registry。
struct MockRegistry {
    upscalers: Vec<MockUpscaler>,
}

impl UpscalerRegistry for MockRegistry {
    fn list(&self) -> Vec<UpscalerInfo> {
        self.upscalers
            .iter()
            .map(|u| UpscalerInfo {
                name: u.id.clone(),
                ready: UpscalerReady::Ready,
            })
            .collect()
    }

    fn get(&self, name: &str) -> Option<&dyn Upscaler> {
        self.upscalers
            .iter()
            .find(|u| u.id == name)
            .map(|u| u as &dyn Upscaler)
    }
}

/// Builtin 種別だけのカタログ（DL が発生しない）。
fn builtin_catalog(ids: &[&str]) -> Vec<UpscalerVariant> {
    ids.iter()
        .map(|id| UpscalerVariant {
            id: (*id).to_string(),
            display_name: (*id).to_string(),
            scale: 1,
            kind: UpscalerKind::Builtin,
        })
        .collect()
}

fn write_images(dir: &std::path::Path, count: usize) {
    for i in 0..count {
        RgbaImage::from_pixel(4, 4, Rgba([10, 20, 30, 255]))
            .save(dir.join(format!("img{i}.png")))
            .expect("PNG 書き出し");
    }
}

fn request(
    main: &str,
    secondary: Option<&str>,
    rate: f64,
    src: &std::path::Path,
    out: &std::path::Path,
) -> UpscaleRequest {
    UpscaleRequest {
        source: SourceSelection::InputFolder {
            folder: src.to_string_lossy().into_owned(),
        },
        output_folder: out.to_string_lossy().into_owned(),
        mode: UpscaleMode::ScaleBy {
            scale: 1.0,
            max_side_length: 0,
        },
        main_upscaler: main.to_string(),
        secondary_upscaler: secondary.map(str::to_string),
        secondary_rate: rate,
    }
}

/// ジョブを実行して完了通知（ちょうど 1 回）と進捗イベント数を返す。
fn run_job(
    registry: &dyn UpscalerRegistry,
    catalog: &[UpscalerVariant],
    req: &UpscaleRequest,
    base: &std::path::Path,
) -> (AppResult<UpscaleReport>, usize) {
    let cancel_registry = CancelRegistry::new();
    let active = ActiveDownloads::new();
    let mut emitter = RecordingUpscaleEmitter::new();
    let mut dl_emitter = RecordingUpscalerDownloadEmitter::new();
    let mut completed: Vec<AppResult<UpscaleReport>> = Vec::new();
    run_upscale_job(
        registry,
        catalog,
        &cancel_registry,
        &NeverFetcher,
        &active,
        base,
        req,
        "op-prepare",
        &mut emitter,
        &mut dl_emitter,
        &mut |r| completed.push(r),
    );
    assert_eq!(completed.len(), 1, "完了通知はちょうど 1 回");
    (completed.pop().unwrap(), emitter.events.len())
}

/// prepare の挙動（失敗種別は ModelLoad / NotFound / InvalidInput から選ぶ）。
#[derive(Debug, Clone, Copy)]
enum PrepareBehavior {
    Ok,
    FailModelLoad,
    FailNotFound,
    FailInvalidInput,
}

impl PrepareBehavior {
    fn error_kind(self) -> Option<AppErrorKind> {
        match self {
            PrepareBehavior::Ok => None,
            PrepareBehavior::FailModelLoad => Some(AppErrorKind::ModelLoad),
            PrepareBehavior::FailNotFound => Some(AppErrorKind::NotFound),
            PrepareBehavior::FailInvalidInput => Some(AppErrorKind::InvalidInput),
        }
    }
}

fn behavior_strategy() -> impl Strategy<Value = PrepareBehavior> {
    prop_oneof![
        Just(PrepareBehavior::Ok),
        Just(PrepareBehavior::FailModelLoad),
        Just(PrepareBehavior::FailNotFound),
        Just(PrepareBehavior::FailInvalidInput),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    // Feature: onnx-gpu-inference, Property 19: Prepare_Step の順序と失敗時の全体エラー
    // **Validates: Requirements 3.3, 11.2, 11.3, 11.4**
    #[test]
    fn prepare_step_order_and_whole_job_error(
        main_registered in any::<bool>(),
        main_behavior in behavior_strategy(),
        // None = Secondary 無し。Some((登録の有無, 挙動, 混合率の刻み))。
        secondary in prop::option::of((any::<bool>(), behavior_strategy(), 1u32..=20)),
        image_count in 1usize..=3,
    ) {
        let base = tempdir().unwrap();
        let source = tempdir().unwrap();
        let output = tempdir().unwrap();
        write_images(source.path(), image_count);

        let log = Arc::new(Mutex::new(Vec::<String>::new()));
        let mk = |id: &str, behavior: PrepareBehavior| MockUpscaler {
            id: id.to_string(),
            log: Arc::clone(&log),
            prepare_error: behavior.error_kind(),
            backend: None,
        };

        let mut upscalers = Vec::new();
        if main_registered {
            upscalers.push(mk("main-up", main_behavior));
        }
        if let Some((registered, behavior, _)) = secondary {
            if registered {
                upscalers.push(mk("sec-up", behavior));
            }
        }
        let registry = MockRegistry { upscalers };
        let catalog = builtin_catalog(&["main-up", "sec-up"]);
        let rate = secondary.map_or(0.0, |(_, _, steps)| f64::from(steps) * 0.05);
        let req = request(
            "main-up",
            secondary.map(|_| "sec-up"),
            rate,
            source.path(),
            output.path(),
        );

        // 期待する prepare 列: Main → Secondary、登録済みのみ。最初の失敗で打ち切る。
        let mut candidates: Vec<(&str, PrepareBehavior)> = Vec::new();
        if main_registered {
            candidates.push(("main-up", main_behavior));
        }
        if let Some((true, behavior, _)) = secondary {
            candidates.push(("sec-up", behavior));
        }
        let mut expected_prepares: Vec<String> = Vec::new();
        let mut first_failure: Option<(&str, AppErrorKind)> = None;
        for (id, behavior) in &candidates {
            expected_prepares.push(format!("prepare:{id}"));
            if let Some(kind) = behavior.error_kind() {
                first_failure = Some((id, kind));
                break;
            }
        }

        let (result, progress_events) = run_job(&registry, &catalog, &req, base.path());
        let log = log.lock().unwrap().clone();
        let prepares: Vec<String> = log.iter().filter(|l| l.starts_with("prepare:")).cloned().collect();
        prop_assert_eq!(&prepares, &expected_prepares);

        match first_failure {
            Some((id, kind)) => {
                let err = result.expect_err("prepare 失敗は全体エラー");
                prop_assert_eq!(err.kind, kind);
                let expected_msg = format!("{id} の読み込みに失敗しました");
                prop_assert!(err.message.contains(&expected_msg), "メッセージ: {}", err.message);
                // upscale は呼ばれず、進捗もなく、出力も作られない。
                prop_assert!(log.iter().all(|l| l.starts_with("prepare:")));
                prop_assert_eq!(progress_events, 0);
                prop_assert_eq!(std::fs::read_dir(output.path()).unwrap().count(), 0);
            }
            None => {
                let report = result.expect("prepare 全成功（または対象なし）は Ok");
                prop_assert_eq!(report.total, image_count);
                // すべての prepare が最初の upscale より前に完了している。
                if let Some(first_upscale) = log.iter().position(|l| l.starts_with("upscale:")) {
                    prop_assert!(log[first_upscale..].iter().all(|l| l.starts_with("upscale:")));
                }
                // Main が未登録なら変換未対応、登録済みなら変換される。
                if !main_registered {
                    prop_assert_eq!(report.unsupported, image_count);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 単体テスト
// ---------------------------------------------------------------------------

/// BackendInfo の組み立て。
fn gpu_info() -> BackendInfo {
    BackendInfo {
        backend: InferenceBackend::GpuDirectMl,
        fallback_reasons: Vec::new(),
    }
}

fn cpu_info() -> BackendInfo {
    BackendInfo {
        backend: InferenceBackend::Cpu,
        fallback_reasons: vec!["DirectML 非対応（テスト）".to_string()],
    }
}

/// 指定 backend を返すモックで run_upscale_job を実行し、Report を返す。
fn run_with_backends(
    main_backend: Option<BackendInfo>,
    secondary: Option<(&str, Option<BackendInfo>)>,
) -> UpscaleReport {
    let base = tempdir().unwrap();
    let source = tempdir().unwrap();
    let output = tempdir().unwrap();
    write_images(source.path(), 2);
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut upscalers = vec![MockUpscaler {
        id: "main-up".into(),
        log: Arc::clone(&log),
        prepare_error: None,
        backend: main_backend,
    }];
    // Main と同一 ID の場合は登録を重複させない。
    if let Some((id, backend)) = &secondary {
        if *id != "main-up" {
            upscalers.push(MockUpscaler {
                id: (*id).to_string(),
                log: Arc::clone(&log),
                prepare_error: None,
                backend: backend.clone(),
            });
        }
    }
    let registry = MockRegistry { upscalers };
    let catalog = builtin_catalog(&["main-up", "sec-up"]);
    let req = request(
        "main-up",
        secondary.as_ref().map(|(id, _)| *id),
        if secondary.is_some() { 0.5 } else { 0.0 },
        source.path(),
        output.path(),
    );
    let (result, _) = run_job(&registry, &catalog, &req, base.path());
    result.expect("ジョブは Ok")
}

#[test]
fn empty_registry_is_not_a_job_error_and_marks_all_unsupported() {
    let base = tempdir().unwrap();
    let source = tempdir().unwrap();
    let output = tempdir().unwrap();
    write_images(source.path(), 3);
    let catalog = builtin_catalog(&["main-up"]);
    let req = request("main-up", None, 0.0, source.path(), output.path());

    let (result, _) = run_job(&EmptyUpscalerRegistry, &catalog, &req, base.path());

    let report = result.expect("空 Registry でも全体エラーにならない");
    assert_eq!(report.total, 3);
    assert_eq!(report.unsupported, 3);
    assert_eq!(report.failed, 3);
    assert_eq!(report.succeeded, 0);
    assert!(report.devices.is_empty());
}

#[test]
fn devices_contains_main_backend_only() {
    let report = run_with_backends(Some(gpu_info()), None);
    assert_eq!(report.devices.len(), 1);
    assert_eq!(report.devices[0].upscaler, "main-up");
    assert_eq!(
        report.devices[0].device.backend,
        InferenceBackend::GpuDirectMl
    );
    assert_eq!(report.devices[0].device.label, "GPU (DirectML)");
}

#[test]
fn devices_contains_main_and_secondary_in_order() {
    let report = run_with_backends(Some(gpu_info()), Some(("sec-up", Some(cpu_info()))));
    let ids: Vec<&str> = report.devices.iter().map(|d| d.upscaler.as_str()).collect();
    assert_eq!(ids, ["main-up", "sec-up"]);
    assert_eq!(report.devices[1].device.backend, InferenceBackend::Cpu);
    assert_eq!(report.devices[1].device.label, "CPU");
    assert_eq!(
        report.devices[1].device.fallback_reasons,
        vec!["DirectML 非対応（テスト）".to_string()]
    );
}

#[test]
fn devices_are_merged_when_main_and_secondary_are_same() {
    let report = run_with_backends(Some(gpu_info()), Some(("main-up", None)));
    assert_eq!(report.devices.len(), 1);
    assert_eq!(report.devices[0].upscaler, "main-up");
}

#[test]
fn devices_is_empty_for_builtin_only() {
    // Builtin 相当（backend() が None）のみなら devices は空。
    let report = run_with_backends(None, None);
    assert!(report.devices.is_empty());
    let report = run_with_backends(None, Some(("sec-up", None)));
    assert!(report.devices.is_empty());
}
