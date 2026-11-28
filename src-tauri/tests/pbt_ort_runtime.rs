//! `ort_runtime` の EP 選択と Device_Policy 解析のプロパティテスト。
//!
//! 実 ONNX Runtime・GPU は使わず、候補ごとの成否を模擬した `build_with_plan` で検証する。

use proptest::prelude::*;
use tag_editor_core::services::ort_runtime::{
    build_with_plan, ep_plan, parse_device_policy, DevicePolicy, EpKind,
};

/// 1 候補の種別を生成する。Windows 以外は Cpu のみ。
fn ep_kind_strategy() -> impl Strategy<Value = EpKind> {
    #[cfg(windows)]
    {
        prop_oneof![Just(EpKind::DirectMl), Just(EpKind::Cpu)]
    }
    #[cfg(not(windows))]
    {
        Just(EpKind::Cpu)
    }
}

/// 長さ 1〜4、最後は CPU の EP_Plan と、各候補の成否（true = 成功）を生成する。
fn plan_and_outcomes() -> impl Strategy<Value = (Vec<EpKind>, Vec<bool>)> {
    (1usize..=4).prop_flat_map(|len| {
        (
            proptest::collection::vec(ep_kind_strategy(), len - 1),
            proptest::collection::vec(any::<bool>(), len),
        )
            .prop_map(|(mut head, outcomes)| {
                head.push(EpKind::Cpu);
                (head, outcomes)
            })
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    /// Feature: onnx-gpu-inference, Property 1: EP 候補の選択とフォールバック理由の保持
    ///
    /// **Validates: Requirements 2.5, 2.6, 2.9, 3.1**
    #[test]
    fn property_1_ep_selection_and_fallback_reasons((plan, outcomes) in plan_and_outcomes()) {
        // 呼び出された候補の添字を記録して、失敗理由に添字を埋め込む。
        let mut index = 0usize;
        let mut called = 0usize;
        let result = build_with_plan(&plan, |_kind| {
            let i = index;
            index += 1;
            called += 1;
            if outcomes[i] { Ok(i) } else { Err(format!("fail-{i}")) }
        });

        match outcomes.iter().position(|&ok| ok) {
            Some(first_ok) => {
                let (built, info) = result.expect("成功候補があれば Ok");
                // 最初に成功した候補で構築し、以降の候補は試さない。
                prop_assert_eq!(built, first_ok);
                prop_assert_eq!(called, first_ok + 1);
                prop_assert_eq!(info.backend, plan[first_ok].backend());
                // それより前の失敗理由が順序どおりすべて残る。
                let expected: Vec<String> = (0..first_ok).map(|i| format!("fail-{i}")).collect();
                prop_assert_eq!(info.fallback_reasons, expected);
            }
            None => {
                // 全失敗は全理由を順序どおり返す。
                let reasons = result.err().expect("全失敗なら Err");
                let expected: Vec<String> =
                    (0..plan.len()).map(|i| format!("fail-{i}")).collect();
                prop_assert_eq!(called, plan.len());
                prop_assert_eq!(reasons, expected);
            }
        }
    }

    /// Feature: onnx-gpu-inference, Property 2: Device_Policy の解析
    ///
    /// **Validates: Requirements 2.7**
    #[test]
    fn property_2_device_policy_parse(
        value in proptest::option::of(".*"),
        // trim 後に cpu となる文字列（大小混在・前後の空白）も必ず生成する。
        cpu_case in proptest::collection::vec(any::<bool>(), 3),
        pad_l in "[ \t]{0,3}",
        pad_r in "[ \t]{0,3}",
    ) {
        let expected = match value.as_deref() {
            Some(v) if v.trim().to_lowercase() == "cpu" => DevicePolicy::CpuOnly,
            _ => DevicePolicy::Auto,
        };
        prop_assert_eq!(parse_device_policy(value.as_deref()), expected);

        // 大文字小文字・前後の空白を変えた "cpu" は常に CpuOnly。
        let word: String = "cpu"
            .chars()
            .zip(cpu_case.iter())
            .map(|(c, &up)| if up { c.to_ascii_uppercase() } else { c })
            .collect();
        let padded = format!("{pad_l}{word}{pad_r}");
        prop_assert_eq!(parse_device_policy(Some(&padded)), DevicePolicy::CpuOnly);

        // CpuOnly の EP_Plan は CPU だけ。Auto の最後は常に CPU。
        prop_assert_eq!(ep_plan(DevicePolicy::CpuOnly), vec![EpKind::Cpu]);
        prop_assert_eq!(ep_plan(DevicePolicy::Auto).last().copied(), Some(EpKind::Cpu));
    }
}
