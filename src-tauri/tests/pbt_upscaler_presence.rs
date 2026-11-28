// Feature: upscaler-model-management, Property 3: 取得状態の判定
//
// 本ファイルは upscaler_catalog::upscaler_catalog_presence に関する Correctness Property を検証する。
// 後続の Property 4 / 5 は同ファイルへ追記する。ジェネレータ・ヘルパは関数化してある。
//
// - Property 3（Validates: Requirements 2.3, 3.1, 3.2, 3.3, 3.4, 3.5）:
//     検証済みカタログと、各 Downloadable の重みファイル状態（不在 / サイズ0 / サイズ1以上 / ディレクトリ）
//     および Model_Dir の有無の任意の組み合わせに対し、
//       * カタログと同じ順序・同じ件数で状態を返す
//       * Builtin は常に Present
//       * Downloadable は「通常ファイルかつサイズ 1 バイト以上」のときに限り Present
//       * Model_Dir 不在なら全 Downloadable が NotPresent

use proptest::prelude::*;
use std::path::Path;
use tag_editor_core::models::{UpscalerKind, UpscalerVariant};
use tag_editor_core::services::upscaler_catalog::{
    builtin_upscaler_catalog, upscaler_catalog_presence, upscaler_weight_path,
};

/// 重みファイルの状態。
#[derive(Debug, Clone)]
enum FileState {
    /// 不在。
    Absent,
    /// サイズ 0 の通常ファイル。
    Empty,
    /// サイズ 1 以上の通常ファイル。
    NonEmpty(usize),
    /// ディレクトリ。
    Dir,
}

impl FileState {
    /// 「通常ファイルかつサイズ 1 バイト以上」か（期待される Present 判定）。
    fn expect_present(&self) -> bool {
        matches!(self, FileState::NonEmpty(_))
    }
}

/// 重みファイル状態の生成器。
fn file_state_strategy() -> impl Strategy<Value = FileState> {
    prop_oneof![
        Just(FileState::Absent),
        Just(FileState::Empty),
        (1usize..=64).prop_map(FileState::NonEmpty),
        Just(FileState::Dir),
    ]
}

/// カタログ件数以上の長さの状態列の生成器（先頭から Downloadable に順に割り当てる）。
fn states_strategy(len: usize) -> impl Strategy<Value = Vec<FileState>> {
    prop::collection::vec(file_state_strategy(), len)
}

/// 重みファイルを状態に応じて作成する。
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
        FileState::Dir => {
            std::fs::create_dir_all(path).unwrap();
        }
    }
}

/// Downloadable かを返す。
fn is_downloadable(v: &UpscalerVariant) -> bool {
    matches!(v.kind, UpscalerKind::Downloadable { .. })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    /// Feature: upscaler-model-management, Property 3: 取得状態の判定
    /// **Validates: Requirements 2.3, 3.1, 3.2, 3.3, 3.4, 3.5**
    #[test]
    fn prop_upscaler_catalog_presence(
        model_dir_exists in any::<bool>(),
        states in states_strategy(builtin_upscaler_catalog().len()),
    ) {
        let catalog = builtin_upscaler_catalog();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();

        // Downloadable に状態を順に割り当てる。Model_Dir 不在時は何も作成しない。
        let mut expected: Vec<bool> = Vec::with_capacity(catalog.len());
        let mut it = states.iter();
        for v in &catalog {
            if !is_downloadable(v) {
                expected.push(true);
                continue;
            }
            let st = it.next().unwrap_or(&FileState::Absent);
            if model_dir_exists {
                let path = upscaler_weight_path(base, v).unwrap();
                apply_state(&path, st);
                expected.push(st.expect_present());
            } else {
                expected.push(false);
            }
        }

        let result = upscaler_catalog_presence(base, &catalog);

        // 同件数・同順序。
        prop_assert_eq!(result.len(), catalog.len());
        for ((r, v), exp) in result.iter().zip(&catalog).zip(&expected) {
            prop_assert_eq!(&r.variant, v);
            prop_assert_eq!(r.present, *exp, "id={} kind={:?}", v.id, v.kind);
            if !is_downloadable(v) {
                prop_assert!(r.present, "Builtin は常に Present: {}", v.id);
            }
        }
    }
}

// Feature: upscaler-model-management, Property 4: IO エラーの分類
//
// - Property 4（Validates: Requirements 3.7）:
//     任意の std::io::ErrorKind（メッセージ有無とも）に対し classify_weight(Err(..)) は
//       * NotFound のとき NotPresent かつ check_error なし
//       * それ以外のとき NotPresent かつ check_error あり（Some）
//       * Present を返すことはない

use std::io::ErrorKind;
use tag_editor_core::services::upscaler_catalog::{classify_weight, WeightState};

