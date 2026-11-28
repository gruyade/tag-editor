//! タイル推論の窓計画（純粋ロジック）。
//!
//! 全タイルを同一寸法のフレームにそろえるため、窓の左上は core の左上から
//! pad を引いた座標（負になり得る）とし、画像外は呼び出し側が端画素の複製で埋める。

/// 矩形領域（画素単位）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// 1 タイルの窓。`core` は最終出力に寄与する領域。窓の左上は core の左上から pad だけ
/// 左上へずらした座標で、負になり得る（画像の外側は端画素の複製で埋める）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TileWindow {
    pub core: Rect,
    pub origin_x: i64,
    pub origin_y: i64,
}

/// Tile_Frame の寸法とタイル格子の設定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FramePlan {
    pub core_w: u32,
    pub core_h: u32,
    pub pad: u32,
    pub frame_w: u32,
    pub frame_h: u32,
}

/// 偶数へ切り上げる（オーバーフロー時は飽和）。
fn round_up_even(v: u32) -> u32 {
    v.saturating_add(v & 1)
}

/// Dynamic_Input_Model 用。各軸で core = min(tile_core, 画像寸法)、
/// frame = min(tile_core, 画像寸法を偶数へ切り上げ) + 2 × pad。
pub fn frame_plan_dynamic(width: u32, height: u32, tile_core: u32, pad: u32) -> FramePlan {
    let margin = pad.saturating_mul(2);
    FramePlan {
        core_w: tile_core.min(width),
        core_h: tile_core.min(height),
        pad,
        frame_w: tile_core.min(round_up_even(width)).saturating_add(margin),
        frame_h: tile_core.min(round_up_even(height)).saturating_add(margin),
    }
}

/// Fixed_Input_Model 用。frame = モデル入力、各軸で core = min(frame − 2 × pad, 画像寸法)。
/// frame が 2 × pad 以下になる設定は呼び出し側で除外する（pad は 8 固定、frame は 64 以上）。
pub fn frame_plan_fixed(
    width: u32,
    height: u32,
    frame_w: u32,
    frame_h: u32,
    pad: u32,
) -> FramePlan {
    let margin = pad.saturating_mul(2);
    FramePlan {
        core_w: frame_w.saturating_sub(margin).min(width),
        core_h: frame_h.saturating_sub(margin).min(height),
        pad,
        frame_w,
        frame_h,
    }
}

/// core_w × core_h の格子で画像を覆うタイルを行優先順で返す。幅・高さ・core のいずれかが 0 なら空。
pub fn plan_windows(width: u32, height: u32, plan: &FramePlan) -> Vec<TileWindow> {
    if width == 0 || height == 0 || plan.core_w == 0 || plan.core_h == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut y = 0u32;
    while y < height {
        let h = plan.core_h.min(height - y);
        let mut x = 0u32;
        while x < width {
            let w = plan.core_w.min(width - x);
            out.push(TileWindow {
                core: Rect { x, y, w, h },
                origin_x: i64::from(x) - i64::from(plan.pad),
                origin_y: i64::from(y) - i64::from(plan.pad),
            });
            x += w;
        }
        y += h;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 画像がcoreに収まる場合は1タイル() {
        let plan = frame_plan_dynamic(100, 80, 256, 16);
        assert_eq!(plan.core_w, 100);
        assert_eq!(plan.core_h, 80);
        assert_eq!((plan.frame_w, plan.frame_h), (132, 112));
        let ws = plan_windows(100, 80, &plan);
        assert_eq!(ws.len(), 1);
        assert_eq!(
            ws[0].core,
            Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 80
            }
        );
        assert_eq!((ws[0].origin_x, ws[0].origin_y), (-16, -16));
    }

    #[test]
    fn 端の部分タイルが行優先で並ぶ() {
        let plan = frame_plan_dynamic(300, 130, 128, 16);
        let ws = plan_windows(300, 130, &plan);
        assert_eq!(ws.len(), 3 * 2);
        assert_eq!(
            ws[2].core,
            Rect {
                x: 256,
                y: 0,
                w: 44,
                h: 128
            }
        );
        assert_eq!(
            ws[3].core,
            Rect {
                x: 0,
                y: 128,
                w: 128,
                h: 2
            }
        );
        assert_eq!(
            ws[5].core,
            Rect {
                x: 256,
                y: 128,
                w: 44,
                h: 2
            }
        );
        assert_eq!((ws[1].origin_x, ws[1].origin_y), (112, -16));
    }

    #[test]
    fn 画像がtile_coreより小さい場合のframe() {
        let plan = frame_plan_dynamic(10, 20, 256, 16);
        assert_eq!((plan.core_w, plan.core_h), (10, 20));
        assert_eq!((plan.frame_w, plan.frame_h), (10 + 32, 20 + 32));
    }

    #[test]
    fn 奇数寸法はframeのみ偶数へ切り上げ() {
        let plan = frame_plan_dynamic(101, 51, 256, 16);
        assert_eq!((plan.core_w, plan.core_h), (101, 51));
        assert_eq!((plan.frame_w, plan.frame_h), (102 + 32, 52 + 32));
        // tile_core が奇数寸法より小さければ切り上げの影響なし
        let plan = frame_plan_dynamic(257, 257, 256, 16);
        assert_eq!((plan.frame_w, plan.frame_h), (256 + 32, 256 + 32));
        assert_eq!(plan_windows(257, 257, &plan).len(), 4);
    }

    #[test]
    fn 幅1の薄い画像() {
        let plan = frame_plan_dynamic(1, 600, 256, 16);
        assert_eq!((plan.core_w, plan.core_h), (1, 256));
        assert_eq!((plan.frame_w, plan.frame_h), (2 + 32, 256 + 32));
        let ws = plan_windows(1, 600, &plan);
        assert_eq!(ws.len(), 3);
        assert_eq!(
            ws[2].core,
            Rect {
                x: 0,
                y: 512,
                w: 1,
                h: 88
            }
        );
    }

    #[test]
    fn fixedは64と8でcoreが48() {
        let plan = frame_plan_fixed(1000, 1000, 64, 64, 8);
        assert_eq!((plan.core_w, plan.core_h), (48, 48));
        assert_eq!((plan.frame_w, plan.frame_h, plan.pad), (64, 64, 8));
        // 画像が小さい軸は画像寸法に制限される
        let plan = frame_plan_fixed(20, 1000, 64, 64, 8);
        assert_eq!((plan.core_w, plan.core_h), (20, 48));
        assert_eq!(plan_windows(20, 100, &plan).len(), 3);
    }

    #[test]
    fn 幅高さcoreのいずれかが0なら空() {
        let plan = frame_plan_dynamic(0, 10, 256, 16);
        assert!(plan_windows(0, 10, &plan).is_empty());
        let plan = frame_plan_dynamic(10, 0, 256, 16);
        assert!(plan_windows(10, 0, &plan).is_empty());
        let plan = frame_plan_dynamic(10, 10, 0, 16);
        assert!(plan_windows(10, 10, &plan).is_empty());
    }
}
