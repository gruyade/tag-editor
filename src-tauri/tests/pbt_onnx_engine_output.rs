// Feature: onnx-gpu-inference, Property 14: 出力寸法は Target_Dims に一致する
// Feature: onnx-gpu-inference, Property 15: 透過の扱い
// Feature: onnx-gpu-inference, Property 16: 組み込みアップスケーラーの変換
//
// Validates: Requirements 9.1, 9.2, 9.4, 9.5, 9.6, 9.7, 9.8, 9.9
//
// 対象: `tag_editor_core::services::onnx_upscaler`
//   (`OnnxUpscaler` / `BuiltinUpscaler` / `ModelSource` / `TileRunner`)。
//
// 模擬 ModelSource / TileRunner はテスト内で定義する（実 ort は使わない）。
// 模擬 runner は入力を最近傍で scale 倍する（Dynamic 入力・CPU バックエンド）。
//
// ジェネレータ制約:
//   - 画像は 1〜40 画素四方、画素値は任意。
//   - Scale_By: 倍率 0.1〜4.0、最大辺 0（上限なし）または 1〜160。
//   - Scale_To: 目標幅・高さは 0〜64 で、両方 0 は除外（検証済み設定のみ）。
//   - 模擬 runner の倍率は 2〜4。

use image::imageops::{self, FilterType};
use image::{GrayImage, Luma, Rgba, RgbaImage};
use proptest::prelude::*;

use tag_editor_core::error::AppResult;
use tag_editor_core::logic::upscale_geom::{
    resize_dims_for_mode, scale_by_dims, scale_to_output_dims,
};
use tag_editor_core::models::{InferenceBackend, UpscaleMode, UpscaleSettings};
use tag_editor_core::services::onnx_upscaler::{
    BuiltinKind, BuiltinUpscaler, InputKind, LoadedOnnx, ModelSource, OnnxUpscaler, TileOutput,
    TileRunner, WeightSignature,
};
use tag_editor_core::services::ort_runtime::BackendInfo;
use tag_editor_core::services::upscale_service::Upscaler;

/// 最近傍 scale 倍の模擬 runner。
struct NearestRunner {
    scale: u32,
}

impl TileRunner for NearestRunner {
    fn run(&mut self, input: &[f32], fh: u32, fw: u32) -> AppResult<TileOutput> {
        let s = self.scale;
        let (oh, ow) = (fh * s, fw * s);
        let mut data = vec![0f32; 3 * (oh * ow) as usize];
        for c in 0..3usize {
            for y in 0..oh {
                for x in 0..ow {
                    data[c * (oh * ow) as usize + (y * ow + x) as usize] =
                        input[c * (fh * fw) as usize + ((y / s) * fw + x / s) as usize];
                }
            }
        }
        Ok(TileOutput { data, h: oh, w: ow })
    }
}

/// 常に CPU の Dynamic 入力モデルを返す模擬 ModelSource。
struct FakeSource {
    scale: u32,
}

impl ModelSource for FakeSource {
    fn signature(&self) -> std::io::Result<WeightSignature> {
        Ok(WeightSignature {
            len: 1,
            modified: None,
        })
    }

    fn load(&self, _cpu_only: bool) -> AppResult<LoadedOnnx> {
        Ok(LoadedOnnx {
            runner: Box::new(NearestRunner { scale: self.scale }),
            backend: BackendInfo {
                backend: InferenceBackend::Cpu,
                fallback_reasons: vec![],
            },
            input: InputKind::Dynamic,
        })
    }
}

fn onnx_upscaler(scale: u32) -> OnnxUpscaler {
    OnnxUpscaler::new("fake", Box::new(FakeSource { scale }), scale)
}

