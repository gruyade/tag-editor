// Feature: upscaler-model-management, Property 9: ダウンロード成功の結果（新規・上書き）
//
// 本ファイルは upscaler_download::download_upscaler_weight に関する Correctness Property を検証する。
// 後続の Property 10（失敗・キャンセルの原子性）/ Property 11（進捗の範囲）は同ファイルへ追記する。
// ジェネレータとヘルパは関数化してある。
//
// - Property 9（Validates: Requirements 5.6, 5.8）:
//     1 バイト以上のバイト列、任意のチャンク分割、重みが事前に不在または別内容で存在する
//     任意の事前状態に対し、download_upscaler_weight が成功すると
//       * 保存先ファイルの内容は取得したバイト列と一致する
//       * 取得状態は Present（upscaler_catalog_presence / classify_weight）
//       * 一時ファイル（<file_name>.download.tmp）は残らない

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use proptest::prelude::*;
use tag_editor_core::models::{UpscalerKind, UpscalerSource, UpscalerVariant};
use tag_editor_core::services::upscaler_catalog::{
    classify_weight, upscaler_catalog_presence, upscaler_weight_path, WeightMeta, WeightState,
};
use tag_editor_core::services::upscaler_download::test_support::{
    sha256_of_bytes, MockWeightFetcher,
};
use tag_editor_core::services::upscaler_download::{download_upscaler_weight, DownloadStats};

/// 一時ファイルの接尾辞（設計: `<file_name>.download.tmp`）。
const TMP_SUFFIX: &str = ".download.tmp";

/// テスト用の Downloadable variant。
fn test_variant(id: &str, file_name: &str) -> UpscalerVariant {
    UpscalerVariant {
        id: id.to_string(),
        display_name: format!("Test {id}"),
        scale: 4,
        kind: UpscalerKind::Downloadable {
            source: UpscalerSource {
                url: format!("https://example.invalid/{file_name}"),
                file_name: file_name.to_string(),
                sha256: "0".repeat(64),
            },
        },
    }
}

/// variant の生成器（id・保存名はファイルシステム安全な範囲）。
fn variant_strategy() -> impl Strategy<Value = UpscalerVariant> {
    ("[a-z][a-z0-9-]{0,11}", "[A-Za-z0-9_-]{1,12}")
        .prop_map(|(id, stem)| test_variant(&id, &format!("{stem}.pth")))
}

/// 1 バイト以上のバイト列の生成器。
fn payload_strategy() -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(any::<u8>(), 1..=2048)
}

/// バイト列を任意のチャンク列へ分割する（連結すると元のバイト列に戻る。空チャンクを含みうる）。
fn split_into_chunks(bytes: &[u8], cuts: &[usize]) -> Vec<Vec<u8>> {
    let mut points: Vec<usize> = cuts.iter().map(|c| c % (bytes.len() + 1)).collect();
    points.sort_unstable();
    let mut chunks = Vec::new();
    let mut prev = 0;
    for p in points {
        chunks.push(bytes[prev..p].to_vec());
        prev = p;
    }
    chunks.push(bytes[prev..].to_vec());
    chunks
}

/// (バイト列, チャンク列) の生成器。
fn payload_and_chunks_strategy() -> impl Strategy<Value = (Vec<u8>, Vec<Vec<u8>>)> {
    (
        payload_strategy(),
        prop::collection::vec(any::<usize>(), 0..=8),
    )
        .prop_map(|(bytes, cuts)| {
            let chunks = split_into_chunks(&bytes, &cuts);
            (bytes, chunks)
        })
}

/// 事前状態。
#[derive(Debug, Clone)]
enum PreState {
    /// 重みが存在しない（Model_Dir も無い）。
    Absent,
    /// 別内容の重みが存在する（1 バイト以上）。
    Existing(Vec<u8>),
    /// 保存先ディレクトリはあるが重みは無い。
    EmptyDir,
}

/// 事前状態の生成器。
fn pre_state_strategy() -> impl Strategy<Value = PreState> {
    prop_oneof![
        Just(PreState::Absent),
        Just(PreState::EmptyDir),
        prop::collection::vec(any::<u8>(), 1..=512).prop_map(PreState::Existing),
    ]
}

/// 事前状態を base_dir 上に作る。
fn setup_pre_state(base_dir: &Path, variant: &UpscalerVariant, pre: &PreState) {
    let dest = upscaler_weight_path(base_dir, variant).expect("downloadable has path");
    match pre {
        PreState::Absent => {}
        PreState::EmptyDir => {
            std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        }
        PreState::Existing(old) => {
            std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
            std::fs::write(&dest, old).unwrap();
        }
    }
}

