// Feature: folder-upscaling, Property 16: 進捗系列の単調性と各画像 1 回
//
// Validates: Requirements 11.3, 11.4, 11.5
//
// 対象: `tag_editor_core::services::upscale_service::run_upscale`。
//
// プロパティ本文:
//   任意の対象列について、`run_upscale` が通知する `UpscaleProgress` は、処理開始前に
//   `done = 0` かつ `current = None` の初期イベントを、最初の対象開始時に `done = 0`
//   かつ `current = Some(先頭パス)` の開始イベントを含み、以降 `done` は対象が終端する
//   たびにちょうど 1 ずつ単調増加して最終的に対象総数へ達する。同一の対象総数がすべての
//   イベントで保たれ、各対象の終端は `done` を一度だけ増加させる（重複や飛びがない）。
//
// 検証対象の要件対応:
//   - 11.3: 処理開始前に初期イベント（done=0 / current=None）を 1 回通知する。
//   - 11.4: 最初の対象開始時に開始イベント（done=0 / current=Some(先頭)）を通知する。
//   - 11.5: 各対象の終端で done をちょうど 1 増やし、最終的に total へ達する。
//
// ジェネレータ制約（本文が前提とする入力空間へ最小限に絞り、それぞれ正当化）:
//   - Source_Folder 直下に対応画像（`.png`）を 1〜6 件、識別可能な basename で作成する。
//     preflight が Natural_Name_Order で対象順を固定するため、進捗の current 遷移が
//     入力順（= planned 順）であることを planned と突き合わせて検証できる。
//   - 各画像は「成功」「衝突（既存 Output_File）」「失敗（デコード不能な破損バイト）」の
//     いずれかの結末を取りうるよう振り分ける。結末の種類が変わっても進捗系列の不変量
//     （初期/開始イベント・done の単調増加・各対象 1 回・total 一定）が保たれることを
//     確認するため、3 分類を高頻度で踏むプールから選ぶ。
//   - 実 process_one_image はデコード・エンコード・保存を行うため、恒等アップスケーラー
//     （scale=1.0）と小さな寸法（1〜4）で I/O を最小化する。変換ロジックの正しさは
//     Property 3〜7・17 で検証済みで、本テストは進捗系列のみを対象とする。

use image::{Rgba, RgbaImage};
use proptest::prelude::*;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use tag_editor_core::error::AppResult;
use tag_editor_core::models::{
    SourceSelection, UpscaleMode, UpscaleProgress, UpscaleRequest, UpscaleSettings, UpscalerInfo,
    UpscalerKind, UpscalerReady, UpscalerVariant,
};
use tag_editor_core::services::upscale_service::{
    preflight, run_upscale, Upscaler, UpscalerRegistry,
};
use tempfile::tempdir;

/// 恒等アップスケーラー。受け取った RGBA をそのまま返す（scale=1.0 相当）。
///
/// 進捗系列の検証が目的のため、変換内容には依存しない。crate 内 `mock` は
/// `#[cfg(test)]` で tests からは使えないため、公開トレイト `Upscaler` に対して
/// 独自実装を用意する（既存 pbt_color_mode_alpha / pbt_preflight_collision と同方針）。
struct IdentityUpscaler {
    name: String,
    ready: UpscalerReady,
}

impl IdentityUpscaler {
    fn ready(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            ready: UpscalerReady::Ready,
        }
    }
}

impl Upscaler for IdentityUpscaler {
    fn name(&self) -> &str {
        &self.name
    }

    fn ready(&self) -> UpscalerReady {
        self.ready.clone()
    }

    fn upscale(&self, image: &RgbaImage, _settings: &UpscaleSettings) -> AppResult<RgbaImage> {
        Ok(image.clone())
    }
}

/// Main が Ready な最小 Registry。名称解決は線形探索。
struct IdentityRegistry {
    upscalers: Vec<IdentityUpscaler>,
}

impl IdentityRegistry {
    fn ready_main() -> Self {
        Self {
            upscalers: vec![IdentityUpscaler::ready("main")],
        }
    }
}

impl UpscalerRegistry for IdentityRegistry {
    fn list(&self) -> Vec<UpscalerInfo> {
        self.upscalers
            .iter()
            .map(|u| UpscalerInfo {
                name: u.name().to_owned(),
                ready: u.ready(),
            })
            .collect()
    }

