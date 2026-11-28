//! `infer_tiled` のプロパティテスト（onnx-gpu-inference, Property 11〜13）。
//!
//! 実 ONNX Runtime は使わず、テスト内で定義した模擬 `TileRunner` で検証する。
//! 画像寸法・core・pad は小さな値（core は 3〜9 を含む）で生成し、端のタイルを頻繁に踏む。

use image::{imageops, imageops::FilterType, Rgb, RgbImage};
use proptest::prelude::*;
use tag_editor_core::error::AppResult;
use tag_editor_core::logic::upscale_tiles::{
    frame_plan_dynamic, frame_plan_fixed, plan_windows, FramePlan,
};
use tag_editor_core::services::onnx_upscaler::{
    infer_tiled, quantize_unit_f32, TileOutput, TileRunner,
};

/// ランダムな RGB 画像（1〜40 四方）を生成する。
fn image_strategy() -> impl Strategy<Value = RgbImage> {
    (1u32..=40, 1u32..=40).prop_flat_map(|(w, h)| {
        proptest::collection::vec(any::<u8>(), (w * h * 3) as usize)
            .prop_map(move |buf| RgbImage::from_raw(w, h, buf).expect("寸法と長さが一致する"))
    })
}

/// 画像寸法に対する FramePlan（Dynamic / Fixed）を生成する。pad の下限は `min_pad`。
fn plan_strategy(w: u32, h: u32, min_pad: u32) -> impl Strategy<Value = FramePlan> {
    let dynamic =
        (3u32..=40, min_pad..=8).prop_map(move |(core, pad)| frame_plan_dynamic(w, h, core, pad));
    // 3〜9 の小さな core を含む。frame = core + 2 × pad（> 2 × pad を保証）。
    let fixed = (3u32..=12, 3u32..=12, min_pad..=8)
        .prop_map(move |(cw, ch, pad)| frame_plan_fixed(w, h, cw + 2 * pad, ch + 2 * pad, pad));
    prop_oneof![dynamic, fixed]
}

/// 画像・計画・倍率（2〜4）の組を生成する。
fn case_strategy(min_pad: u32) -> impl Strategy<Value = (RgbImage, FramePlan, u32)> {
    image_strategy().prop_flat_map(move |img| {
        let (w, h) = img.dimensions();
        (Just(img), plan_strategy(w, h, min_pad), 2u32..=4)
    })
}

/// 入力を記録し、倍率倍のゼロ出力を返す模擬ランナー。
struct RecordingRunner {
    scale: u32,
    calls: Vec<(Vec<f32>, u32, u32)>,
}

impl TileRunner for RecordingRunner {
    fn run(&mut self, input: &[f32], fh: u32, fw: u32) -> AppResult<TileOutput> {
        self.calls.push((input.to_vec(), fh, fw));
        let (h, w) = (fh * self.scale, fw * self.scale);
        Ok(TileOutput {
            data: vec![0.0; 3 * (h * w) as usize],
            h,
            w,
        })
    }
}

/// 入力を最近傍で `scale` 倍する純関数（NCHW）。
fn nearest_up(input: &[f32], fh: u32, fw: u32, scale: u32) -> TileOutput {
    let (oh, ow) = (fh * scale, fw * scale);
    let mut data = vec![0f32; 3 * (oh * ow) as usize];
    for c in 0..3usize {
        for y in 0..oh {
            for x in 0..ow {
                data[c * (oh * ow) as usize + (y * ow + x) as usize] =
                    input[c * (fh * fw) as usize + ((y / scale) * fw + x / scale) as usize];
            }
        }
    }
    TileOutput { data, h: oh, w: ow }
}

/// 最近傍で倍率倍する模擬ランナー。
struct NearestRunner {
    scale: u32,
}

impl TileRunner for NearestRunner {
    fn run(&mut self, input: &[f32], fh: u32, fw: u32) -> AppResult<TileOutput> {
        Ok(nearest_up(input, fh, fw, self.scale))
    }
}

