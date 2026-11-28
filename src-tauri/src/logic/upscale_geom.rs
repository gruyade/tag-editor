//! アップスケール寸法計算・中央切り出し・画素混合の純粋ロジック。
//!
//! フォルダアップスケールのサービス層から利用する決定的な関数群。
//! 実装は後続タスクで追加する。

/// Scale_By の出力寸法を計算する。
///
/// `max_side_length` が 0 の場合は上限なしとして扱う。倍率適用後の長辺が
/// 上限を超える場合は、長辺を上限へ制限し、短辺は入力のアスペクト比から求める。
///
/// 出力の幅・高さは常に 1 以上。通常経路は `max(1, floor(入力寸法 × 倍率))`、
/// 長辺制限経路の短辺は `max(1, floor(上限 × 入力短辺 / 入力長辺))` とする。
/// 1 への補正が入った場合、アスペクト比は厳密には保たれない
/// （例: 1×201, 倍率 1.0, 上限 8 → (1, 8)）。
pub fn scale_by_dims(input_w: u32, input_h: u32, scale: f64, max_side_length: u32) -> (u32, u32) {
    let input_long = input_w.max(input_h);
    let input_short = input_w.min(input_h);
    let scaled_long = (input_long as f64 * scale).floor();

    // 上限なし、または倍率適用後の長辺が上限内なら、各辺を個別に切り捨てる。
    // 0 出力を避けるため各辺は 1 以上に補正する。
    if max_side_length == 0 || scaled_long <= max_side_length as f64 {
        return (
            ((input_w as f64 * scale).floor() as u32).max(1),
            ((input_h as f64 * scale).floor() as u32).max(1),
        );
    }

    // 上限超過時は長辺を固定し、入力のアスペクト比から短辺を求める（1 以上に補正）。
    let limited_short =
        ((max_side_length as f64 * input_short as f64 / input_long as f64).floor() as u32).max(1);
    if input_w >= input_h {
        (max_side_length, limited_short)
    } else {
        (limited_short, max_side_length)
    }
}

#[cfg(test)]
mod scale_by_dims_tests {
    use super::scale_by_dims;

    #[test]
    fn scales_both_dimensions_without_a_limit() {
        assert_eq!(scale_by_dims(101, 51, 2.5, 0), (252, 127));
    }

    #[test]
    fn keeps_floor_scaled_dimensions_at_the_limit_boundary() {
        assert_eq!(scale_by_dims(100, 50, 2.0, 200), (200, 100));
    }

    #[test]
    fn limits_landscape_images_and_preserves_aspect_ratio() {
        assert_eq!(scale_by_dims(400, 200, 2.0, 600), (600, 300));
    }

    #[test]
    fn limits_portrait_images_and_preserves_aspect_ratio() {
        assert_eq!(scale_by_dims(200, 400, 2.0, 600), (300, 600));
    }

    #[test]
    fn clamps_limited_short_side_to_at_least_one() {
        // 反例: 短辺が floor で 0 になる極端な縦横比
        assert_eq!(scale_by_dims(1, 201, 1.0, 8), (1, 8));
        assert_eq!(scale_by_dims(201, 1, 1.0, 8), (8, 1));
    }

    #[test]
    fn clamps_scaled_dimensions_to_at_least_one() {
        assert_eq!(scale_by_dims(1, 3, 0.1, 0), (1, 1));
    }

    #[test]
    fn allows_downscaling_when_limit_is_smaller_than_input() {
        assert_eq!(scale_by_dims(400, 200, 2.0, 100), (100, 50));
    }
}

/// Scale_To（両辺指定・cover 方式）で目標寸法を満たすための倍率を計算する。
///
/// 目標の両辺が 0 でない場合のみ意味を持つ。片側 0 の場合は
/// [`scale_to_fit_one_side_dims`]、引き伸ばしは [`scale_to_stretch_dims`] を使う。
pub fn scale_to_scale(input_w: u32, input_h: u32, target_w: u32, target_h: u32) -> f64 {
    let width_scale = target_w as f64 / input_w as f64;
    let height_scale = target_h as f64 / input_h as f64;

    width_scale.max(height_scale)
}

