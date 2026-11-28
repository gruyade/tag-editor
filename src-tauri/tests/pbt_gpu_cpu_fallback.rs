// Feature: onnx-gpu-inference, Property 18: GPU 実行失敗時の CPU への切替え
//
// Validates: Requirements 12.1, 12.2, 12.3, 12.5
//
// 対象: `tag_editor_core::services::onnx_upscaler::OnnxUpscaler`。
//
// 模擬 ModelSource は、通常ロード(`cpu_only = false`)で GPU の模擬 runner、
// CPU 指定のロードで CPU の模擬 runner を返す。
//   - GPU runner: 出力を 0.5 倍にし、`fail_after` 回の成功後に失敗する。
//     失敗前のタイル結果が最終出力に混ざれば CPU 参照と一致しなくなる。
//   - CPU runner: 最近傍 2 倍（常に成功）。
// 入力は Fixed 入力（Tile_Pad 8、フレーム 18〜24）にして、1〜40 画素の画像でも
// 複数タイルになるようにし、失敗位置を任意のタイルにできるようにする。
//
// 検証:
//   - 最初の画像の出力が、最初から CPU runner で実行した参照出力と全画素で一致
//   - CPU セッションの構築は全体で 1 回
//   - backend() は Cpu、fallback_reasons に GPU 失敗の原因を含む
//   - 後続の画像では GPU の runner を呼ばず、出力は CPU 参照と一致

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use image::RgbaImage;
use proptest::prelude::*;

use tag_editor_core::error::{AppError, AppResult};
use tag_editor_core::logic::upscale_tiles::{frame_plan_fixed, plan_windows};
use tag_editor_core::models::{InferenceBackend, UpscaleMode, UpscaleSettings};
use tag_editor_core::services::onnx_upscaler::{
    InputKind, LoadedOnnx, ModelSource, OnnxUpscaler, TileOutput, TileRunner, WeightSignature,
    FIXED_TILE_PAD,
};
use tag_editor_core::services::ort_runtime::BackendInfo;
use tag_editor_core::services::upscale_service::Upscaler;

/// 模擬 GPU 失敗の原因文字列。
const GPU_FAILURE: &str = "模擬 GPU 失敗(デバイス喪失)";

/// 最近傍 2 倍の模擬 runner。`mult` を掛け、`fail_after` 回成功した後は失敗する。
struct FakeRunner {
    mult: f32,
    fail_after: Option<usize>,
    calls: usize,
    /// この runner の呼び出し回数(失敗した呼び出しも含む)の共有カウンタ。
    counter: Arc<AtomicUsize>,
}

impl TileRunner for FakeRunner {
    fn run(&mut self, input: &[f32], fh: u32, fw: u32) -> AppResult<TileOutput> {
        self.calls += 1;
        self.counter.fetch_add(1, Ordering::SeqCst);
        if self.fail_after.is_some_and(|n| self.calls > n) {
            return Err(AppError::model_load(GPU_FAILURE));
        }
        let (oh, ow) = (fh * 2, fw * 2);
        let mut data = vec![0f32; 3 * (oh * ow) as usize];
        for c in 0..3usize {
            for y in 0..oh {
                for x in 0..ow {
                    data[c * (oh * ow) as usize + (y * ow + x) as usize] =
                        self.mult * input[c * (fh * fw) as usize + ((y / 2) * fw + x / 2) as usize];
                }
            }
        }
        Ok(TileOutput { data, h: oh, w: ow })
    }
}

/// 模擬 ModelSource。`gpu_fail_after` が `Some` なら通常ロードは GPU(失敗する runner)、
/// `None` なら通常ロードも CPU(参照出力用)。
struct FakeSource {
    gpu_fail_after: Option<usize>,
    input: InputKind,
    gpu_loads: AtomicUsize,
    cpu_loads: AtomicUsize,
    gpu_calls: Arc<AtomicUsize>,
}

impl FakeSource {
    fn new(gpu_fail_after: Option<usize>, input: InputKind) -> Arc<Self> {
        Arc::new(Self {
            gpu_fail_after,
            input,
            gpu_loads: AtomicUsize::new(0),
            cpu_loads: AtomicUsize::new(0),
            gpu_calls: Arc::new(AtomicUsize::new(0)),
        })
    }
}

/// 共有された FakeSource を ModelSource として渡すためのラッパー。
struct SharedSource(Arc<FakeSource>);

impl ModelSource for SharedSource {
    fn signature(&self) -> std::io::Result<WeightSignature> {
        Ok(WeightSignature {
            len: 1,
            modified: None,
        })
    }

