//! ONNX 版アップスケーラーの基礎部品と組み込みエンジン（onnx-gpu-inference）。
//!
//! 本ファイルは次を提供する。
//!
//! - タイル寸法などの定数（設計判断 16）
//! - 入力形状の分類 [`classify_input`]（要件 7.2〜7.4）
//! - 出力 f32 → 8 ビット変換 [`quantize_unit_f32`]（要件 9.7, 9.8）
//! - 出力画素数の上限判定（要件 9.10）
//! - 組み込みエンジン [`BuiltinUpscaler`]（None / Lanczos / Nearest、要件 8.11, 9.9）
//! - タイル推論 [`infer_tiled`] と推論器 [`TileRunner`] / [`OrtTileRunner`]（要件 7.1, 8.4）
//! - 実モデルを用いる [`OnnxUpscaler`]、供給元 [`ModelSource`]、
//!   [`CatalogUpscalerRegistry`]（要件 7.7〜7.13, 10.x）

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::SystemTime;

use image::imageops::{self, FilterType};
use image::{GrayImage, Luma, Rgb, RgbImage, RgbaImage};

use crate::error::{AppError, AppResult};
use crate::logic::upscale_geom::resize_dims_for_mode;
use crate::logic::upscale_tiles::{plan_windows, FramePlan};
use crate::models::{
    InferenceBackend, UpscaleSettings, UpscalerInfo, UpscalerKind, UpscalerReady, UpscalerVariant,
};
use crate::services::ort_runtime::{self, BackendInfo, OrtSession};
use crate::services::upscale_service::{Upscaler, UpscalerRegistry};
use crate::services::upscaler_catalog::upscaler_weight_path;

/// GPU 実行時の Dynamic_Input_Model の Tile_Core（一辺の画素数）。
pub const GPU_TILE_CORE: u32 = 256;
/// CPU 実行時の Dynamic_Input_Model の Tile_Core。メモリを抑えるため小さくする。
pub const CPU_TILE_CORE: u32 = 128;
/// Dynamic_Input_Model の Tile_Pad。
pub const DYNAMIC_TILE_PAD: u32 = 16;
/// Fixed_Input_Model の Tile_Pad。
pub const FIXED_TILE_PAD: u32 = 8;
/// Native_Scale 倍後の出力画素数の上限（確保前に拒否する）。
pub const MAX_NATIVE_OUTPUT_PIXELS: u64 = 100_000_000;

/// モデルの入力形状の種別。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputKind {
    /// 高さ・幅ともに可変。
    Dynamic,
    /// 高さ・幅ともに固定（入力 `[N, C, h, w]` の `h` と `w`）。
    Fixed { h: u32, w: u32 },
}

/// 入力テンソルの形状と型からモデル入力の種別を分類する。
///
/// - 4 次元かつ要素型が f32 でなければ `ModelLoad`。
/// - 高さ・幅（添字 2, 3）がともに正なら [`InputKind::Fixed`]、ともに負（可変）なら
///   [`InputKind::Dynamic`]。
/// - 片方だけ固定、または 0 を含む場合は、原因を付けて `ModelLoad`。
///
/// バッチ次元とチャネル数は検査しない（モデル依存）。
pub fn classify_input(dims: &[i64], dtype_is_f32: bool) -> AppResult<InputKind> {
    if dims.len() != 4 {
        return Err(AppError::model_load(format!(
            "モデルの入力が 4 次元ではありません（{} 次元: {dims:?}）",
            dims.len()
        )));
    }
    if !dtype_is_f32 {
        return Err(AppError::model_load(
            "モデルの入力の要素型が f32 ではありません",
        ));
    }
    let (h, w) = (dims[2], dims[3]);
    if h == 0 || w == 0 {
        return Err(AppError::model_load(format!(
            "モデルの入力の高さ・幅が 0 です（高さ {h}, 幅 {w}）"
        )));
    }
    match (h > 0, w > 0) {
        (true, true) => {
            let to_u32 = |v: i64| {
                u32::try_from(v).map_err(|_| {
                    AppError::model_load(format!("モデルの入力寸法が大きすぎます: {v}"))
                })
            };
            Ok(InputKind::Fixed {
                h: to_u32(h)?,
                w: to_u32(w)?,
            })
        }
        (false, false) => Ok(InputKind::Dynamic),
        _ => Err(AppError::model_load(format!(
            "モデルの入力の高さと幅の片方だけが固定です（高さ {h}, 幅 {w}）"
        ))),
    }
}

/// 0〜1 の f32 を 8 ビットへ変換する: `round(clamp(v, 0, 1) × 255)`。
///
/// NaN は 0 になる。
pub fn quantize_unit_f32(v: f32) -> u8 {
    if v.is_nan() {
        return 0;
    }
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Native_Scale 倍後の出力画素数（`width × scale` × `height × scale`）。u64 で計算する。
pub fn native_output_pixels(width: u32, height: u32, scale: u32) -> u64 {
    let w = u64::from(width) * u64::from(scale);
    let h = u64::from(height) * u64::from(scale);
    w.saturating_mul(h)
}

/// Native_Scale 倍後の出力画素数が上限を超えるか判定する。
pub fn exceeds_output_limit(width: u32, height: u32, scale: u32) -> bool {
    native_output_pixels(width, height, scale) > MAX_NATIVE_OUTPUT_PIXELS
}

/// 組み込みエンジンの種別。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltinKind {
    /// 変換なし。Target_Dims が入力寸法と等しければ複製、異なれば Lanczos3。
    None,
    /// 常に Lanczos3 で Target_Dims へ拡縮する。
    Lanczos,
    /// 常に最近傍で Target_Dims へ拡縮する。
    Nearest,
}