/// Scale_To（両辺指定・Crop_To_Fit 有効時）の cover リサイズ後寸法を計算する。
///
/// 縦横比を保ち、各辺を切り上げて目標寸法以上にする。両辺 0 でない前提。
pub fn scale_to_resize_dims(
    input_w: u32,
    input_h: u32,
    target_w: u32,
    target_h: u32,
) -> (u32, u32) {
    let scale = scale_to_scale(input_w, input_h, target_w, target_h);
    let resize_w = (input_w as f64 * scale).ceil() as u32;
    let resize_h = (input_h as f64 * scale).ceil() as u32;

    // 浮動小数点演算の丸め誤差で目標寸法を下回らないよう下限を保証する。
    (resize_w.max(target_w), resize_h.max(target_h))
}

/// Scale_To の出力計画（リサイズ寸法と任意の切り出し矩形）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScaleToPlan {
    /// リサイズ後の (幅, 高さ)。
    pub resize: (u32, u32),
    /// 切り出し矩形 (x, y, 幅, 高さ)。切り出し不要なら None。
    pub crop: Option<(u32, u32, u32, u32)>,
}

/// 両辺指定かつ Crop_To_Fit 無効時の引き伸ばし寸法（縦横比は保たない）。
pub fn scale_to_stretch_dims(target_w: u32, target_h: u32) -> (u32, u32) {
    (target_w, target_h)
}

/// 片側のみ指定（もう一方が 0）時の縦横比維持フィット寸法。
///
/// 0 でない側は目標値、他方は `max(1, floor(目標 × 入力他方 / 入力対応辺))`。
/// 両方 0 でない場合や両方 0 の場合は呼び出し側で扱う前提で、
/// 両方非 0 のときは幅指定を優先して計算する。
pub fn scale_to_fit_one_side_dims(
    input_w: u32,
    input_h: u32,
    target_w: u32,
    target_h: u32,
) -> (u32, u32) {
    if target_w != 0 {
        let h = (target_w as u64 * input_h as u64 / input_w.max(1) as u64) as u32;
        (target_w, h.max(1))
    } else {
        let w = (target_h as u64 * input_w as u64 / input_h.max(1) as u64) as u32;
        (w.max(1), target_h)
    }
}

/// Scale_To の出力計画を求める。
///
/// - 両辺非 0 かつ `crop_to_fit`: cover リサイズ（切り上げ）＋中央切り出し
/// - 両辺非 0 かつ `!crop_to_fit`: 引き伸ばし（切り出しなし）
/// - 片側 0: 縦横比維持フィット（`crop_to_fit` は実効 false、切り出しなし）
pub fn scale_to_output_dims(
    input_w: u32,
    input_h: u32,
    target_w: u32,
    target_h: u32,
    crop_to_fit: bool,
) -> ScaleToPlan {
    if target_w == 0 || target_h == 0 {
        return ScaleToPlan {
            resize: scale_to_fit_one_side_dims(input_w, input_h, target_w, target_h),
            crop: None,
        };
    }
    if !crop_to_fit {
        return ScaleToPlan {
            resize: scale_to_stretch_dims(target_w, target_h),
            crop: None,
        };
    }
    let (resize_w, resize_h) = scale_to_resize_dims(input_w, input_h, target_w, target_h);
    let (x, y) = crop_to_fit_origin(resize_w, resize_h, target_w, target_h);
    ScaleToPlan {
        resize: (resize_w, resize_h),
        crop: Some((x, y, target_w, target_h)),
    }
}

/// Crop_To_Fit で目標矩形を中央配置する左上座標を計算する。
pub fn crop_to_fit_origin(
    resize_w: u32,
    resize_h: u32,
    target_w: u32,
    target_h: u32,
) -> (u32, u32) {
    // Scale_To の倍率計算により、通常はリサイズ後寸法が目標寸法以上になる。
    // 不正な入力でも座標を非負に保ち、妥当な入力では中央配置の式をそのまま適用する。
    (
        resize_w.saturating_sub(target_w) / 2,
        resize_h.saturating_sub(target_h) / 2,
    )
}