/// 端を複製する 3×3 平均の後に最近傍で倍率倍する（受容野の半径 1）。
fn blur_then_nearest(input: &[f32], fh: u32, fw: u32, scale: u32) -> TileOutput {
    let (h, w) = (fh as i64, fw as i64);
    let plane = (fh * fw) as usize;
    let mut blurred = vec![0f32; input.len()];
    for c in 0..3usize {
        for y in 0..h {
            for x in 0..w {
                let mut sum = 0f32;
                for dy in -1..=1i64 {
                    for dx in -1..=1i64 {
                        let sy = (y + dy).clamp(0, h - 1);
                        let sx = (x + dx).clamp(0, w - 1);
                        sum += input[c * plane + (sy * w + sx) as usize];
                    }
                }
                blurred[c * plane + (y * w + x) as usize] = sum / 9.0;
            }
        }
    }
    nearest_up(&blurred, fh, fw, scale)
}

/// 局所演算の模擬ランナー。
struct BlurRunner {
    scale: u32,
}

impl TileRunner for BlurRunner {
    fn run(&mut self, input: &[f32], fh: u32, fw: u32) -> AppResult<TileOutput> {
        Ok(blur_then_nearest(input, fh, fw, self.scale))
    }
}

/// 画像全体を 1 フレームとして局所演算し、8 ビットへ戻した基準出力を作る。
fn whole_frame_reference(img: &RgbImage, scale: u32) -> RgbImage {
    let (w, h) = img.dimensions();
    let plane = (w * h) as usize;
    let mut input = vec![0f32; plane * 3];
    for (x, y, Rgb(p)) in img.enumerate_pixels() {
        for (c, v) in p.iter().enumerate() {
            input[c * plane + (y * w + x) as usize] = f32::from(*v) / 255.0;
        }
    }
    let out = blur_then_nearest(&input, h, w, scale);
    let (ow, oh) = (out.w as usize, out.h as usize);
    let oplane = ow * oh;
    RgbImage::from_fn(out.w, out.h, |x, y| {
        let i = y as usize * ow + x as usize;
        Rgb([
            quantize_unit_f32(out.data[i]),
            quantize_unit_f32(out.data[oplane + i]),
            quantize_unit_f32(out.data[2 * oplane + i]),
        ])
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    /// Feature: onnx-gpu-inference, Property 11: 全タイルの Tile_Frame と入力テンソル
    ///
    /// **Validates: Requirements 7.1, 8.4**
    #[test]
    fn prop11_all_tiles_use_same_frame_and_valid_tensor((img, plan, scale) in case_strategy(0)) {
        let (w, h) = img.dimensions();
        let mut runner = RecordingRunner { scale, calls: Vec::new() };
        infer_tiled(&mut runner, &img, &plan, scale).expect("推論は成功する");

        // 呼び出し回数はタイル数に等しい。
        prop_assert_eq!(runner.calls.len(), plan_windows(w, h, &plan).len());
        for (input, fh, fw) in &runner.calls {
            // すべての呼び出しで同一の Tile_Frame 寸法。
            prop_assert_eq!((*fh, *fw), (plan.frame_h, plan.frame_w));
            prop_assert_eq!(input.len(), 3 * (*fh as usize) * (*fw as usize));
            prop_assert!(input.iter().all(|v| (0.0..=1.0).contains(v)));
        }
    }

    /// Feature: onnx-gpu-inference, Property 12: 最近傍の模擬でのタイル合成の一致
    ///
    /// **Validates: Requirements 8.6, 8.8, 8.10**
    #[test]
    fn prop12_nearest_mock_matches_nearest_upscale((img, plan, scale) in case_strategy(0)) {
        let (w, h) = img.dimensions();
        let mut runner = NearestRunner { scale };
        let out = infer_tiled(&mut runner, &img, &plan, scale).expect("推論は成功する");
        prop_assert_eq!(out.dimensions(), (w * scale, h * scale));
        let expect = imageops::resize(&img, w * scale, h * scale, FilterType::Nearest);
        prop_assert!(out == expect, "タイル合成が最近傍の倍率倍と一致しない");
    }

    /// Feature: onnx-gpu-inference, Property 13: 局所演算でのタイル不変性
    ///
    /// **Validates: Requirements 8.9, 8.10**
    #[test]
    fn prop13_local_op_is_tile_invariant((img, plan, scale) in case_strategy(1)) {
        let mut runner = BlurRunner { scale };
        let out = infer_tiled(&mut runner, &img, &plan, scale).expect("推論は成功する");
        let expect = whole_frame_reference(&img, scale);
        prop_assert!(out == expect, "タイル推論が全体 1 フレーム推論と一致しない");
    }
}
