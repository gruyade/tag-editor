//! onnx-gpu-inference タスク 5.7: エンジン（`onnx_upscaler`）の単体テスト。
//!
//! 実モデル・ort セッションは使わず、テスト内で定義した模擬 `ModelSource` /
//! `TileRunner` でロード回数・推論回数・寸法契約・GPU/CPU 失敗の扱いを検証する。
//!
//! Requirements: 7.5, 7.11, 7.12, 8.11, 8.12, 9.3, 9.10, 10.4, 11.5, 12.4

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::time::Duration;

use image::{Rgba, RgbaImage};
use tag_editor_core::commands::adapters::list_upscalers_core;
use tag_editor_core::error::{AppError, AppErrorKind, AppResult};
use tag_editor_core::logic::upscale_tiles::{frame_plan_dynamic, plan_windows};
use tag_editor_core::models::{
    InferenceBackend, InferenceDevice, UpscaleMode, UpscaleSettings, UpscalerReady,
};
use tag_editor_core::services::onnx_upscaler::{
    exceeds_output_limit, native_output_pixels, upscale_rgba, BuiltinKind, BuiltinUpscaler,
    CatalogUpscalerRegistry, FileModelSource, InputKind, LoadedOnnx, ModelSource, OnnxUpscaler,
    TileOutput, TileRunner, WeightSignature, CPU_TILE_CORE, DYNAMIC_TILE_PAD,
    MAX_NATIVE_OUTPUT_PIXELS,
};
use tag_editor_core::services::ort_runtime::BackendInfo;
use tag_editor_core::services::upscale_service::{Upscaler, UpscalerRegistry};
use tag_editor_core::services::upscaler_catalog::builtin_upscaler_catalog;

// ---------------------------------------------------------------------------
// 模擬
// ---------------------------------------------------------------------------

/// 共有カウンタ。ランナーとソースの外から観測する。
#[derive(Default)]
struct Counters {
    loads: AtomicUsize,
    cpu_loads: AtomicUsize,
    runs: AtomicUsize,
}

/// 最近傍 `scale` 倍の模擬ランナー。
struct MockRunner {
    scale: u32,
    counters: Arc<Counters>,
    /// 真なら出力の高さを 1 だけ多く申告する（寸法不一致の模擬）。
    wrong_height: bool,
    /// 真なら常に失敗する。
    fail: bool,
}

impl TileRunner for MockRunner {
    fn run(&mut self, input: &[f32], fh: u32, fw: u32) -> AppResult<TileOutput> {
        self.counters.runs.fetch_add(1, Ordering::SeqCst);
        if self.fail {
            return Err(AppError::model_load("模擬推論失敗"));
        }
        let s = self.scale;
        let (oh, ow) = (fh * s, fw * s);
        let (ohu, owu) = (oh as usize, ow as usize);
        let mut data = vec![0f32; 3 * ohu * owu];
        for c in 0..3usize {
            for y in 0..ohu {
                for x in 0..owu {
                    data[c * ohu * owu + y * owu + x] = input[c * (fh as usize * fw as usize)
                        + (y / s as usize) * fw as usize
                        + x / s as usize];
                }
            }
        }
        let h = if self.wrong_height { oh + 1 } else { oh };
        Ok(TileOutput { data, h, w: ow })
    }
}

/// 模擬 `ModelSource` の設定と状態。
struct MockInner {
    counters: Arc<Counters>,
    scale: u32,
    sig_len: u64,
    backend: InferenceBackend,
    wrong_height: bool,
    runner_fails: bool,
    /// ロード中に待つ時間。同時要求の合流を観測しやすくする。
    load_delay: Duration,
}

/// 孤児規則を避けるためのローカル型。
#[derive(Clone)]
struct MockSource(Arc<MockInner>);

impl MockSource {
    fn new(scale: u32) -> Self {
        Self(Arc::new(MockInner {
            counters: Arc::new(Counters::default()),
            scale,
            sig_len: 10,
            backend: InferenceBackend::Cpu,
            wrong_height: false,
            runner_fails: false,
            load_delay: Duration::from_millis(20),
        }))
    }

