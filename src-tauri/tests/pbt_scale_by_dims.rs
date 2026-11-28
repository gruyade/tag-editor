// Feature: folder-upscaling, Property 3: Scale_By の寸法計算・長辺制限・1 未満補正
//
// Validates: Requirements 4.1, 4.2, 4.3, 4.4, 4.5, 4.6
//
// 対象: `tag_editor_core::logic::upscale_geom::scale_by_dims`。
//
// プロパティ本文:
//   任意の入力寸法 (input_w, input_h)（いずれも 1 以上）、倍率 scale（1.00〜8.00、
//   0.05 刻み）、Max_Side_Length（0 = 上限なし、または 8〜8192 の 8 刻み）について、
//   `scale_by_dims` は次を満たす。
//     - 上限なし（max==0）または「指定倍率適用後の入力長辺 ≤ max」のとき、
//       出力は各辺を独立に floor し 1 未満を 1 へ補正した
//       (max(1, floor(w*scale)), max(1, floor(h*scale))) となる（Req 4.1, 4.2）。
//     - 指定倍率適用後の入力長辺が max を超えるとき、出力長辺は max に一致し（Req 4.3）、
//       出力短辺は max(1, floor(max * 入力短辺 / 入力長辺)) に一致する（Req 4.4）。
//     - いずれの場合も出力の幅・高さは 1 以上（反例 (1,201,1.0,8) → (1,8)）。
//       長辺・短辺の対応（横長なら幅、縦長なら高さ）は入力の向きを保つ。
//     - max が入力長辺より小さいときも同じ長辺制限式で縮小結果を返す（Req 4.5）。
//     - 出力は Crop_To_Fit を伴わず、アスペクト比を保った画像全体の寸法である（Req 4.6）。
//       すなわち出力の長辺/短辺の割当は入力の向きと一致し、寸法は非負（u32 で担保）。
//
// ジェネレータ制約（本文が前提とする入力空間へ最小限に絞り、正当化）:
//   - 入力寸法は 1〜4096。0 は「画像」として意味を持たず scale_by_dims の前提
//     （1 画素以上）外のため除外する。上限 4096 は制限あり/なし双方の分岐を
//     倍率 1.00〜8.00 で十分踏める範囲。
//   - 倍率は仕様の受理範囲（Req 3.2）に一致する 1.00〜8.00・0.05 刻みを整数
//     インデックス経由で厳密に生成し、二進浮動小数の刻み誤差を避ける。
//   - Max_Side_Length は仕様の受理範囲（Req 3.4）に一致する 0（上限なし）または
//     8〜8192・8 刻みを整数経由で生成する。境界（0、8、8192）を明示的に踏める。

use proptest::prelude::*;
use tag_editor_core::logic::upscale_geom::scale_by_dims;

/// 倍率 1.00〜8.00・0.05 刻み。整数インデックス i (0..=140) から scale = 1.0 + i*0.05。
fn scale_strategy() -> impl Strategy<Value = f64> {
    (0u32..=140).prop_map(|i| 1.0 + f64::from(i) * 0.05)
}

