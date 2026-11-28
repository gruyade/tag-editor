//! ローカル E2E（実 GPU・実モデル・実 Runtime_Library 用）。
//!
//! 全テストを `#[ignore]` にしており、CI では実行しない。ローカルでは次のように実行する。
//!
//! ```text
//! # DirectML 版 onnxruntime.dll を指定して 1〜4 を実行
//! $env:ORT_DYLIB_PATH = "<DirectML 版 onnxruntime.dll>"
//! cargo test --release -p tag-editor-core --test e2e_onnx_gpu -- --ignored --nocapture --test-threads=1
//!
//! # 5: CPU 版 onnxruntime.dll を指定（ort の初期化はプロセスで一度きりのため別プロセスで実行）
//! $env:ORT_DYLIB_PATH = "<CPU 版 onnxruntime.dll>"; $env:E2E_ORT_CPU_DLL = "1"
//! cargo test --release -p tag-editor-core --test e2e_onnx_gpu -- --ignored --nocapture e2e_onnx_gpu_05
//!
//! # 6: テスト実行ファイルを 3 つの DLL と同じフォルダへ複製し、ORT_DYLIB_PATH なしで実行
//! $env:E2E_PACKAGE_LAYOUT = "1"; <複製した exe> --ignored --nocapture e2e_onnx_gpu_06
//! ```
//!
//! 環境変数:
//! - `TAGEDITOR_E2E_BASE_DIR`: モデルの基準ディレクトリ（既定 `%APPDATA%/com.tageditor.app`）。
//! - `E2E_ORT_CPU_DLL=1`: CPU 版 DLL を使う実行であることを示す（05 だけが動き、1〜4 は未実施）。
//! - `E2E_PACKAGE_LAYOUT=1`: Release_Package 相当の配置での実行であることを示す（06 だけが動く）。
//!
//! 未取得の Onnx_Weight は、アプリの明示ダウンロード機構（`download_upscaler_weight`、
//! SHA-256 検証付き）でカタログの固定 URL から取得する。

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use image::{DynamicImage, Rgba, RgbaImage};

use tag_editor_core::models::{
    InferenceBackend, UpscaleMode, UpscaleSettings, UpscalerKind, UpscalerVariant,
};
use tag_editor_core::services::inference_service::{
    preprocess_image, OwnedOrtRunner, SessionRunner,
};
use tag_editor_core::services::model_service::{load_variant, resolve_model_dir};
use tag_editor_core::services::onnx_upscaler::CatalogUpscalerRegistry;
use tag_editor_core::services::upscale_service::UpscalerRegistry;
use tag_editor_core::services::upscaler_catalog::{builtin_upscaler_catalog, upscaler_weight_path};
use tag_editor_core::services::upscaler_download::{
    download_upscaler_weight, sha256_hex, UreqWeightFetcher,
};

/// 強制 CPU を指定する環境変数（`ort_runtime::DEVICE_ENV` と同じ）。
const DEVICE_ENV: &str = "TAGEDITOR_ORT_DEVICE";
/// DirectML 非対応ビルドで `error_on_failure` 付き登録が返すメッセージの断片。
const NOT_SUPPORTED_MSG: &str = "DirectML is not supported in this build of ONNX Runtime";

// ---------------------------------------------------------------------------
// 共通の補助
// ---------------------------------------------------------------------------

/// 環境変数 `TAGEDITOR_ORT_DEVICE` を書き換えるため、テストを直列化する。
fn serial() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// `E2E_ORT_CPU_DLL=1` か（CPU 版 DLL での実行）。
fn cpu_dll_mode() -> bool {
    std::env::var("E2E_ORT_CPU_DLL").is_ok_and(|v| v == "1")
}

/// `E2E_PACKAGE_LAYOUT=1` か（Release_Package 相当の配置での実行）。
fn package_mode() -> bool {
    std::env::var("E2E_PACKAGE_LAYOUT").is_ok_and(|v| v == "1")
}

