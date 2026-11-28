// Feature: folder-upscaling, Property 8: 設定妥当性の同値条件
//
// Property 8: 任意のアップスケール設定について、`validate_upscale_request` が
// 設定を受理すること（Ok）は、次の連言と同値である。
//   - Scale_By と Scale_To のいずれか 1 つだけが指定される（型 `UpscaleMode` で担保）
//   - Scale_By の倍率が 1.00〜8.00 かつ 0.05 刻み
//   - Scale_To の目標幅・目標高さがそれぞれ 0（未指定）または 64〜8192 かつ 8 刻み、
//     かつ両方 0 ではない
//   - Scale_By のとき Max_Side_Length が 0〜8192 かつ 8 刻み（0 は上限なし）
//   - Scale_To のとき Max_Side_Length は適用対象として送信されない（型で担保）
//   - Secondary_Rate が 0.00〜1.00 かつ 0.05 刻み
//   - Secondary_Rate > 0 なら Secondary_Upscaler が指定される
//   - Main_Upscaler が指定される
// いずれかが崩れると `InvalidInput` として拒否する。
//
// Validates: Requirements 3.1, 3.2, 3.3, 3.4, 3.5, 3.6, 3.7, 3.8, 3.9, 3.10, 3.11, 6.2

use proptest::prelude::*;
use tag_editor_core::error::AppErrorKind;
use tag_editor_core::models::{SourceSelection, UpscaleMode, UpscaleRequest};
use tag_editor_core::services::upscale_service::validate_upscale_request;

// --- 実装が用いる範囲・刻み定数（テスト側の独立実装として再掲） ---
const SCALE_MIN: f64 = 1.0;
const SCALE_MAX: f64 = 8.0;
const SCALE_STEP: f64 = 0.05;
const TARGET_MIN: u32 = 64;
const TARGET_MAX: u32 = 8192;
const TARGET_STEP: u32 = 8;
const RATE_MIN: f64 = 0.0;
const RATE_MAX: f64 = 1.0;
const RATE_STEP: f64 = 0.05;

/// テスト側の独立した受理述語。実装 `validate_upscale_request` が Ok を返す
/// 条件を、Property 8 の連言としてそのまま書き下す。実装とは別ロジックで
/// 表現することで、両者の同値性を検証する。
fn accepts_expected(request: &UpscaleRequest) -> bool {
    // Main_Upscaler は必須（空白のみは未指定扱い、要件 6.2）。
    if request.main_upscaler.trim().is_empty() {
        return false;
    }

    // 方式ごとの数値範囲・刻み（要件 3.2, 3.3, 3.4, 3.5）。
    let mode_ok = match &request.mode {
        UpscaleMode::ScaleBy {
            scale,
            max_side_length,
        } => {
            let scale_ok = in_float_step(*scale, SCALE_MIN, SCALE_MAX, SCALE_STEP);
            // Max_Side_Length は 0（上限なし）または 8 刻みで 8192 以下。
            let max_ok = *max_side_length == 0
                || (*max_side_length % TARGET_STEP == 0 && *max_side_length <= TARGET_MAX);
            scale_ok && max_ok
        }
        UpscaleMode::ScaleTo {
            target_w, target_h, ..
        } => {
            // 各辺は 0（未指定）または 64〜8192 かつ 8 刻み、両方 0 は不可（要件 3.11）。
            let side_ok = |v: u32| v == 0 || in_int_step(v, TARGET_MIN, TARGET_MAX, TARGET_STEP);
            side_ok(*target_w) && side_ok(*target_h) && !(*target_w == 0 && *target_h == 0)
        }
    };
    if !mode_ok {
        return false;
    }

    // Secondary_Rate の範囲・刻み（要件 3.6）。
    if !in_float_step(request.secondary_rate, RATE_MIN, RATE_MAX, RATE_STEP) {
        return false;
    }

    // Secondary_Rate > 0 なら Secondary_Upscaler が必須（要件 3.8）。
    if request.secondary_rate > RATE_MIN {
        let has_secondary = request
            .secondary_upscaler
            .as_deref()
            .is_some_and(|name| !name.trim().is_empty());
        if !has_secondary {
            return false;
        }
    }

    true
}

/// 浮動小数点値が範囲内かつ刻みに一致するか（実装と同じ許容誤差で判定）。
fn in_float_step(value: f64, min: f64, max: f64, step: f64) -> bool {
    if !value.is_finite() || value < min || value > max {
        return false;
    }
    let step_index = ((value - min) / step).round();
    let reconstructed = min + step_index * step;
    (value - reconstructed).abs() <= 1e-9
}

/// 整数値が範囲内かつ刻みに一致するか。
fn in_int_step(value: u32, min: u32, max: u32, step: u32) -> bool {
    value >= min && value <= max && (value - min).is_multiple_of(step)
}

// --- 生成器 ---

/// 刻みインデックスから浮動小数点値を組み立てる生成器。
///
/// `on_step == true` のときは `min + idx*step`（範囲内の刻み一致値）を、
/// `false` のときは刻みや範囲を意図的に外した値を生成する。二進浮動小数点
/// 誤差を避けるため、刻み一致値は必ずインデックス経由で構成する。
fn scale_strategy() -> impl Strategy<Value = f64> {
    prop_oneof![
        // 範囲内・刻み一致（1.00, 1.05, ..., 8.00）。
        (0u32..=140).prop_map(|idx| SCALE_MIN + f64::from(idx) * SCALE_STEP),
        // 刻み外し（+0.02 など半端な加算）。
        (0u32..=140).prop_map(|idx| SCALE_MIN + f64::from(idx) * SCALE_STEP + 0.02),
        // 範囲外（下限未満・上限超過）。
        prop::sample::select(vec![0.0, 0.95, 0.99, 8.05, 9.0, 100.0, -1.0]),
        // 非有限。
        prop::sample::select(vec![f64::NAN, f64::INFINITY, f64::NEG_INFINITY]),
    ]
}

