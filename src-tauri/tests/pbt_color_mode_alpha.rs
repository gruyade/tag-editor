// Feature: folder-upscaling, Property 17: 色モード正規化と保存経路のアルファ扱い
//
// Validates: Requirements 9.3, 9.4, 9.5
//
// 対象: `tag_editor_core::services::upscale_service::process_one_image`。
//
// プロパティ本文:
//   任意の入力画像（RGB／RGBA／グレースケール／グレースケール+アルファ）について、
//   Upscaler へ渡す前の正規化結果は RGB または RGBA であり、透過情報が存在する場合は
//   RGBA になる。透過を持つ RGBA を PNG（同形式）として保存し読み直すと各画素の
//   アルファ値が保持され、透過入力を JPEG として保存する場合は透明画素が黒色の
//   不透明背景へ合成された RGB になる。
//
// ジェネレータ制約（design.md「Testing Strategy」の色モードエッジを踏む）:
//   - 入力色モードは Luma8 / LumaA8 / Rgb8 / Rgba8 の 4 種を等確率で踏み、
//     RGB/RGBA 以外（グレースケール系）の正規化と、アルファ有無の双方を網羅する。
//     image クレートで安定生成でき、要件 9.3 が対象とする色モードの代表を成す。
//   - 画素値・アルファは境界（0 / 255）と付近を高頻度で踏むプールから選び、
//     完全透明（alpha=0）と不透明（alpha=255）を確実に含める。JPEG の黒背景合成
//     （要件 9.5）とアルファ保持（要件 9.4）の境界を検証するため。
//   - 寸法は 1〜8 の小さな範囲。恒等アップスケーラー（scale=1.0）と組み合わせ、
//     正規化・保存経路の色扱いだけを分離して検証する（変換ロジックは Property 3〜7 で検証済み）。
//   - 実体をファイルシステムへ書く必要があるため、毎回新規の一時ディレクトリを用いる。
//     入力 PNG を各色モードで書き出し、`image::open` 経由の読込→正規化を通す。

use image::{DynamicImage, GrayAlphaImage, GrayImage, Luma, LumaA, Rgb, RgbImage, Rgba, RgbaImage};
use proptest::prelude::*;
use std::path::Path;
use tag_editor_core::models::{ItemOutcome, UpscaleMode, UpscaleSettings, UpscalerReady};
use tag_editor_core::services::upscale_service::Upscaler;
use tempfile::tempdir;

/// 恒等アップスケーラー。正規化後の RGBA をそのまま返す（scale=1.0 相当）。
///
/// 変換を挟まないことで、process_one_image の「RGBA 正規化」と「保存経路の
/// 色扱い」だけを分離して検証できる。受け取った RGBA を記録し、正規化結果の
/// 検査にも用いる。
struct IdentityUpscaler {
    received: std::sync::Mutex<Option<RgbaImage>>,
}

impl IdentityUpscaler {
    fn new() -> Self {
        Self {
            received: std::sync::Mutex::new(None),
        }
    }

    /// 直近に受け取った（＝正規化済みの）RGBA 画像を返す。
    fn last_received(&self) -> Option<RgbaImage> {
        self.received.lock().unwrap().clone()
    }
}

impl Upscaler for IdentityUpscaler {
    fn name(&self) -> &str {
        "identity"
    }

    fn ready(&self) -> UpscalerReady {
        UpscalerReady::Ready
    }

    fn upscale(
        &self,
        image: &RgbaImage,
        _settings: &UpscaleSettings,
    ) -> tag_editor_core::AppResult<RgbaImage> {
        *self.received.lock().unwrap() = Some(image.clone());
        Ok(image.clone())
    }
}

/// 生成する入力の色モード。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ColorMode {
    /// 8bit グレースケール（アルファなし）。
    Luma8,
    /// 8bit グレースケール + アルファ（透過あり）。
    LumaA8,
    /// 8bit RGB（アルファなし）。
    Rgb8,
    /// 8bit RGBA（透過あり）。
    Rgba8,
}

impl ColorMode {
    /// この色モードが透過情報を持ちうるか（要件 9.3: 透過ありなら RGBA へ）。
    fn has_alpha(self) -> bool {
        matches!(self, ColorMode::LumaA8 | ColorMode::Rgba8)
    }
}

fn color_mode_strategy() -> impl Strategy<Value = ColorMode> {
    prop_oneof![
        Just(ColorMode::Luma8),
        Just(ColorMode::LumaA8),
        Just(ColorMode::Rgb8),
        Just(ColorMode::Rgba8),
    ]
}

/// チャンネル値の生成器。境界（0 / 255）と付近を高頻度で踏む。
fn channel_strategy() -> impl Strategy<Value = u8> {
    prop_oneof![
        4 => prop::sample::select(vec![0u8, 1, 128, 254, 255]),
        1 => any::<u8>(),
    ]
}