/// モデルの基準ディレクトリ。
fn base_dir() -> PathBuf {
    if let Ok(v) = std::env::var("TAGEDITOR_E2E_BASE_DIR") {
        return PathBuf::from(v);
    }
    let appdata = std::env::var("APPDATA").expect("APPDATA が未設定");
    PathBuf::from(appdata).join("com.tageditor.app")
}

/// 指定デバイスで closure を実行する（`TAGEDITOR_ORT_DEVICE` を一時的に設定）。
/// 呼び出し側は `serial()` のガードを保持していること。
fn with_device<T>(cpu: bool, f: impl FnOnce() -> T) -> T {
    let prev = std::env::var(DEVICE_ENV).ok();
    if cpu {
        std::env::set_var(DEVICE_ENV, "cpu");
    } else {
        std::env::remove_var(DEVICE_ENV);
    }
    let out = f();
    match prev {
        Some(v) => std::env::set_var(DEVICE_ENV, v),
        None => std::env::remove_var(DEVICE_ENV),
    }
    out
}

/// 1〜4 を動かしてよい実行か（CPU 版 DLL・配置確認の実行では未実施にする）。
fn skip_unless_dml_run(name: &str) -> bool {
    if cpu_dll_mode() || package_mode() {
        println!("[未実施] {name}: DirectML 版 DLL の通常実行でのみ動作する");
        return true;
    }
    false
}

fn downloadables() -> Vec<UpscalerVariant> {
    builtin_upscaler_catalog()
        .into_iter()
        .filter(|v| matches!(v.kind, UpscalerKind::Downloadable { .. }))
        .collect()
}

fn expected_sha256(v: &UpscalerVariant) -> &str {
    match &v.kind {
        UpscalerKind::Downloadable { source } => &source.sha256,
        UpscalerKind::Builtin => unreachable!(),
    }
}

/// 未取得の Onnx_Weight を明示ダウンロード機構で取得する（取得済みは何もしない）。
fn ensure_weights() {
    let base = base_dir();
    let fetcher = UreqWeightFetcher::new();
    let cancel = AtomicBool::new(false);
    for v in downloadables() {
        let path = upscaler_weight_path(&base, &v).unwrap();
        if path.metadata().is_ok_and(|m| m.is_file() && m.len() > 0) {
            continue;
        }
        let t = Instant::now();
        let mut last_mb = 0u64;
        let got = download_upscaler_weight(&fetcher, &v, &base, &cancel, &mut |s| {
            let mb = s.bytes_done / (1024 * 1024);
            if mb >= last_mb + 20 {
                last_mb = mb;
                println!("  取得中 {}: {mb} MiB", v.id);
            }
        })
        .unwrap_or_else(|e| panic!("{} の取得に失敗: {e:?}", v.id));
        println!(
            "[取得] {} -> {} ({:.1}s)",
            v.id,
            got.display(),
            t.elapsed().as_secs_f64()
        );
    }
}

/// 決定的な合成画像（滑らかな勾配 + 円 + 軽いノイズ）。
fn synth_rgba(w: u32, h: u32) -> RgbaImage {
    let mut seed: u32 = 0x1234_5678;
    RgbaImage::from_fn(w, h, |x, y| {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let noise = ((seed >> 24) as i32 % 9) - 4;
        let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
        let mut r = 255.0 * fx;
        let mut g = 255.0 * fy;
        let mut b = 128.0 + 100.0 * ((fx * 9.0).sin() * (fy * 7.0).cos());
        let (dx, dy) = (fx - 0.5, fy - 0.5);
        if dx * dx + dy * dy < 0.06 {
            r = 240.0;
            g = 60.0;
            b = 40.0;
        }
        let c = |v: f32| (v as i32 + noise).clamp(0, 255) as u8;
        Rgba([c(r), c(g), c(b), 255])
    })
}

/// ScaleTo で「ネイティブ倍率ちょうど」の寸法を指定する設定（Lanczos を介さない）。
fn native_settings(w: u32, h: u32, scale: u32) -> UpscaleSettings {
    UpscaleSettings {
        mode: UpscaleMode::ScaleTo {
            target_w: w * scale,
            target_h: h * scale,
            crop_to_fit: false,
        },
        secondary_rate: 0.0,
    }
}

