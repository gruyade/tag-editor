// Feature: onnx-gpu-inference, Property 4: カタログの sha256 検証
//
// Downloadable_Upscaler の候補（他のフィールドは妥当）と任意の sha256 文字列に対し、
// validate_upscaler_catalog は sha256 が 64 桁の小文字 16 進数であるときに限り登録集合へ入れ、
// それ以外は除外集合へ入れる。登録集合と除外集合の和は入力全体に一致する。

use proptest::prelude::*;
use tag_editor_core::models::{UpscalerKind, UpscalerSource, UpscalerVariant};
use tag_editor_core::services::upscaler_catalog::validate_upscaler_catalog;

/// 期待される形式（64 桁の小文字 16 進数）か。テスト側の独立した判定。
fn is_lower_hex64(s: &str) -> bool {
    s.chars().count() == 64 && s.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
}

/// 他のフィールドが妥当な Downloadable 候補。
fn candidate(id: &str, sha256: String) -> UpscalerVariant {
    UpscalerVariant {
        id: id.to_string(),
        display_name: format!("Test {id}"),
        scale: 4,
        kind: UpscalerKind::Downloadable {
            source: UpscalerSource {
                url: format!("https://example.invalid/{id}.onnx"),
                file_name: format!("{id}.onnx"),
                sha256,
            },
        },
    }
}

/// sha256 文字列の生成器。妥当なもの・長さ違い・大文字・非 16 進・空・多バイト文字を混ぜる。
fn sha256_strategy() -> impl Strategy<Value = String> {
    prop_oneof![
        // 妥当（64 桁の小文字 16 進）
        3 => "[0-9a-f]{64}",
        // 長さが不正な小文字 16 進
        2 => "[0-9a-f]{0,63}",
        2 => "[0-9a-f]{65,80}",
        // 64 桁だが大文字を含む
        2 => "[0-9a-fA-F]{64}",
        // 64 桁だが 16 進以外を含む
        2 => "[0-9a-z]{64}",
        // 任意文字列（多バイト文字を含む）
        2 => ".{0,80}",
        1 => Just(String::new()),
        // 64 文字だがバイト長が 64 を超える（多バイト）
        1 => "[あ-ん]{64}",
    ]
}

/// 候補列（id は重複しない）と sha256 の組。
fn candidates_strategy() -> impl Strategy<Value = Vec<(String, String)>> {
    prop::collection::vec(sha256_strategy(), 1..=8).prop_map(|shas| {
        shas.into_iter()
            .enumerate()
            .map(|(i, s)| (format!("up{i}"), s))
            .collect()
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    // Feature: onnx-gpu-inference, Property 4: カタログの sha256 検証
    // **Validates: Requirements 5.7**
    #[test]
    fn prop_catalog_sha256_validation(entries in candidates_strategy()) {
        let candidates: Vec<UpscalerVariant> = entries
            .iter()
            .map(|(id, sha)| candidate(id, sha.clone()))
            .collect();
        let total = candidates.len();
        let expected_valid = entries.iter().filter(|(_, s)| is_lower_hex64(s)).count();

        let (registered, excluded) = validate_upscaler_catalog(candidates);

        // 登録集合と除外集合の和は入力全体に一致する。
        prop_assert_eq!(registered.len() + excluded.len(), total);
        prop_assert_eq!(registered.len(), expected_valid);

        // 登録されたものはすべて妥当な sha256、除外されたものはすべて不正な sha256。
        let sha_of = |v: &UpscalerVariant| match &v.kind {
            UpscalerKind::Downloadable { source } => source.sha256.clone(),
            UpscalerKind::Builtin => unreachable!("Downloadable のみ生成している"),
        };
        for v in &registered {
            prop_assert!(is_lower_hex64(&sha_of(v)), "不正な sha256 が登録された: {:?}", sha_of(v));
        }
        for v in &excluded {
            prop_assert!(!is_lower_hex64(&sha_of(v)), "妥当な sha256 が除外された: {:?}", sha_of(v));
        }

        // 入力の sha256 の多重集合が一致する（取りこぼし・重複なし）。
        let mut input: Vec<String> = entries.iter().map(|(_, s)| s.clone()).collect();
        let mut output: Vec<String> = registered.iter().chain(excluded.iter()).map(sha_of).collect();
        input.sort();
        output.sort();
        prop_assert_eq!(input, output);
    }
}
