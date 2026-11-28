// Feature: folder-upscaling, Property 6: Crop_To_Fit の中央切り出し座標
//
// Validates: Requirements 5.3
//
// 対象: `tag_editor_core::logic::upscale_geom::crop_to_fit_origin`。
//
// プロパティ本文:
//   任意のリサイズ寸法（≥ 目標寸法）と目標寸法について、crop_to_fit_origin は
//     (floor((resize_w - target_w) / 2), floor((resize_h - target_h) / 2))
//   を返す。返す座標は非負であり、切り出し矩形はリサイズ画像内に収まる
//   （x + target_w <= resize_w、y + target_h <= resize_h）。切り出し後の
//   出力寸法は target_w × target_h である。
//
// ジェネレータ制約（本文が前提とする「resize >= target」の入力空間へ絞る）:
//   - target_w, target_h は現実的な出力寸法（Scale_To の目標）を模し 1..=8192 の
//     範囲で生成する。0 は目標寸法として意味を持たないため除外する。
//   - resize_w, resize_h は target 以上を保証するため target + 余白（0 以上）で
//     構成する。余白 0（resize == target で origin=0 の境界）から大きめの値まで
//     踏めるよう、偶数差・奇数差の双方を発生させる余白幅を許す。

use proptest::prelude::*;
use tag_editor_core::logic::upscale_geom::crop_to_fit_origin;

/// 目標寸法とその目標以上のリサイズ寸法の組を生成する。
///
/// `(target, target + margin)` の形で resize >= target を常に満たしつつ、
/// margin=0（境界）から差が偶数・奇数の両方に到達する範囲を踏む。
fn dim_pair() -> impl Strategy<Value = (u32, u32)> {
    (1u32..=8192, 0u32..=8192).prop_map(|(target, margin)| (target, target.saturating_add(margin)))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    /// Property 6 本体: 中央配置の式・非負・矩形内包・出力寸法一致。
    #[test]
    fn crop_to_fit_origin_centers_within_resize(
        (target_w, resize_w) in dim_pair(),
        (target_h, resize_h) in dim_pair(),
    ) {
        let (x, y) = crop_to_fit_origin(resize_w, resize_h, target_w, target_h);

        // 中央配置の式（floor((resize - target) / 2)）。
        prop_assert_eq!(
            x,
            (resize_w - target_w) / 2,
            "x が中央配置の式に一致しない: resize_w={}, target_w={}",
            resize_w, target_w
        );
        prop_assert_eq!(
            y,
            (resize_h - target_h) / 2,
            "y が中央配置の式に一致しない: resize_h={}, target_h={}",
            resize_h, target_h
        );

        // 切り出し矩形がリサイズ画像内に収まる（矩形内包）。
        // x, y は u32 のため非負は型で保証される。上限のみ検証する。
        prop_assert!(
            x + target_w <= resize_w,
            "矩形が右にはみ出す: x={}, target_w={}, resize_w={}",
            x, target_w, resize_w
        );
        prop_assert!(
            y + target_h <= resize_h,
            "矩形が下にはみ出す: y={}, target_h={}, resize_h={}",
            y, target_h, resize_h
        );
    }

    /// resize == target のとき origin は (0, 0)（余白なしの境界）。
    #[test]
    fn crop_to_fit_origin_is_zero_when_resize_equals_target(
        target_w in 1u32..=8192,
        target_h in 1u32..=8192,
    ) {
        prop_assert_eq!(
            crop_to_fit_origin(target_w, target_h, target_w, target_h),
            (0, 0),
            "resize == target で origin が (0,0) でない"
        );
    }
}