/// 2 画像の差の統計（全チャンネル）。
struct Diff {
    max: u8,
    mean: f64,
    over2: usize,
    total: usize,
}

fn diff(a: &RgbaImage, b: &RgbaImage) -> Diff {
    assert_eq!(a.dimensions(), b.dimensions());
    let (mut max, mut sum, mut over2, mut total) = (0u8, 0u64, 0usize, 0usize);
    for (pa, pb) in a.pixels().zip(b.pixels()) {
        for c in 0..4 {
            let d = pa[c].abs_diff(pb[c]);
            max = max.max(d);
            sum += u64::from(d);
            over2 += usize::from(d > 2);
            total += 1;
        }
    }
    Diff {
        max,
        mean: sum as f64 / total as f64,
        over2,
        total,
    }
}

/// `nvidia-smi` から (GPU 使用率 %, 使用中 VRAM MiB) を得る。
fn nvsmi() -> Option<(u32, u64)> {
    let out = Command::new("nvidia-smi")
        .args([
            "--query-gpu=utilization.gpu,memory.used",
            "--format=csv,noheader,nounits",
        ])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().next()?;
    let mut it = line.split(',').map(|s| s.trim());
    Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?))
}

/// 推論中の GPU 使用率と VRAM を一定間隔で採取する。
struct GpuMonitor {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<(u32, u64)>>,
    base_mem: u64,
}

/// 採取結果。
struct GpuStats {
    /// 最大 GPU 使用率（%）。
    max_util: u32,
    /// 開始時からの VRAM 増加の最大値（MiB）。
    vram_delta_mib: i64,
}

impl GpuMonitor {
    fn start() -> Self {
        let base_mem = nvsmi().map_or(0, |(_, m)| m);
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let handle = std::thread::spawn(move || {
            let (mut max_util, mut max_mem) = (0u32, 0u64);
            while !flag.load(Ordering::SeqCst) {
                if let Some((u, m)) = nvsmi() {
                    max_util = max_util.max(u);
                    max_mem = max_mem.max(m);
                }
                std::thread::sleep(Duration::from_millis(150));
            }
            (max_util, max_mem)
        });
        Self {
            stop,
            handle: Some(handle),
            base_mem,
        }
    }

    fn finish(mut self) -> GpuStats {
        self.stop.store(true, Ordering::SeqCst);
        let (max_util, max_mem) = self.handle.take().unwrap().join().unwrap();
        GpuStats {
            max_util,
            vram_delta_mib: max_mem as i64 - self.base_mem as i64,
        }
    }
}

fn secs(d: Duration) -> f64 {
    d.as_secs_f64()
}

// ---------------------------------------------------------------------------
// 1. 完全性
// ---------------------------------------------------------------------------

/// 取得済み Onnx_Weight の SHA-256 をカタログの期待値と照合する（未取得は取得してから）。
#[test]
#[ignore]
fn e2e_onnx_gpu_01_weights_integrity() {
    if skip_unless_dml_run("01") {
        return;
    }
    let _g = serial();
    ensure_weights();
    let base = base_dir();
    let mut bad = Vec::new();
    for v in downloadables() {
        let path = upscaler_weight_path(&base, &v).unwrap();
        let actual = sha256_hex(&path).unwrap();
        let ok = actual == expected_sha256(&v);
        println!(
            "[01] {:<26} {:>12} bytes sha256 {} {}",
            v.id,
            path.metadata().unwrap().len(),
            &actual[..12],
            if ok { "一致" } else { "不一致" }
        );
        if !ok {
            bad.push(v.id.clone());
        }
    }
    assert!(bad.is_empty(), "SHA-256 不一致: {bad:?}");
}

// ---------------------------------------------------------------------------
// 2. Upscaler（GPU / CPU の出力差・速度・奇数寸法）
// ---------------------------------------------------------------------------

/// 1 回の変換結果。
struct RunResult {
    out: RgbaImage,
    first: Duration,
    steady: Duration,
}

