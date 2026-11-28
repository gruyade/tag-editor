// Feature: upscaler-model-management, Property 12: ダウンロード失敗は変換を阻止する
//
// Validates: Requirements 4.2, 4.5, 4.8
//
// 対象: `tag_editor_core::commands::adapters::run_upscale_job`（遅延ダウンロードを含むジョブ制御）。
//
// プロパティ本文:
//   任意の Main / Secondary の組み合わせ（Builtin / 未取得 Downloadable / 取得済み Downloadable）と、
//   必要な DL 列のうち任意の位置での失敗またはキャンセルに対し、run_upscale_job は
//     * run_upscale を呼ばない（Registry の get が一度も呼ばれない）
//     * Output_Folder にファイルを作らない
//     * 失敗した DL より後の DL を取得しない（フェッチャへ後続 URL が来ない）
//     * そのエラーを完了通知する（失敗は Download、キャンセルは Cancelled）
//   全 DL が成功したとき（DL 不要の場合を含む）は run_upscale をちょうど 1 回呼ぶ
//   （完了 Report が Ok で、対象画像 1 枚が 1 回だけ処理される）。
//
// 設計上の補足:
//   - run_upscale の呼び出しは、変換エンジン解決用 Registry の `get` 呼び出し回数で観測する
//     （run_upscale は画像ごとに Registry を引く。DL 失敗時は 1 度も引かれない）。
//   - MockWeightFetcher は全 DL 共通の失敗地点しか持てないため、URL ごとに挙動を指定できる
//     独自の WeightFetcher をテスト内に実装する（再試行は同じ URL へ再度来るため URL 単位で指定）。

use std::collections::{BTreeSet, HashMap};
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use image::{Rgba, RgbaImage};
use proptest::prelude::*;
use tempfile::tempdir;

use tag_editor_core::commands::adapters::run_upscale_job;
use tag_editor_core::commands::{
    CancelRegistry, RecordingUpscaleEmitter, RecordingUpscalerDownloadEmitter,
};
use tag_editor_core::models::{
    SourceSelection, UpscaleMode, UpscaleReport, UpscaleRequest, UpscalerDownloadStatus,
    UpscalerInfo, UpscalerKind, UpscalerSource, UpscalerVariant,
};
use tag_editor_core::services::upscale_service::{Upscaler, UpscalerRegistry};
use tag_editor_core::services::upscaler_catalog::upscaler_weight_path;
use tag_editor_core::services::upscaler_download::test_support::sha256_of_bytes;
use tag_editor_core::services::upscaler_download::{ActiveDownloads, FetchError, WeightFetcher};
use tag_editor_core::{AppErrorKind, AppResult};

/// 成功時にフェッチャが書き込む本文（1 バイト以上）。
const PAYLOAD: [u8; 3] = [1, 2, 3];

/// URL ごとの取得挙動。
#[derive(Debug, Clone, Copy)]
enum Behavior {
    /// 本文を書き込んで成功する。
    Succeed,
    /// 接続失敗（`FetchError::Other`）。再試行でも毎回失敗する。
    FailOther,
    /// 読み取り無通信タイムアウト（`FetchError::Timeout`）。
    FailTimeout,
    /// キャンセルフラグを立てて `Cancelled` を返す。
    Cancel,
}

/// URL 単位で挙動を切り替え、取得要求の URL を順に記録するテスト用フェッチャ。
struct ScriptedFetcher {
    behaviors: HashMap<String, Behavior>,
    urls: Mutex<Vec<String>>,
}

impl ScriptedFetcher {
    fn new(behaviors: HashMap<String, Behavior>) -> Self {
        Self {
            behaviors,
            urls: Mutex::new(Vec::new()),
        }
    }

    fn requested(&self) -> Vec<String> {
        self.urls.lock().unwrap().clone()
    }
}

impl WeightFetcher for ScriptedFetcher {
    fn fetch(
        &self,
        url: &str,
        _timeout: Duration,
        out: &mut dyn Write,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(u64, Option<u64>),
    ) -> Result<u64, FetchError> {
        self.urls.lock().unwrap().push(url.to_string());
        match self
            .behaviors
            .get(url)
            .copied()
            .unwrap_or(Behavior::Succeed)
        {
            Behavior::Succeed => {
                out.write_all(&PAYLOAD)
                    .map_err(|e| FetchError::Other(e.to_string()))?;
                let n = PAYLOAD.len() as u64;
                on_progress(n, Some(n));
                Ok(n)
            }
            Behavior::FailOther => Err(FetchError::Other("接続失敗（テスト）".into())),
            Behavior::FailTimeout => Err(FetchError::Timeout),
            Behavior::Cancel => {
                cancel.store(true, Ordering::SeqCst);
                Err(FetchError::Cancelled)
            }
        }
    }
}

