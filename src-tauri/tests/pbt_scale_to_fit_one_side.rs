// Feature: folder-upscaling, Property 19: Scale_To 片方 0 のフィット
//
// Validates: Requirements 5.5, 5.6, 5.7
//
// 対象: `tag_editor_core::logic::upscale_geom::scale_to_output_dims`。
//
// プロパティ本文:
//   目標寸法の一方のみが 0 のとき、Crop_To_Fit の値に関わらず切り出しは None。
//   0 でない側は目標値そのもの、もう一方は
//   max(1, floor(目標 × 入力の他方 / 入力の対応辺)) で、両辺とも 1 以上。
//
// ジェネレータ制約:
//   - 0 でない側の目標は 64〜8192 の範囲から引く（要件 3.3）。
//   - 入力寸法は 1〜65535 とし、極端な縦横比（1x65535 等）も踏ませる。
//     floor が 0 になり max(1, _) で補正される場合を含める。
//   - 期待値は u64 で計算し、実装と独立に floor を求める。

use proptest::prelude::*;
use tag_editor_core::logic::upscale_geom::scale_to_output_dims;

/// 0 でない側の目標寸法ジェネレータ。
fn target_strategy() -> impl Strategy<Value = u32> {
    prop_oneof![
        1 => Just(64u32),
        1 => Just(8192u32),
        6 => 64u32..=8192,
    ]
}

/// 入力寸法ジェネレータ。極端な値（1・65535）を高頻度で混ぜる。
fn input_strategy() -> impl Strategy<Value = u32> {
    prop_oneof![
        1 => Just(1u32),
        1 => Just(65535u32),
        6 => 1u32..=65535,
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    /// 要件 5.5, 5.6, 5.7: 幅のみ指定（高さ 0）。
    #[test]
    fn width_only_fits_keeping_aspect(
        input_w in input_strategy(),
        input_h in input_strategy(),
        target_w in target_strategy(),
        crop_to_fit in any::<bool>(),
    ) {
        let plan = scale_to_output_dims(input_w, input_h, target_w, 0, crop_to_fit);

        let expected_h = ((target_w as u64 * input_h as u64) / input_w as u64).max(1) as u32;
        prop_assert!(plan.crop.is_none(), "切り出しが指定された: {:?}", plan.crop);
        prop_assert_eq!(plan.resize.0, target_w);
        prop_assert_eq!(
            plan.resize.1,
            expected_h,
            "高さが期待値と一致しない: input=({}, {}), target_w={}",
            input_w, input_h, target_w
        );
        prop_assert!(plan.resize.0 >= 1 && plan.resize.1 >= 1);
    }

    /// 要件 5.5, 5.6, 5.7: 高さのみ指定（幅 0）。
    #[test]
    fn height_only_fits_keeping_aspect(
        input_w in input_strategy(),
        input_h in input_strategy(),
        target_h in target_strategy(),
        crop_to_fit in any::<bool>(),
    ) {
        let plan = scale_to_output_dims(input_w, input_h, 0, target_h, crop_to_fit);

        let expected_w = ((target_h as u64 * input_w as u64) / input_h as u64).max(1) as u32;
        prop_assert!(plan.crop.is_none(), "切り出しが指定された: {:?}", plan.crop);
        prop_assert_eq!(plan.resize.1, target_h);
        prop_assert_eq!(
            plan.resize.0,
            expected_w,
            "幅が期待値と一致しない: input=({}, {}), target_h={}",
            input_w, input_h, target_h
        );
        prop_assert!(plan.resize.0 >= 1 && plan.resize.1 >= 1);
    }
}