/// Secondary_Rate の生成器。範囲内刻み一致・刻み外し・範囲外・非有限を混ぜる。
fn rate_strategy() -> impl Strategy<Value = f64> {
    prop_oneof![
        // 範囲内・刻み一致（0.00, 0.05, ..., 1.00）。
        (0u32..=20).prop_map(|idx| RATE_MIN + f64::from(idx) * RATE_STEP),
        // 刻み外し。
        (0u32..=20).prop_map(|idx| RATE_MIN + f64::from(idx) * RATE_STEP + 0.01),
        // 範囲外。
        prop::sample::select(vec![-0.05, -1.0, 1.01, 1.5, 2.0]),
        // 非有限。
        prop::sample::select(vec![f64::NAN, f64::INFINITY]),
    ]
}

/// Max_Side_Length の生成器。0（上限なし）・刻み一致・刻み外し・範囲外を混ぜる。
fn max_side_strategy() -> impl Strategy<Value = u32> {
    prop_oneof![
        Just(0u32),
        (1u32..=1024).prop_map(|k| k * TARGET_STEP), // 8 刻み（8..=8192）
        prop::sample::select(vec![1u32, 7, 9, 63, 100, 8193, 8200, 10_000]),
    ]
}

/// 目標寸法（幅・高さ）の生成器。刻み一致・刻み外し・範囲外を混ぜる。
fn target_dim_strategy() -> impl Strategy<Value = u32> {
    prop_oneof![
        (8u32..=1024).prop_map(|k| k * TARGET_STEP), // 8 刻み（64..=8192）
        // 0（未指定）、1〜63 の範囲外、刻み外し、上限超過（要件 3.11）。
        Just(0u32),
        1u32..=63,
        prop::sample::select(vec![65u32, 71, 100, 8193, 8200, 16_384]),
    ]
}

/// UpscaleMode の生成器。Scale_By / Scale_To の双方を混ぜる。
fn mode_strategy() -> impl Strategy<Value = UpscaleMode> {
    let scale_by = (scale_strategy(), max_side_strategy()).prop_map(|(scale, max_side_length)| {
        UpscaleMode::ScaleBy {
            scale,
            max_side_length,
        }
    });
    let scale_to = (target_dim_strategy(), target_dim_strategy(), any::<bool>()).prop_map(
        |(target_w, target_h, crop_to_fit)| UpscaleMode::ScaleTo {
            target_w,
            target_h,
            crop_to_fit,
        },
    );
    prop_oneof![scale_by, scale_to]
}

/// Main_Upscaler 名の生成器。空・空白のみ・非空を混ぜる（要件 6.2）。
fn main_upscaler_strategy() -> impl Strategy<Value = String> {
    prop::sample::select(vec!["", "   ", "\t", "main", "ESRGAN", "アップスケーラー"])
        .prop_map(|s| s.to_string())
}

/// Secondary_Upscaler 名の生成器。未指定・空文字・空白のみ・非空を混ぜる。
fn secondary_upscaler_strategy() -> impl Strategy<Value = Option<String>> {
    prop::sample::select(vec![
        None,
        Some(String::new()),
        Some("  ".to_string()),
        Some("secondary".to_string()),
        Some("副".to_string()),
    ])
}

/// UpscaleRequest の生成器。各フィールドを独立に振り、有効/無効を広く混ぜる。
fn request_strategy() -> impl Strategy<Value = UpscaleRequest> {
    (
        mode_strategy(),
        main_upscaler_strategy(),
        secondary_upscaler_strategy(),
        rate_strategy(),
    )
        .prop_map(
            |(mode, main_upscaler, secondary_upscaler, secondary_rate)| UpscaleRequest {
                source: SourceSelection::InputFolder {
                    folder: "input".to_string(),
                },
                output_folder: "output".to_string(),
                mode,
                main_upscaler,
                secondary_upscaler,
                secondary_rate,
            },
        )
}

/// 固定例: 目標 512×0・入力 1000×500 は縦横比維持で 512×256、切り出しなし。
#[test]
fn scale_to_output_dims_one_side_zero_example() {
    use tag_editor_core::logic::upscale_geom::{scale_to_output_dims, ScaleToPlan};

    for crop_to_fit in [false, true] {
        assert_eq!(
            scale_to_output_dims(1000, 500, 512, 0, crop_to_fit),
            ScaleToPlan {
                resize: (512, 256),
                crop: None,
            }
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// Property 8: 受理は連言条件と同値であり、崩れると InvalidInput で拒否する。
    #[test]
    fn accepts_iff_all_conditions_hold(request in request_strategy()) {
        let result = validate_upscale_request(&request);
        let expected = accepts_expected(&request);

        prop_assert_eq!(
            result.is_ok(),
            expected,
            "受理判定が期待と不一致: request={:?}, actual_ok={}, expected_ok={}",
            request,
            result.is_ok(),
            expected
        );

        match result {
            Ok(settings) => {
                // 受理時は設定が要求の方式・混合率をそのまま反映する。
                prop_assert_eq!(&settings.mode, &request.mode);
                prop_assert!((settings.secondary_rate - request.secondary_rate).abs() <= 1e-9);
            }
            Err(error) => {
                // 拒否は必ず InvalidInput（要件 3.7）。
                prop_assert!(
                    error.kind == AppErrorKind::InvalidInput,
                    "拒否種別が InvalidInput でない: {:?}",
                    error
                );
            }
        }
    }
}
