//! ONNX Runtime の共通モジュール。
//!
//! Runtime_Library（`onnxruntime.dll` 等）のパス解決、`ort` の一度きりの初期化、
//! 実行プロバイダ（EP）の登録、セッション構築を一元化する。Tagger と Onnx_Upscaler
//! は同じ関数でセッションを構築する。
//!
//! # EP の選択
//!
//! 方針（[`DevicePolicy`]）から優先順の候補列（[`ep_plan`]）を作り、先頭から順に試す
//! （[`build_with_plan`]）。Windows の `Auto` は `[DirectMl, Cpu]`、それ以外は `[Cpu]`。
//! 上位候補が失敗した理由は [`BackendInfo::fallback_reasons`] に順序どおり残す。
//! 環境変数 `TAGEDITOR_ORT_DEVICE=cpu` で強制的に CPU のみにできる。
//!
//! # CUDA など別の EP を足す手順
//!
//! 1. `src-tauri/Cargo.toml` の `ort` に対象 EP の feature（例: `cuda`）を追加する。
//! 2. [`EpKind`] に候補（例: `Cuda`）を追加し、`backend()` の対応を足す。
//! 3. その EP を登録する構築関数（`build_directml` と同形）を 1 つ追加し、
//!    [`build_with_kind`] の分岐に加える。
//! 4. [`ep_plan`] の `Auto` に優先順（例: `[Cuda, DirectMl, Cpu]`）を入れる。
//! 5. `models::InferenceBackend` に対応する値（例: `GpuCuda`）を足し、
//!    `From<&BackendInfo> for InferenceDevice` のラベルを追加する。
//!
//! [`build_with_plan`]・[`BackendInfo`]・結果 DTO の構造は変えなくてよい。

use std::path::{Path, PathBuf};

use ort::session::Session;

use crate::error::{AppError, AppResult};
use crate::models::{InferenceBackend, InferenceDevice};

/// ONNX Runtime 共有ライブラリのファイル名（OS ごと）。
#[cfg(target_os = "windows")]
pub const ORT_DYLIB_FILENAME: &str = "onnxruntime.dll";
#[cfg(target_os = "linux")]
pub const ORT_DYLIB_FILENAME: &str = "libonnxruntime.so";
#[cfg(target_os = "macos")]
pub const ORT_DYLIB_FILENAME: &str = "libonnxruntime.dylib";

/// 環境変数名: 強制 CPU など Device_Policy の指定。
pub const DEVICE_ENV: &str = "TAGEDITOR_ORT_DEVICE";

/// 実行プロバイダの候補。Windows 以外では DirectMl を持たない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EpKind {
    /// DirectML（DirectX 12 対応 GPU）。Windows 専用。
    #[cfg(windows)]
    DirectMl,
    /// CPU。常に最後の候補。
    Cpu,
}

impl EpKind {
    /// この候補で構築したときの Inference_Backend。
    pub fn backend(self) -> InferenceBackend {
        match self {
            #[cfg(windows)]
            EpKind::DirectMl => InferenceBackend::GpuDirectMl,
            EpKind::Cpu => InferenceBackend::Cpu,
        }
    }
}

/// EP_Plan の作り方を決める方針。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevicePolicy {
    /// 既定。利用できる GPU 系 EP を優先し、CPU へフォールバックする。
    Auto,
    /// CPU のみ（`TAGEDITOR_ORT_DEVICE=cpu`）。
    CpuOnly,
}

/// 構築結果のバックエンド情報。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendInfo {
    /// 実際に使うバックエンド。
    pub backend: InferenceBackend,
    /// 成功した候補より前に失敗した EP の理由（失敗した順）。
    pub fallback_reasons: Vec<String>,
}

impl From<&BackendInfo> for InferenceDevice {
    fn from(info: &BackendInfo) -> Self {
        let label = match info.backend {
            InferenceBackend::GpuDirectMl => "GPU (DirectML)",
            InferenceBackend::Cpu => "CPU",
        };
        InferenceDevice {
            backend: info.backend,
            label: label.to_string(),
            fallback_reasons: info.fallback_reasons.clone(),
        }
    }
}

