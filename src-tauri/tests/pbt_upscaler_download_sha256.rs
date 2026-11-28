// Feature: onnx-gpu-inference, Property 5: SHA-256 検証付きの取得
//
// 取得内容（バイト列）と期待値、取得先に既存の確定済みファイルがあるかどうかに対し、
// download_upscaler_weight は取得内容の SHA-256 が期待値と等しいときに限り成功し、
// 確定名のファイルの内容が取得内容と一致する。
// 等しくないときは Download エラーを返し、メッセージに期待値と実際の値の先頭 12 桁を含み、
// 一時ファイルが残らず、既存の確定済みファイルは内容を含めて変化しない。

use std::path::Path;
use std::sync::atomic::AtomicBool;

use proptest::prelude::*;
use tag_editor_core::error::AppErrorKind;
use tag_editor_core::models::{UpscalerKind, UpscalerSource, UpscalerVariant};
use tag_editor_core::services::upscaler_catalog::upscaler_weight_path;
use tag_editor_core::services::upscaler_download::download_upscaler_weight;
use tag_editor_core::services::upscaler_download::test_support::{
    sha256_of_bytes, MockWeightFetcher,
};

/// 一時ファイルの接尾辞（設計: `<file_name>.download.tmp`）。
const TMP_SUFFIX: &str = ".download.tmp";

/// 期待値を指定した Downloadable variant。
fn variant_with(sha256: String) -> UpscalerVariant {
    UpscalerVariant {
        id: "test-up".to_string(),
        display_name: "Test".to_string(),
        scale: 4,
        kind: UpscalerKind::Downloadable {
            source: UpscalerSource {
                url: "https://example.invalid/model.onnx".to_string(),
                file_name: "model.onnx".to_string(),
                sha256,
            },
        },
    }
}

/// 期待値の種別。
#[derive(Debug, Clone)]
enum Expect {
    /// 取得内容と一致する。
    Match,
    /// 取得内容と異なる（妥当な形式の小文字 16 進 64 桁）。
    Mismatch(String),
}

/// バイト列をチャンクへ分割する（連結で元に戻る）。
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

fn tmp_leftovers(dir: &Path) -> Vec<String> {
    if !dir.exists() {
        return Vec::new();
    }
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(TMP_SUFFIX))
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    // Feature: onnx-gpu-inference, Property 5: SHA-256 検証付きの取得
    // **Validates: Requirements 6.1, 6.2, 6.3, 6.4**
    #[test]
    fn prop_download_sha256_verification(
        bytes in prop::collection::vec(any::<u8>(), 1..=2048),
        cuts in prop::collection::vec(any::<usize>(), 0..=8),
        other_hex in "[0-9a-f]{64}",
        use_match in any::<bool>(),
        existing in prop::option::of(prop::collection::vec(any::<u8>(), 1..=512)),
    ) {
        let actual = sha256_of_bytes(&bytes);
        // 不一致の期待値は実際の値と必ず異なるものにする。
        let expect = if use_match || other_hex == actual {
            Expect::Match
        } else {
            Expect::Mismatch(other_hex)
        };
        let expected_hex = match &expect {
            Expect::Match => actual.clone(),
            Expect::Mismatch(h) => h.clone(),
        };
        let variant = variant_with(expected_hex.clone());

        let tmp = tempfile::tempdir().unwrap();
        let base_dir = tmp.path();
        let dest = upscaler_weight_path(base_dir, &variant).unwrap();
        if let Some(old) = &existing {
            std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
            std::fs::write(&dest, old).unwrap();
        }

        let fetcher = MockWeightFetcher::new(split_into_chunks(&bytes, &cuts));
        let cancel = AtomicBool::new(false);
        let result = download_upscaler_weight(&fetcher, &variant, base_dir, &cancel, &mut |_| {});

        match expect {
            Expect::Match => {
                let path = result.expect("SHA-256 一致なら成功する");
                prop_assert_eq!(path, dest.clone());
                prop_assert_eq!(std::fs::read(&dest).unwrap(), bytes.clone());
            }
            Expect::Mismatch(_) => {
                let err = result.expect_err("SHA-256 不一致なら失敗する");
                prop_assert_eq!(err.kind, AppErrorKind::Download);
                // 期待値と実際の値の先頭 12 桁を含む。
                prop_assert!(err.message.contains(&expected_hex[..12]), "msg: {}", err.message);
                prop_assert!(err.message.contains(&actual[..12]), "msg: {}", err.message);
                // 不一致は再試行しない（取得は 1 回）。
                prop_assert_eq!(fetcher.call_count(), 1);
                // 既存ファイルは内容を含めて不変、なければ確定名は作られない。
                match &existing {
                    Some(old) => prop_assert_eq!(&std::fs::read(&dest).unwrap(), old),
                    None => prop_assert!(!dest.exists()),
                }
            }
        }

        // いずれの場合も一時ファイルは残らない。
        prop_assert!(tmp_leftovers(dest.parent().unwrap()).is_empty());
    }
}
