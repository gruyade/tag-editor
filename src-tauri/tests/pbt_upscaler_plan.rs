// Feature: upscaler-model-management, Property 8: ダウンロード計画
//
// Validates: Requirements 4.1, 4.3, 4.4, 4.7
//
// 任意のカタログ・取得状態・Main / Secondary 指定・secondary_rate に対し、plan_downloads は
// {Main, 有効な Secondary} のうち「カタログに存在し・Downloadable・present == false」のものだけを、
// Main → Secondary の順で、id 重複なく返す。期待値はテスト側の参照実装で独立に計算する。

use proptest::prelude::*;
use tag_editor_core::models::{UpscalerKind, UpscalerPresence, UpscalerSource, UpscalerVariant};
use tag_editor_core::services::upscale_service::plan_downloads;

const POOL: [&str; 6] = ["a", "b", "c", "d", "e", "f"];

fn presence_entry(id: &str, builtin: bool, present: bool) -> UpscalerPresence {
    let kind = if builtin {
        UpscalerKind::Builtin
    } else {
        UpscalerKind::Downloadable {
            source: UpscalerSource {
                url: format!("https://example.invalid/{id}.pth"),
                file_name: format!("{id}.pth"),
                sha256: "0".repeat(64),
            },
        }
    };
    UpscalerPresence {
        variant: UpscalerVariant {
            id: id.to_owned(),
            display_name: id.to_owned(),
            scale: 4,
            kind,
        },
        present,
        check_error: None,
    }
}

/// id 一意のカタログ（種別・取得状態は任意、Builtin を高頻度で含む）。
fn catalog_strategy() -> impl Strategy<Value = Vec<UpscalerPresence>> {
    proptest::collection::vec((prop::bool::weighted(0.4), any::<bool>()), 0..=POOL.len()).prop_map(
        |flags| {
            flags
                .into_iter()
                .enumerate()
                .map(|(i, (builtin, present))| presence_entry(POOL[i], builtin, present))
                .collect()
        },
    )
}

/// 既知 id・未知 id・空文字を混ぜた id。
fn id_strategy() -> impl Strategy<Value = String> {
    prop_oneof![
        6 => proptest::sample::select(POOL.to_vec()).prop_map(str::to_owned),
        2 => Just("unknown".to_owned()),
        1 => Just(String::new()),
    ]
}

fn rate_strategy() -> impl Strategy<Value = f64> {
    prop_oneof![
        3 => Just(0.0_f64),
        5 => 0.01_f64..=1.0,
    ]
}

/// 参照実装。
fn expected_ids(
    catalog: &[UpscalerPresence],
    main: &str,
    secondary: Option<&str>,
    rate: f64,
) -> Vec<String> {
    let mut candidates = vec![main.to_owned()];
    if let Some(s) = secondary {
        if !s.is_empty() && rate > 0.0 {
            candidates.push(s.to_owned());
        }
    }
    let mut out: Vec<String> = Vec::new();
    for id in candidates {
        let needed = catalog.iter().any(|p| {
            p.variant.id == id
                && !p.present
                && matches!(p.variant.kind, UpscalerKind::Downloadable { .. })
        });
        if needed && !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    // Feature: upscaler-model-management, Property 8: ダウンロード計画
    #[test]
    fn plan_downloads_matches_reference(
        catalog in catalog_strategy(),
        main in id_strategy(),
        secondary in prop::option::of(id_strategy()),
        rate in rate_strategy(),
    ) {
        let plan = plan_downloads(&catalog, &main, secondary.as_deref(), rate);
        let got: Vec<String> = plan.iter().map(|v| v.id.clone()).collect();
        let want = expected_ids(&catalog, &main, secondary.as_deref(), rate);
        prop_assert_eq!(&got, &want);

        // 返された定義はカタログ上の定義そのもの。
        for v in &plan {
            let src = catalog.iter().find(|p| p.variant.id == v.id).unwrap();
            prop_assert_eq!(v, &src.variant);
        }
    }
}