/// モデルを持たない組み込みアップスケーラー。
#[derive(Debug, Clone)]
pub struct BuiltinUpscaler {
    id: String,
    kind: BuiltinKind,
}

impl BuiltinUpscaler {
    /// id と種別から生成する。
    pub fn new(id: impl Into<String>, kind: BuiltinKind) -> Self {
        Self {
            id: id.into(),
            kind,
        }
    }
}

impl Upscaler for BuiltinUpscaler {
    fn name(&self) -> &str {
        &self.id
    }

    fn ready(&self) -> UpscalerReady {
        UpscalerReady::Ready
    }

    fn upscale(&self, image: &RgbaImage, settings: &UpscaleSettings) -> AppResult<RgbaImage> {
        let (iw, ih) = image.dimensions();
        let (tw, th) = resize_dims_for_mode(iw, ih, &settings.mode);
        if tw == 0 || th == 0 {
            return Err(AppError::invalid_input(format!(
                "変換後の寸法が 0 になります: {tw}x{th}"
            )));
        }
        let filter = match self.kind {
            BuiltinKind::None if (tw, th) == (iw, ih) => return Ok(image.clone()),
            BuiltinKind::None | BuiltinKind::Lanczos => FilterType::Lanczos3,
            BuiltinKind::Nearest => FilterType::Nearest,
        };
        Ok(imageops::resize(image, tw, th, filter))
    }
}

// ---------------------------------------------------------------------------
// タイル推論（要件 7.1, 7.5, 8.4, 8.6, 8.12）
// ---------------------------------------------------------------------------

/// 1 フレームの推論結果。`data` は `[1,3,h,w]` を NCHW 行優先に並べた f32。
#[derive(Debug, Clone)]
pub struct TileOutput {
    pub data: Vec<f32>,
    pub h: u32,
    pub w: u32,
}

/// 1 フレームの推論。実装は ort のセッション、テストでは模擬。
pub trait TileRunner: Send {
    /// `input` は `[1,3,fh,fw]`（NCHW、RGB、0〜1）を行優先に並べた f32。
    fn run(&mut self, input: &[f32], fh: u32, fw: u32) -> AppResult<TileOutput>;
}

/// ort のセッションを包む [`TileRunner`] 実装。先頭の入力名を保持する。
pub struct OrtTileRunner {
    session: ort::session::Session,
    input_name: String,
}

impl OrtTileRunner {
    /// セッションから先頭の入力名を取り出して生成する。入力が無ければ `ModelLoad`。
    pub fn new(session: ort::session::Session) -> AppResult<Self> {
        let input_name = session
            .inputs()
            .first()
            .map(|i| i.name().to_string())
            .ok_or_else(|| AppError::model_load("モデルに入力が定義されていない"))?;
        Ok(Self {
            session,
            input_name,
        })
    }
}

impl TileRunner for OrtTileRunner {
    fn run(&mut self, input: &[f32], fh: u32, fw: u32) -> AppResult<TileOutput> {
        use ort::value::TensorRef;

        let shape = [1_i64, 3, i64::from(fh), i64::from(fw)];
        let tensor = TensorRef::from_array_view((shape, input))
            .map_err(|e| AppError::model_load(format!("入力テンソル構築に失敗: {e}")))?;
        let outputs = self
            .session
            .run(ort::inputs![self.input_name.as_str() => tensor])
            .map_err(|e| AppError::model_load(format!("推論実行に失敗: {e}")))?;
        let output = outputs
            .iter()
            .next()
            .ok_or_else(|| AppError::model_load("モデル出力が空"))?;
        let (out_shape, data) = output
            .1
            .try_extract_tensor::<f32>()
            .map_err(|e| AppError::model_load(format!("出力テンソル抽出に失敗: {e}")))?;
        if out_shape.len() != 4 {
            return Err(AppError::model_load(format!(
                "モデル出力が 4 次元ではない: {} 次元",
                out_shape.len()
            )));
        }
        let (h, w) = (out_shape[2], out_shape[3]);
        let (h, w) = match (u32::try_from(h), u32::try_from(w)) {
            (Ok(h), Ok(w)) => (h, w),
            _ => {
                return Err(AppError::model_load(format!(
                    "モデル出力の寸法が不正: {h}x{w}"
                )))
            }
        };
        Ok(TileOutput {
            data: data.to_vec(),
            h,
            w,
        })
    }
}

/// 窓内の座標を画像内へクランプして、`[1,3,fh,fw]`（値 / 255）の入力テンソルを作る。
fn build_frame_input(rgb: &RgbImage, ox: i64, oy: i64, fw: u32, fh: u32) -> Vec<f32> {
    let (w, h) = rgb.dimensions();
    let plane = fw as usize * fh as usize;
    let mut buf = vec![0f32; plane * 3];
    let max_x = i64::from(w) - 1;
    let max_y = i64::from(h) - 1;
    for fy in 0..fh {
        let sy = (oy + i64::from(fy)).clamp(0, max_y) as u32;
        for fx in 0..fw {
            let sx = (ox + i64::from(fx)).clamp(0, max_x) as u32;
            let Rgb(p) = *rgb.get_pixel(sx, sy);
            let idx = fy as usize * fw as usize + fx as usize;
            for (c, v) in p.iter().enumerate() {
                buf[c * plane + idx] = f32::from(*v) / 255.0;
            }
        }
    }
    buf
}

