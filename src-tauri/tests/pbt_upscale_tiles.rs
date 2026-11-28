// Feature: onnx-gpu-inference, Property 9: Tile_Frame の計算
// Feature: onnx-gpu-inference, Property 10: タイル窓の被覆
//
// Validates: Requirements 8.3, 8.5, 8.7
//
// 対象: `tag_editor_core::logic::upscale_tiles`
//   (`frame_plan_dynamic` / `frame_plan_fixed` / `plan_windows`)。
//
// Property 9:
//   任意の画像寸法（1 以上）、偶数の tile_core、偶数の pad に対し、frame_plan_dynamic の
//   各軸は frame = min(tile_core, 画像寸法を偶数へ切り上げ) + 2×pad（偶数）、
//   core = min(tile_core, 画像寸法) で、core + 2×pad ≤ frame。
//   任意の画像寸法と frame > 2×pad のモデル入力寸法に対し、frame_plan_fixed の frame は
//   モデル入力寸法に等しく、core = min(frame − 2×pad, 画像寸法)。
//
// Property 10:
//   任意の画像寸法（1 以上）と FramePlan に対し、plan_windows の core 集合は画像の全画素を
//   ちょうど 1 回ずつ覆い、各窓の左上は core の左上から pad を引いた座標に等しい。
//   幅・高さ・core のいずれかが 0 なら空。
//
// ジェネレータ制約:
//   - 画像寸法は 1〜300（被覆の画素カウントを軽く保ちつつ複数タイル・端の部分タイルを踏む）。
//   - tile_core / pad は仕様どおり偶数（Property 9 の前提）。
//   - Property 10 の FramePlan は frame_w/h を core + 2×pad 以上の任意値にし、
//     core は 0 を含む 0〜64 で生成する（0 の空ケースを踏む）。

use proptest::prelude::*;
use tag_editor_core::logic::upscale_tiles::{
    frame_plan_dynamic, frame_plan_fixed, plan_windows, FramePlan,
};

/// 偶数へ切り上げる（テスト側の独立実装）。
fn even_up(v: u32) -> u32 {
    v + (v & 1)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    /// Feature: onnx-gpu-inference, Property 9: Tile_Frame の計算（Dynamic）
    ///
    /// Validates: Requirements 8.3
    #[test]
    fn property9_dynamic_frame_plan(
        w in 1u32..=2000,
        h in 1u32..=2000,
        tile_core in (1u32..=256).prop_map(|k| k * 2), // 2..=512 の偶数
        pad in (0u32..=32).prop_map(|k| k * 2),        // 0..=64 の偶数
    ) {
        let p = frame_plan_dynamic(w, h, tile_core, pad);
        prop_assert_eq!(p.pad, pad);
        prop_assert_eq!(p.frame_w, tile_core.min(even_up(w)) + 2 * pad);
        prop_assert_eq!(p.frame_h, tile_core.min(even_up(h)) + 2 * pad);
        prop_assert_eq!(p.frame_w % 2, 0);
        prop_assert_eq!(p.frame_h % 2, 0);
        prop_assert_eq!(p.core_w, tile_core.min(w));
        prop_assert_eq!(p.core_h, tile_core.min(h));
        prop_assert!(p.core_w + 2 * pad <= p.frame_w);
        prop_assert!(p.core_h + 2 * pad <= p.frame_h);
    }

    /// Feature: onnx-gpu-inference, Property 9: Tile_Frame の計算（Fixed）
    ///
    /// Validates: Requirements 8.5
    #[test]
    fn property9_fixed_frame_plan(
        w in 1u32..=2000,
        h in 1u32..=2000,
        pad in 0u32..=32,
        extra_w in 1u32..=512,
        extra_h in 1u32..=512,
    ) {
        // frame > 2×pad を満たすモデル入力寸法。
        let fw = 2 * pad + extra_w;
        let fh = 2 * pad + extra_h;
        let p = frame_plan_fixed(w, h, fw, fh, pad);
        prop_assert_eq!(p.frame_w, fw);
        prop_assert_eq!(p.frame_h, fh);
        prop_assert_eq!(p.pad, pad);
        prop_assert_eq!(p.core_w, (fw - 2 * pad).min(w));
        prop_assert_eq!(p.core_h, (fh - 2 * pad).min(h));
    }

    /// Feature: onnx-gpu-inference, Property 10: タイル窓の被覆
    ///
    /// Validates: Requirements 8.7
    #[test]
    fn property10_windows_cover_exactly_once(
        w in 1u32..=300,
        h in 1u32..=300,
        core_w in 0u32..=64,
        core_h in 0u32..=64,
        pad in 0u32..=32,
        margin_w in 0u32..=16,
        margin_h in 0u32..=16,
    ) {
        let plan = FramePlan {
            core_w,
            core_h,
            pad,
            frame_w: core_w + 2 * pad + margin_w,
            frame_h: core_h + 2 * pad + margin_h,
        };
        let ws = plan_windows(w, h, &plan);

        if core_w == 0 || core_h == 0 {
            prop_assert!(ws.is_empty());
        } else {
            let mut count = vec![0u8; (w as usize) * (h as usize)];
            let mut area: u64 = 0;
            for t in &ws {
                let c = t.core;
                // core は画像内に収まり、空でなく、格子サイズを超えない。
                prop_assert!(c.w >= 1 && c.h >= 1);
                prop_assert!(c.w <= core_w && c.h <= core_h);
                prop_assert!(c.x + c.w <= w && c.y + c.h <= h);
                // 窓の左上は core の左上から pad を引いた座標。
                prop_assert_eq!(t.origin_x, i64::from(c.x) - i64::from(pad));
                prop_assert_eq!(t.origin_y, i64::from(c.y) - i64::from(pad));
                area += u64::from(c.w) * u64::from(c.h);
                for yy in c.y..c.y + c.h {
                    for xx in c.x..c.x + c.w {
                        let i = (yy as usize) * (w as usize) + xx as usize;
                        count[i] += 1;
                    }
                }
            }
            // 面積の総和 = 画像面積、かつ全画素がちょうど 1 回。
            prop_assert_eq!(area, u64::from(w) * u64::from(h));
            prop_assert!(count.iter().all(|&n| n == 1));
        }
    }
}