/// 構築したセッションとそのバックエンド情報。
pub struct OrtSession {
    /// 構築済みの ort セッション。
    pub session: Session,
    /// 使用したバックエンドとフォールバック理由。
    pub backend: BackendInfo,
}

/// `TAGEDITOR_ORT_DEVICE` の値を方針へ変換する純粋関数。
///
/// 前後の空白を除き、大文字小文字を区別せず `cpu` なら [`DevicePolicy::CpuOnly`]。
/// 未設定・空・その他は [`DevicePolicy::Auto`]。
pub fn parse_device_policy(value: Option<&str>) -> DevicePolicy {
    match value {
        Some(v) if v.trim().eq_ignore_ascii_case("cpu") => DevicePolicy::CpuOnly,
        _ => DevicePolicy::Auto,
    }
}

/// 環境変数から Device_Policy を得る。
pub fn device_policy_from_env() -> DevicePolicy {
    parse_device_policy(std::env::var(DEVICE_ENV).ok().as_deref())
}

/// 方針から EP_Plan（優先順の候補列）を作る純粋関数。最後は常に CPU。
pub fn ep_plan(policy: DevicePolicy) -> Vec<EpKind> {
    match policy {
        #[cfg(windows)]
        DevicePolicy::Auto => vec![EpKind::DirectMl, EpKind::Cpu],
        #[cfg(not(windows))]
        DevicePolicy::Auto => vec![EpKind::Cpu],
        DevicePolicy::CpuOnly => vec![EpKind::Cpu],
    }
}

/// 候補を順に試し、最初に成功したもので `S` を得る。
///
/// 成功した候補より前の失敗理由を順序どおり [`BackendInfo::fallback_reasons`] に保持する。
/// すべて失敗した場合は全失敗理由を返す。実 ort に依存しないため単体・PBT で検証できる。
pub fn build_with_plan<S>(
    plan: &[EpKind],
    mut build: impl FnMut(EpKind) -> Result<S, String>,
) -> Result<(S, BackendInfo), Vec<String>> {
    let mut reasons: Vec<String> = Vec::new();
    for &kind in plan {
        match build(kind) {
            Ok(session) => {
                return Ok((
                    session,
                    BackendInfo {
                        backend: kind.backend(),
                        fallback_reasons: reasons,
                    },
                ));
            }
            Err(reason) => reasons.push(reason),
        }
    }
    Err(reasons)
}