/// 指定デバイスの Registry を作り、`prepare` の所要時間・バックエンド・変換結果を返す。
fn upscale_on(
    cpu: bool,
    v: &UpscalerVariant,
    inputs: &[(u32, u32)],
) -> (
    Duration,
    tag_editor_core::services::ort_runtime::BackendInfo,
    Vec<RunResult>,
    Option<GpuStats>,
) {
    with_device(cpu, || {
        let catalog = builtin_upscaler_catalog();
        let registry = CatalogUpscalerRegistry::new(&base_dir(), &catalog);
        let up = registry.get(&v.id).expect("Registry に未登録");
        let monitor = (!cpu).then(GpuMonitor::start);
        let t = Instant::now();
        up.prepare()
            .unwrap_or_else(|e| panic!("{} の prepare に失敗: {e:?}", v.id));
        let prepare = t.elapsed();
        let backend = up.backend().expect("prepare 後は backend が Some");
        let mut results = Vec::new();
        for &(w, h) in inputs {
            let img = synth_rgba(w, h);
            let st = native_settings(w, h, v.scale);
            let t = Instant::now();
            let out = up
                .upscale(&img, &st)
                .unwrap_or_else(|e| panic!("{} {w}x{h} の変換に失敗: {e:?}", v.id));
            let first = t.elapsed();
            let t = Instant::now();
            let _ = up.upscale(&img, &st).unwrap();
            results.push(RunResult {
                out,
                first,
                steady: t.elapsed(),
            });
        }
        (prepare, backend, results, monitor.map(GpuMonitor::finish))
    })
}

#[test]
#[ignore]
fn e2e_onnx_gpu_02_upscalers_gpu_vs_cpu() {
    if skip_unless_dml_run("02") {
        return;
    }
    let _g = serial();
    ensure_weights();
    let inputs = [(64u32, 64u32), (131, 97)];
    let mut failures: Vec<String> = Vec::new();
    for v in downloadables() {
        let (gp, gb, gr, gs) = upscale_on(false, &v, &inputs);
        let gs = gs.unwrap();
        println!(
            "[02] {} GPU backend={:?} reasons={:?} prepare={:.2}s nvidia-smi 最大使用率={}% VRAM増加={}MiB",
            v.id, gb.backend, gb.fallback_reasons, secs(gp), gs.max_util, gs.vram_delta_mib
        );
        if gb.backend != InferenceBackend::GpuDirectMl {
            failures.push(format!("{}: GPU(DirectML) が使われていない", v.id));
        }
        let (cp, cb, cr, _) = upscale_on(true, &v, &inputs);
        println!(
            "[02] {} CPU backend={:?} reasons={:?} prepare={:.2}s",
            v.id,
            cb.backend,
            cb.fallback_reasons,
            secs(cp)
        );
        if cb.backend != InferenceBackend::Cpu || !cb.fallback_reasons.is_empty() {
            failures.push(format!("{}: 強制 CPU の結果が想定外", v.id));
        }
        for (i, &(w, h)) in inputs.iter().enumerate() {
            let want = (w * v.scale, h * v.scale);
            let (g, c) = (&gr[i], &cr[i]);
            let d = diff(&g.out, &c.out);
            println!(
                "[02] {} {w}x{h}: 出力 GPU {:?} / CPU {:?} (期待 {:?}) | GPU 初回 {:.3}s 定常 {:.3}s | CPU 初回 {:.3}s 定常 {:.3}s | 差 最大 {} 平均 {:.4} (>2: {}/{})",
                v.id, g.out.dimensions(), c.out.dimensions(), want,
                secs(g.first), secs(g.steady), secs(c.first), secs(c.steady),
                d.max, d.mean, d.over2, d.total
            );
            if g.out.dimensions() != want || c.out.dimensions() != want {
                failures.push(format!("{} {w}x{h}: 出力寸法が期待と異なる", v.id));
            }
        }
    }
    assert!(failures.is_empty(), "失敗: {failures:#?}");
}

// ---------------------------------------------------------------------------
// 3. 大きな画像（1024×1024）のタイル推論
// ---------------------------------------------------------------------------