/// 指定色モードの単色画像を PNG としてファイルへ書き出し、期待 RGBA と共に返す。
///
/// 単色にすることで、各色モードの正規化後 RGBA を厳密に予測でき、JPEG の非可逆
/// 圧縮誤差も画素間で一定になる。返す `expected_rgba` は「Upscaler へ渡る前の
/// 正規化結果」の期待値（要件 9.3 の RGB/RGBA 変換規則に従う）。
fn write_input_png(
    dir: &Path,
    name: &str,
    mode: ColorMode,
    w: u32,
    h: u32,
    ch: [u8; 4],
) -> (String, RgbaImage) {
    let path = dir.join(name);
    let (dynimg, expected): (DynamicImage, RgbaImage) = match mode {
        ColorMode::Luma8 => {
            let gray = ch[0];
            let img = GrayImage::from_pixel(w, h, Luma([gray]));
            // グレースケール（アルファなし）→ RGB 相当（R=G=B=gray, A=255）。
            let expected = RgbaImage::from_pixel(w, h, Rgba([gray, gray, gray, 255]));
            (DynamicImage::ImageLuma8(img), expected)
        }
        ColorMode::LumaA8 => {
            let gray = ch[0];
            let alpha = ch[3];
            let img = GrayAlphaImage::from_pixel(w, h, LumaA([gray, alpha]));
            // グレースケール+アルファ → RGBA（R=G=B=gray, A=alpha）。
            let expected = RgbaImage::from_pixel(w, h, Rgba([gray, gray, gray, alpha]));
            (DynamicImage::ImageLumaA8(img), expected)
        }
        ColorMode::Rgb8 => {
            let img = RgbImage::from_pixel(w, h, Rgb([ch[0], ch[1], ch[2]]));
            let expected = RgbaImage::from_pixel(w, h, Rgba([ch[0], ch[1], ch[2], 255]));
            (DynamicImage::ImageRgb8(img), expected)
        }
        ColorMode::Rgba8 => {
            let img = RgbaImage::from_pixel(w, h, Rgba([ch[0], ch[1], ch[2], ch[3]]));
            let expected = img.clone();
            (DynamicImage::ImageRgba8(img), expected)
        }
    };
    dynimg.save(&path).expect("入力 PNG の書き出しに失敗");
    (path.to_string_lossy().into_owned(), expected)
}

