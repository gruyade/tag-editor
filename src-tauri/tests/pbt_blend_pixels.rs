// Feature: folder-upscaling, Property 7: 画素混合と Secondary_Rate の境界
//
// Property 7: 任意の同一寸法の Main 出力・Secondary 出力と `0.0 <= rate <= 1.0`
// について、`blend_pixels` の各チャンネル値は
//   round(main * (1 - rate) + secondary * rate)
// に等しく 0〜255 に収まる。`rate == 0.0` のとき出力は Main 出力に一致し、
// `rate == 1.0` のとき出力は Secondary 出力に一致する。
//
// Validates: Requirements 6.3, 6.7, 6.8
//
// 対象: `tag_editor_core::logic::upscale_geom::blend_pixels`。
//
// ジェネレータ制約（design.md「Testing Strategy」の混合エッジを踏む）:
//   - rate は 0.00〜1.00 を 0.05 刻みで生成する（境界 0.00 / 0.05 / 1.00 を
//     確実に踏む）。設定検証で受理される rate はこの範囲・刻みのため、
//     入力空間をそこへ絞る。二進浮動小数点誤差を避けるため刻みインデックス
//     経由で構成する。
//   - 画素バッファは同色／異色・全チャンネル境界値（0 / 255）を高頻度で
//     踏むため、各チャンネルを小さなプール（0, 1, 127, 128, 254, 255 と任意値）
//     から生成する。長さは 0（空）から 32 まで振り、同一長前提を満たす。

use proptest::prelude::*;
use tag_editor_core::logic::upscale_geom::blend_pixels;

const RATE_STEP: f64 = 0.05;

/// rate 生成器。0.00〜1.00 を 0.05 刻みで生成（0.00 / 1.00 を含む）。
fn rate_strategy() -> impl Strategy<Value = f64> {
    (0u32..=20).prop_map(|idx| f64::from(idx) * RATE_STEP)
}

/// 単一チャンネル値の生成器。境界値（0 / 255）と付近を高頻度で踏む。
fn channel_strategy() -> impl Strategy<Value = u8> {
    prop_oneof![
        4 => prop::sample::select(vec![0u8, 1, 127, 128, 254, 255]),
        1 => any::<u8>(),
    ]
}

/// 同一長の Main / Secondary バッファ対を生成する。
///
/// まず共通の長さ（0〜32）を選び、その長さぶん Main・Secondary を独立生成する
/// ことで、必ず同一長かつ同色/異色が混在する画素対を得る。
fn buffer_pair_strategy() -> impl Strategy<Value = (Vec<u8>, Vec<u8>)> {
    (0usize..=32).prop_flat_map(|len| {
        (
            prop::collection::vec(channel_strategy(), len),
            prop::collection::vec(channel_strategy(), len),
        )
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    /// 各チャンネルは round(main*(1-rate)+secondary*rate) に等しく 0〜255 に収まり、
    /// 入出力長が一致する。
    #[test]
    fn channels_match_rounded_blend_and_stay_in_range(
        (main, secondary) in buffer_pair_strategy(),
        rate in rate_strategy(),
    ) {
        let result = blend_pixels(&main, &secondary, rate);

        // 同一長前提: 入力長と出力長が一致する。
        prop_assert_eq!(
            result.len(),
            main.len(),
            "入出力長不一致: main.len()={}, result.len()={}",
            main.len(),
            result.len()
        );

        for (idx, (&out, (&m, &s))) in result
            .iter()
            .zip(main.iter().zip(secondary.iter()))
            .enumerate()
        {
            let expected = (f64::from(m) * (1.0 - rate) + f64::from(s) * rate).round();
            // 0〜255 に収まる（clamp 前の期待値も範囲内のはずだが明示検証）。
            prop_assert!(
                (0.0..=255.0).contains(&expected),
                "期待値が範囲外: idx={}, main={}, secondary={}, rate={}, expected={}",
                idx, m, s, rate, expected
            );
            prop_assert_eq!(
                out,
                expected as u8,
                "混合値不一致: idx={}, main={}, secondary={}, rate={}, actual={}, expected={}",
                idx, m, s, rate, out, expected as u8
            );
        }
    }

    /// rate == 0.0 のとき出力は Main に一致する（要件 6.7）。
    #[test]
    fn rate_zero_yields_main((main, secondary) in buffer_pair_strategy()) {
        prop_assert_eq!(
            blend_pixels(&main, &secondary, 0.0),
            main,
            "rate=0.0 で Main と不一致"
        );
    }

    /// rate == 1.0 のとき出力は Secondary に一致する（要件 6.8）。
    #[test]
    fn rate_one_yields_secondary((main, secondary) in buffer_pair_strategy()) {
        prop_assert_eq!(
            blend_pixels(&main, &secondary, 1.0),
            secondary,
            "rate=1.0 で Secondary と不一致"
        );
    }
}
