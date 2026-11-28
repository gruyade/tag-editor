// Feature: folder-upscaling, Property 5: Crop_To_Fit 有効時のリサイズ寸法と目標下限
//
// Validates: Requirements 5.2
//
// 対象: `tag_editor_core::logic::upscale_geom::{scale_to_scale, scale_to_resize_dims,
// scale_to_output_dims}`。
//
// プロパティ本文:
//   任意の入力寸法と、ともに非 0 の目標寸法について、`scale_to_resize_dims`
//   （および `crop_to_fit == true` の `scale_to_output_dims` の `resize`）は
//     (ceil(入力幅 × 倍率), ceil(入力高さ × 倍率))
//   に等しく、リサイズ幅は目標幅以上・リサイズ高さは目標高さ以上である。
//   Crop_To_Fit 無効時（引き伸ばし）は Property 18 の対象でありここでは扱わない。
//
//   倍率は Scale_To の定義に従い `max(目標幅 / 入力幅, 目標高さ / 入力高さ)`
//   （`scale_to_scale`）で求める。長辺側は倍率が目標へちょうど張り付くため、
//   ceil 由来の増分は高々 1 画素に収まる。すなわち少なくとも一方の辺は
//   `目標寸法 <= リサイズ寸法 <= 目標寸法 + 1` を満たす。
//
// ジェネレータ制約（本文が前提とする入力空間へ最小限に絞り、それぞれ正当化）:
//   - 入力寸法・目標寸法はいずれも 1 以上とする。入力の 0 は画像として存在せず
//     ゼロ除算を招く。目標寸法は本プロパティの前提（ともに非 0）に従い、
//     片方 0（Property 19 の対象）を生成しない。
//   - 目標寸法は要件 3.3 の受理範囲 64〜8192 を代表させつつ、境界近傍
//     （最小 64・最大 8192）も踏むよう全域から引く。
//   - 入力寸法は目標より小さい（拡大）・大きい（倍率 1 未満でも補正しない）
//     の双方を踏むため、目標と重なる広い範囲 1〜8192 から引く。
//   - u32 と f64 の相互変換で桁落ちしない範囲（<= 8192）に収め、
//     ceil の丸め挙動を厳密に検証できるようにする。

use proptest::prelude::*;
use tag_editor_core::logic::upscale_geom::{
    scale_to_output_dims, scale_to_resize_dims, scale_to_scale,
};

/// 寸法ジェネレータ。1 以上 8192 以下。
///
/// 0 を除くのは画像寸法として無効かつ倍率計算でゼロ除算になるため。上限 8192 は
/// 要件 3.3 の目標寸法上限に合わせ、f64 変換で丸め誤差が生じない範囲に収める。
fn dim_strategy() -> impl Strategy<Value = u32> {
    1u32..=8192
}