    fn with(scale: u32, f: impl FnOnce(&mut MockInner)) -> Self {
        let mut inner = MockInner {
            counters: Arc::new(Counters::default()),
            scale,
            sig_len: 10,
            backend: InferenceBackend::Cpu,
            wrong_height: false,
            runner_fails: false,
            load_delay: Duration::from_millis(20),
        };
        f(&mut inner);
        Self(Arc::new(inner))
    }

    fn counters(&self) -> &Counters {
        &self.0.counters
    }

    fn loaded(&self, cpu_only: bool) -> LoadedOnnx {
        let backend = if cpu_only {
            InferenceBackend::Cpu
        } else {
            self.0.backend
        };
        LoadedOnnx {
            runner: Box::new(MockRunner {
                scale: self.0.scale,
                counters: self.0.counters.clone(),
                wrong_height: self.0.wrong_height,
                fail: self.0.runner_fails,
            }),
            backend: BackendInfo {
                backend,
                fallback_reasons: vec![],
            },
            input: InputKind::Dynamic,
        }
    }
}

impl ModelSource for MockSource {
    fn signature(&self) -> std::io::Result<WeightSignature> {
        Ok(WeightSignature {
            len: self.0.sig_len,
            modified: None,
        })
    }

    fn load(&self, cpu_only: bool) -> AppResult<LoadedOnnx> {
        if cpu_only {
            self.0.counters.cpu_loads.fetch_add(1, Ordering::SeqCst);
        } else {
            self.0.counters.loads.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(self.0.load_delay);
        }
        Ok(self.loaded(cpu_only))
    }
}

fn scale_by(scale: f64) -> UpscaleSettings {
    UpscaleSettings {
        mode: UpscaleMode::ScaleBy {
            scale,
            max_side_length: 0,
        },
        secondary_rate: 0.0,
    }
}

fn img(w: u32, h: u32) -> RgbaImage {
    RgbaImage::from_fn(w, h, |x, y| {
        Rgba([
            (x * 9 % 256) as u8,
            (y * 5 % 256) as u8,
            ((x + y) % 256) as u8,
            255,
        ])
    })
}

fn upscaler(src: &MockSource, declared_scale: u32) -> OnnxUpscaler {
    OnnxUpscaler::new("m", Box::new(src.clone()), declared_scale)
}

// ---------------------------------------------------------------------------
// Registry / 一覧 / Builtin
// ---------------------------------------------------------------------------

#[test]
fn 組み込みカタログのレジストリは全idを解決できる() {
    let dir = tempfile::tempdir().unwrap();
    let catalog = builtin_upscaler_catalog();
    let reg = CatalogUpscalerRegistry::new(dir.path(), &catalog);
    for v in &catalog {
        let up = reg.get(&v.id);
        assert!(up.is_some(), "未登録: {}", v.id);
        assert_eq!(up.unwrap().name(), v.id);
    }
    assert!(reg.get("存在しないid").is_none());
}

#[test]
fn 重みなしの一時ディレクトリでも全entriesが変換可能() {
    let dir = tempfile::tempdir().unwrap();
    let catalog = builtin_upscaler_catalog();
    let reg = CatalogUpscalerRegistry::new(dir.path(), &catalog);
    let listing = list_upscalers_core(&reg, dir.path(), &catalog);
    assert_eq!(listing.entries.len(), catalog.len());
    assert!(listing.entries.iter().all(|e| e.converter_available));
}

#[test]
fn 組み込み3種はreadyでprepareがok() {
    for (id, kind) in [
        ("none", BuiltinKind::None),
        ("lanczos", BuiltinKind::Lanczos),
        ("nearest", BuiltinKind::Nearest),
    ] {
        let up = BuiltinUpscaler::new(id, kind);
        assert_eq!(up.ready(), UpscalerReady::Ready, "{id}");
        assert!(up.prepare().is_ok(), "{id}");
        assert!(up.backend().is_none(), "{id}");
    }
}

