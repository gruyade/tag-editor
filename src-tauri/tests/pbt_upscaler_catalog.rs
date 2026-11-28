// Feature: upscaler-model-management, Property 1: カタログ検証の健全性
//
// 本ファイルは upscaler_catalog::validate_upscaler_catalog に関する Correctness Property を検証する。
// 後続の Property 2（識別子の一意化と分割）は同ファイルへ追記する。ジェネレータは関数化してある。
//
// - Property 1（Validates: Requirements 1.4, 1.5, 1.6, 1.11）:
//     空・空白のみの id / 表示名、範囲外の倍率、非 https の URL、パス区切りを含む保存名を
//     含む任意の候補列について、登録集合の全要素は
//       * id と表示名が trim 後に非空
//       * 倍率が 1（id == "none" のみ）または 2 以上 4 以下の整数
//       * Downloadable は https の URL と、区切り文字（/ \）を含まない非空の保存名を持つ

use proptest::prelude::*;
use tag_editor_core::models::{UpscalerKind, UpscalerSource, UpscalerVariant};
use tag_editor_core::services::upscaler_catalog::validate_upscaler_catalog;

/// id の生成器。空文字・空白のみ・予約 id "none" を含める。
fn id_strategy() -> impl Strategy<Value = String> {
    prop_oneof![
        Just(String::new()),
        Just("   ".to_string()),
        Just("none".to_string()),
        "[a-z0-9_-]{1,8}",
    ]
}

/// 表示名の生成器。空文字・空白のみを含める。
fn display_name_strategy() -> impl Strategy<Value = String> {
    prop_oneof![
        Just(String::new()),
        Just("  \t ".to_string()),
        "[A-Za-z0-9 +_-]{1,16}",
    ]
}

/// 倍率の生成器。範囲外（0, 5 以上）と境界（1, 2, 4）を含める。
fn scale_strategy() -> impl Strategy<Value = u32> {
    prop_oneof![Just(0u32), Just(1u32), 2u32..=4, 5u32..=64, Just(u32::MAX)]
}

/// URL の生成器。https / http / その他スキーム / 空を含める。
fn url_strategy() -> impl Strategy<Value = String> {
    prop_oneof![
        "https://[a-z0-9./_-]{1,24}",
        "http://[a-z0-9./_-]{1,24}",
        "(ftp|file|HTTPS)://[a-z0-9./_-]{1,12}",
        Just(String::new()),
    ]
}

/// 保存名の生成器。空・空白・パス区切り含有・"." / ".." を含める。
fn file_name_strategy() -> impl Strategy<Value = String> {
    prop_oneof![
        Just(String::new()),
        Just("  ".to_string()),
        Just(".".to_string()),
        Just("..".to_string()),
        "[a-z0-9_.-]{1,16}",
        "[a-z0-9_.-]{1,6}[/\\\\][a-z0-9_.-]{0,6}",
    ]
}

/// SHA-256 の生成器。正しい形式（64 桁の小文字 16 進）と不正な形式を含める。
fn sha256_strategy() -> impl Strategy<Value = String> {
    prop_oneof![
        3 => "[0-9a-f]{64}",
        1 => Just(String::new()),
        1 => "[0-9a-f]{1,63}",
        1 => "[0-9a-f]{65}",
        1 => "[0-9A-F]{64}",
        1 => "[g-z]{64}",
    ]
}

/// 種別の生成器。
fn kind_strategy() -> impl Strategy<Value = UpscalerKind> {
    prop_oneof![
        Just(UpscalerKind::Builtin),
        (url_strategy(), file_name_strategy(), sha256_strategy()).prop_map(
            |(url, file_name, sha256)| {
                UpscalerKind::Downloadable {
                    source: UpscalerSource {
                        url,
                        file_name,
                        sha256,
                    },
                }
            }
        ),
    ]
}

/// アップスケーラー候補 1 件の生成器。
fn variant_strategy() -> impl Strategy<Value = UpscalerVariant> {
    (
        id_strategy(),
        display_name_strategy(),
        scale_strategy(),
        kind_strategy(),
    )
        .prop_map(|(id, display_name, scale, kind)| UpscalerVariant {
            id,
            display_name,
            scale,
            kind,
        })
}

/// 候補列の生成器。
fn candidates_strategy() -> impl Strategy<Value = Vec<UpscalerVariant>> {
    prop::collection::vec(variant_strategy(), 0..24)
}

/// 重複 id の一意化接尾辞（"-2", "-3", ...）を除いた元の id を返す。
fn base_id(id: &str) -> &str {
    if let Some((head, tail)) = id.rsplit_once('-') {
        if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) {
            return head;
        }
    }
    id
}