#[cfg(test)]
mod crop_to_fit_origin_tests {
    use super::crop_to_fit_origin;

    #[test]
    fn crop_to_fit_origin_returns_zero_for_matching_dimensions() {
        assert_eq!(crop_to_fit_origin(640, 480, 640, 480), (0, 0));
    }

    #[test]
    fn crop_to_fit_origin_centers_even_differences() {
        assert_eq!(crop_to_fit_origin(800, 600, 400, 300), (200, 150));
    }

    #[test]
    fn crop_to_fit_origin_floors_odd_differences_and_contains_target() {
        let (x, y) = crop_to_fit_origin(801, 601, 400, 300);

        assert_eq!((x, y), (200, 150));
        assert!(x + 400 <= 801);
        assert!(y + 300 <= 601);
    }
}

/// アップスケールモードから出力（リサイズ後）寸法を求める。
///
/// - Scale_By: [`scale_by_dims`]
/// - Scale_To: [`scale_to_output_dims`] の `resize`（切り出し前の寸法）
///
/// 実推論系 Upscaler と `MockUpscaler` が同一の寸法規則に従うための共通入口。
pub fn resize_dims_for_mode(
    input_w: u32,
    input_h: u32,
    mode: &crate::models::UpscaleMode,
) -> (u32, u32) {
    use crate::models::UpscaleMode;
    match mode {
        UpscaleMode::ScaleBy {
            scale,
            max_side_length,
        } => scale_by_dims(input_w, input_h, *scale, *max_side_length),
        UpscaleMode::ScaleTo {
            target_w,
            target_h,
            crop_to_fit,
        } => scale_to_output_dims(input_w, input_h, *target_w, *target_h, *crop_to_fit).resize,
    }
}

#[cfg(test)]
mod resize_dims_for_mode_tests {
    use super::{resize_dims_for_mode, scale_by_dims, scale_to_output_dims};
    use crate::models::UpscaleMode;

    #[test]
    fn scale_by_matches_scale_by_dims() {
        let mode = UpscaleMode::ScaleBy {
            scale: 2.0,
            max_side_length: 600,
        };
        assert_eq!(resize_dims_for_mode(400, 200, &mode), (600, 300));
        assert_eq!(
            resize_dims_for_mode(400, 200, &mode),
            scale_by_dims(400, 200, 2.0, 600)
        );
    }

    #[test]
    fn scale_to_matches_resize_of_output_plan() {
        // cover（切り上げ）・引き伸ばし・片側 0 の各経路でモックと同じ寸法になる
        for (tw, th, crop) in [
            (300, 300, true),
            (300, 300, false),
            (300, 0, true),
            (0, 90, false),
        ] {
            let mode = UpscaleMode::ScaleTo {
                target_w: tw,
                target_h: th,
                crop_to_fit: crop,
            };
            assert_eq!(
                resize_dims_for_mode(101, 51, &mode),
                scale_to_output_dims(101, 51, tw, th, crop).resize
            );
        }
    }
}

/// Main と Secondary の対応画素を指定率で混合する。
///
/// `main` と `secondary` は同じ長さであることを前提とする。
/// `rate` は通常 `0.0..=1.0` の範囲で設定検証済みだが、結果は常に
/// 画素チャンネルの範囲（`0..=255`）へ収める。
pub fn blend_pixels(main: &[u8], secondary: &[u8], rate: f64) -> Vec<u8> {
    assert_eq!(
        main.len(),
        secondary.len(),
        "Main と Secondary の画素バッファ長が一致していない"
    );

    main.iter()
        .zip(secondary.iter())
        .map(|(&main, &secondary)| {
            let blended = f64::from(main) * (1.0 - rate) + f64::from(secondary) * rate;
            blended.round().clamp(0.0, 255.0) as u8
        })
        .collect()
}

#[cfg(test)]
mod blend_pixels_tests {
    use super::blend_pixels;

