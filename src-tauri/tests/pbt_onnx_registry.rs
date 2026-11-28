//! `OnnxUpscaler` のロード回数と `CatalogUpscalerRegistry` の登録集合・準備状態のプロパティテスト。
//!
//! - Property 8: モデルのロード回数（Validates: Requirements 7.7, 7.8, 7.9, 7.10）
//! - Property 17: Registry の登録集合と準備状態（Validates: Requirements 10.1, 10.2, 10.3, 10.6）
//!
//! 実 ONNX Runtime は使わず、偽 `ModelSource` と恒等の `TileRunner` で検証する。

use proptest::prelude::*;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use image::{Rgba, RgbaImage};
use tag_editor_core::error::{AppError, AppResult};
use tag_editor_core::models::{
    InferenceBackend, UpscaleMode, UpscaleSettings, UpscalerKind, UpscalerReady, UpscalerSource,
    UpscalerVariant,
};
use tag_editor_core::services::onnx_upscaler::{
    CatalogUpscalerRegistry, InputKind, LoadedOnnx, ModelSource, OnnxUpscaler, TileOutput,
    TileRunner, WeightSignature,
};
use tag_editor_core::services::ort_runtime::BackendInfo;
use tag_editor_core::services::upscale_service::{Upscaler, UpscalerRegistry};
use tag_editor_core::services::upscaler_catalog::{
    upscaler_weight_path, validate_upscaler_catalog,
};

// ---------------------------------------------------------------------------
// Property 8
// ---------------------------------------------------------------------------

/// 入力をそのまま返す（倍率 1）の推論器。
struct IdentityRunner;

impl TileRunner for IdentityRunner {
    fn run(&mut self, input: &[f32], fh: u32, fw: u32) -> AppResult<TileOutput> {
        Ok(TileOutput {
            data: input.to_vec(),
            h: fh,
            w: fw,
        })
    }
}

/// ロード回数を数え、署名を外部から変えられる偽の供給元。
struct FakeSource {
    sig: Mutex<WeightSignature>,
    loads: AtomicUsize,
    load_fails: bool,
}

impl FakeSource {
    fn new(load_fails: bool) -> Self {
        Self {
            sig: Mutex::new(WeightSignature {
                len: 1,
                modified: None,
            }),
            loads: AtomicUsize::new(0),
            load_fails,
        }
    }

    /// 署名を変える（長さを単調増加させ、過去の署名と必ず異なる値にする）。
    fn bump_signature(&self) {
        self.sig.lock().unwrap().len += 1;
    }

    fn current(&self) -> WeightSignature {
        *self.sig.lock().unwrap()
    }
}

/// `Arc` 共有された偽供給元を `Box<dyn ModelSource>` として渡すための薄い包み。
struct SharedSource(Arc<FakeSource>);

impl ModelSource for SharedSource {
    fn signature(&self) -> std::io::Result<WeightSignature> {
        Ok(self.0.current())
    }

    fn load(&self, _cpu_only: bool) -> AppResult<LoadedOnnx> {
        self.0.loads.fetch_add(1, Ordering::SeqCst);
        if self.0.load_fails {
            return Err(AppError::model_load("模擬ロード失敗"));
        }
        Ok(LoadedOnnx {
            runner: Box::new(IdentityRunner),
            backend: BackendInfo {
                backend: InferenceBackend::Cpu,
                fallback_reasons: vec![],
            },
            input: InputKind::Dynamic,
        })
    }
}

/// 操作列の 1 要素。
#[derive(Debug, Clone, Copy)]
enum Op {
    Prepare,
    Upscale,
    ChangeSignature,
}

fn op_strategy() -> impl Strategy<Value = Op> {
    prop_oneof![
        Just(Op::Prepare),
        Just(Op::Upscale),
        Just(Op::ChangeSignature),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(150))]

    /// Feature: onnx-gpu-inference, Property 8: モデルのロード回数
    ///
    /// ロードの回数は「最初の使用 + 署名が変化した後の最初の使用」の回数に等しく、
    /// 署名が変わらない間は成功も失敗も再ロードされず、失敗時は同じエラーを返す。
    ///
    /// **Validates: Requirements 7.7, 7.8, 7.9, 7.10**
    #[test]
    fn prop_model_load_count(
        load_fails in any::<bool>(),
        ops in proptest::collection::vec(op_strategy(), 0..=30),
    ) {
        let source = Arc::new(FakeSource::new(load_fails));
        let up = OnnxUpscaler::new("fake", Box::new(SharedSource(source.clone())), 1);
        let image = RgbaImage::from_pixel(4, 4, Rgba([10, 20, 30, 255]));
        let settings = UpscaleSettings {
            mode: UpscaleMode::ScaleTo { target_w: 4, target_h: 4, crop_to_fit: false },
            secondary_rate: 0.0,
        };

        // モデル側の期待値: 最後にロードした署名と、期待ロード回数。
        let mut last_loaded: Option<WeightSignature> = None;
        let mut expected_loads = 0usize;
        let mut first_error: Option<AppError> = None;

        for op in ops {
            let used: Option<AppResult<()>> = match op {
                Op::ChangeSignature => {
                    source.bump_signature();
                    None
                }
                Op::Prepare => Some(up.prepare()),
                Op::Upscale => Some(up.upscale(&image, &settings).map(|out| {
                    assert_eq!(out.dimensions(), (4, 4));
                })),
            };
            let Some(result) = used else { continue };

            let cur = source.current();
            if last_loaded != Some(cur) {
                expected_loads += 1;
                last_loaded = Some(cur);
            }
            prop_assert_eq!(source.loads.load(Ordering::SeqCst), expected_loads);

            if load_fails {
                // 失敗は再ロードされず、常に同じエラーを返す。
                let e = result.expect_err("ロード失敗の供給元はエラーになる");
                match &first_error {
                    Some(first) => prop_assert_eq!(&e, first),
                    None => first_error = Some(e),
                }
            } else {
                prop_assert!(result.is_ok(), "{:?}", result);
            }
        }
        prop_assert_eq!(source.loads.load(Ordering::SeqCst), expected_loads);
    }
}

