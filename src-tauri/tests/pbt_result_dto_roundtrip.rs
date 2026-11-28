// Feature: onnx-gpu-inference, Property 3: 結果 DTO のシリアライズの往復
//
// Property 3: 任意の `InferBatchResult`（`device` の有無）と `UpscaleReport`
// （`devices` の有無・複数件）について、JSON へシリアライズして復元すると
// 元の値と等しい。また、新フィールド（`device` / `devices`）を持たない旧形式
// JSON も欠落フィールドを既定値（None / 空）として復元できる。
//
// 対象: tag_editor_core::models::{InferBatchResult, UpscaleReport,
//       InferenceDevice, InferenceBackend, UpscalerDevice}
//
// ジェネレータ方針:
//   - 文字列は任意の Unicode（日本語・空文字を含む）を許可する。
//   - f32 は有限値のみ（JSON は NaN/Inf を表現できず、DTO の実運用値でもない）。
//     serde_json は f32 を最短表現で出力するため、有限値は厳密に往復する。
//   - Option / Vec は空・非空の双方が出るようにし、skip_serializing_if の
//     分岐（出力から省略 → 既定値で復元）も往復で検証する。
//
// Validates: Requirements 3.6

use proptest::prelude::*;

use tag_editor_core::models::{
    InferBatchResult, InferenceBackend, InferenceDevice, ItemMessage, TagOverview, TagStat,
    UpscaleReport, UpscalerDevice,
};

fn text() -> impl Strategy<Value = String> {
    prop_oneof![Just(String::new()), "[a-zA-Z0-9_ .:-]{0,16}", "\\PC{0,12}",]
}

fn backend() -> impl Strategy<Value = InferenceBackend> {
    prop_oneof![
        Just(InferenceBackend::GpuDirectMl),
        Just(InferenceBackend::Cpu)
    ]
}

fn device() -> impl Strategy<Value = InferenceDevice> {
    (backend(), text(), prop::collection::vec(text(), 0..4)).prop_map(
        |(backend, label, fallback_reasons)| InferenceDevice {
            backend,
            label,
            fallback_reasons,
        },
    )
}

fn upscaler_device() -> impl Strategy<Value = UpscalerDevice> {
    (text(), device()).prop_map(|(upscaler, device)| UpscalerDevice { upscaler, device })
}

fn tag_stat() -> impl Strategy<Value = TagStat> {
    (text(), 0.0f32..=1.0f32, 0usize..10_000).prop_map(|(name, c, n)| TagStat {
        name,
        representative_confidence: c,
        image_count: n,
    })
}

fn overview() -> impl Strategy<Value = TagOverview> {
    (
        prop::collection::vec(tag_stat(), 0..4),
        prop::collection::vec(tag_stat(), 0..4),
    )
        .prop_map(|(adopted, discarded)| TagOverview { adopted, discarded })
}

fn infer_result() -> impl Strategy<Value = InferBatchResult> {
    (
        (
            0usize..10_000,
            0usize..10_000,
            0usize..10_000,
            0usize..10_000,
        ),
        prop::collection::vec(text(), 0..4),
        overview(),
        prop::option::of(device()),
    )
        .prop_map(
            |((succeeded, failed, excluded, cancelled), messages, overview, device)| {
                InferBatchResult {
                    succeeded,
                    failed,
                    excluded,
                    cancelled,
                    messages,
                    overview,
                    device,
                }
            },
        )
}

fn item_message() -> impl Strategy<Value = ItemMessage> {
    (text(), prop::option::of(text()), text()).prop_map(|(input_path, output_path, reason)| {
        ItemMessage {
            input_path,
            output_path,
            reason,
        }
    })
}

fn upscale_report() -> impl Strategy<Value = UpscaleReport> {
    (
        (
            0usize..10_000,
            0usize..10_000,
            0usize..10_000,
            0usize..10_000,
        ),
        (0usize..10_000, 0usize..10_000),
        prop::collection::vec(item_message(), 0..4),
        prop::collection::vec(upscaler_device(), 0..4),
    )
        .prop_map(
            |((total, excluded, succeeded, conflicted), (failed, cancelled), messages, devices)| {
                UpscaleReport {
                    total,
                    excluded,
                    succeeded,
                    conflicted,
                    failed,
                    unsupported: failed / 2,
                    cancelled,
                    messages,
                    devices,
                }
            },
        )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    /// Feature: onnx-gpu-inference, Property 3: 結果 DTO のシリアライズの往復
    ///
    /// InferBatchResult の JSON 往復で値が保たれ、`device` が None のとき
    /// JSON にキーが現れない。
    ///
    /// **Validates: Requirements 3.6**
    #[test]
    fn infer_batch_result_roundtrip(r in infer_result()) {
        let json = serde_json::to_string(&r).expect("シリアライズ可能");
        let back: InferBatchResult = serde_json::from_str(&json).expect("復元可能");
        prop_assert_eq!(&back, &r);
        if r.device.is_none() {
            let v: serde_json::Value = serde_json::from_str(&json).unwrap();
            prop_assert!(v.get("device").is_none());
        }
    }

    /// Feature: onnx-gpu-inference, Property 3: 結果 DTO のシリアライズの往復
    ///
    /// UpscaleReport（`devices` を含む）の JSON 往復で値が保たれ、`devices`
    /// が空のときは JSON にキーが現れない。
    ///
    /// **Validates: Requirements 3.6**
    #[test]
    fn upscale_report_roundtrip(r in upscale_report()) {
        let json = serde_json::to_string(&r).expect("シリアライズ可能");
        let back: UpscaleReport = serde_json::from_str(&json).expect("復元可能");
        prop_assert_eq!(&back, &r);
        if r.devices.is_empty() {
            let v: serde_json::Value = serde_json::from_str(&json).unwrap();
            prop_assert!(v.get("devices").is_none());
        }
    }
}

/// 旧形式 JSON（`device` なし）の InferBatchResult は `device: None` で復元される。
#[test]
fn legacy_infer_batch_result_without_device() {
    let json = r#"{
        "succeeded": 3, "failed": 1, "excluded": 2, "cancelled": 0,
        "messages": ["a"],
        "overview": { "adopted": [], "discarded": [] }
    }"#;
    let r: InferBatchResult = serde_json::from_str(json).expect("旧形式を復元できる");
    assert_eq!(r.succeeded, 3);
    assert_eq!(r.failed, 1);
    assert_eq!(r.excluded, 2);
    assert_eq!(r.messages, vec!["a".to_string()]);
    assert_eq!(r.device, None);
}

/// 旧形式 JSON（`devices` / `unsupported` なし）の UpscaleReport は既定値で復元される。
#[test]
fn legacy_upscale_report_without_devices() {
    let json = r#"{
        "total": 5, "excluded": 1, "succeeded": 3, "conflicted": 1,
        "failed": 1, "cancelled": 0, "messages": []
    }"#;
    let r: UpscaleReport = serde_json::from_str(json).expect("旧形式を復元できる");
    assert_eq!(r.total, 5);
    assert_eq!(r.succeeded, 3);
    assert_eq!(r.unsupported, 0);
    assert!(r.devices.is_empty());
}