/// `get` の呼び出し回数を記録する Registry（常に未登録を返す）。
/// run_upscale が実行されたかどうかの観測に使う。
#[derive(Default)]
struct CountingRegistry {
    get_calls: AtomicUsize,
}

impl UpscalerRegistry for CountingRegistry {
    fn list(&self) -> Vec<UpscalerInfo> {
        Vec::new()
    }

    fn get(&self, _name: &str) -> Option<&dyn Upscaler> {
        self.get_calls.fetch_add(1, Ordering::SeqCst);
        None
    }
}

/// Main / Secondary の種別。
#[derive(Debug, Clone, Copy)]
enum Slot {
    /// 組み込み（DL 不要）。
    Builtin,
    /// 未取得の Downloadable（DL 対象）。
    Absent,
    /// 取得済みの Downloadable（DL 不要）。
    Present,
}

fn slot_strategy() -> impl Strategy<Value = Slot> {
    prop_oneof![Just(Slot::Builtin), Just(Slot::Absent), Just(Slot::Present)]
}

/// スロットから variant を作る。
fn make_variant(id: &str, slot: Slot) -> UpscalerVariant {
    let kind = match slot {
        Slot::Builtin => UpscalerKind::Builtin,
        Slot::Absent | Slot::Present => UpscalerKind::Downloadable {
            source: UpscalerSource {
                url: format!("https://example.invalid/{id}.pth"),
                file_name: format!("{id}.pth"),
                // 取得時検証を通すため、フェッチャの本文に一致する値にする。
                sha256: sha256_of_bytes(&PAYLOAD),
            },
        },
    };
    UpscalerVariant {
        id: id.to_string(),
        display_name: id.to_string(),
        scale: 4,
        kind,
    }
}

/// variant の取得元 URL（Downloadable のみ）。
fn url_of(v: &UpscalerVariant) -> String {
    match &v.kind {
        UpscalerKind::Downloadable { source } => source.url.clone(),
        UpscalerKind::Builtin => unreachable!("Builtin に URL は無い"),
    }
}

/// 注入する失敗の種別。
#[derive(Debug, Clone, Copy)]
enum Fault {
    Other,
    Timeout,
    Cancel,
}

fn fault_strategy() -> impl Strategy<Value = Fault> {
    prop_oneof![
        Just(Fault::Other),
        Just(Fault::Timeout),
        Just(Fault::Cancel)
    ]
}