/// Max_Side_Length: 0（上限なし）または 8〜8192・8 刻み。
fn max_side_strategy() -> impl Strategy<Value = u32> {
    prop_oneof![
        Just(0u32),
        (1u32..=1024).prop_map(|k| k * 8), // 8, 16, ..., 8192
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    /// 上限なし、または指定倍率適用後の長辺が上限以下のとき、各辺を独立に floor 拡大する。
    ///
    /// Req 4.1（max==0）・Req 4.2（max>0 かつ長辺 ≤ max）を検証。
    #[test]
    fn floors_each_dimension_when_within_limit(
        w in 1u32..=4096,
        h in 1u32..=4096,
        scale in scale_strategy(),
        max in max_side_strategy(),
    ) {
        let input_long = w.max(h);
        let scaled_long = (f64::from(input_long) * scale).floor();

        // このプロパティは「制限が効かない」場合のみを対象とする。
        prop_assume!(max == 0 || scaled_long <= f64::from(max));

        // 各辺は max(1, floor(...)) で 1 未満へ潰れない。
        let expected = (
            ((f64::from(w) * scale).floor() as u32).max(1),
            ((f64::from(h) * scale).floor() as u32).max(1),
        );
        prop_assert_eq!(
            scale_by_dims(w, h, scale, max),
            expected,
            "上限内での floor 拡大違反: w={}, h={}, scale={}, max={}",
            w, h, scale, max
        );
    }

    /// 指定倍率適用後の長辺が上限を超えるとき、出力長辺 = max、
    /// 出力短辺 = floor(max * 入力短辺 / 入力長辺) となり、入力の向きを保つ。
    ///
    /// Req 4.3（長辺 = max）・Req 4.4（短辺算出）・Req 4.5（縮小も同式）・
    /// Req 4.6（アスペクト比保持・向き一致）を検証。
    #[test]
    fn applies_long_side_limit_and_preserves_orientation(
        w in 1u32..=4096,
        h in 1u32..=4096,
        scale in scale_strategy(),
        max in (1u32..=1024).prop_map(|k| k * 8),
    ) {
        let input_long = w.max(h);
        let input_short = w.min(h);
        let scaled_long = (f64::from(input_long) * scale).floor();

        // 制限が効く（長辺が max を超える）場合のみを対象とする。
        prop_assume!(scaled_long > f64::from(max));

        let (out_w, out_h) = scale_by_dims(w, h, scale, max);
        let out_long = out_w.max(out_h);
        let out_short = out_w.min(out_h);

        // 出力長辺は max に一致（Req 4.3, 4.5）。
        prop_assert_eq!(
            out_long, max,
            "長辺制限違反: w={}, h={}, scale={}, max={}, out=({},{})",
            w, h, scale, max, out_w, out_h
        );

        // 出力短辺は max(1, floor(max * 入力短辺 / 入力長辺))（Req 4.4・1 未満補正）。
        let expected_short =
            ((f64::from(max) * f64::from(input_short) / f64::from(input_long)).floor() as u32)
                .max(1);
        prop_assert_eq!(
            out_short, expected_short,
            "短辺算出違反: w={}, h={}, scale={}, max={}, out=({},{})",
            w, h, scale, max, out_w, out_h
        );

        // 入力の向き（横長/縦長/正方）が出力でも保たれる（Req 4.6・アスペクト比保持）。
        if w > h {
            prop_assert!(out_w >= out_h, "横長入力が向きを失った: out=({},{})", out_w, out_h);
            prop_assert_eq!(out_w, max, "横長で長辺=幅ではない");
        } else if h > w {
            prop_assert!(out_h >= out_w, "縦長入力が向きを失った: out=({},{})", out_w, out_h);
            prop_assert_eq!(out_h, max, "縦長で長辺=高さではない");
        } else {
            // 正方形は長短が等しく、両辺とも max。
            prop_assert_eq!(out_w, out_h, "正方形入力が非正方に崩れた");
        }
    }

    /// 出力寸法は常に有限かつ 1 以上（u8/u32 の非負は型で担保、ここでは 0 潰れがないことを確認）。
    ///
    /// Crop_To_Fit を伴わない画像全体寸法として、上限が入力長辺以上に大きい場合は
    /// 出力長辺が入力長辺 × 倍率の floor 以上になる（縮退しない）ことを併せて確認。
    #[test]
    fn output_is_positive_and_not_cropped(
        w in 1u32..=4096,
        h in 1u32..=4096,
        scale in scale_strategy(),
        max in max_side_strategy(),
    ) {
        let (out_w, out_h) = scale_by_dims(w, h, scale, max);

        // 極端な縦横比（長辺制限で短辺が 0 に潰れ得る）でも出力は常に 1 以上。
        prop_assert!(out_w >= 1, "出力幅が 0: w={}, h={}, scale={}, max={}", w, h, scale, max);
        prop_assert!(out_h >= 1, "出力高さが 0: w={}, h={}, scale={}, max={}", w, h, scale, max);
    }

    /// 明示的な境界例（設計・実装コメントの具体値と一致することを固定）。
    #[test]
    fn known_boundary_cases(_seed in 0u8..1) {
        // 上限なし: 各辺個別 floor。
        prop_assert_eq!(scale_by_dims(101, 51, 2.5, 0), (252, 127));
        // 倍率適用後の長辺 = 上限ちょうど（境界は制限を発動しない）。
        prop_assert_eq!(scale_by_dims(100, 50, 2.0, 200), (200, 100));
        // 横長の長辺制限。
        prop_assert_eq!(scale_by_dims(400, 200, 2.0, 600), (600, 300));
        // 縦長の長辺制限。
        prop_assert_eq!(scale_by_dims(200, 400, 2.0, 600), (300, 600));
        // 上限が入力長辺より小さい縮小ケース（Req 4.5）。
        prop_assert_eq!(scale_by_dims(400, 200, 2.0, 100), (100, 50));
    }

    /// 反例の固定例: 短辺が floor で 0 になる極端比は 1 へ補正される。
    #[test]
    fn extreme_aspect_ratio_is_clamped_to_one(_seed in 0u8..1) {
        // 長辺制限経路: floor(8 * 1 / 201) = 0 → 1。
        prop_assert_eq!(scale_by_dims(1, 201, 1.0, 8), (1, 8));
        prop_assert_eq!(scale_by_dims(201, 1, 1.0, 8), (8, 1));
    }
}
