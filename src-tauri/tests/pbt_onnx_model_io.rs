//! `onnx_upscaler` の入力形状分類と 8 ビット変換のプロパティテスト。
//!
//! - Property 6: 入力形状の分類（Validates: Requirements 7.2, 7.3, 7.4）
//! - Property 7: 8 ビット変換規則（Validates: Requirements 7.6）

use proptest::prelude::*;
use tag_editor_core::error::AppErrorKind;
use tag_editor_core::services::onnx_upscaler::{classify_input, quantize_unit_f32, InputKind};

/// 1 次元分の値。可変（-1）または正の固定値。
fn dim_strategy() -> impl Strategy<Value = i64> {
    prop_oneof![Just(-1i64), 1i64..=4096]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    /// Feature: onnx-gpu-inference, Property 6: 入力形状の分類
    ///
    /// 次元数（4 以外を含む）・各次元・要素型の任意の組合せで、分類結果が仕様どおりになる。
    ///
    /// **Validates: Requirements 7.2, 7.3, 7.4**
    #[test]
    fn prop_classify_input(
        dims in proptest::collection::vec(dim_strategy(), 0..=6),
        is_f32 in any::<bool>(),
    ) {
        let result = classify_input(&dims, is_f32);

        if dims.len() == 4 && is_f32 {
            let (h, w) = (dims[2], dims[3]);
            match (h > 0, w > 0) {
                // 高さ・幅ともに固定 → Fixed。
                (true, true) => prop_assert_eq!(
                    result,
                    Ok(InputKind::Fixed { h: h as u32, w: w as u32 })
                ),
                // ともに可変 → Dynamic。
                (false, false) => prop_assert_eq!(result, Ok(InputKind::Dynamic)),
                // 片方だけ固定 → 原因を含む ModelLoad。
                _ => {
                    let e = result.expect_err("片方だけ固定はエラー");
                    prop_assert_eq!(e.kind, AppErrorKind::ModelLoad);
                    prop_assert!(!e.message.is_empty());
                }
            }
        } else {
            // 次元数が 4 でない、または f32 でない → 原因を含む ModelLoad。
            let e = result.expect_err("次元数・型の不一致はエラー");
            prop_assert_eq!(e.kind, AppErrorKind::ModelLoad);
            prop_assert!(!e.message.is_empty());
        }
    }
}

/// 有限の f32（0 未満・1 超・境界付近を含む）の生成器。
fn finite_f32() -> impl Strategy<Value = f32> {
    prop_oneof![
        -2.0f32..=2.0,
        0.0f32..=1.0,
        proptest::num::f32::NORMAL,
        proptest::num::f32::SUBNORMAL,
        proptest::num::f32::ZERO,
        (0u32..=510).prop_map(|k| (k as f32 + 0.5) / 255.0 / 2.0),
        Just(0.0f32),
        Just(1.0f32),
        Just(-1.0f32),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    /// Feature: onnx-gpu-inference, Property 7: 8 ビット変換規則
    ///
    /// 有限の f32 に対し、結果は `round(clamp(v, 0, 1) × 255)` に等しい。
    ///
    /// **Validates: Requirements 7.6**
    #[test]
    fn prop_quantize_unit_f32(v in finite_f32()) {
        prop_assume!(v.is_finite());
        let expected = (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        prop_assert_eq!(quantize_unit_f32(v), expected);
    }
}