    #[test]
    fn blend_pixels_uses_rate_and_rounds_each_channel() {
        let main = [0, 100, 255, 10];
        let secondary = [255, 0, 255, 20];

        assert_eq!(blend_pixels(&main, &secondary, 0.5), vec![128, 50, 255, 15]);
        assert_eq!(blend_pixels(&main, &secondary, 0.25), vec![64, 75, 255, 13]);
    }

    #[test]
    fn blend_pixels_returns_input_at_rate_boundaries() {
        let main = [0, 64, 255];
        let secondary = [255, 128, 1];

        assert_eq!(blend_pixels(&main, &secondary, 0.0), main);
        assert_eq!(blend_pixels(&main, &secondary, 1.0), secondary);
    }

    #[test]
    fn blend_pixels_clamps_channels_to_u8_range() {
        let main = [0, 255];
        let secondary = [255, 0];

        assert_eq!(blend_pixels(&main, &secondary, -1.0), vec![0, 255]);
        assert_eq!(blend_pixels(&main, &secondary, 2.0), vec![255, 0]);
    }

    #[test]
    #[should_panic(expected = "画素バッファ長が一致していない")]
    fn blend_pixels_requires_equal_buffer_lengths() {
        let _ = blend_pixels(&[0], &[], 0.5);
    }
}

#[cfg(test)]
mod scale_to_output_tests {
    use super::{
        scale_to_fit_one_side_dims, scale_to_output_dims, scale_to_stretch_dims, ScaleToPlan,
    };

    #[test]
    fn stretch_returns_target() {
        assert_eq!(scale_to_stretch_dims(512, 300), (512, 300));
    }

    #[test]
    fn fit_width_only() {
        assert_eq!(scale_to_fit_one_side_dims(1000, 500, 512, 0), (512, 256));
    }

    #[test]
    fn fit_height_only() {
        assert_eq!(scale_to_fit_one_side_dims(1000, 500, 0, 100), (200, 100));
    }

    #[test]
    fn fit_clamps_other_side_to_one() {
        assert_eq!(scale_to_fit_one_side_dims(1000, 1, 10, 0), (10, 1));
        assert_eq!(scale_to_fit_one_side_dims(1, 1000, 0, 10), (1, 10));
    }

    #[test]
    fn output_crop_both_sides() {
        assert_eq!(
            scale_to_output_dims(300, 200, 500, 333, true),
            ScaleToPlan {
                resize: (500, 334),
                crop: Some((0, 0, 500, 333)),
            }
        );
    }

    #[test]
    fn output_stretch_without_crop() {
        let plan = scale_to_output_dims(300, 200, 500, 333, false);
        assert_eq!(plan.resize, (500, 333));
        assert_eq!(plan.crop, None);
    }

    #[test]
    fn output_one_side_ignores_crop_flag() {
        for crop in [true, false] {
            let plan = scale_to_output_dims(1000, 500, 512, 0, crop);
            assert_eq!(plan.resize, (512, 256));
            assert_eq!(plan.crop, None);
        }
    }
}

#[cfg(test)]
mod scale_to_tests {
    use super::{scale_to_resize_dims, scale_to_scale};

    #[test]
    fn scale_to_uses_the_larger_dimension_ratio() {
        let scale = scale_to_scale(400, 200, 800, 600);

        assert_eq!(scale, 3.0);
    }

    #[test]
    fn scale_to_does_not_clamp_a_scale_below_one() {
        let scale = scale_to_scale(1600, 1200, 800, 600);

        assert_eq!(scale, 0.5);
    }

    #[test]
    fn scale_to_resize_rounds_each_dimension_up() {
        let resized = scale_to_resize_dims(300, 200, 500, 333);

        assert_eq!(resized, (500, 334));
    }

    #[test]
    fn scale_to_resize_keeps_both_dimensions_at_or_above_targets() {
        let resized = scale_to_resize_dims(1920, 1080, 640, 480);

        assert!(resized.0 >= 640);
        assert!(resized.1 >= 480);
        assert_eq!(resized, (854, 480));
    }
}