/// 一時ファイルのパス。
fn tmp_path_of(dest: &Path) -> PathBuf {
    let name = dest.file_name().unwrap().to_string_lossy().into_owned();
    dest.with_file_name(format!("{name}{TMP_SUFFIX}"))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    // Feature: upscaler-model-management, Property 9: ダウンロード成功の結果（新規・上書き）
    // **Validates: Requirements 5.6, 5.8**
    #[test]
    fn prop_download_success_result(
        variant in variant_strategy(),
        (bytes, chunks) in payload_and_chunks_strategy(),
        pre in pre_state_strategy(),
    ) {
        // 取得内容に一致する SHA-256 をカタログへ設定する（取得時検証を通すため）。
        let mut variant = variant;
        if let UpscalerKind::Downloadable { source } = &mut variant.kind {
            source.sha256 = sha256_of_bytes(&bytes);
        }
        let tmp = tempfile::tempdir().unwrap();
        let base_dir = tmp.path();
        setup_pre_state(base_dir, &variant, &pre);

        let fetcher = MockWeightFetcher::new(chunks);
        let cancel = AtomicBool::new(false);
        let mut last: Option<DownloadStats> = None;
        let result = download_upscaler_weight(
            &fetcher,
            &variant,
            base_dir,
            &cancel,
            &mut |s| last = Some(s),
        );

        let dest = result.expect("download should succeed");
        prop_assert_eq!(Some(dest.clone()), upscaler_weight_path(base_dir, &variant));

        // 内容が取得したバイト列と一致する。
        prop_assert_eq!(std::fs::read(&dest).unwrap(), bytes.clone());

        // 取得状態は Present（カタログ判定・classify_weight の両方）。
        let presence = upscaler_catalog_presence(base_dir, std::slice::from_ref(&variant));
        prop_assert_eq!(presence.len(), 1);
        prop_assert!(presence[0].present);
        prop_assert!(presence[0].check_error.is_none());
        let meta = std::fs::metadata(&dest).map(|m| WeightMeta { is_file: m.is_file(), len: m.len() });
        prop_assert_eq!(classify_weight(meta), WeightState::Present);

        // 一時ファイルが残らない。
        prop_assert!(!tmp_path_of(&dest).exists());
        let names: Vec<String> = std::fs::read_dir(dest.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        prop_assert!(
            names.iter().all(|n| !n.ends_with(TMP_SUFFIX)),
            "leftover tmp: {:?}", names
        );

        // 最終進捗は取得バイト数と一致する。
        prop_assert_eq!(last.map(|s| s.bytes_done), Some(bytes.len() as u64));
    }
}

// ---------------------------------------------------------------------------
// Property 10: ダウンロード失敗・キャンセルの原子性
// ---------------------------------------------------------------------------

/// 失敗・中止の種別。
#[derive(Debug, Clone)]
enum Interruption {
    Other,
    Timeout,
    Cancel,
}

fn interruption_strategy() -> impl Strategy<Value = Interruption> {
    prop_oneof![
        Just(Interruption::Other),
        Just(Interruption::Timeout),
        Just(Interruption::Cancel),
    ]
}

/// (チャンク列, 失敗地点 k) の生成器。k は必ず chunks.len() 未満（発動を保証）。
fn chunks_and_fail_point_strategy() -> impl Strategy<Value = (Vec<Vec<u8>>, usize)> {
    payload_and_chunks_strategy().prop_flat_map(|(_, chunks)| {
        let n = chunks.len();
        (Just(chunks), 0..n)
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    // Feature: upscaler-model-management, Property 10: ダウンロード失敗・キャンセルの原子性
    // **Validates: Requirements 4.5, 5.5, 5.7, 5.9**
    #[test]
    fn prop_download_failure_cancel_atomicity(
        variant in variant_strategy(),
        (chunks, k) in chunks_and_fail_point_strategy(),
        interruption in interruption_strategy(),
        pre in pre_state_strategy(),
    ) {
        use tag_editor_core::services::upscaler_download::test_support::MockFailure;

        let tmp = tempfile::tempdir().unwrap();
        let base_dir = tmp.path();
        setup_pre_state(base_dir, &variant, &pre);
        let dest = upscaler_weight_path(base_dir, &variant).unwrap();

        let fetcher = MockWeightFetcher::new(chunks);
        let fetcher = match interruption {
            Interruption::Other => fetcher.with_failure_at(k, MockFailure::Other("boom".into())),
            Interruption::Timeout => fetcher.with_failure_at(k, MockFailure::Timeout),
            Interruption::Cancel => fetcher.with_cancel_at(k),
        };
        let cancel = AtomicBool::new(false);
        let result = download_upscaler_weight(&fetcher, &variant, base_dir, &cancel, &mut |_| {});
        prop_assert!(result.is_err(), "should fail or be cancelled");

        // 一時ファイルは残らない。
        prop_assert!(!tmp_path_of(&dest).exists());
        if let Some(parent) = dest.parent() {
            if parent.exists() {
                let names: Vec<String> = std::fs::read_dir(parent)
                    .unwrap()
                    .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .collect();
                prop_assert!(
                    names.iter().all(|n| !n.ends_with(TMP_SUFFIX)),
                    "leftover tmp: {:?}", names
                );
            }
        }

        match &pre {
            PreState::Existing(old) => {
                // 事前内容と完全に同一、かつ Present のまま。
                prop_assert_eq!(&std::fs::read(&dest).unwrap(), old);
                let meta = std::fs::metadata(&dest)
                    .map(|m| WeightMeta { is_file: m.is_file(), len: m.len() });
                prop_assert_eq!(classify_weight(meta), WeightState::Present);
                let presence = upscaler_catalog_presence(base_dir, std::slice::from_ref(&variant));
                prop_assert!(presence[0].present);
            }
            PreState::Absent | PreState::EmptyDir => {
                // 保存先は存在しない。
                prop_assert!(!dest.exists());
                let presence = upscaler_catalog_presence(base_dir, std::slice::from_ref(&variant));
                prop_assert!(!presence[0].present);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Property 11: 進捗の範囲
// ---------------------------------------------------------------------------

/// 進捗率（%）を計算する。総量が不明（None）または 0 のときは None。
///
/// 出典: adapters.rs の spawn_upscaler_download_core（タスク 6.3 で実装）と同じ式
/// `min(100, bytes_done * 100 / bytes_total)`。download_upscaler_weight 自体は percent を
/// 計算せず DownloadStats を渡すだけなので、テスト側で計算して範囲を検証する。
fn progress_percent(stats: &DownloadStats) -> Option<u64> {
    match stats.bytes_total {
        Some(total) if total > 0 => Some(std::cmp::min(100, stats.bytes_done * 100 / total)),
        _ => None,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    // Feature: upscaler-model-management, Property 11: 進捗の範囲
    // **Validates: Requirements 5.4**
    #[test]
    fn prop_progress_range(
        variant in variant_strategy(),
        (bytes, chunks) in payload_and_chunks_strategy(),
        total_known in any::<bool>(),
    ) {
        let mut variant = variant;
        if let UpscalerKind::Downloadable { source } = &mut variant.kind {
            source.sha256 = sha256_of_bytes(&bytes);
        }
        let tmp = tempfile::tempdir().unwrap();
        let base_dir = tmp.path();

        let fetcher = MockWeightFetcher::new(chunks);
        let fetcher = if total_known { fetcher } else { fetcher.with_total(None) };
        let cancel = AtomicBool::new(false);
        let mut notified: Vec<DownloadStats> = Vec::new();
        let result = download_upscaler_weight(
            &fetcher,
            &variant,
            base_dir,
            &cancel,
            &mut |s| notified.push(s),
        );
        prop_assert!(result.is_ok(), "download should succeed");

        // 間引きがあっても、成功時は最終通知が必ず存在する。
        prop_assert!(!notified.is_empty());

        // 1 回の試行内で bytes_done は単調非減少。
        for w in notified.windows(2) {
            prop_assert!(w[0].bytes_done <= w[1].bytes_done, "not monotonic: {:?}", w);
        }

        // percent は常に 0 以上 100 以下（総量不明なら None）。
        for s in &notified {
            match progress_percent(s) {
                Some(p) => {
                    prop_assert!(total_known);
                    prop_assert!(p <= 100, "percent out of range: {}", p);
                }
                None => prop_assert!(!total_known),
            }
            prop_assert_eq!(s.bytes_total.is_some(), total_known);
        }

        // 最終通知は総バイト数と一致し、総量既知なら percent 100。
        let last = notified.last().unwrap();
        prop_assert_eq!(last.bytes_done, bytes.len() as u64);
        if total_known {
            prop_assert_eq!(last.bytes_total, Some(bytes.len() as u64));
            prop_assert_eq!(progress_percent(last), Some(100));
        } else {
            prop_assert_eq!(last.bytes_total, None);
            prop_assert_eq!(progress_percent(last), None);
        }
    }
}