    fn get(&self, name: &str) -> Option<&dyn Upscaler> {
        self.upscalers
            .iter()
            .find(|u| u.name() == name)
            .map(|u| u as &dyn Upscaler)
    }
}

/// 各対象へ割り当てる結末の種類。進捗系列は結末の種類に依存しない不変量を持つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fate {
    /// 正常な PNG。Output_File が無いため成功する。
    Succeed,
    /// 既存 Output_File を用意し衝突させる。
    Conflict,
    /// デコード不能な破損バイト。個別失敗となる。
    Fail,
}

fn fate_strategy() -> impl Strategy<Value = Fate> {
    prop_oneof![Just(Fate::Succeed), Just(Fate::Conflict), Just(Fate::Fail),]
}

/// 1 対象の生成仕様。
#[derive(Debug, Clone)]
struct ItemSpec {
    /// basename プールのインデックス（一意な入力名の生成に使う）。
    index: usize,
    fate: Fate,
}

fn item_spec_strategy() -> impl Strategy<Value = (usize, Fate)> {
    (0usize..1000, fate_strategy())
}

/// 恒等アップスケーラー・Scale_By=1.0・Secondary なしの設定。
fn identity_settings() -> UpscaleSettings {
    UpscaleSettings {
        mode: UpscaleMode::ScaleBy {
            scale: 1.0,
            max_side_length: 0,
        },
        secondary_rate: 0.0,
    }
}

