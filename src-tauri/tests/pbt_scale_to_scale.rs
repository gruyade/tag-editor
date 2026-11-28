// Feature: folder-upscaling, Property 4: Scale_To の倍率（1 未満を補正しない）
//
// **Validates: Requirements 5.1**
//
// 対象: `tag_editor_core::logic::upscale_geom::scale_to_scale`。
//
// プロパティ本文:
//   任意の入力寸法と、ともに非 0 の目標寸法について、
//   `scale_to_scale(iw, ih, tw, th)` は `max(tw/iw, th/ih)` に等しく、
//   入力が目標より大きく倍率が 1 未満になる場合でも 1 へ補正しない（要件 5.1）。
//   下記の「目標到達」「最小性」は倍率式の帰結を確かめる補助検証であり、
//   Property 4 の本文（5.1）の範囲内で扱う。
//
// ジェネレータ制約（本文が前提とする入力空間へ最小限に絞り、それぞれ正当化）:
//   - 目標寸法 tw/th は「ともに非 0」に限定する（1 以上で生成）。片側 0 は
//     Scale_To の縦横比維持フィット（scale_to_fit_one_side_dims）の対象で、
//     scale_to_scale の前提外のため生成しない。
//   - 入力寸法 iw/ih は 1 以上の正の画素数。0 はゼロ除算になるため生成しない。
//   - 浮動小数点比較は f64 の丸め誤差を許容するため、到達・最小性の検証には
//     相対/絶対の微小許容を用いる。倍率一致（5.1）は仕様上の式そのままなので
//     厳密一致を要求する。
//   - 1 未満を確実に踏むため、目標が入力より小さくなり得る範囲を含める。

use proptest::prelude::*;
use tag_editor_core::logic::upscale_geom::scale_to_scale;

/// 寸法ジェネレータ。1〜4096 の正の画素数。上限は現実的な画像サイズを
/// 模しつつ、拡大・縮小の双方（1 未満倍率）を踏めるよう広めに取る。
fn dim() -> impl Strategy<Value = u32> {
    1u32..=4096
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    /// 要件 5.1: 倍率は max(tw/iw, th/ih) と厳密に一致する。
    #[test]
    fn scale_equals_max_ratio(iw in dim(), ih in dim(), tw in dim(), th in dim()) {
        let s = scale_to_scale(iw, ih, tw, th);
        let expected = (tw as f64 / iw as f64).max(th as f64 / ih as f64);
        prop_assert_eq!(
            s,
            expected,
            "倍率不一致: iw={}, ih={}, tw={}, th={}, s={}, expected={}",
            iw, ih, tw, th, s, expected
        );
    }

    /// 要件 5.1（補助）: 倍率適用後は両次元とも目標以上へ到達する。
    #[test]
    fn scale_reaches_both_targets(iw in dim(), ih in dim(), tw in dim(), th in dim()) {
        let s = scale_to_scale(iw, ih, tw, th);
        // 丸め誤差を吸収する微小許容（目標比の相対誤差）。
        let eps = 1e-9;
        prop_assert!(
            s * iw as f64 >= tw as f64 * (1.0 - eps),
            "幅が目標未満: iw={}, tw={}, s={}, s*iw={}",
            iw, tw, s, s * iw as f64
        );
        prop_assert!(
            s * ih as f64 >= th as f64 * (1.0 - eps),
            "高さが目標未満: ih={}, th={}, s={}, s*ih={}",
            ih, th, s, s * ih as f64
        );
    }

    /// 要件 5.1（補助）: これは両次元を目標以上へ届かせる最小倍率である。
    /// s を僅かに下回る倍率 s*(1-δ) では、少なくとも一方の次元が目標に届かない。
    #[test]
    fn scale_is_minimal(iw in dim(), ih in dim(), tw in dim(), th in dim()) {
        let s = scale_to_scale(iw, ih, tw, th);
        let smaller = s * (1.0 - 1e-6);
        let width_ok = smaller * iw as f64 >= tw as f64;
        let height_ok = smaller * ih as f64 >= th as f64;
        prop_assert!(
            !(width_ok && height_ok),
            "最小性違反: より小さい倍率 {} でも両次元が目標以上 (iw={}, ih={}, tw={}, th={})",
            smaller, iw, ih, tw, th
        );
    }

    /// 要件 5.1: 目標が入力より小さい場合、倍率 < 1 をそのまま返す（補正なし）。
    #[test]
    fn scale_below_one_not_clamped(
        iw in 2000u32..=4096,
        ih in 2000u32..=4096,
        tw in 1u32..=1000,
        th in 1u32..=1000,
    ) {
        let s = scale_to_scale(iw, ih, tw, th);
        prop_assert!(
            s < 1.0,
            "1 未満補正なし違反: 縮小ケースで s>=1 (iw={}, ih={}, tw={}, th={}, s={})",
            iw, ih, tw, th, s
        );
    }

    /// 明示的な境界例（要件 5.1）。
    #[test]
    fn known_examples(_seed in 0u8..1) {
        // 幅比 2.0・高さ比 3.0 → 大きい方 3.0。
        prop_assert_eq!(scale_to_scale(400, 200, 800, 600), 3.0);
        // 縮小: 目標が入力の半分 → 0.5 をそのまま返す。
        prop_assert_eq!(scale_to_scale(1600, 1200, 800, 600), 0.5);
    }
}
