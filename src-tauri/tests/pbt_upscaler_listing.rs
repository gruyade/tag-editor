// Feature: upscaler-model-management, Property 7: 未取得でも選択は拒否されない
//
// Validates: Requirements 2.4
//
// 対象: `tag_editor_core::services::upscale_service::preflight`。
//
// プロパティ本文:
//   取得状態（tempdir の Model_Dir 配下に各 Downloadable の重みが有り/無し）の
//   任意の組み合わせと、カタログ（`builtin_upscaler_catalog()`）に存在する id を
//   Main（および rate > 0 の場合は Secondary）に指定した任意の有効な要求に対し、
//   preflight は未取得や変換エンジン未登録を理由に拒否しない（Ok を返す）。
//   カタログに存在しない id（Main、または rate > 0 の Secondary）は
//   ModelLoad で拒否される。
//
// ジェネレータ制約:
//   - preflight は取得状態を参照しないが、状態が結果に影響しないことを示すため
//     重みファイルの有無を実際に配置する。
//   - Secondary_Rate は 0.00〜1.00 の 0.05 刻み。rate > 0 のとき Secondary は必須。
//   - Scale_By は 1.00〜8.00 の 0.05 刻みの有効値。Source/Output は別 tempdir。
//
// 後続の Property 6 が同ファイルへ追記できるよう、生成器・補助は関数化している。

use std::fs;
use std::path::Path;

use proptest::prelude::*;
use tag_editor_core::error::AppErrorKind;
use tag_editor_core::models::{
    SourceSelection, UpscaleMode, UpscaleRequest, UpscalerKind, UpscalerVariant,
};
use tag_editor_core::services::upscale_service::preflight;
use tag_editor_core::services::upscaler_catalog::{builtin_upscaler_catalog, upscaler_weight_path};
use tempfile::tempdir;

// --- 補助 ---

/// Downloadable の重みを、presence の真偽列（循環参照）に従って Model_Dir 配下へ配置する。
fn place_weights(base_dir: &Path, catalog: &[UpscalerVariant], present: &[bool]) {
    let downloadables = catalog
        .iter()
        .filter(|v| matches!(v.kind, UpscalerKind::Downloadable { .. }));
    for (i, v) in downloadables.enumerate() {
        if !present[i % present.len()] {
            continue;
        }
        let path = upscaler_weight_path(base_dir, v).expect("Downloadable は保存先を持つ");
        fs::create_dir_all(path.parent().expect("親ディレクトリ")).expect("重みディレクトリ作成");
        fs::write(&path, b"weights").expect("重みファイル作成");
    }
}

/// 有効な InputFolder 要求を組み立てる。
fn build_request(
    source: &Path,
    output: &Path,
    scale: f64,
    main: String,
    secondary: Option<String>,
    rate: f64,
) -> UpscaleRequest {
    UpscaleRequest {
        source: SourceSelection::InputFolder {
            folder: source.to_string_lossy().into_owned(),
        },
        output_folder: output.to_string_lossy().into_owned(),
        mode: UpscaleMode::ScaleBy {
            scale,
            max_side_length: 0,
        },
        main_upscaler: main,
        secondary_upscaler: secondary,
        secondary_rate: rate,
    }
}

// --- 生成器 ---

/// 取得状態の組み合わせ（Downloadable ごとの有無。循環で割り当てる）。
fn presence_strategy() -> impl Strategy<Value = Vec<bool>> {
    prop::collection::vec(any::<bool>(), 1..=10)
}

/// カタログ内の id インデックス（生成時にカタログ長で剰余を取る）。
fn catalog_index_strategy() -> impl Strategy<Value = usize> {
    0usize..1000
}

/// Secondary_Rate: 0.00〜1.00 の 0.05 刻み。
fn rate_strategy() -> impl Strategy<Value = f64> {
    (0u32..=20).prop_map(|k| f64::from(k) * 0.05)
}

/// Scale_By の倍率: 1.00〜8.00 の 0.05 刻み。
fn scale_strategy() -> impl Strategy<Value = f64> {
    (0u32..=140).prop_map(|k| 1.0 + f64::from(k) * 0.05)
}