/// 小さな単色 PNG を書き出す。
fn write_png(dir: &Path, name: &str) {
    let image = RgbaImage::from_pixel(2, 2, Rgba([10, 20, 30, 255]));
    image
        .save(dir.join(name))
        .expect("入力 PNG の書き出しに失敗");
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(150))]

    /// 進捗系列の不変量（初期/開始イベント・total 一定・done 単調増加で最終 total・
    /// current 遷移が入力順・各対象ちょうど 1 回終端カウント）を、成功/衝突/失敗の
    /// 混在列で検証する。
    #[test]
    fn progress_series_is_monotonic_and_counts_each_item_once(
        raw in prop::collection::vec(item_spec_strategy(), 1..7)
    ) {
        // index を一意化して安定した入力名を割り当てる（大小無視の FS 衝突を避ける）。
        let mut specs: Vec<ItemSpec> = Vec::new();
        let mut used = std::collections::BTreeSet::new();
        for (i, (idx, fate)) in raw.into_iter().enumerate() {
            // i を混ぜて一意性を保証する。
            let unique = idx * 7 + i;
            if used.insert(unique) {
                specs.push(ItemSpec { index: unique, fate });
            }
        }
        prop_assume!(!specs.is_empty());

        let source = tempdir().expect("source 一時ディレクトリ作成");
        let output = tempdir().expect("output 一時ディレクトリ作成");

        // 入力画像と、結末に応じた既存 Output_File / 破損入力を用意する。
        for spec in &specs {
            let name = format!("img{:04}.png", spec.index);
            match spec.fate {
                Fate::Succeed => {
                    write_png(source.path(), &name);
                }
                Fate::Conflict => {
                    write_png(source.path(), &name);
                    // 同名の既存 Output_File を作り衝突させる。
                    std::fs::write(output.path().join(&name), b"EXISTING")
                        .expect("既存 Output_File 作成");
                }
                Fate::Fail => {
                    // 拡張子は対応だがデコード不能な破損バイト。
                    std::fs::write(source.path().join(&name), b"NOT-A-PNG")
                        .expect("破損入力作成");
                }
            }
        }

        let request = UpscaleRequest {
            source: SourceSelection::InputFolder {
                folder: source.path().to_string_lossy().into_owned(),
            },
            output_folder: output.path().to_string_lossy().into_owned(),
            mode: UpscaleMode::ScaleBy {
                scale: 1.0,
                max_side_length: 0,
            },
            main_upscaler: "main".to_owned(),
            secondary_upscaler: None,
            secondary_rate: 0.0,
        };
        let registry = IdentityRegistry::ready_main();

        // カタログは main_upscaler "main" を指す Builtin 定義 1 件。
        // run_upscale には従来どおり Ready な "main" を登録した Registry を渡す。
        let catalog = vec![UpscalerVariant {
            id: "main".to_owned(),
            display_name: "main".to_owned(),
            scale: 2,
            kind: UpscalerKind::Builtin,
        }];
        let pf = preflight(&catalog, &request).expect("preflight 成功");
        prop_assert_eq!(pf.planned.len(), specs.len());
        prop_assert!(!pf.empty);
        let total = pf.planned.len();
        // planned 順（Natural_Name_Order）の入力パス列を控える。
        let planned_inputs: Vec<String> =
            pf.planned.iter().map(|p| p.input_path.clone()).collect();

        // 進捗イベントを記録する。
        let mut events: Vec<UpscaleProgress> = Vec::new();
        let cancel = AtomicBool::new(false);
        let report = run_upscale(
            &registry,
            &identity_settings(),
            &pf,
            "main",
            None,
            "op-progress",
            &cancel,
            &mut |p: UpscaleProgress| events.push(p),
        );

        // 少なくとも初期イベント + 各対象の開始/終端が通知される。
        prop_assert!(events.len() >= 2, "イベントが少なすぎる: {}", events.len());

        // (11.3) 初期イベント: done=0 / current=None。
        prop_assert_eq!(events[0].done, 0, "初期イベントの done が 0 でない");
        prop_assert!(events[0].current.is_none(), "初期イベントの current が None でない");

        // total は全イベントで一定 = 対象総数。operation_id も一定。
        prop_assert!(
            events.iter().all(|e| e.total == total),
            "total が一定でない: {:?}",
            events.iter().map(|e| e.total).collect::<Vec<_>>()
        );
        prop_assert!(
            events.iter().all(|e| e.operation_id == "op-progress"),
            "operation_id が一定でない"
        );

        // (11.4) 開始イベント: done=0 / current=Some(先頭)。初期イベントの次に現れる。
        prop_assert_eq!(events[1].done, 0, "開始イベントの done が 0 でない");
        prop_assert_eq!(
            events[1].current.as_deref(),
            Some(planned_inputs[0].as_str()),
            "開始イベントの current が先頭対象でない"
        );

        // (11.5) done は 0 から単調非減少で、最終的に total へ達する。
        let dones: Vec<usize> = events.iter().map(|e| e.done).collect();
        prop_assert!(
            dones.windows(2).all(|w| w[0] <= w[1]),
            "done が単調非減少でない: {:?}",
            dones
        );
        prop_assert_eq!(
            *dones.last().unwrap(),
            total,
            "最終 done が対象総数に達していない: {:?}",
            dones
        );
        // done は 0 と total の範囲に収まる。
        prop_assert!(dones.iter().all(|&d| d <= total), "done が total を超えた: {:?}", dones);

        // 各対象はちょうど 1 回終端カウントされる（done の増分は 0 か 1 のみで、
        // 合計増分がちょうど total = 各対象 1 回・重複や飛びがない）。
        let mut increments = 0usize;
        for w in dones.windows(2) {
            let step = w[1] - w[0];
            prop_assert!(step <= 1, "done が一度に 2 以上増えた: {:?}", dones);
            increments += step;
        }
        prop_assert_eq!(
            increments, total,
            "done の総増分が対象総数と一致しない（各対象 1 回でない）: {:?}",
            dones
        );

        // current の遷移が入力順であること。current=Some を持つイベントに現れる
        // 「新しいパス」の初出順が planned 順（Natural_Name_Order）と一致する。
        let mut first_seen: Vec<String> = Vec::new();
        for e in &events {
            if let Some(cur) = &e.current {
                if !first_seen.contains(cur) {
                    first_seen.push(cur.clone());
                }
            }
        }
        prop_assert_eq!(
            &first_seen,
            &planned_inputs,
            "current の初出順が planned 順（入力順）と一致しない"
        );

        // Report の 4 分類合計は対象総数（最終 done）と一致する。
        prop_assert_eq!(
            report.succeeded + report.conflicted + report.failed + report.cancelled,
            total,
            "Report の分類合計が対象総数と不一致"
        );
        prop_assert_eq!(report.total, total);
    }
}
