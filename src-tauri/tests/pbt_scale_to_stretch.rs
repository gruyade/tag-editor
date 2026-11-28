// Feature: folder-upscaling, Property 18: Scale_To 引き伸ばし（Crop_To_Fit 無効・両方非 0）
//
// Validates: Requirements 5.4
//
// 対象: `tag_editor_core::logic::upscale_geom::scale_to_output_dims`。
//
// プロパティ本文:
//   任意の入力寸法と、両方非 0 の目標寸法（Crop_To_Fit 無効）について、
//   出力計画のリサイズ寸法は (目標幅, 目標高さ) そのもの（縦横比は保たない）で、
//   切り出し指定は None である。
//
// ジェネレータ制約:
//   - 目標寸法は要件 3.3 の受理範囲 64〜8192 を 8 刻みで引く。
//   - 入力寸法は 1〜65535 とし、極端な縦横比（1x65535 等）も踏ませる。
//     引き伸ばしは入力寸法に依存しないことを確認するため広く取る。

use proptest::prelude::*;
use tag_editor_core::logic::upscale_geom::scale_to_output_dims;

/// 目標寸法ジェネレータ。64〜8192、8 刻み。
fn target_strategy() -> impl Strategy<Value = u32> {
    (8u32..=1024).prop_map(|n| n * 8)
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

    /// 要件 5.4: 引き伸ばしは resize=(tw, th)、crop=None。
    #[test]
    fn stretch_resizes_to_target_without_crop(
        input_w in input_strategy(),
        input_h in input_strategy(),
        target_w in target_strategy(),
        target_h in target_strategy(),
    ) {
        let plan = scale_to_output_dims(input_w, input_h, target_w, target_h, false);

        prop_assert_eq!(
            plan.resize,
            (target_w, target_h),
            "リサイズ寸法が目標寸法と一致しない: input=({}, {}), target=({}, {})",
            input_w, input_h, target_w, target_h
        );
        prop_assert!(
            plan.crop.is_none(),
            "Crop_To_Fit 無効なのに切り出しが指定された: {:?}",
            plan.crop
        );
    }
}