/// カタログに存在しない id。
fn unknown_id_strategy() -> impl Strategy<Value = String> {
    "[a-z0-9]{1,12}".prop_map(|s| format!("unknown-{s}"))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    // Feature: upscaler-model-management, Property 7: 未取得でも選択は拒否されない
    /// カタログ内 id の選択は取得状態に関わらず受理され、カタログ外 id は ModelLoad で拒否される。
    #[test]
    fn selection_not_rejected_when_not_downloaded(
        present in presence_strategy(),
        main_idx in catalog_index_strategy(),
        secondary_idx in catalog_index_strategy(),
        rate in rate_strategy(),
        scale in scale_strategy(),
        unknown in unknown_id_strategy(),
    ) {
        let catalog = builtin_upscaler_catalog();
        let model_dir = tempdir().expect("model 一時ディレクトリ");
        let source_dir = tempdir().expect("source 一時ディレクトリ");
        let output_dir = tempdir().expect("output 一時ディレクトリ");
        place_weights(model_dir.path(), &catalog, &present);
        fs::write(source_dir.path().join("a.png"), b"x").expect("入力画像作成");

        let main_id = catalog[main_idx % catalog.len()].id.clone();
        let secondary_id = catalog[secondary_idx % catalog.len()].id.clone();
        // rate > 0 のときのみ Secondary を指定する（必須条件）。
        let secondary = (rate > 0.0).then(|| secondary_id.clone());

        // (1) カタログ内 id は受理される。
        let ok_request = build_request(
            source_dir.path(), output_dir.path(), scale, main_id.clone(), secondary.clone(), rate,
        );
        let result = preflight(&catalog, &ok_request);
        prop_assert!(
            result.is_ok(),
            "カタログ内 id が拒否された: main={}, secondary={:?}, rate={}, err={:?}",
            main_id, secondary, rate, result.err()
        );

        // (2) カタログ外の Main は ModelLoad で拒否される。
        let bad_main = build_request(
            source_dir.path(), output_dir.path(), scale, unknown.clone(), secondary.clone(), rate,
        );
        let err = preflight(&catalog, &bad_main).expect_err("未知の Main は拒否されるはず");
        prop_assert_eq!(err.kind, AppErrorKind::ModelLoad);

        // (3) rate > 0 のときカタログ外の Secondary は ModelLoad で拒否される。
        if rate > 0.0 {
            let bad_secondary = build_request(
                source_dir.path(), output_dir.path(), scale, main_id, Some(unknown), rate,
            );
            let err = preflight(&catalog, &bad_secondary)
                .expect_err("未知の Secondary は拒否されるはず");
            prop_assert_eq!(err.kind, AppErrorKind::ModelLoad);
        }
    }
}

// ---------------------------------------------------------------------------
// Property 6: 一覧の完全性と選択順
//
// Validates: Requirements 2.1, 7.2
//
// 対象: `tag_editor_core::commands::adapters::list_upscalers_core`。
//
// プロパティ本文:
//   任意の取得状態（Downloadable ごとの重みの有無）と変換エンジン登録状況
//   （カタログ id ごとの登録有無）に対し、
//   - entries はカタログ全件を定義順で含む（件数・id・表示名・倍率が一致）。
//   - selection_order は全 id の順列で、表示名の自然順（同順位は id）に並ぶ。
//   - 取得状態や変換エンジン登録状況を変えても entries の id 並びと
//     selection_order は変わらない。
// ---------------------------------------------------------------------------

use std::collections::HashSet;

use tag_editor_core::commands::adapters::list_upscalers_core;
use tag_editor_core::logic::natural_order::natural_cmp;
use tag_editor_core::models::{UpscaleSettings, UpscalerInfo, UpscalerReady};
use tag_editor_core::services::upscale_service::{Upscaler, UpscalerRegistry};

/// 変換は行わない最小の Upscaler（登録有無の表現にだけ使う）。
struct StubUpscaler {
    name: String,
}

impl Upscaler for StubUpscaler {
    fn name(&self) -> &str {
        &self.name
    }

    fn ready(&self) -> UpscalerReady {
        UpscalerReady::Ready
    }