/// Property 2 用: 重複 id を高頻度で生成する候補の生成器。
/// id は 3 種 + 空白のみ。接尾辞形式（"a-2" 等）は含めない（一意化結果との衝突を避ける）。
/// 有効（Builtin・倍率 2..=4・表示名非空・id 非空）と無効（倍率 0 / 空表示名 / 空 id）を混在。
fn dup_candidates_strategy() -> impl Strategy<Value = Vec<UpscalerVariant>> {
    let id = prop_oneof![
        Just("a".to_string()),
        Just("b".to_string()),
        Just("c".to_string()),
        Just("  ".to_string()),
    ];
    let name = prop_oneof![4 => Just("N".to_string()), 1 => Just(" ".to_string())];
    let scale = prop_oneof![4 => 2u32..=4, 1 => Just(0u32)];
    let variant = (id, name, scale).prop_map(|(id, display_name, scale)| UpscalerVariant {
        id,
        display_name,
        scale,
        kind: UpscalerKind::Builtin,
    });
    prop::collection::vec(variant, 0..24)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    /// Feature: upscaler-model-management, Property 2: 識別子の一意化と分割
    /// **Validates: Requirements 1.9, 1.10**
    #[test]
    fn prop_validate_upscaler_catalog_unique_ids_and_partition(
        candidates in dup_candidates_strategy()
    ) {
        let total = candidates.len();
        // 生成規則上の有効な候補（登録されるはずのもの）を入力順に抽出。
        let valid: Vec<UpscalerVariant> = candidates
            .iter()
            .filter(|v| {
                !v.id.trim().is_empty()
                    && !v.display_name.trim().is_empty()
                    && (2..=4).contains(&v.scale)
            })
            .cloned()
            .collect();

        let (registered, excluded) = validate_upscaler_catalog(candidates);

        // 1.9: 登録集合内の id は互いに異なる。
        let ids: std::collections::HashSet<&str> =
            registered.iter().map(|v| v.id.as_str()).collect();
        prop_assert_eq!(ids.len(), registered.len(), "id 重複: {:?}", registered);

        // 分割: 登録 + 除外 == 入力件数。
        prop_assert_eq!(registered.len() + excluded.len(), total);
        prop_assert_eq!(registered.len(), valid.len());

        // 1.10: 有効候補のうち各 id の最初の出現は接尾辞なしで登録される（順序保持）。
        let mut seen = std::collections::HashSet::new();
        for (orig, reg) in valid.iter().zip(registered.iter()) {
            if seen.insert(orig.id.clone()) {
                prop_assert_eq!(&reg.id, &orig.id, "最初の出現の id が変化");
            } else {
                prop_assert_ne!(&reg.id, &orig.id, "重複 id が未変更");
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    /// Feature: upscaler-model-management, Property 1: カタログ検証の健全性
    /// **Validates: Requirements 1.4, 1.5, 1.6, 1.11**
    #[test]
    fn prop_validate_upscaler_catalog_soundness(candidates in candidates_strategy()) {
        let (registered, _excluded) = validate_upscaler_catalog(candidates);

        for v in &registered {
            // 1.4: id・表示名は trim 後に非空。
            prop_assert!(!v.id.trim().is_empty(), "空の id: {:?}", v);
            prop_assert!(!v.display_name.trim().is_empty(), "空の表示名: {:?}", v);

            // 1.6: 倍率は 1（none のみ）または 2..=4。
            // 一意化で "none" が "none-2" 等になった場合も元 id で判定する。
            if v.scale == 1 {
                prop_assert_eq!(base_id(&v.id), "none", "none 以外の倍率 1: {:?}", v);
            } else {
                prop_assert!((2..=4).contains(&v.scale), "範囲外の倍率: {:?}", v);
            }

            // 1.5 / 1.11: Downloadable は https の URL と区切り無しの非空保存名。
            if let UpscalerKind::Downloadable { source } = &v.kind {
                prop_assert!(source.url.starts_with("https://"), "非 https の URL: {:?}", v);
                prop_assert!(!source.file_name.trim().is_empty(), "空の保存名: {:?}", v);
                prop_assert!(
                    source.sha256.len() == 64
                        && source.sha256.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
                    "不正な sha256: {:?}",
                    v
                );
                prop_assert!(
                    !source.file_name.contains(['/', '\\']),
                    "区切りを含む保存名: {:?}",
                    v
                );
            }
        }
    }
}