// ---------------------------------------------------------------------------
// 未取得の Onnx_Weight
// ---------------------------------------------------------------------------

#[test]
fn 不在_ディレクトリ_空ファイルの重みは未取得のmodel_load() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.onnx");
    let as_dir = dir.path().join("dir.onnx");
    std::fs::create_dir(&as_dir).unwrap();
    let empty = dir.path().join("empty.onnx");
    std::fs::write(&empty, b"").unwrap();

    for path in [missing, as_dir, empty] {
        let up = OnnxUpscaler::new("m", Box::new(FileModelSource::new(path.clone())), 4);
        assert!(
            matches!(up.ready(), UpscalerReady::NotReady { .. }),
            "{}",
            path.display()
        );
        let e = up.prepare().unwrap_err();
        assert_eq!(e.kind, AppErrorKind::ModelLoad, "{}", path.display());
        assert!(
            e.message.contains("未取得"),
            "{}: {}",
            path.display(),
            e.message
        );
        // upscale も同じ分類で失敗する。
        let e = up.upscale(&img(4, 4), &scale_by(2.0)).unwrap_err();
        assert_eq!(e.kind, AppErrorKind::ModelLoad);
        assert!(e.message.contains("未取得"));
    }
}

// ---------------------------------------------------------------------------
// 出力画素数の上限
// ---------------------------------------------------------------------------

#[test]
fn 出力画素数上限の境界() {
    // ちょうど 1e8 は許可、1e8 + 1 は拒否。
    assert_eq!(
        native_output_pixels(1, 100_000_000, 1),
        MAX_NATIVE_OUTPUT_PIXELS
    );
    assert!(!exceeds_output_limit(1, 100_000_000, 1));
    assert!(exceeds_output_limit(1, 100_000_001, 1));
    assert!(!exceeds_output_limit(2500, 2500, 4));
    assert!(exceeds_output_limit(2501, 2500, 4));
    // u32 最大の積でも u64 で計算され、オーバーフローせず拒否される。
    assert!(exceeds_output_limit(u32::MAX, u32::MAX, u32::MAX));
    assert!(native_output_pixels(u32::MAX, u32::MAX, u32::MAX) > MAX_NATIVE_OUTPUT_PIXELS);
}

#[test]
fn 上限超過は推論前にinvalid_inputで拒否する() {
    let src = MockSource::new(2);
    let mut loaded = src.loaded(false);
    // 1x1 を 10001 倍 → 100,020,001 画素（確保前に拒否される）。
    let e = upscale_rgba(&mut loaded, &src, &img(1, 1), (2, 2), 10_001).unwrap_err();
    assert_eq!(e.kind, AppErrorKind::InvalidInput);
    assert_eq!(src.counters().runs.load(Ordering::SeqCst), 0);
}

// ---------------------------------------------------------------------------
// ロードの合流・prepare
// ---------------------------------------------------------------------------