// ---------------------------------------------------------------------------
// Property 17
// ---------------------------------------------------------------------------

/// 重みファイルの状態。
#[derive(Debug, Clone)]
enum FileState {
    Absent,
    Empty,
    NonEmpty(usize),
    Dir,
}

impl FileState {
    fn expect_present(&self) -> bool {
        matches!(self, FileState::NonEmpty(_))
    }
}

fn file_state_strategy() -> impl Strategy<Value = FileState> {
    prop_oneof![
        Just(FileState::Absent),
        Just(FileState::Empty),
        (1usize..=64).prop_map(FileState::NonEmpty),
        Just(FileState::Dir),
    ]
}

fn apply_state(path: &Path, state: &FileState) {
    match state {
        FileState::Absent => {}
        FileState::Empty => {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"").unwrap();
        }
        FileState::NonEmpty(n) => {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, vec![0xABu8; *n]).unwrap();
        }
        FileState::Dir => std::fs::create_dir_all(path).unwrap(),
    }
}

/// 候補 1 件の生成器。id は小文字のみ（大文字小文字を区別しない FS での保存先衝突を避ける）。
fn candidate_strategy() -> impl Strategy<Value = UpscalerVariant> {
    let id = prop_oneof![
        prop::sample::select(vec!["a", "b", "none", "dup", "nearest", "lanczos"])
            .prop_map(String::from),
        "[a-z0-9_-]{1,8}",
    ];
    // 先頭は英数字（"." や ".." を避ける）。
    let file_name = "[a-z0-9][a-z0-9_.-]{0,9}";
    (id, file_name, 1u32..=4, any::<bool>()).prop_map(|(id, fname, scale, builtin)| {
        let kind = if builtin {
            UpscalerKind::Builtin
        } else {
            UpscalerKind::Downloadable {
                source: UpscalerSource {
                    url: "https://example.com/w".to_string(),
                    file_name: fname,
                    sha256: "0".repeat(64),
                },
            }
        };
        UpscalerVariant {
            display_name: format!("N-{id}"),
            id,
            scale,
            kind,
        }
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    /// Feature: onnx-gpu-inference, Property 17: Registry の登録集合と準備状態
    ///
    /// `list()` の名称集合はカタログの id 集合に等しく、未登録 id の `get` は `None`。
    /// `ready` は Builtin が `Ready`、Downloadable は重みの取得状態に応じて `Ready` / `NotReady`。
    ///
    /// **Validates: Requirements 10.1, 10.2, 10.3, 10.6**
    #[test]
    fn prop_registry_set_and_ready(
        candidates in proptest::collection::vec(candidate_strategy(), 0..=12),
        states in proptest::collection::vec(file_state_strategy(), 12),
    ) {
        let (catalog, _excluded) = validate_upscaler_catalog(candidates);
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();

        // Downloadable に状態を順に割り当て、期待される準備状態を決める。
        let mut expected_ready: Vec<bool> = Vec::new();
        let mut it = states.iter();
        for v in &catalog {
            match upscaler_weight_path(base, v) {
                None => expected_ready.push(true),
                Some(path) => {
                    let st = it.next().unwrap_or(&FileState::Absent);
                    apply_state(&path, st);
                    expected_ready.push(st.expect_present());
                }
            }
        }

        let registry = CatalogUpscalerRegistry::new(base, &catalog);

        // 名称集合はカタログ id 集合に等しい。
        let listed = registry.list();
        let names: BTreeSet<String> = listed.iter().map(|i| i.name.clone()).collect();
        let ids: BTreeSet<String> = catalog.iter().map(|v| v.id.clone()).collect();
        prop_assert_eq!(listed.len(), catalog.len());
        prop_assert_eq!(names, ids);

        // カタログに無い id は None（生成する id は小文字のみなので大文字は必ず未登録）。
        prop_assert!(registry.get("MISSING").is_none());

        // 準備状態。
        for (v, exp) in catalog.iter().zip(&expected_ready) {
            let engine = registry.get(&v.id);
            prop_assert!(engine.is_some(), "未登録: {}", v.id);
            let ready = engine.unwrap().ready();
            let info = listed.iter().find(|i| i.name == v.id).unwrap();
            prop_assert_eq!(&info.ready, &ready);
            match (&v.kind, *exp) {
                (UpscalerKind::Builtin, _) | (_, true) => {
                    prop_assert_eq!(ready, UpscalerReady::Ready, "id={}", v.id)
                }
                (_, false) => prop_assert!(
                    matches!(ready, UpscalerReady::NotReady { .. }),
                    "id={} ready={:?}", v.id, ready
                ),
            }
        }
    }
}