    fn load(&self, cpu_only: bool) -> AppResult<LoadedOnnx> {
        let this = &self.0;
        let as_gpu = !cpu_only && this.gpu_fail_after.is_some();
        if cpu_only {
            this.cpu_loads.fetch_add(1, Ordering::SeqCst);
        } else {
            this.gpu_loads.fetch_add(1, Ordering::SeqCst);
        }
        let runner = if as_gpu {
            FakeRunner {
                mult: 0.5,
                fail_after: this.gpu_fail_after,
                calls: 0,
                counter: this.gpu_calls.clone(),
            }
        } else {
            FakeRunner {
                mult: 1.0,
                fail_after: None,
                calls: 0,
                counter: Arc::new(AtomicUsize::new(0)),
            }
        };
        Ok(LoadedOnnx {
            runner: Box::new(runner),
            backend: BackendInfo {
                backend: if as_gpu {
                    InferenceBackend::GpuDirectMl
                } else {
                    InferenceBackend::Cpu
                },
                fallback_reasons: vec![],
            },
            input: this.input,
        })
    }
}

fn upscaler(src: &Arc<FakeSource>) -> OnnxUpscaler {
    OnnxUpscaler::new("m", Box::new(SharedSource(src.clone())), 2)
}

/// 画像を 2 倍の Target_Dims へ変換する設定。
fn settings_2x(w: u32, h: u32) -> UpscaleSettings {
    UpscaleSettings {
        mode: UpscaleMode::ScaleTo {
            target_w: w * 2,
            target_h: h * 2,
            crop_to_fit: false,
        },
        secondary_rate: 0.0,
    }
}

/// 1〜40 画素四方の任意の RGBA 画像。
fn image_strategy() -> impl Strategy<Value = RgbaImage> {
    (1u32..=40, 1u32..=40).prop_flat_map(|(w, h)| {
        prop::collection::vec(any::<u8>(), (w * h * 4) as usize)
            .prop_map(move |v| RgbaImage::from_raw(w, h, v).unwrap())
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(150))]

    /// Feature: onnx-gpu-inference, Property 18: GPU 実行失敗時の CPU への切替え
    ///
    /// **Validates: Requirements 12.1, 12.2, 12.3, 12.5**
    #[test]
    fn prop_gpu_failure_falls_back_to_cpu(
        first in image_strategy(),
        rest in prop::collection::vec(image_strategy(), 0..4),
        fail_pos in 0usize..1000,
        frame_w in 18u32..=24,
        frame_h in 18u32..=24,
    ) {
        let input = InputKind::Fixed { h: frame_h, w: frame_w };
        let (w, h) = first.dimensions();
        // 失敗位置は最初の画像のタイルのいずれか(0 番目〜最後)。
        let plan = frame_plan_fixed(w, h, frame_w, frame_h, FIXED_TILE_PAD);
        let tiles = plan_windows(w, h, &plan).len();
        prop_assert!(tiles >= 1);
        let fail_after = fail_pos % tiles; // fail_after 個成功し、次のタイルで失敗する

        // 参照: 最初から CPU runner だけで実行する。
        let ref_src = FakeSource::new(None, input);
        let reference = upscaler(&ref_src);

        let src = FakeSource::new(Some(fail_after), input);
        let up = upscaler(&src);
        up.prepare().unwrap();
        prop_assert_eq!(up.backend().unwrap().backend, InferenceBackend::GpuDirectMl);

        // 最初の画像: GPU 失敗 → CPU で最初から再実行。
        let out = up.upscale(&first, &settings_2x(w, h)).unwrap();
        let expected = reference.upscale(&first, &settings_2x(w, h)).unwrap();
        prop_assert_eq!(&out, &expected);

        let info = up.backend().unwrap();
        prop_assert_eq!(info.backend, InferenceBackend::Cpu);
        prop_assert!(
            info.fallback_reasons.iter().any(|r| r.contains(GPU_FAILURE)),
            "reasons = {:?}", info.fallback_reasons
        );
        prop_assert_eq!(src.cpu_loads.load(Ordering::SeqCst), 1);
        // GPU runner は失敗した呼び出しまで(成功 fail_after 回 + 失敗 1 回)。
        let gpu_calls_after_first = src.gpu_calls.load(Ordering::SeqCst);
        prop_assert_eq!(gpu_calls_after_first, fail_after + 1);

        // 後続の画像: CPU を使い、GPU の runner は呼ばない。
        for img in &rest {
            let (iw, ih) = img.dimensions();
            let out = up.upscale(img, &settings_2x(iw, ih)).unwrap();
            let expected = reference.upscale(img, &settings_2x(iw, ih)).unwrap();
            prop_assert_eq!(&out, &expected);
        }
        prop_assert_eq!(src.gpu_calls.load(Ordering::SeqCst), gpu_calls_after_first);
        prop_assert_eq!(src.cpu_loads.load(Ordering::SeqCst), 1);
        prop_assert_eq!(src.gpu_loads.load(Ordering::SeqCst), 1);
        prop_assert_eq!(up.backend().unwrap().backend, InferenceBackend::Cpu);
    }
}