/// stable な ErrorKind 一覧。
fn error_kinds() -> Vec<ErrorKind> {
    vec![
        ErrorKind::NotFound,
        ErrorKind::PermissionDenied,
        ErrorKind::ConnectionRefused,
        ErrorKind::ConnectionReset,
        ErrorKind::ConnectionAborted,
        ErrorKind::NotConnected,
        ErrorKind::AddrInUse,
        ErrorKind::AddrNotAvailable,
        ErrorKind::BrokenPipe,
        ErrorKind::AlreadyExists,
        ErrorKind::WouldBlock,
        ErrorKind::InvalidInput,
        ErrorKind::InvalidData,
        ErrorKind::TimedOut,
        ErrorKind::WriteZero,
        ErrorKind::Interrupted,
        ErrorKind::Unsupported,
        ErrorKind::UnexpectedEof,
        ErrorKind::OutOfMemory,
        ErrorKind::Other,
    ]
}

/// ErrorKind の生成器。
fn error_kind_strategy() -> impl Strategy<Value = ErrorKind> {
    prop::sample::select(error_kinds())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    /// Feature: upscaler-model-management, Property 4: IO エラーの分類
    /// **Validates: Requirements 3.7**
    #[test]
    fn prop_io_error_classification(
        kind in error_kind_strategy(),
        msg in proptest::option::of(".*"),
    ) {
        let err = match &msg {
            Some(m) => std::io::Error::new(kind, m.clone()),
            None => std::io::Error::from(kind),
        };
        let state = classify_weight(Err(err));
        prop_assert_ne!(&state, &WeightState::Present);
        match state {
            WeightState::NotPresent { check_error } => {
                if kind == ErrorKind::NotFound {
                    prop_assert!(check_error.is_none(), "NotFound は check_error なし: {:?}", check_error);
                } else {
                    prop_assert!(check_error.is_some(), "kind={:?} は check_error あり", kind);
                }
            }
            WeightState::Present => prop_assert!(false, "Present は返らない"),
        }
    }
}

// Feature: upscaler-model-management, Property 5: 重み保存先の一意性
//
// - Property 5（Validates: Requirements 3.6）:
//     検証済みカタログ（validate_upscaler_catalog 通過列 / builtin_upscaler_catalog()）に対し
//       * 各 Downloadable の重みパスは互いに異なる
//       * すべて resolve_model_dir(base_dir) 配下にある
//       * Tagger の variant_dir（builtin_catalog() 全件）配下に入らず、一致もしない
//       * Builtin の保存先は None

use std::collections::HashSet;
use tag_editor_core::models::UpscalerSource;
use tag_editor_core::services::model_service::{builtin_catalog, resolve_model_dir, variant_dir};
use tag_editor_core::services::upscaler_catalog::validate_upscaler_catalog;

/// 重み保存先の検査（Property 5 の本体）。
fn check_weight_paths(base: &Path, catalog: &[UpscalerVariant]) -> Result<(), TestCaseError> {
    let model_dir = resolve_model_dir(base);
    let tagger_dirs: Vec<_> = builtin_catalog()
        .iter()
        .map(|m| variant_dir(base, m))
        .collect();
    let mut seen = HashSet::new();
    for v in catalog {
        let path = upscaler_weight_path(base, v);
        match &v.kind {
            UpscalerKind::Builtin => prop_assert!(path.is_none(), "Builtin は None: {}", v.id),
            UpscalerKind::Downloadable { .. } => {
                let p = path.expect("Downloadable は Some");
                prop_assert!(seen.insert(p.clone()), "重複パス: {:?}", p);
                prop_assert!(p.starts_with(&model_dir), "Model_Dir 外: {:?}", p);
                for td in &tagger_dirs {
                    prop_assert!(p != *td, "Tagger と一致: {:?}", p);
                    prop_assert!(!p.starts_with(td), "Tagger 配下: {:?} in {:?}", p, td);
                }
            }
        }
    }
    Ok(())
}

/// 衝突しやすい id 候補（重複・Tagger の variant id を含む）。
fn id_strategy() -> impl Strategy<Value = String> {
    let tagger_ids: Vec<String> = builtin_catalog().into_iter().map(|m| m.id).collect();
    prop_oneof![
        prop::sample::select(vec!["a", "a-2", "b", "none", "dup", "dup-2"]).prop_map(String::from),
        prop::sample::select(tagger_ids),
        "[A-Za-z0-9_-]{1,8}",
    ]
}

/// 候補 1 件の生成器（同一 file_name を高頻度で含む）。
fn candidate_strategy() -> impl Strategy<Value = UpscalerVariant> {
    let file_name = prop_oneof![
        Just("w.pth".to_string()),
        Just("same.bin".to_string()),
        "[A-Za-z0-9_.-]{1,10}",
    ];
    (id_strategy(), file_name, 2u32..=4, any::<bool>()).prop_map(|(id, fname, scale, builtin)| {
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

    /// Feature: upscaler-model-management, Property 5: 重み保存先の一意性
    /// **Validates: Requirements 3.6**
    #[test]
    fn prop_weight_path_uniqueness(
        candidates in prop::collection::vec(candidate_strategy(), 0..=20),
        base in "[A-Za-z0-9_]{1,8}",
    ) {
        let base_dir = std::path::PathBuf::from(&base);
        let (registered, _excluded) = validate_upscaler_catalog(candidates);
        check_weight_paths(&base_dir, &registered)?;
        check_weight_paths(&base_dir, &builtin_upscaler_catalog())?;
    }
}