/// Runtime_Library のパスを解決する純粋部分。
///
/// 1. `env_value`（`ORT_DYLIB_PATH` の値）: ファイルならそのまま、ディレクトリなら
///    OS ごとのファイル名を結合したパスが存在する場合に採用する。
/// 2. `exe_dir` に Runtime_Library があればそのパス。
///
/// いずれも採用できなければ `None`。
pub fn resolve_ort_dylib_path_from(
    env_value: Option<&str>,
    exe_dir: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(configured) = env_value {
        let configured = PathBuf::from(configured);
        let candidate = if configured.is_dir() {
            configured.join(ORT_DYLIB_FILENAME)
        } else {
            configured
        };
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    let candidate = exe_dir?.join(ORT_DYLIB_FILENAME);
    candidate.is_file().then_some(candidate)
}

/// ONNX Runtime 共有ライブラリのパスを解決する。
///
/// 探索順序は [`resolve_ort_dylib_path_from`] を参照（環境変数 `ORT_DYLIB_PATH` →
/// 実行ファイルと同じディレクトリ）。見つからなければ `None` を返し、呼び出し側は
/// `ort` 既定のシステム検索へ委ねる。
pub fn resolve_ort_dylib_path() -> Option<PathBuf> {
    let env_value = std::env::var("ORT_DYLIB_PATH").ok();
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    resolve_ort_dylib_path_from(env_value.as_deref(), exe_dir.as_deref())
}

/// `ort`（ONNX Runtime、`load-dynamic`）をプロセス内で一度だけ初期化する。
///
/// `ort` は共有ライブラリを動的ロードする（`load-dynamic` 機能）。ライブラリの
/// 場所を [`ort::init_from`] で明示的に教えずに `Session::builder()` を呼ぶと、
/// ランタイムが見つからない環境（CI 等）で `ort` 内部の Mutex が poison した
/// まま unwind 不能な panic を起こしプロセスが異常終了する（Linux: SIGABRT、
/// Windows: STATUS_STACK_BUFFER_OVERRUN として観測された）。
///
/// [`resolve_ort_dylib_path`] でライブラリが見つかった場合のみ `init_from` を
/// 呼ぶ。見つからない場合は明示初期化をスキップし、`ort` 既定のシステム検索に
/// 委ねる（従来の挙動を保つ）。`OnceLock` によりプロセス内で一度だけ実行され、
/// 複数スレッドからの同時呼び出しは初期化の完了後に続行する（`ort` の要件:
/// 他の `ort` API 使用前に一度だけ呼ぶ）。
pub fn ensure_ort_initialized() {
    static INIT: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    INIT.get_or_init(|| {
        if let Some(dylib_path) = resolve_ort_dylib_path() {
            if let Ok(builder) = ort::init_from(&dylib_path) {
                builder.commit();
            }
        }
    });
}

/// 候補共通の最終工程: ビルダーから `.onnx` を読み込んでセッションを確定する。
///
/// ビルダーの用意（EP 登録など）は候補ごとに異なり、確定処理だけを共有する。
/// 失敗は `prefix` を付けた理由文字列にする（`prefix` が空なら原因のみ）。
fn commit_session(
    builder: Result<ort::session::builder::SessionBuilder, String>,
    onnx_path: &Path,
    prefix: &str,
) -> Result<Session, String> {
    let mut builder = builder?;
    builder.commit_from_file(onnx_path).map_err(|e| {
        if prefix.is_empty() {
            e.to_string()
        } else {
            format!("{prefix}: {e}")
        }
    })
}

/// CPU のみのセッションを構築する候補。
fn build_cpu(onnx_path: &Path) -> Result<Session, String> {
    commit_session(Session::builder().map_err(|e| e.to_string()), onnx_path, "")
}

/// DirectML 候補のセッションを構築する（Windows 専用）。
///
/// DirectML EP はメモリパターン最適化と並列実行をサポートしないため、登録前に
/// 無効化する（`ort` は自動設定しない）。デバイスは DeviceFilter::Gpu と
/// HighPerformance で選び、アダプタ番号は指定しない（番号は環境ごとに意味が変わる）。
/// `error_on_failure()` により、DirectML 非対応の Runtime_Library などでの登録失敗を
/// 握りつぶさずエラーとして返す（CPU 継続で GPU 使用と誤認するのを防ぐ）。
#[cfg(windows)]
fn build_directml(onnx_path: &Path) -> Result<Session, String> {
    use ort::ep::{
        self,
        directml::{DeviceFilter, PerformancePreference},
        ExecutionProvider,
    };

    // 非対応の Runtime_Library では登録前に判定して失敗させる。
    // 非対応ビルドへ DirectML の登録を 2 回行うと STATUS_ACCESS_VIOLATION になる。
    if !ep::DirectML::default().is_available().unwrap_or(false) {
        return Err(
            "DirectML: DirectML is not supported in this build of ONNX Runtime".to_string(),
        );
    }
    let fmt = |e: &dyn std::fmt::Display| format!("DirectML: {e}");
    let builder = (|| {
        let builder = Session::builder().map_err(|e| fmt(&e))?;
        let builder = builder.with_memory_pattern(false).map_err(|e| fmt(&e))?;
        let builder = builder
            .with_parallel_execution(false)
            .map_err(|e| fmt(&e))?;
        builder
            .with_execution_providers([ep::DirectML::default()
                .with_device_filter(DeviceFilter::Gpu)
                .with_performance_preference(PerformancePreference::HighPerformance)
                .build()
                .error_on_failure()])
            .map_err(|e| fmt(&e))
    })();
    commit_session(builder, onnx_path, "DirectML")
}

/// 候補の種別に応じてセッションを構築する。
fn build_with_kind(kind: EpKind, onnx_path: &Path) -> Result<Session, String> {
    match kind {
        #[cfg(windows)]
        EpKind::DirectMl => build_directml(onnx_path),
        EpKind::Cpu => build_cpu(onnx_path),
    }
}

/// 候補列に従って構築し、全失敗は ModelLoad（パスと全理由）にする。
fn build_planned(onnx_path: &Path, plan: &[EpKind]) -> AppResult<OrtSession> {
    ensure_ort_initialized();
    match build_with_plan(plan, |kind| build_with_kind(kind, onnx_path)) {
        Ok((session, backend)) => Ok(OrtSession { session, backend }),
        Err(reasons) => Err(AppError::model_load(format!(
            "ONNX セッションを構築できません: {}",
            reasons.join(" / ")
        ))
        .with_path(onnx_path.to_string_lossy().into_owned())),
    }
}

/// `.onnx` ファイルから EP_Plan に従ってセッションを構築する。
///
/// 全候補が失敗したら、モデルのパスと全失敗理由を含む `ModelLoad` を返す。
/// 実 `ort::Session` の構築に到達するため、Runtime_Library を要する。
pub fn build_session(onnx_path: &Path, policy: DevicePolicy) -> AppResult<OrtSession> {
    build_planned(onnx_path, &ep_plan(policy))
}

/// CPU のみでセッションを構築する（GPU 実行失敗後の再構築用）。
pub fn build_cpu_session(onnx_path: &Path) -> AppResult<OrtSession> {
    build_planned(onnx_path, &[EpKind::Cpu])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_device_policy_examples() {
        assert_eq!(parse_device_policy(Some("cpu")), DevicePolicy::CpuOnly);
        assert_eq!(parse_device_policy(Some("CPU")), DevicePolicy::CpuOnly);
        assert_eq!(parse_device_policy(Some(" Cpu ")), DevicePolicy::CpuOnly);
        assert_eq!(parse_device_policy(Some("gpu")), DevicePolicy::Auto);
        assert_eq!(parse_device_policy(Some("")), DevicePolicy::Auto);
        assert_eq!(parse_device_policy(None), DevicePolicy::Auto);
    }

    // build_with_plan の選択・理由保持は tests/pbt_ort_runtime.rs（Property 1）で検証する。

    /// Windows の EP_Plan は [DirectMl, Cpu]（要件 2.1）。
    #[cfg(windows)]
    #[test]
    fn ep_plan_on_windows_is_directml_then_cpu() {
        assert_eq!(
            ep_plan(DevicePolicy::Auto),
            vec![EpKind::DirectMl, EpKind::Cpu]
        );
        assert_eq!(ep_plan(DevicePolicy::CpuOnly), vec![EpKind::Cpu]);
    }

    /// Windows 以外の EP_Plan は [Cpu] のみ（要件 2.2）。
    #[cfg(not(windows))]
    #[test]
    fn ep_plan_on_non_windows_is_cpu_only() {
        assert_eq!(ep_plan(DevicePolicy::Auto), vec![EpKind::Cpu]);
        assert_eq!(ep_plan(DevicePolicy::CpuOnly), vec![EpKind::Cpu]);
    }

    /// 環境変数の指定がファイルなら、そのファイルを採用する（要件 1.2）。
    #[test]
    fn resolve_env_file_is_used() {
        let env_dir = tempfile::tempdir().unwrap();
        let exe_dir = tempfile::tempdir().unwrap();
        let env_lib = env_dir.path().join(ORT_DYLIB_FILENAME);
        std::fs::write(&env_lib, b"x").unwrap();
        std::fs::write(exe_dir.path().join(ORT_DYLIB_FILENAME), b"x").unwrap();
        let got = resolve_ort_dylib_path_from(env_lib.to_str(), Some(exe_dir.path()));
        assert_eq!(got, Some(env_lib));
    }

    /// 環境変数の指定がディレクトリなら、ファイル名を結合して採用する（要件 1.2）。
    #[test]
    fn resolve_env_dir_joins_filename() {
        let env_dir = tempfile::tempdir().unwrap();
        let exe_dir = tempfile::tempdir().unwrap();
        let env_lib = env_dir.path().join(ORT_DYLIB_FILENAME);
        std::fs::write(&env_lib, b"x").unwrap();
        std::fs::write(exe_dir.path().join(ORT_DYLIB_FILENAME), b"x").unwrap();
        let got = resolve_ort_dylib_path_from(env_dir.path().to_str(), Some(exe_dir.path()));
        assert_eq!(got, Some(env_lib));
    }

    /// 環境変数の指定先が不在（またはライブラリのないディレクトリ）なら exe のフォルダへ（要件 1.3）。
    #[test]
    fn resolve_falls_back_to_exe_dir_when_env_missing() {
        let exe_dir = tempfile::tempdir().unwrap();
        let exe_lib = exe_dir.path().join(ORT_DYLIB_FILENAME);
        std::fs::write(&exe_lib, b"x").unwrap();
        let got = resolve_ort_dylib_path_from(Some("/no/such/path"), Some(exe_dir.path()));
        assert_eq!(got, Some(exe_lib.clone()));
        // ライブラリを含まない空ディレクトリを指す場合も同様。
        let empty = tempfile::tempdir().unwrap();
        let got = resolve_ort_dylib_path_from(empty.path().to_str(), Some(exe_dir.path()));
        assert_eq!(got, Some(exe_lib));
    }

    /// どこにも無ければ None（ort 既定の探索に委ねる。要件 1.6）。
    #[test]
    fn resolve_returns_none_when_nowhere() {
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(resolve_ort_dylib_path_from(None, Some(empty.path())), None);
        assert_eq!(resolve_ort_dylib_path_from(None, None), None);
    }

    /// model_service.rs に Runtime_Library 解決・初期化・セッション構築の定義が残っていない（要件 1.7）。
    #[test]
    fn model_service_has_no_ort_runtime_definitions() {
        let src = include_str!("model_service.rs");
        assert!(!src.contains("const ORT_DYLIB_FILENAME"));
        assert!(!src.contains("fn resolve_ort_dylib_path"));
        assert!(!src.contains("fn ensure_ort_initialized"));
        assert!(!src.contains("fn build_session"));
    }

    /// Cargo.toml の構造検査: directml は cfg(windows) の依存にだけあり、
    /// ort は全て `=2.0.0-rc.13` に固定されている（要件 2.10）。
    #[test]
    fn cargo_toml_directml_is_windows_only_and_ort_pinned() {
        let toml = include_str!("../../Cargo.toml");
        let marker = "[target.'cfg(windows)'.dependencies]";
        let (common, windows) = toml
            .split_once(marker)
            .expect("cfg(windows) の依存セクションがある");
        // コメント行を除いた依存行だけを見る。
        let code_lines = |s: &str| -> Vec<String> {
            s.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(str::to_string)
                .collect()
        };
        let common_lines = code_lines(common);
        let windows_section = windows.split("\n[").next().unwrap_or("");
        let windows_lines = code_lines(windows_section);

        assert!(
            common_lines.iter().all(|l| !l.contains("directml")),
            "共通の依存に directml を含めてはならない"
        );
        assert!(
            windows_lines
                .iter()
                .any(|l| l.starts_with("ort") && l.contains("\"directml\"")),
            "cfg(windows) の ort に directml がある"
        );
        // 全ての ort 依存が固定版であること（共通 + Windows）。
        let ort_lines: Vec<_> = common_lines
            .iter()
            .chain(windows_lines.iter())
            .filter(|l| l.starts_with("ort ") || l.starts_with("ort="))
            .collect();
        assert!(ort_lines.len() >= 2);
        assert!(ort_lines.iter().all(|l| l.contains("\"=2.0.0-rc.13\"")));
    }

    #[test]
    fn inference_device_labels() {
        let gpu = BackendInfo {
            backend: InferenceBackend::GpuDirectMl,
            fallback_reasons: vec![],
        };
        let cpu = BackendInfo {
            backend: InferenceBackend::Cpu,
            fallback_reasons: vec!["r".into()],
        };
        assert_eq!(InferenceDevice::from(&gpu).label, "GPU (DirectML)");
        let d = InferenceDevice::from(&cpu);
        assert_eq!(d.label, "CPU");
        assert_eq!(d.fallback_reasons, vec!["r".to_string()]);
    }
}