fn settings(mode: UpscaleMode) -> UpscaleSettings {
    UpscaleSettings {
        mode,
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

/// 検証済み（Target_Dims が 0 にならない）アップスケール方式。
fn mode_strategy() -> impl Strategy<Value = UpscaleMode> {
    prop_oneof![
        (0.1f64..4.0, prop_oneof![Just(0u32), 1u32..=160]).prop_map(|(scale, max_side_length)| {
            UpscaleMode::ScaleBy {
                scale,
                max_side_length,
            }
        }),
        (0u32..=64, 0u32..=64, any::<bool>())
            .prop_filter("両辺 0 は検証で除外される", |(w, h, _)| *w != 0
                || *h != 0)
            .prop_map(|(target_w, target_h, crop_to_fit)| UpscaleMode::ScaleTo {
                target_w,
                target_h,
                crop_to_fit,
            }),
    ]
}

/// 全画素を不透明にする。
fn make_opaque(img: &mut RgbaImage) {
    for p in img.pixels_mut() {
        p[3] = 255;
    }
}

/// 少なくとも 1 画素を透過（alpha < 255）にする。
fn make_translucent(img: &mut RgbaImage) {
    let a = img.get_pixel(0, 0)[3];
    img.put_pixel(0, 0, Rgba([0, 0, 0, a % 255]));
}

/// alpha 成分だけを取り出す。
fn alpha_plane(img: &RgbaImage) -> GrayImage {
    GrayImage::from_fn(img.width(), img.height(), |x, y| {
        Luma([img.get_pixel(x, y)[3]])
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    /// Feature: onnx-gpu-inference, Property 14: 出力寸法は Target_Dims に一致する
    ///
    /// **Validates: Requirements 9.1, 9.2, 9.6**
    #[test]
    fn prop_output_dims_equal_target_dims(
        img in image_strategy(),
        mode in mode_strategy(),
        scale in 2u32..=4,
    ) {
        let (w, h) = img.dimensions();
        let target = resize_dims_for_mode(w, h, &mode);

        // resize_dims_for_mode は方式ごとの寸法関数と等しい。
        let expected = match &mode {
            UpscaleMode::ScaleBy { scale, max_side_length } =>
                scale_by_dims(w, h, *scale, *max_side_length),
            UpscaleMode::ScaleTo { target_w, target_h, crop_to_fit } =>
                scale_to_output_dims(w, h, *target_w, *target_h, *crop_to_fit).resize,
        };
        prop_assert_eq!(target, expected);

        let s = settings(mode);
        // 3 種の Builtin_Engine。
        for kind in [BuiltinKind::None, BuiltinKind::Lanczos, BuiltinKind::Nearest] {
            let out = BuiltinUpscaler::new("b", kind).upscale(&img, &s).unwrap();
            prop_assert_eq!(out.dimensions(), target);
        }
        // 模擬 TileRunner を持つ Onnx_Upscaler。
        let out = onnx_upscaler(scale).upscale(&img, &s).unwrap();
        prop_assert_eq!(out.dimensions(), target);
    }

    /// Feature: onnx-gpu-inference, Property 15: 透過の扱い
    ///
    /// **Validates: Requirements 9.4, 9.5**
    #[test]
    fn prop_alpha_handling(
        mut img in image_strategy(),
        mode in mode_strategy(),
        scale in 2u32..=4,
        translucent in any::<bool>(),
    ) {
        if translucent { make_translucent(&mut img) } else { make_opaque(&mut img) }
        let (w, h) = img.dimensions();
        let (tw, th) = resize_dims_for_mode(w, h, &mode);

        let out = onnx_upscaler(scale).upscale(&img, &settings(mode)).unwrap();
        prop_assert_eq!(out.dimensions(), (tw, th));
        let out_alpha = alpha_plane(&out);

        if translucent {
            // 透過画素を含む: 入力 alpha を Lanczos3 で Target_Dims へリサイズした結果に等しい。
            let expected = imageops::resize(&alpha_plane(&img), tw, th, FilterType::Lanczos3);
            prop_assert_eq!(out_alpha, expected);
        } else {
            // 全画素不透明: 出力 alpha は全画素 255。
            prop_assert!(out_alpha.pixels().all(|p| p[0] == 255));
        }
    }

    /// Feature: onnx-gpu-inference, Property 16: 組み込みアップスケーラーの変換
    ///
    /// **Validates: Requirements 9.7, 9.8, 9.9**
    #[test]
    fn prop_builtin_conversion(img in image_strategy(), mode in mode_strategy()) {
        let (w, h) = img.dimensions();
        let (tw, th) = resize_dims_for_mode(w, h, &mode);
        let s = settings(mode);
        let run = |kind| BuiltinUpscaler::new("b", kind).upscale(&img, &s).unwrap();

        let lanczos = imageops::resize(&img, tw, th, FilterType::Lanczos3);
        let nearest = imageops::resize(&img, tw, th, FilterType::Nearest);
        prop_assert_eq!(run(BuiltinKind::Lanczos), lanczos.clone());
        prop_assert_eq!(run(BuiltinKind::Nearest), nearest);
        // None: Target_Dims が入力寸法と等しければ複製、異なれば Lanczos3。
        if (tw, th) == (w, h) {
            prop_assert_eq!(run(BuiltinKind::None), img.clone());
        } else {
            prop_assert_eq!(run(BuiltinKind::None), lanczos);
        }
    }

    /// Feature: onnx-gpu-inference, Property 16: 組み込みアップスケーラーの変換（None・同寸法）
    ///
    /// **Validates: Requirements 9.9**
    #[test]
    fn prop_none_same_dims_is_identity(img in image_strategy()) {
        let (w, h) = img.dimensions();
        let s = settings(UpscaleMode::ScaleTo {
            target_w: w,
            target_h: h,
            crop_to_fit: false,
        });
        let out = BuiltinUpscaler::new("none", BuiltinKind::None).upscale(&img, &s).unwrap();
        prop_assert_eq!(out, img);
    }
}