#[test]
#[ignore]
fn e2e_onnx_gpu_03_large_image_tiling() {
    if skip_unless_dml_run("03") {
        return;
    }
    let _g = serial();
    ensure_weights();
    // CPU は所要時間が長いモデル（4x+ / 2x+ / SwinIR）を除く。
    // 環境変数 E2E_LARGE_CPU_IDS（カンマ区切りの id）で CPU 実行の対象を追加できる。
    let mut cpu_ids: Vec<String> = [
        "r-esrgan-general-4xv3",
        "r-esrgan-animevideo",
        "r-esrgan-4x-plus-anime6b",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    if let Ok(extra) = std::env::var("E2E_LARGE_CPU_IDS") {
        cpu_ids.extend(extra.split(',').map(|s| s.trim().to_string()));
    }
    let img = synth_rgba(1024, 1024);
    for v in downloadables() {
        let st = native_settings(1024, 1024, v.scale);
        let catalog = builtin_upscaler_catalog();

        // GPU
        let (gpu_out, gpu_time, gpu_stats, gpu_backend) = with_device(false, || {
            let registry = CatalogUpscalerRegistry::new(&base_dir(), &catalog);
            let up = registry.get(&v.id).unwrap();
            let monitor = GpuMonitor::start();
            up.prepare().unwrap();
            let t = Instant::now();
            let out = up.upscale(&img, &st).unwrap();
            let el = t.elapsed();
            let backend = up.backend().unwrap();
            (out, el, monitor.finish(), backend)
        });
        println!(
            "[03] {} GPU 1024x1024 -> {:?}: {:.2}s | backend={:?} reasons={:?} | nvidia-smi 最大使用率={}% VRAM増加(最大)={}MiB",
            v.id, gpu_out.dimensions(), secs(gpu_time), gpu_backend.backend,
            gpu_backend.fallback_reasons, gpu_stats.max_util, gpu_stats.vram_delta_mib
        );
        assert_eq!(gpu_out.dimensions(), (1024 * v.scale, 1024 * v.scale));
        assert_eq!(gpu_backend.backend, InferenceBackend::GpuDirectMl);

        // CPU（軽いモデルのみ）
        if cpu_ids.contains(&v.id) {
            let (cpu_out, cpu_time) = with_device(true, || {
                let registry = CatalogUpscalerRegistry::new(&base_dir(), &catalog);
                let up = registry.get(&v.id).unwrap();
                up.prepare().unwrap();
                let t = Instant::now();
                let out = up.upscale(&img, &st).unwrap();
                (out, t.elapsed())
            });
            let d = diff(&gpu_out, &cpu_out);
            println!(
                "[03] {} CPU 1024x1024: {:.2}s | GPU/CPU 差 最大 {} 平均 {:.4} (>2: {}/{})",
                v.id,
                secs(cpu_time),
                d.max,
                d.mean,
                d.over2,
                d.total
            );
        } else {
            println!(
                "[03] {} CPU 1024x1024: [未実施] 所要時間が長いため省略",
                v.id
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 4. Tagger（GPU / CPU の確信度差・速度）
// ---------------------------------------------------------------------------

/// 指定デバイスで Tagger を読み込み、確信度・所要時間・バックエンドを返す。
fn tagger_on(
    cpu: bool,
    variant: &str,
    img: &DynamicImage,
) -> (
    Vec<f32>,
    InferenceBackend,
    Vec<String>,
    Duration,
    Duration,
    Option<GpuStats>,
) {
    with_device(cpu, || {
        let dir = resolve_model_dir(&base_dir()).join(variant);
        let monitor = (!cpu).then(GpuMonitor::start);
        let t = Instant::now();
        let model = load_variant(&dir).unwrap_or_else(|e| panic!("{variant} の読込に失敗: {e:?}"));
        let load = t.elapsed();
        let backend = model.backend.backend;
        let reasons = model.backend.fallback_reasons.clone();
        let input = preprocess_image(img, model.input_size, model.channel_order);
        let runner = OwnedOrtRunner::new(model);
        let first = runner.run(&input).unwrap();
        let runs = 5;
        let t = Instant::now();
        for _ in 0..runs {
            let _ = runner.run(&input).unwrap();
        }
        let steady = t.elapsed() / runs;
        (
            first,
            backend,
            reasons,
            load,
            steady,
            monitor.map(GpuMonitor::finish),
        )
    })
}

#[test]
#[ignore]
fn e2e_onnx_gpu_04_tagger_gpu_vs_cpu() {
    if skip_unless_dml_run("04") {
        return;
    }
    let _g = serial();
    let img = DynamicImage::ImageRgba8(synth_rgba(640, 480));
    let mut failures: Vec<String> = Vec::new();
    for variant in ["wd14-vit-v3", "wd14-eva02-large-v3"] {
        let dir = resolve_model_dir(&base_dir()).join(variant);
        if !dir.is_dir() {
            println!("[04] {variant}: [未実施] モデル未取得");
            continue;
        }
        let (gc, gb, gr, gl, gs, gstats) = tagger_on(false, variant, &img);
        let (cc, cb, cr, cl, cs, _) = tagger_on(true, variant, &img);
        let gstats = gstats.unwrap();
        assert_eq!(gc.len(), cc.len());
        let max = gc
            .iter()
            .zip(&cc)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f32, f32::max);
        let sum_g: f32 = gc.iter().sum();
        let sum_c: f32 = cc.iter().sum();
        println!(
            "[04] {variant}: GPU backend={gb:?} reasons={gr:?} load={:.2}s 推論(定常)={:.1}ms | CPU backend={cb:?} reasons={cr:?} load={:.2}s 推論(定常)={:.1}ms | 確信度 最大絶対差={max:.6} 総和 GPU {sum_g:.3} / CPU {sum_c:.3} | nvidia-smi 最大使用率={}% VRAM増加={}MiB",
            secs(gl), secs(gs) * 1000.0, secs(cl), secs(cs) * 1000.0,
            gstats.max_util, gstats.vram_delta_mib
        );
        if gb != InferenceBackend::GpuDirectMl {
            failures.push(format!("{variant}: GPU(DirectML) が使われていない"));
        }
        if cb != InferenceBackend::Cpu {
            failures.push(format!("{variant}: 強制 CPU が CPU になっていない"));
        }
        if max > 0.01 {
            failures.push(format!("{variant}: 確信度の最大絶対差 {max} > 0.01"));
        }
    }
    assert!(failures.is_empty(), "失敗: {failures:#?}");
}

// ---------------------------------------------------------------------------
// 5. CPU 版 DLL でのフォールバック（ORT_DYLIB_PATH に CPU 版を指定した別プロセスで実行）
// ---------------------------------------------------------------------------

#[test]
#[ignore]
fn e2e_onnx_gpu_05_cpu_dll_fallback() {
    if !cpu_dll_mode() {
        println!(
            "[未実施] 05: E2E_ORT_CPU_DLL=1 と CPU 版 ORT_DYLIB_PATH での別プロセス実行が必要"
        );
        return;
    }
    let _g = serial();
    ensure_weights();
    let img = DynamicImage::ImageRgba8(synth_rgba(256, 256));

    // Tagger: Auto は CPU へフォールバックし、理由に非対応メッセージを含む。
    let (_, backend, reasons, ..) = tagger_on(false, "wd14-vit-v3", &img);
    println!("[05] Tagger Auto: backend={backend:?} reasons={reasons:?}");
    assert_eq!(backend, InferenceBackend::Cpu);
    assert!(
        reasons.iter().any(|r| r.contains(NOT_SUPPORTED_MSG)),
        "フォールバック理由に非対応メッセージがない: {reasons:?}"
    );
    // 強制 CPU は理由が空。
    let (_, backend, reasons, ..) = tagger_on(true, "wd14-vit-v3", &img);
    println!("[05] Tagger 強制CPU: backend={backend:?} reasons={reasons:?}");
    assert_eq!(backend, InferenceBackend::Cpu);
    assert!(reasons.is_empty(), "強制 CPU で理由が空でない: {reasons:?}");

    // Upscaler（軽いモデル）も同様。
    let v = downloadables()
        .into_iter()
        .find(|v| v.id == "r-esrgan-animevideo")
        .unwrap();
    let (_, backend, results, _) = upscale_on(false, &v, &[(64, 64)]);
    println!(
        "[05] Upscaler {} Auto: backend={:?} reasons={:?} 出力={:?}",
        v.id,
        backend.backend,
        backend.fallback_reasons,
        results[0].out.dimensions()
    );
    assert_eq!(backend.backend, InferenceBackend::Cpu);
    assert!(backend
        .fallback_reasons
        .iter()
        .any(|r| r.contains(NOT_SUPPORTED_MSG)));
    assert_eq!(results[0].out.dimensions(), (64 * v.scale, 64 * v.scale));
}

// ---------------------------------------------------------------------------
// 6. 配布物（Release_Package）相当の配置
// ---------------------------------------------------------------------------

/// 実行ファイルと同じフォルダに onnxruntime.dll・onnxruntime_providers_shared.dll・
/// DirectML.dll を置いた配置で、`ORT_DYLIB_PATH` なしに GPU 推論が動くことを確認する。
#[test]
#[ignore]
fn e2e_onnx_gpu_06_package_layout() {
    if !package_mode() {
        println!("[未実施] 06: E2E_PACKAGE_LAYOUT=1 と、DLL を同じフォルダに置いた複製 exe での実行が必要");
        return;
    }
    let _g = serial();
    ensure_weights();
    assert!(
        std::env::var("ORT_DYLIB_PATH").is_err(),
        "06 は ORT_DYLIB_PATH なしで実行すること"
    );
    let exe_dir = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    for dll in [
        "onnxruntime.dll",
        "onnxruntime_providers_shared.dll",
        "DirectML.dll",
    ] {
        assert!(
            exe_dir.join(dll).is_file(),
            "{dll} が exe と同じフォルダにない"
        );
    }
    println!("[06] exe フォルダ: {}", exe_dir.display());

    let img = DynamicImage::ImageRgba8(synth_rgba(256, 256));
    let (_, backend, reasons, ..) = tagger_on(false, "wd14-vit-v3", &img);
    println!("[06] Tagger: backend={backend:?} reasons={reasons:?}");
    assert_eq!(backend, InferenceBackend::GpuDirectMl);

    let v = downloadables()
        .into_iter()
        .find(|v| v.id == "r-esrgan-animevideo")
        .unwrap();
    let (_, ub, results, stats) = upscale_on(false, &v, &[(64, 64)]);
    let stats = stats.unwrap();
    println!(
        "[06] Upscaler {}: backend={:?} reasons={:?} 出力={:?} nvidia-smi 最大使用率={}%",
        v.id,
        ub.backend,
        ub.fallback_reasons,
        results[0].out.dimensions(),
        stats.max_util
    );
    assert_eq!(ub.backend, InferenceBackend::GpuDirectMl);

    // 読み込まれた onnxruntime / DirectML の実体パスを PowerShell で確認する。
    let script = format!(
        "(Get-Process -Id {}).Modules | Where-Object {{ $_.ModuleName -match 'DirectML|onnxruntime' }} | ForEach-Object {{ $_.FileName }}",
        std::process::id()
    );
    let out = Command::new("powershell")
        .args(["-NoProfile", "-Command", &script])
        .output()
        .expect("powershell の起動に失敗");
    let modules = String::from_utf8_lossy(&out.stdout).to_string();
    println!("[06] 読み込み済みモジュール:\n{modules}");
    let lower = modules.to_lowercase();
    let dir_lower = exe_dir.to_string_lossy().to_lowercase();
    assert!(
        lower.contains(&format!("{dir_lower}\\directml.dll")),
        "DirectML.dll が exe と同じフォルダから読み込まれていない"
    );
    assert!(lower.contains(&format!("{dir_lower}\\onnxruntime.dll")));
}