/// 1 枚の RGB をタイル推論して Native_Scale 倍の RGB を得る。
///
/// 各タイルは `plan_windows` の窓（画像外は端画素で埋める）を Tile_Frame として推論し、
/// 出力のうち `core` に対応する領域だけを書き込む。出力寸法が `frame × scale` と
/// 異なる場合は期待値と実際の寸法を含む `ModelLoad` を返す。
pub fn infer_tiled(
    runner: &mut dyn TileRunner,
    rgb: &RgbImage,
    plan: &FramePlan,
    scale: u32,
) -> AppResult<RgbImage> {
    let (w, h) = rgb.dimensions();
    let mut out = RgbImage::new(w.saturating_mul(scale), h.saturating_mul(scale));
    let (fw, fh) = (plan.frame_w, plan.frame_h);
    let (exp_w, exp_h) = (fw.saturating_mul(scale), fh.saturating_mul(scale));

    for win in plan_windows(w, h, plan) {
        let input = build_frame_input(rgb, win.origin_x, win.origin_y, fw, fh);
        let res = runner.run(&input, fh, fw)?;
        if (res.h, res.w) != (exp_h, exp_w) {
            return Err(AppError::model_load(format!(
                "モデル出力寸法が期待と異なる: 期待 {exp_w}x{exp_h}、実際 {}x{}",
                res.w, res.h
            )));
        }
        let (ow, oh) = (res.w as usize, res.h as usize);
        if res.data.len() != 3 * ow * oh {
            return Err(AppError::model_load(format!(
                "モデル出力のデータ長が不正: 期待 {}、実際 {}",
                3 * ow * oh,
                res.data.len()
            )));
        }
        // core の左上の、フレーム内オフセット（元画素単位）。
        let off_x = (i64::from(win.core.x) - win.origin_x) as u32;
        let off_y = (i64::from(win.core.y) - win.origin_y) as u32;
        let plane = ow * oh;
        for dy in 0..win.core.h * scale {
            let src_y = (off_y * scale + dy) as usize;
            let dst_y = win.core.y * scale + dy;
            for dx in 0..win.core.w * scale {
                let src_x = (off_x * scale + dx) as usize;
                let i = src_y * ow + src_x;
                let px = Rgb([
                    quantize_unit_f32(res.data[i]),
                    quantize_unit_f32(res.data[plane + i]),
                    quantize_unit_f32(res.data[2 * plane + i]),
                ]);
                out.put_pixel(win.core.x * scale + dx, dst_y, px);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tile_tests {
    use super::*;
    use crate::logic::upscale_tiles::{frame_plan_dynamic, frame_plan_fixed};

    /// 最近傍 scale 倍の模擬ランナー。
    struct NearestRunner {
        scale: u32,
        wrong_dims: bool,
    }

    impl TileRunner for NearestRunner {
        fn run(&mut self, input: &[f32], fh: u32, fw: u32) -> AppResult<TileOutput> {
            let s = self.scale;
            let (oh, ow) = (fh * s, fw * s);
            let mut data = vec![0f32; 3 * (oh * ow) as usize];
            for c in 0..3usize {
                for y in 0..oh {
                    for x in 0..ow {
                        data[c * (oh * ow) as usize + (y * ow + x) as usize] =
                            input[c * (fh * fw) as usize + ((y / s) * fw + x / s) as usize];
                    }
                }
            }
            let (h, w) = if self.wrong_dims {
                (oh + 1, ow)
            } else {
                (oh, ow)
            };
            Ok(TileOutput { data, h, w })
        }
    }

    fn sample(w: u32, h: u32) -> RgbImage {
        RgbImage::from_fn(w, h, |x, y| {
            Rgb([
                (x * 7 % 256) as u8,
                (y * 13 % 256) as u8,
                ((x + y) * 5 % 256) as u8,
            ])
        })
    }

    #[test]
    fn 最近傍の模擬でタイル合成が拡大と一致する() {
        let img = sample(23, 17);
        for plan in [
            frame_plan_dynamic(23, 17, 8, 4),
            frame_plan_dynamic(23, 17, 256, 16),
            frame_plan_fixed(23, 17, 16, 16, 4),
        ] {
            let mut r = NearestRunner {
                scale: 2,
                wrong_dims: false,
            };
            let out = infer_tiled(&mut r, &img, &plan, 2).unwrap();
            let expect = imageops::resize(&img, 46, 34, FilterType::Nearest);
            assert_eq!(out, expect);
        }
    }

    #[test]
    fn 出力寸法の不一致は期待と実際を含むmodel_load() {
        let img = sample(5, 5);
        let plan = frame_plan_dynamic(5, 5, 8, 2);
        let mut r = NearestRunner {
            scale: 2,
            wrong_dims: true,
        };
        let err = infer_tiled(&mut r, &img, &plan, 2).unwrap_err().to_string();
        assert!(err.contains("期待") && err.contains("実際"), "{err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::UpscaleMode;
    use image::Rgba;

    #[test]
    fn classify_fixed_dynamic_and_errors() {
        assert_eq!(
            classify_input(&[1, 3, 64, 64], true).unwrap(),
            InputKind::Fixed { h: 64, w: 64 }
        );
        assert_eq!(
            classify_input(&[-1, 3, -1, -1], true).unwrap(),
            InputKind::Dynamic
        );
        assert!(classify_input(&[1, 3, 64, -1], true).is_err());
        assert!(classify_input(&[1, 3, -1, 64], true).is_err());
        assert!(classify_input(&[1, 3, 64], true).is_err());
        assert!(classify_input(&[1, 3, 64, 64], false).is_err());
        assert!(classify_input(&[1, 3, 0, 64], true).is_err());
    }

    #[test]
    fn quantize_rounds_and_clamps() {
        assert_eq!(quantize_unit_f32(-1.0), 0);
        assert_eq!(quantize_unit_f32(2.0), 255);
        assert_eq!(quantize_unit_f32(0.5), 128); // 127.5 → 128
        assert_eq!(quantize_unit_f32(f32::NAN), 0);
        assert_eq!(quantize_unit_f32(1.0 / 255.0), 1);
    }

    #[test]
    fn output_limit_boundary() {
        // 10000 × 10000 = 上限ちょうどは許可、1 超えで拒否。
        assert!(!exceeds_output_limit(2500, 2500, 4));
        assert!(exceeds_output_limit(2501, 2500, 4));
        assert!(exceeds_output_limit(u32::MAX, u32::MAX, u32::MAX));
    }

    fn settings(w: u32, h: u32) -> UpscaleSettings {
        UpscaleSettings {
            mode: UpscaleMode::ScaleTo {
                target_w: w,
                target_h: h,
                crop_to_fit: false,
            },
            secondary_rate: 0.0,
        }
    }

    fn sample() -> RgbaImage {
        RgbaImage::from_fn(64, 64, |x, y| Rgba([x as u8, y as u8, 7, 255]))
    }

    #[test]
    fn builtin_none_clones_when_same_dims_else_resizes() {
        let up = BuiltinUpscaler::new("none", BuiltinKind::None);
        let img = sample();
        assert_eq!(up.upscale(&img, &settings(64, 64)).unwrap(), img);
        assert_eq!(
            up.upscale(&img, &settings(128, 128)).unwrap().dimensions(),
            (128, 128)
        );
        assert_eq!(up.ready(), UpscalerReady::Ready);
        assert!(up.backend().is_none());
        assert_eq!(up.name(), "none");
    }

    #[test]
    fn builtin_nearest_and_lanczos_output_target_dims() {
        let img = sample();
        for kind in [BuiltinKind::Nearest, BuiltinKind::Lanczos] {
            let up = BuiltinUpscaler::new("x", kind);
            let out = up.upscale(&img, &settings(128, 192)).unwrap();
            assert_eq!(out.dimensions(), (128, 192));
        }
        // 最近傍は 2 倍で画素が複製される。
        let out = BuiltinUpscaler::new("n", BuiltinKind::Nearest)
            .upscale(&img, &settings(128, 128))
            .unwrap();
        assert_eq!(out.get_pixel(0, 0), out.get_pixel(1, 1));
    }
}

// ---------------------------------------------------------------------------
// OnnxUpscaler / ModelSource / Registry（要件 7.7〜7.13, 9.1, 9.3〜9.6, 10.1〜10.3, 10.6, 12.1〜12.4）
// ---------------------------------------------------------------------------

/// 重みファイルの署名（サイズと更新時刻）。変化を検出してセッションを再構築する。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WeightSignature {
    /// ファイルサイズ（バイト）。
    pub len: u64,
    /// 最終更新時刻。取得できない環境は `None`。
    pub modified: Option<SystemTime>,
}

/// 読み込み済みモデル。推論器・バックエンド情報・入力形状の種別を持つ。
pub struct LoadedOnnx {
    /// フレーム単位の推論器。
    pub runner: Box<dyn TileRunner>,
    /// 実際に使うバックエンドとフォールバック理由。
    pub backend: BackendInfo,
    /// 入力形状の種別。
    pub input: InputKind,
}

/// 推論中に `Mutex` で保護する状態。GPU 失敗時は CPU のセッションで置換する。
pub type ModelState = LoadedOnnx;

/// モデルの供給元。テストでは読込回数や失敗を制御する偽実装に差し替える。
pub trait ModelSource: Send + Sync {
    /// 重みの署名を返す。存在しない・通常ファイルでない場合は `Err`。
    fn signature(&self) -> std::io::Result<WeightSignature>;
    /// モデルを読み込む。`cpu_only` が真なら CPU のみのセッションを構築する。
    fn load(&self, cpu_only: bool) -> AppResult<LoadedOnnx>;
}

/// `.onnx` ファイルから `ort_runtime` でセッションを構築する [`ModelSource`]。
#[derive(Debug, Clone)]
pub struct FileModelSource {
    path: PathBuf,
}

impl FileModelSource {
    /// 重みファイルのパスから生成する。
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

impl ModelSource for FileModelSource {
    fn signature(&self) -> std::io::Result<WeightSignature> {
        let meta = std::fs::metadata(&self.path)
            .map_err(|e| std::io::Error::new(e.kind(), format!("{} ({e})", self.path.display())))?;
        if !meta.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("通常ファイルではない: {}", self.path.display()),
            ));
        }
        Ok(WeightSignature {
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }

    fn load(&self, cpu_only: bool) -> AppResult<LoadedOnnx> {
        use ort::value::{TensorElementType, ValueType};

        let path_str = self.path.to_string_lossy().into_owned();
        let OrtSession { session, backend } = if cpu_only {
            ort_runtime::build_cpu_session(&self.path)?
        } else {
            ort_runtime::build_session(&self.path, ort_runtime::device_policy_from_env())?
        };
        let first = session.inputs().first().ok_or_else(|| {
            AppError::model_load("モデルに入力が定義されていない").with_path(path_str.clone())
        })?;
        let (dims, is_f32) = match first.dtype() {
            ValueType::Tensor { ty, shape, .. } => (
                shape.iter().copied().collect::<Vec<i64>>(),
                *ty == TensorElementType::Float32,
            ),
            _ => {
                return Err(AppError::model_load("モデルの最初の入力がテンソルではない")
                    .with_path(path_str))
            }
        };
        let input = classify_input(&dims, is_f32).map_err(|e| e.with_path(path_str))?;
        let runner = OrtTileRunner::new(session)?;
        Ok(LoadedOnnx {
            runner: Box::new(runner),
            backend,
            input,
        })
    }
}

/// 構築済みモデル。同一セッションへの推論は `Mutex` で 1 つずつに直列化する（要件 7.13）。
pub struct OnnxModel {
    state: Mutex<ModelState>,
}

impl OnnxModel {
    /// 読み込み済みモデルから生成する。
    pub fn new(loaded: LoadedOnnx) -> Self {
        Self {
            state: Mutex::new(loaded),
        }
    }

    /// 汚染（推論中のパニック）から回復してロックを得る。
    fn lock(&self) -> MutexGuard<'_, ModelState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// 署名ごとのロード結果（成功も失敗も保持する）。
struct CacheEntry {
    signature: WeightSignature,
    result: Result<Arc<OnnxModel>, AppError>,
}

/// ONNX 版モデルを実行する Upscaler。重みは遅延読込し、署名が同じ間は再利用する。
pub struct OnnxUpscaler {
    id: String,
    source: Box<dyn ModelSource>,
    declared_scale: u32,
    cache: Mutex<Option<CacheEntry>>,
}

impl OnnxUpscaler {
    /// id・供給元・カタログ上の倍率から生成する。
    pub fn new(id: impl Into<String>, source: Box<dyn ModelSource>, declared_scale: u32) -> Self {
        Self {
            id: id.into(),
            source,
            declared_scale,
            cache: Mutex::new(None),
        }
    }

    /// 署名を取得する。未取得・通常ファイルでない・サイズ 0 は「未取得」の `ModelLoad`。
    fn current_signature(&self) -> AppResult<WeightSignature> {
        let sig = self
            .source
            .signature()
            .map_err(|e| AppError::model_load(format!("重みが未取得です: {e}")))?;
        if sig.len == 0 {
            return Err(AppError::model_load("重みが未取得です: サイズが 0 です"));
        }
        Ok(sig)
    }

    /// 署名が同じ間はキャッシュ（成功・失敗とも）を返し、変化したら再ロードする。
    ///
    /// ロード中は `cache` のロックを保持するため、同時要求は 1 回のロードに合流する。
    fn model(&self) -> AppResult<Arc<OnnxModel>> {
        let sig = self.current_signature()?;
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = cache.as_ref() {
            if entry.signature == sig {
                return entry.result.clone();
            }
        }
        let result = self
            .source
            .load(false)
            .map(|loaded| Arc::new(OnnxModel::new(loaded)));
        *cache = Some(CacheEntry {
            signature: sig,
            result: result.clone(),
        });
        result
    }
}

impl Upscaler for OnnxUpscaler {
    fn name(&self) -> &str {
        &self.id
    }

    fn ready(&self) -> UpscalerReady {
        match self.current_signature() {
            Ok(_) => UpscalerReady::Ready,
            Err(e) => UpscalerReady::NotReady { reason: e.message },
        }
    }

    fn prepare(&self) -> AppResult<()> {
        self.model().map(|_| ())
    }

    fn backend(&self) -> Option<BackendInfo> {
        let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        match cache.as_ref()?.result.as_ref() {
            Ok(model) => Some(model.lock().backend.clone()),
            Err(_) => None,
        }
    }

    fn upscale(&self, image: &RgbaImage, settings: &UpscaleSettings) -> AppResult<RgbaImage> {
        let (iw, ih) = image.dimensions();
        let target = resize_dims_for_mode(iw, ih, &settings.mode);
        let model = self.model()?;
        let mut state = model.lock();
        upscale_rgba(
            &mut state,
            self.source.as_ref(),
            image,
            target,
            self.declared_scale,
        )
    }
}

/// 現在のバックエンドと入力種別から Tile_Frame の計画を決める。
fn frame_plan_for(
    input: InputKind,
    backend: InferenceBackend,
    width: u32,
    height: u32,
) -> AppResult<FramePlan> {
    use crate::logic::upscale_tiles::{frame_plan_dynamic, frame_plan_fixed};
    match input {
        InputKind::Dynamic => {
            let core = match backend {
                InferenceBackend::GpuDirectMl => GPU_TILE_CORE,
                InferenceBackend::Cpu => CPU_TILE_CORE,
            };
            Ok(frame_plan_dynamic(width, height, core, DYNAMIC_TILE_PAD))
        }
        InputKind::Fixed { h, w } => {
            if w <= FIXED_TILE_PAD * 2 || h <= FIXED_TILE_PAD * 2 {
                return Err(AppError::model_load(format!(
                    "モデルの固定入力 {w}x{h} が小さすぎてタイル分割できない"
                )));
            }
            Ok(frame_plan_fixed(width, height, w, h, FIXED_TILE_PAD))
        }
    }
}

/// RGBA を RGB と alpha に分離する。全画素 255 のとき `opaque` が真。
fn split_rgba(image: &RgbaImage) -> (RgbImage, GrayImage, bool) {
    let (w, h) = image.dimensions();
    let mut rgb = RgbImage::new(w, h);
    let mut alpha = GrayImage::new(w, h);
    let mut opaque = true;
    for (x, y, p) in image.enumerate_pixels() {
        rgb.put_pixel(x, y, Rgb([p[0], p[1], p[2]]));
        alpha.put_pixel(x, y, Luma([p[3]]));
        opaque &= p[3] == 255;
    }
    (rgb, alpha, opaque)
}

/// 1 枚の RGBA を Target_Dims へ変換する。
///
/// 1. 出力画素数の上限を確保前に判定する。
/// 2. RGB と alpha を分離し、backend に応じた FramePlan でタイル推論する。
/// 3. GPU の推論が失敗したら `source` から CPU セッションを 1 回構築し、
///    原因を `fallback_reasons` に追記して backend を CPU へ更新し、最初から再実行する。
///    CPU の失敗は再試行しない。
/// 4. 寸法が `target` と異なれば Lanczos3 でリサイズし、alpha を結合する。
pub fn upscale_rgba(
    model: &mut ModelState,
    source: &dyn ModelSource,
    image: &RgbaImage,
    target: (u32, u32),
    scale: u32,
) -> AppResult<RgbaImage> {
    let (w, h) = image.dimensions();
    let (tw, th) = target;
    if w == 0 || h == 0 || tw == 0 || th == 0 {
        return Err(AppError::invalid_input(format!(
            "画像寸法が 0 です（入力 {w}x{h}、目標 {tw}x{th}）"
        )));
    }
    if exceeds_output_limit(w, h, scale) {
        return Err(AppError::invalid_input(format!(
            "出力が大きすぎます: {}x{} 画素（上限 {MAX_NATIVE_OUTPUT_PIXELS} 画素）",
            u64::from(w) * u64::from(scale),
            u64::from(h) * u64::from(scale),
        )));
    }

    let (rgb, alpha, opaque) = split_rgba(image);

    let plan = frame_plan_for(model.input, model.backend.backend, w, h)?;
    let first = infer_tiled(model.runner.as_mut(), &rgb, &plan, scale);
    let native = match first {
        Ok(out) => out,
        Err(gpu_err) if model.backend.backend == InferenceBackend::GpuDirectMl => {
            let cpu = source.load(true).map_err(|cpu_err| {
                AppError::model_load(format!(
                    "GPU 推論に失敗し、CPU への切替えも失敗した（GPU: {} / CPU: {}）",
                    gpu_err.message, cpu_err.message
                ))
            })?;
            let mut reasons = std::mem::take(&mut model.backend.fallback_reasons);
            reasons.push(format!(
                "GPU 推論に失敗したため CPU へ切替え: {}",
                gpu_err.message
            ));
            reasons.extend(cpu.backend.fallback_reasons);
            *model = LoadedOnnx {
                runner: cpu.runner,
                input: cpu.input,
                backend: BackendInfo {
                    backend: InferenceBackend::Cpu,
                    fallback_reasons: reasons,
                },
            };
            let plan = frame_plan_for(model.input, model.backend.backend, w, h)?;
            infer_tiled(model.runner.as_mut(), &rgb, &plan, scale)?
        }
        Err(e) => return Err(e),
    };

    let native = if native.dimensions() == target {
        native
    } else {
        imageops::resize(&native, tw, th, FilterType::Lanczos3)
    };
    let alpha = if opaque {
        None
    } else if alpha.dimensions() == target {
        Some(alpha)
    } else {
        Some(imageops::resize(&alpha, tw, th, FilterType::Lanczos3))
    };

    Ok(RgbaImage::from_fn(tw, th, |x, y| {
        let Rgb([r, g, b]) = *native.get_pixel(x, y);
        let a = alpha.as_ref().map_or(255, |a| a.get_pixel(x, y)[0]);
        image::Rgba([r, g, b, a])
    }))
}

/// カタログ全体に対応する [`UpscalerRegistry`]。登録名はカタログの識別子。
pub struct CatalogUpscalerRegistry {
    engines: Vec<Box<dyn Upscaler>>,
    index: HashMap<String, usize>,
}

impl CatalogUpscalerRegistry {
    /// カタログを順に走査して登録する。
    ///
    /// Builtin は id から [`BuiltinKind`] を決め、Downloadable は `upscaler_weight_path`
    /// の保存先を読む [`OnnxUpscaler`] にする。
    pub fn new(base_dir: &Path, catalog: &[UpscalerVariant]) -> Self {
        let mut engines: Vec<Box<dyn Upscaler>> = Vec::new();
        let mut index = HashMap::new();
        for v in catalog {
            let engine: Box<dyn Upscaler> = match (&v.kind, upscaler_weight_path(base_dir, v)) {
                (UpscalerKind::Downloadable { .. }, Some(path)) => Box::new(OnnxUpscaler::new(
                    v.id.clone(),
                    Box::new(FileModelSource::new(path)),
                    v.scale,
                )),
                _ => {
                    let kind = match v.id.as_str() {
                        "none" => BuiltinKind::None,
                        "nearest" => BuiltinKind::Nearest,
                        _ => BuiltinKind::Lanczos,
                    };
                    Box::new(BuiltinUpscaler::new(v.id.clone(), kind))
                }
            };
            index.insert(v.id.clone(), engines.len());
            engines.push(engine);
        }
        Self { engines, index }
    }
}

impl UpscalerRegistry for CatalogUpscalerRegistry {
    fn list(&self) -> Vec<UpscalerInfo> {
        self.engines
            .iter()
            .map(|e| UpscalerInfo {
                name: e.name().to_string(),
                ready: e.ready(),
            })
            .collect()
    }

    fn get(&self, name: &str) -> Option<&dyn Upscaler> {
        self.index.get(name).map(|&i| self.engines[i].as_ref())
    }
}

#[cfg(test)]
mod engine_tests {
    use super::*;
    use crate::models::UpscaleMode;
    use crate::services::upscaler_catalog::builtin_upscaler_catalog;
    use image::Rgba;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// 最近傍 scale 倍。`fail_after` 回目以降の呼び出しで失敗する。
    struct FakeRunner {
        scale: u32,
        calls: usize,
        fail_after: Option<usize>,
    }

    impl TileRunner for FakeRunner {
        fn run(&mut self, input: &[f32], fh: u32, fw: u32) -> AppResult<TileOutput> {
            self.calls += 1;
            if self.fail_after.is_some_and(|n| self.calls > n) {
                return Err(AppError::model_load("模擬 GPU 失敗"));
            }
            let s = self.scale;
            let (oh, ow) = (fh * s, fw * s);
            let mut data = vec![0f32; 3 * (oh * ow) as usize];
            for c in 0..3usize {
                for y in 0..oh {
                    for x in 0..ow {
                        data[c * (oh * ow) as usize + (y * ow + x) as usize] =
                            input[c * (fh * fw) as usize + ((y / s) * fw + x / s) as usize];
                    }
                }
            }
            Ok(TileOutput { data, h: oh, w: ow })
        }
    }

    struct FakeSource {
        sig: Mutex<std::io::Result<WeightSignature>>,
        loads: AtomicUsize,
        cpu_loads: AtomicUsize,
        gpu_fail_after: Option<usize>,
        load_fails: bool,
        input: InputKind,
    }

    impl FakeSource {
        fn new(gpu_fail_after: Option<usize>) -> Self {
            Self {
                sig: Mutex::new(Ok(WeightSignature {
                    len: 10,
                    modified: None,
                })),
                loads: AtomicUsize::new(0),
                cpu_loads: AtomicUsize::new(0),
                gpu_fail_after,
                load_fails: false,
                input: InputKind::Dynamic,
            }
        }
        fn set_len(&self, len: u64) {
            *self.sig.lock().unwrap() = Ok(WeightSignature {
                len,
                modified: None,
            });
        }
    }

    impl ModelSource for Arc<FakeSource> {
        fn signature(&self) -> std::io::Result<WeightSignature> {
            match &*self.sig.lock().unwrap() {
                Ok(s) => Ok(*s),
                Err(e) => Err(std::io::Error::new(e.kind(), e.to_string())),
            }
        }
        fn load(&self, cpu_only: bool) -> AppResult<LoadedOnnx> {
            if cpu_only {
                self.cpu_loads.fetch_add(1, Ordering::SeqCst);
            } else {
                self.loads.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            if self.load_fails {
                return Err(AppError::model_load("模擬ロード失敗"));
            }
            let (backend, fail_after) = if cpu_only {
                (InferenceBackend::Cpu, None)
            } else {
                (
                    if self.gpu_fail_after.is_some() {
                        InferenceBackend::GpuDirectMl
                    } else {
                        InferenceBackend::Cpu
                    },
                    self.gpu_fail_after,
                )
            };
            Ok(LoadedOnnx {
                runner: Box::new(FakeRunner {
                    scale: 2,
                    calls: 0,
                    fail_after,
                }),
                backend: BackendInfo {
                    backend,
                    fallback_reasons: vec![],
                },
                input: self.input,
            })
        }
    }

    fn settings(w: u32, h: u32) -> UpscaleSettings {
        UpscaleSettings {
            mode: UpscaleMode::ScaleTo {
                target_w: w,
                target_h: h,
                crop_to_fit: false,
            },
            secondary_rate: 0.0,
        }
    }

    fn img(w: u32, h: u32, alpha: u8) -> RgbaImage {
        RgbaImage::from_fn(w, h, |x, y| {
            Rgba([
                (x * 9 % 256) as u8,
                (y * 5 % 256) as u8,
                ((x + y) % 256) as u8,
                alpha,
            ])
        })
    }

    fn upscaler(src: &Arc<FakeSource>) -> OnnxUpscaler {
        OnnxUpscaler::new("m", Box::new(src.clone()), 2)
    }

    #[test]
    fn 署名が同じ間は再利用し変化で再構築する() {
        let src = Arc::new(FakeSource::new(None));
        let up = upscaler(&src);
        assert_eq!(up.ready(), UpscalerReady::Ready);
        up.prepare().unwrap();
        up.upscale(&img(8, 8, 255), &settings(16, 16)).unwrap();
        up.upscale(&img(8, 8, 255), &settings(16, 16)).unwrap();
        assert_eq!(src.loads.load(Ordering::SeqCst), 1);
        src.set_len(11);
        up.prepare().unwrap();
        assert_eq!(src.loads.load(Ordering::SeqCst), 2);
        assert!(up.backend().is_some());
    }

    #[test]
    fn ロード失敗は署名が同じ間キャッシュされる() {
        let mut s = FakeSource::new(None);
        s.load_fails = true;
        let src = Arc::new(s);
        let up = upscaler(&src);
        let e1 = up.prepare().unwrap_err();
        let e2 = up.prepare().unwrap_err();
        assert_eq!(e1, e2);
        assert_eq!(src.loads.load(Ordering::SeqCst), 1);
        assert!(up.backend().is_none());
        src.set_len(99);
        let _ = up.prepare();
        assert_eq!(src.loads.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn 同時要求のロードは1回に合流する() {
        let src = Arc::new(FakeSource::new(None));
        let up = Arc::new(upscaler(&src));
        let hs: Vec<_> = (0..8)
            .map(|_| {
                let up = up.clone();
                std::thread::spawn(move || up.prepare().unwrap())
            })
            .collect();
        for h in hs {
            h.join().unwrap();
        }
        assert_eq!(src.loads.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn 未取得は未取得とパスを含むmodel_load() {
        let up = OnnxUpscaler::new(
            "m",
            Box::new(FileModelSource::new(PathBuf::from("no/such/model.onnx"))),
            2,
        );
        assert!(matches!(up.ready(), UpscalerReady::NotReady { .. }));
        let e = up.prepare().unwrap_err();
        assert_eq!(e.kind, crate::error::AppErrorKind::ModelLoad);
        assert!(e.message.contains("未取得") && e.message.contains("model.onnx"));

        let src = Arc::new(FakeSource::new(None));
        src.set_len(0);
        assert!(matches!(
            upscaler(&src).ready(),
            UpscalerReady::NotReady { .. }
        ));
        assert!(upscaler(&src).prepare().is_err());
    }

    #[test]
    fn 透過なしは不透明で透過ありはalphaを拡縮して結合する() {
        let src = Arc::new(FakeSource::new(None));
        let up = upscaler(&src);
        let out = up.upscale(&img(8, 6, 255), &settings(16, 12)).unwrap();
        assert_eq!(out.dimensions(), (16, 12));
        assert!(out.pixels().all(|p| p[3] == 255));

        // Target_Dims がネイティブ倍率と異なる → Lanczos3 で調整。
        let out = up.upscale(&img(8, 6, 100), &settings(20, 9)).unwrap();
        assert_eq!(out.dimensions(), (20, 9));
        assert!(out.pixels().all(|p| p[3] == 100));
    }

    #[test]
    fn 出力画素数の上限は確保前に拒否する() {
        let src = Arc::new(FakeSource::new(None));
        let mut loaded = src.load(false).unwrap();
        // 2501x2500 を scale 4 → 上限超過。実画像は 1 画素幅で作れない大きさなので
        // 寸法だけ大きい画像を作る代わりに scale を大きくして判定を通す。
        let e = upscale_rgba(&mut loaded, &src, &img(3, 3, 255), (6, 6), 6000).unwrap_err();
        assert_eq!(e.kind, crate::error::AppErrorKind::InvalidInput);
    }

    #[test]
    fn gpu失敗でcpuへ切替え以降もcpuで実行する() {
        let src = Arc::new(FakeSource::new(Some(0)));
        let up = upscaler(&src);
        up.prepare().unwrap();
        assert_eq!(up.backend().unwrap().backend, InferenceBackend::GpuDirectMl);

        let out = up.upscale(&img(8, 8, 255), &settings(16, 16)).unwrap();
        let expect = imageops::resize(&img(8, 8, 255), 16, 16, FilterType::Nearest);
        assert_eq!(out, expect);
        let b = up.backend().unwrap();
        assert_eq!(b.backend, InferenceBackend::Cpu);
        assert_eq!(b.fallback_reasons.len(), 1);
        assert_eq!(src.cpu_loads.load(Ordering::SeqCst), 1);

        // 後続は CPU セッションで実行し、再構築しない。
        up.upscale(&img(8, 8, 255), &settings(16, 16)).unwrap();
        assert_eq!(src.cpu_loads.load(Ordering::SeqCst), 1);
        assert_eq!(src.loads.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn cpuの失敗は再試行せず個別失敗() {
        let mut s = FakeSource::new(None);
        s.gpu_fail_after = None;
        let src = Arc::new(s);
        let mut loaded = src.load(false).unwrap();
        loaded.runner = Box::new(FakeRunner {
            scale: 2,
            calls: 0,
            fail_after: Some(0),
        });
        let e = upscale_rgba(&mut loaded, &src, &img(4, 4, 255), (8, 8), 2).unwrap_err();
        assert!(e.message.contains("模擬"));
        assert_eq!(src.cpu_loads.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn registryはカタログ全件を登録し未登録は返さない() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = builtin_upscaler_catalog();
        let reg = CatalogUpscalerRegistry::new(dir.path(), &catalog);
        let list = reg.list();
        assert_eq!(list.len(), catalog.len());
        for (v, info) in catalog.iter().zip(&list) {
            assert_eq!(v.id, info.name);
            assert!(reg.get(&v.id).is_some());
            let builtin = matches!(v.kind, UpscalerKind::Builtin);
            assert_eq!(info.ready == UpscalerReady::Ready, builtin, "{}", v.id);
        }
        assert!(reg.get("unknown").is_none());
    }

    /// 実モデルとランタイムが必要なためローカル E2E でのみ実行する。
    #[test]
    #[ignore]
    fn file_model_source_は実モデルを読み込める() {
        // 取得済み Onnx_Weight を `FileModelSource::load` へ渡して検証する（E2E）。
    }
}