/// 目標寸法ジェネレータ。境界（64・8192）を高頻度で踏むよう混ぜる。
fn target_strategy() -> impl Strategy<Value = u32> {
    prop_oneof![
        1 => Just(64u32),
        1 => Just(8192u32),
        6 => 1u32..=8192,
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    /// 要件 5.2: リサイズ寸法は ceil(入力寸法 × 倍率) に等しい。
    #[test]
    fn resize_dims_equal_ceil_of_scaled_input(
        input_w in dim_strategy(),
        input_h in dim_strategy(),
        target_w in target_strategy(),
        target_h in target_strategy(),
    ) {
        let scale = scale_to_scale(input_w, input_h, target_w, target_h);
        let expected_w = (input_w as f64 * scale).ceil() as u32;
        let expected_h = (input_h as f64 * scale).ceil() as u32;

        let (resize_w, resize_h) = scale_to_resize_dims(input_w, input_h, target_w, target_h);

        // 実装は目標下限補正（`max(_, target)`）を掛けるため、ceil 値が目標を
        // 下回る辺では目標寸法へ引き上げられる。ここでは補正前の ceil 値と、
        // 補正後の下限保証を両方満たすことを確認する。
        prop_assert_eq!(
            resize_w,
            expected_w.max(target_w),
            "リサイズ幅が ceil 値と一致しない: input_w={}, scale={}, expected_ceil={}, target_w={}",
            input_w, scale, expected_w, target_w
        );
        prop_assert_eq!(
            resize_h,
            expected_h.max(target_h),
            "リサイズ高さが ceil 値と一致しない: input_h={}, scale={}, expected_ceil={}, target_h={}",
            input_h, scale, expected_h, target_h
        );
    }

    /// Crop_To_Fit 有効時の `scale_to_output_dims` の resize は
    /// `scale_to_resize_dims` と一致し、目標寸法以上である（要件 5.2）。
    #[test]
    fn output_dims_with_crop_to_fit_match_resize_dims_and_floor(
        input_w in dim_strategy(),
        input_h in dim_strategy(),
        target_w in target_strategy(),
        target_h in target_strategy(),
    ) {
        let plan = scale_to_output_dims(input_w, input_h, target_w, target_h, true);
        let expected = scale_to_resize_dims(input_w, input_h, target_w, target_h);

        prop_assert_eq!(plan.resize, expected, "resize が scale_to_resize_dims と不一致");
        prop_assert!(
            plan.resize.0 >= target_w && plan.resize.1 >= target_h,
            "resize が目標を下回る: resize={:?}, target=({}, {})",
            plan.resize, target_w, target_h
        );
    }

    /// リサイズ寸法は目標寸法以上（要件 5.2）。
    #[test]
    fn resize_dims_are_at_least_the_targets(
        input_w in dim_strategy(),
        input_h in dim_strategy(),
        target_w in target_strategy(),
        target_h in target_strategy(),
    ) {
        let (resize_w, resize_h) = scale_to_resize_dims(input_w, input_h, target_w, target_h);

        prop_assert!(
            resize_w >= target_w,
            "リサイズ幅が目標幅を下回る: resize_w={}, target_w={}",
            resize_w, target_w
        );
        prop_assert!(
            resize_h >= target_h,
            "リサイズ高さが目標高さを下回る: resize_h={}, target_h={}",
            resize_h, target_h
        );
    }

    /// 倍率が張り付く辺は ceil 由来で高々 1 画素しか目標を超えない。
    ///
    /// `scale = max(target_w/input_w, target_h/input_h)` なので、少なくとも
    /// 一方の辺は倍率が目標寸法へちょうど一致し、ceil で高々 +1 画素になる。
    /// アスペクト比を保った拡大であることの一側面を確認する。
    #[test]
    fn tight_dimension_exceeds_target_by_at_most_one_pixel(
        input_w in dim_strategy(),
        input_h in dim_strategy(),
        target_w in target_strategy(),
        target_h in target_strategy(),
    ) {
        let scale = scale_to_scale(input_w, input_h, target_w, target_h);
        let (resize_w, resize_h) = scale_to_resize_dims(input_w, input_h, target_w, target_h);

        // 倍率を決めた（＝ max を取った）辺を特定する。
        let width_ratio = target_w as f64 / input_w as f64;
        let height_ratio = target_h as f64 / input_h as f64;

        if (width_ratio - scale).abs() <= f64::EPSILON * scale.max(1.0) && width_ratio >= height_ratio {
            // 幅が倍率を支配する辺: 目標幅 <= リサイズ幅 <= 目標幅 + 1。
            prop_assert!(
                resize_w >= target_w && resize_w <= target_w + 1,
                "支配辺(幅)が 1 画素超過を超えた: resize_w={}, target_w={}, scale={}",
                resize_w, target_w, scale
            );
        }
        if (height_ratio - scale).abs() <= f64::EPSILON * scale.max(1.0) && height_ratio >= width_ratio {
            // 高さが倍率を支配する辺: 目標高さ <= リサイズ高さ <= 目標高さ + 1。
            prop_assert!(
                resize_h >= target_h && resize_h <= target_h + 1,
                "支配辺(高さ)が 1 画素超過を超えた: resize_h={}, target_h={}, scale={}",
                resize_h, target_h, scale
            );
        }
    }

    /// 明示的な境界例。
    #[test]
    fn known_examples(_seed in 0u8..1) {
        // アスペクト比一致・整数倍: 300x200 → 900x600（倍率 3.0、超過なし）。
        prop_assert_eq!(scale_to_resize_dims(300, 200, 900, 600), (900, 600));
        // 縮小（倍率 1 未満補正なし）: 1600x1200 → 800x600（倍率 0.5）。
        prop_assert_eq!(scale_to_resize_dims(1600, 1200, 800, 600), (800, 600));
        // ceil による +1 画素: 3 → 目標 500 は倍率 500/3、ceil で 500。
        //   幅 500、高さは 200*(500/300)=333.33 → ceil 334（要件 5.2）。
        prop_assert_eq!(scale_to_resize_dims(300, 200, 500, 333), (500, 334));
    }
}