    fn upscale(
        &self,
        image: &image::RgbaImage,
        _settings: &UpscaleSettings,
    ) -> tag_editor_core::error::AppResult<image::RgbaImage> {
        Ok(image.clone())
    }
}

/// 指定 id だけを登録した Registry。
struct StubRegistry {
    upscalers: Vec<StubUpscaler>,
}

impl StubRegistry {
    /// カタログ id のうち、真偽列（循環参照）が true のものを登録する。
    fn from_flags(catalog: &[UpscalerVariant], flags: &[bool]) -> Self {
        let upscalers = catalog
            .iter()
            .enumerate()
            .filter(|(i, _)| flags[i % flags.len()])
            .map(|(_, v)| StubUpscaler { name: v.id.clone() })
            .collect();
        Self { upscalers }
    }
}

impl UpscalerRegistry for StubRegistry {
    fn list(&self) -> Vec<UpscalerInfo> {
        self.upscalers
            .iter()
            .map(|u| UpscalerInfo {
                name: u.name.clone(),
                ready: u.ready(),
            })
            .collect()
    }

    fn get(&self, name: &str) -> Option<&dyn Upscaler> {
        self.upscalers
            .iter()
            .find(|u| u.name == name)
            .map(|u| u as &dyn Upscaler)
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    // Feature: upscaler-model-management, Property 6: 一覧の完全性と選択順
    /// entries は定義順で全件、selection_order は表示名自然順の順列で、状態に依存しない。
    #[test]
    fn listing_is_complete_and_selection_order_is_stable(
        present_a in presence_strategy(),
        present_b in presence_strategy(),
        engines_a in presence_strategy(),
        engines_b in presence_strategy(),
    ) {
        let catalog = builtin_upscaler_catalog();
        let dir_a = tempdir().expect("状態 A 用 Model_Dir");
        let dir_b = tempdir().expect("状態 B 用 Model_Dir");
        place_weights(dir_a.path(), &catalog, &present_a);
        place_weights(dir_b.path(), &catalog, &present_b);
        let registry_a = StubRegistry::from_flags(&catalog, &engines_a);
        let registry_b = StubRegistry::from_flags(&catalog, &engines_b);

        let listing_a = list_upscalers_core(&registry_a, dir_a.path(), &catalog);
        let listing_b = list_upscalers_core(&registry_b, dir_b.path(), &catalog);

        // (1) entries はカタログ全件を定義順で含む。
        prop_assert_eq!(listing_a.entries.len(), catalog.len());
        for (entry, variant) in listing_a.entries.iter().zip(&catalog) {
            prop_assert_eq!(&entry.id, &variant.id);
            prop_assert_eq!(&entry.display_name, &variant.display_name);
            prop_assert_eq!(entry.scale, variant.scale);
        }

        // (2) selection_order は全 id の順列。
        let order = &listing_a.selection_order;
        prop_assert_eq!(order.len(), catalog.len());
        let order_set: HashSet<&String> = order.iter().collect();
        let catalog_set: HashSet<&String> = catalog.iter().map(|v| &v.id).collect();
        prop_assert_eq!(order_set.len(), order.len(), "selection_order に重複がある");
        prop_assert_eq!(order_set, catalog_set);

        // (3) 隣接要素が表示名の自然順（同順位は id 昇順）を満たす。
        let name_of = |id: &String| {
            catalog.iter().find(|v| &v.id == id).expect("カタログ内 id").display_name.clone()
        };
        for pair in order.windows(2) {
            let ord = natural_cmp(&name_of(&pair[0]), &name_of(&pair[1]))
                .then_with(|| pair[0].cmp(&pair[1]));
            prop_assert!(
                ord != std::cmp::Ordering::Greater,
                "自然順に反する並び: {} -> {}", pair[0], pair[1]
            );
        }

        // (4) 取得状態・エンジン登録状況が違っても並びは同じ。
        let ids = |l: &tag_editor_core::models::UpscalerListing| {
            l.entries.iter().map(|e| e.id.clone()).collect::<Vec<_>>()
        };
        prop_assert_eq!(ids(&listing_a), ids(&listing_b));
        prop_assert_eq!(&listing_a.selection_order, &listing_b.selection_order);
    }
}