#[test]
fn バリアで同時開始してもロードは1回() {
    const N: usize = 8;
    let src = MockSource::new(2);
    let up = Arc::new(upscaler(&src, 2));
    let barrier = Arc::new(Barrier::new(N));
    let handles: Vec<_> = (0..N)
        .map(|_| {
            let (up, barrier) = (up.clone(), barrier.clone());
            std::thread::spawn(move || {
                barrier.wait();
                up.prepare().unwrap();
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(src.counters().loads.load(Ordering::SeqCst), 1);
}

#[test]
fn prepareはloadを1回だけ呼び推論しない() {
    let src = MockSource::new(2);
    let up = upscaler(&src, 2);
    up.prepare().unwrap();
    up.prepare().unwrap();
    assert_eq!(src.counters().loads.load(Ordering::SeqCst), 1);
    assert_eq!(src.counters().runs.load(Ordering::SeqCst), 0);
}

// ---------------------------------------------------------------------------
// Scale_By とタイル数
// ---------------------------------------------------------------------------

#[test]
fn 四倍モデルにscale_by_2と8を与えても推論は一度だけ適用される() {
    let (w, h) = (300u32, 20u32);
    // CPU（Tile_Core 128）の Dynamic 計画によるタイル数。
    let plan = frame_plan_dynamic(w, h, CPU_TILE_CORE, DYNAMIC_TILE_PAD);
    let expected_tiles = plan_windows(w, h, &plan).len();
    assert_eq!(expected_tiles, 3);

    for (factor, out_w, out_h) in [(2.0, 600u32, 40u32), (8.0, 2400, 160)] {
        let src = MockSource::new(4);
        let up = upscaler(&src, 4);
        let out = up.upscale(&img(w, h), &scale_by(factor)).unwrap();
        assert_eq!(out.dimensions(), (out_w, out_h), "scale_by {factor}");
        // 4 倍モデルを繰り返し適用せず、1 回のタイル推論後に Lanczos3 で調整する。
        assert_eq!(
            src.counters().runs.load(Ordering::SeqCst),
            expected_tiles,
            "scale_by {factor}"
        );
        assert_eq!(src.counters().loads.load(Ordering::SeqCst), 1);
    }
}

// ---------------------------------------------------------------------------
// 出力寸法の不一致
// ---------------------------------------------------------------------------

#[test]
fn 誤った出力寸法は期待と実際を含むmodel_load() {
    let src = MockSource::with(4, |m| m.wrong_height = true);
    let up = upscaler(&src, 4);
    let e = up.upscale(&img(10, 10), &scale_by(4.0)).unwrap_err();
    assert_eq!(e.kind, AppErrorKind::ModelLoad);
    // Tile_Frame は 10 + 2×16 = 42 → 期待 168x168、実際は高さ +1。
    assert!(e.message.contains("期待 168x168"), "{}", e.message);
    assert!(e.message.contains("実際 168x169"), "{}", e.message);
}

// ---------------------------------------------------------------------------
// CPU 失敗
// ---------------------------------------------------------------------------

#[test]
fn cpuの失敗は個別失敗で再ロードしない() {
    let src = MockSource::with(2, |m| {
        m.backend = InferenceBackend::Cpu;
        m.runner_fails = true;
    });
    let up = upscaler(&src, 2);
    for _ in 0..2 {
        let e = up.upscale(&img(8, 8), &scale_by(2.0)).unwrap_err();
        assert!(e.message.contains("模擬推論失敗"), "{}", e.message);
    }
    // 初回ロードのみ。CPU 再構築も再ロードもしない。
    assert_eq!(src.counters().loads.load(Ordering::SeqCst), 1);
    assert_eq!(src.counters().cpu_loads.load(Ordering::SeqCst), 0);
    // バックエンドは CPU のまま。
    assert_eq!(up.backend().unwrap().backend, InferenceBackend::Cpu);
}

// ---------------------------------------------------------------------------
// デバイス表示
// ---------------------------------------------------------------------------

#[test]
fn backendinfoからinference_deviceのラベルを作る() {
    let gpu = InferenceDevice::from(&BackendInfo {
        backend: InferenceBackend::GpuDirectMl,
        fallback_reasons: vec![],
    });
    assert_eq!(gpu.label, "GPU (DirectML)");
    assert_eq!(gpu.backend, InferenceBackend::GpuDirectMl);
    assert!(gpu.fallback_reasons.is_empty());

    let cpu = InferenceDevice::from(&BackendInfo {
        backend: InferenceBackend::Cpu,
        fallback_reasons: vec!["理由".to_string()],
    });
    assert_eq!(cpu.label, "CPU");
    assert_eq!(cpu.fallback_reasons, vec!["理由".to_string()]);
}

#[test]
fn backendは未ロードでnone_ロード後にsome() {
    let src = MockSource::new(2);
    let up = upscaler(&src, 2);
    assert!(up.backend().is_none());
    up.prepare().unwrap();
    assert_eq!(up.backend().unwrap().backend, InferenceBackend::Cpu);
}