/// 恒等アップスケーラー・Scale_By=1.0・Secondary なしの設定。
fn identity_settings() -> UpscaleSettings {
    UpscaleSettings {
        mode: UpscaleMode::ScaleBy {
            scale: 1.0,
            max_side_length: 0,
        },
        secondary_rate: 0.0,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    /// 要件 9.3: 任意の色モードの入力は、Upscaler へ渡る前に RGB/RGBA へ正規化され、
    /// 透過情報がある場合は RGBA（アルファ保持）になる。恒等アップスケーラーが受け取った
    /// 画像が、色モード別の正規化規則から予測した RGBA と完全一致することで検証する。
    #[test]
    fn normalization_is_deterministic_and_preserves_alpha_channel(
        mode in color_mode_strategy(),
        w in 1u32..=8,
        h in 1u32..=8,
        ch in prop::array::uniform4(channel_strategy()),
    ) {
        let dir = tempdir().expect("一時ディレクトリ作成");
        let (input, expected) = write_input_png(dir.path(), "in.png", mode, w, h, ch);
        let output = dir.path().join("out.png").to_string_lossy().into_owned();

        let main = IdentityUpscaler::new();
        let outcome = process_one_image_public(&main, &input, &output);

        prop_assert!(
            matches!(outcome, ItemOutcome::Succeeded { .. }),
            "処理が成功しなかった: mode={:?}, outcome={:?}",
            mode, outcome
        );

        // Upscaler へ渡された正規化結果は RGBA として予測どおり（要件 9.3）。
        let received = main.last_received().expect("Upscaler が呼ばれていない");
        prop_assert_eq!(received.dimensions(), (w, h));
        prop_assert_eq!(&received, &expected, "正規化結果が色モード規則と不一致: mode={:?}", mode);

        // 透過を持つモードではアルファが 255 以外を取りうる（保持されている）。
        if mode.has_alpha() {
            // 期待アルファがそのまま正規化結果に現れる。
            prop_assert_eq!(received.get_pixel(0, 0).0[3], ch[3]);
        } else {
            // 透過を持たないモードは不透明（A=255）へ正規化される。
            prop_assert_eq!(received.get_pixel(0, 0).0[3], 255u8);
        }
    }

    /// 要件 9.4: 透過を持つ RGBA を PNG（同形式）として保存し読み直すと、各画素の
    /// アルファ値が保持される。恒等アップスケーラーのため、公開 PNG は正規化結果と一致する。
    #[test]
    fn png_output_preserves_alpha(
        gray in channel_strategy(),
        r in channel_strategy(),
        g in channel_strategy(),
        b in channel_strategy(),
        alpha in channel_strategy(),
        w in 1u32..=8,
        h in 1u32..=8,
        use_gray in any::<bool>(),
    ) {
        let dir = tempdir().expect("一時ディレクトリ作成");
        // グレースケール+アルファ か RGBA のどちらかで透過入力を作る。
        let (mode, ch) = if use_gray {
            (ColorMode::LumaA8, [gray, gray, gray, alpha])
        } else {
            (ColorMode::Rgba8, [r, g, b, alpha])
        };
        let (input, expected) = write_input_png(dir.path(), "in.png", mode, w, h, ch);
        let output = dir.path().join("out.png").to_string_lossy().into_owned();

        let main = IdentityUpscaler::new();
        let outcome = process_one_image_public(&main, &input, &output);
        let succeeded = matches!(outcome, ItemOutcome::Succeeded { .. });
        prop_assert!(succeeded, "PNG 保存が成功しなかった: {:?}", outcome);

        // PNG は可逆のため、公開画像は正規化結果（アルファ含む）と完全一致する。
        let saved = image::open(&output).expect("公開 PNG を読み取れる").to_rgba8();
        prop_assert_eq!(&saved, &expected, "PNG 保存でアルファ／色が保持されていない");
        // アルファ値が入力どおり保持されている。
        prop_assert_eq!(saved.get_pixel(0, 0).0[3], alpha, "PNG のアルファが保持されていない");
    }

    /// 要件 9.5: 透過入力を JPEG として保存すると、透明画素が黒色の不透明背景へ
    /// 合成された RGB になる（out ≈ round(c * alpha / 255)、A は不透明扱い）。
    /// 単色入力＋恒等アップスケーラーで JPEG 圧縮誤差を一定に抑え、許容幅で検証する。
    #[test]
    fn jpeg_output_composites_transparency_onto_black(
        r in channel_strategy(),
        g in channel_strategy(),
        b in channel_strategy(),
        alpha in channel_strategy(),
        w in 8u32..=16,
        h in 8u32..=16,
    ) {
        let dir = tempdir().expect("一時ディレクトリ作成");
        let (input, _expected) =
            write_input_png(dir.path(), "in.png", ColorMode::Rgba8, w, h, [r, g, b, alpha]);
        let output = dir.path().join("out.jpg").to_string_lossy().into_owned();

        let main = IdentityUpscaler::new();
        let outcome = process_one_image_public(&main, &input, &output);
        let succeeded = matches!(outcome, ItemOutcome::Succeeded { .. });
        prop_assert!(succeeded, "JPEG 保存が成功しなかった: {:?}", outcome);

        // JPEG は RGB として読み直せ、アルファは不透明（255）扱い。
        let saved = image::open(&output).expect("公開 JPEG を読み取れる").to_rgba8();
        // 黒背景合成の期待値（丸め）: round(c * alpha / 255)。
        let a = u32::from(alpha);
        let expect = |c: u8| ((u32::from(c) * a + 127) / 255) as u8;
        // JPEG は非可逆のため、中央画素で許容幅（クロマサブサンプル等を考慮し広め）を持たせる。
        let px = saved.get_pixel(w / 2, h / 2).0;
        let tol: i32 = 24;
        for (idx, (&got, exp)) in px[..3]
            .iter()
            .zip([expect(r), expect(g), expect(b)])
            .enumerate()
        {
            let diff = (i32::from(got) - i32::from(exp)).abs();
            prop_assert!(
                diff <= tol,
                "JPEG 黒背景合成が期待値から乖離: ch={}, got={}, expect={}, diff={}, rgba=({},{},{},{})",
                idx, got, exp, diff, r, g, b, alpha
            );
        }
        // 完全透明入力は黒（各チャンネルほぼ 0）になる。
        if alpha == 0 {
            prop_assert!(
                px[0] <= tol as u8 && px[1] <= tol as u8 && px[2] <= tol as u8,
                "完全透明が黒背景へ合成されていない: {:?}", px
            );
        }
    }
}

/// process_one_image を「Main のみ・Secondary なし」で呼ぶテスト用ラッパ。
///
/// 恒等アップスケーラーだけを渡し、Secondary_Rate=0 の設定で個別画像を処理する。
fn process_one_image_public(main: &dyn Upscaler, input: &str, output: &str) -> ItemOutcome {
    tag_editor_core::services::upscale_service::process_one_image(
        main,
        None,
        &identity_settings(),
        input,
        output,
    )
}