fn dir_names(dir: &std::path::Path) -> BTreeSet<String> {
    std::fs::read_dir(dir)
        .expect("ディレクトリ列挙")
        .map(|e| {
            e.expect("エントリ")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    // Feature: upscaler-model-management, Property 12: ダウンロード失敗は変換を阻止する
    // **Validates: Requirements 4.2, 4.5, 4.8**
    #[test]
    fn download_failure_prevents_conversion(
        main_slot in slot_strategy(),
        secondary_slot in prop::option::of(slot_strategy()),
        rate_steps in 1u32..=20,
        inject in any::<bool>(),
        fail_raw in any::<usize>(),
        fault in fault_strategy(),
    ) {
        let base = tempdir().expect("base_dir 作成");
        let source = tempdir().expect("source 作成");
        let output = tempdir().expect("output 作成");
        RgbaImage::from_pixel(4, 4, Rgba([10, 20, 30, 255]))
            .save(source.path().join("a.png"))
            .expect("PNG 書き出し");

        // カタログ（Main / 有効な Secondary）。
        let main = make_variant("main-up", main_slot);
        let secondary = secondary_slot.map(|s| make_variant("sec-up", s));
        let mut catalog = vec![main.clone()];
        if let Some(s) = &secondary {
            catalog.push(s.clone());
        }

        // 取得済み指定の重みを事前配置する。
        for (v, slot) in std::iter::once((&main, main_slot))
            .chain(secondary.iter().zip(secondary_slot))
        {
            if matches!(slot, Slot::Present) {
                let path = upscaler_weight_path(base.path(), v).expect("downloadable");
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, b"existing").unwrap();
            }
        }

        // 期待する DL 列（Main → Secondary、未取得 Downloadable のみ）。
        let mut plan: Vec<&UpscalerVariant> = Vec::new();
        if matches!(main_slot, Slot::Absent) {
            plan.push(&main);
        }
        if let (Some(s), Some(Slot::Absent)) = (&secondary, secondary_slot) {
            plan.push(s);
        }

        // 失敗位置（DL 列が空なら失敗は注入できない）。
        let fail_at = if inject && !plan.is_empty() {
            Some(fail_raw % plan.len())
        } else {
            None
        };
        let mut behaviors = HashMap::new();
        if let Some(k) = fail_at {
            behaviors.insert(
                url_of(plan[k]),
                match fault {
                    Fault::Other => Behavior::FailOther,
                    Fault::Timeout => Behavior::FailTimeout,
                    Fault::Cancel => Behavior::Cancel,
                },
            );
        }
        let fetcher = ScriptedFetcher::new(behaviors);
        let registry = CountingRegistry::default();
        let cancel_registry = CancelRegistry::new();
        let active = ActiveDownloads::new();
        let mut emitter = RecordingUpscaleEmitter::new();
        let mut dl_emitter = RecordingUpscalerDownloadEmitter::new();

        let request = UpscaleRequest {
            source: SourceSelection::InputFolder {
                folder: source.path().to_string_lossy().into_owned(),
            },
            output_folder: output.path().to_string_lossy().into_owned(),
            mode: UpscaleMode::ScaleBy { scale: 1.0, max_side_length: 0 },
            main_upscaler: main.id.clone(),
            secondary_upscaler: secondary.as_ref().map(|s| s.id.clone()),
            secondary_rate: if secondary.is_some() { f64::from(rate_steps) * 0.05 } else { 0.0 },
        };

        let mut completed: Vec<AppResult<UpscaleReport>> = Vec::new();
        run_upscale_job(
            &registry,
            &catalog,
            &cancel_registry,
            &fetcher,
            &active,
            base.path(),
            &request,
            "op-flow",
            &mut emitter,
            &mut dl_emitter,
            &mut |r| completed.push(r),
        );

        // 完了通知はちょうど 1 回。
        prop_assert_eq!(completed.len(), 1);
        let result = completed.pop().unwrap();

        match fail_at {
            Some(k) => {
                // エラーが完了通知される（失敗は Download、キャンセルは Cancelled）。
                let err = result.expect_err("DL 失敗時は Err を完了通知する");
                let expected_kind = match fault {
                    Fault::Cancel => AppErrorKind::Cancelled,
                    Fault::Other | Fault::Timeout => AppErrorKind::Download,
                };
                prop_assert_eq!(err.kind, expected_kind);

                // run_upscale を呼ばない（Registry が一度も引かれず、進捗も無い）。
                prop_assert_eq!(registry.get_calls.load(Ordering::SeqCst), 0);
                prop_assert!(emitter.events.is_empty());

                // Output_Folder にファイルを作らない。
                prop_assert!(dir_names(output.path()).is_empty());

                // 失敗した DL より後の DL を取得しない（要求された URL は plan[..=k] のみ、順序も保つ）。
                let requested = fetcher.requested();
                let mut distinct: Vec<String> = Vec::new();
                for u in &requested {
                    if !distinct.contains(u) {
                        distinct.push(u.clone());
                    }
                }
                let expected: Vec<String> = plan[..=k].iter().map(|v| url_of(v)).collect();
                prop_assert_eq!(distinct, expected);

                // 後続アップスケーラーの進捗イベントも出ない。終端は失敗した DL の Failed / Cancelled。
                for later in &plan[k + 1..] {
                    prop_assert!(dl_emitter.events.iter().all(|e| e.upscaler_id != later.id));
                }
                let last = dl_emitter
                    .events
                    .iter()
                    .rev()
                    .find(|e| e.upscaler_id == plan[k].id)
                    .expect("失敗した DL の終端イベント");
                let expected_status = match fault {
                    Fault::Cancel => UpscalerDownloadStatus::Cancelled,
                    Fault::Other | Fault::Timeout => UpscalerDownloadStatus::Failed,
                };
                prop_assert_eq!(last.status, expected_status);

                // 失敗した DL の重みは確定されない。
                let failed_path = upscaler_weight_path(base.path(), plan[k]).unwrap();
                prop_assert!(!failed_path.exists());
            }
            None => {
                // 全 DL 成功（DL 不要を含む）→ 変換が 1 回実行され、Report が Ok で通知される。
                let report = result.expect("全 DL 成功時は Ok を完了通知する");
                prop_assert_eq!(report.total, 1);
                prop_assert_eq!(
                    report.succeeded + report.conflicted + report.failed + report.cancelled,
                    1
                );
                // run_upscale が実行された（画像 1 枚につき Registry が引かれる）。
                prop_assert!(registry.get_calls.load(Ordering::SeqCst) >= 1);
                prop_assert_eq!(emitter.events.last().map(|e| e.done), Some(1));

                // DL は計画した URL だけを 1 回ずつ取得する。
                let expected: Vec<String> = plan.iter().map(|v| url_of(v)).collect();
                prop_assert_eq!(fetcher.requested(), expected);
                for v in &plan {
                    let path = upscaler_weight_path(base.path(), v).unwrap();
                    prop_assert_eq!(std::fs::read(path).unwrap(), PAYLOAD.to_vec());
                }
            }
        }
    }
}
