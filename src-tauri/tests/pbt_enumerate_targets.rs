// Feature: folder-upscaling, Property 1: 列挙述語の同値と分割
//
// Validates: Requirements 2.4, 2.6, 9.1, 9.8, 14.3
//
// 対象: `tag_editor_core::services::upscale_service::enumerate_targets`。
//
// プロパティ本文:
//   任意のフォルダ直下のファイル名集合（隠し名・`.mp4`・対応/非対応拡張子・
//   大文字混在・サブフォルダを含む）について、enumerate_targets が対象へ含める
//   ことは「名前が `.` で始まらず、末尾拡張子が大小無視で `.jpg`／`.jpeg`／
//   `.png`／`.gif` のいずれかに完全一致し、ディレクトリでない」ことと同値である。
//   さらに対象集合と除外集合は交差せず、その和は直下の全ファイル（サブフォルダを
//   除く）に一致し、各除外エントリの理由（Video／Hidden／UnsupportedExtension）は
//   名前から導かれる理由と一致する。サブフォルダは走査されず、対象にも除外にも
//   含まれない。
//
// ジェネレータ制約（本文が前提とする入力空間へ最小限に絞り、それぞれ正当化）:
//   - 直下エントリ名は、各分類（隠し名・mp4・対応画像・非対応拡張子・拡張子なし・
//     大文字混在拡張子）を高頻度で踏むため、少数の basename プールと拡張子プール
//     （対応/非対応/mp4/なし、大小混在）を組み合わせて構成する。これにより述語の
//     全分岐（`.` 始まり優先・拡張子の大小無視完全一致・mp4 判定・その他）を網羅
//     する。
//   - エントリはファイルまたはサブフォルダのいずれかとして作成し、サブフォルダは
//     「対応拡張子に見える名前」も含めて非走査・非記録であることを確認できるように
//     する。
//   - 同名衝突を避けるため、生成した名前集合は重複除去してから実体を作る。ファイル
//     システム上の実体を作る必要があるため、実在の一時ディレクトリを用いる。

use proptest::prelude::*;
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use tag_editor_core::services::upscale_service::enumerate_targets;
use tag_editor_core::ExclusionReason;
use tempfile::tempdir;

/// 対応画像拡張子（大小無視で完全一致するもの）。参照実装と一致させる。
const SUPPORTED: [&str; 4] = ["jpg", "jpeg", "png", "gif"];

/// 1 つの直下エントリの生成仕様。
#[derive(Debug, Clone)]
struct Entry {
    /// エントリ名（basename + 拡張子など）。
    name: String,
    /// true ならサブフォルダ、false なら通常ファイルとして作成する。
    is_dir: bool,
}

/// エントリ名のジェネレータ。
///
/// basename・拡張子・先頭ドットの有無を組み合わせ、述語の全分岐を高頻度で踏む。
/// 拡張子プールは対応（大小混在）・非対応・mp4（大小混在）・拡張子なしを含む。
fn name_strategy() -> impl Strategy<Value = String> {
    let base = prop::sample::select(vec!["a", "B", "img1", "img10", "photo", ""]);
    // 拡張子候補。None は「拡張子なし」。
    let ext = prop::sample::select(vec![
        Some("jpg"),
        Some("JPG"),
        Some("jpeg"),
        Some("Png"),
        Some("GIF"),
        Some("gif"),
        Some("mp4"),
        Some("Mp4"),
        Some("txt"),
        Some("webp"),
        Some(""), // 末尾がドットで終わる（空拡張子）
        None,     // 拡張子なし
    ]);
    // 先頭ドット（隠し名）を付与するか。
    let hidden = any::<bool>();

    (base, ext, hidden).prop_map(|(base, ext, hidden)| {
        let mut name = String::new();
        if hidden {
            name.push('.');
        }
        name.push_str(base);
        if let Some(e) = ext {
            name.push('.');
            name.push_str(e);
        }
        name
    })
}

/// エントリ（名前 + ファイル/フォルダ種別）のジェネレータ。
fn entry_strategy() -> impl Strategy<Value = Entry> {
    (name_strategy(), any::<bool>()).prop_map(|(name, is_dir)| Entry { name, is_dir })
}

/// 名前が空・"." のみなど、ファイルシステム上の実体を作れない/意味を持たない
/// ケースを除外する（本文はファイル/フォルダの列挙を前提とする）。
///
/// Windows は末尾のドット・空白を保存時に切り詰めるため、列挙結果の basename が
/// 生成名と一致しなくなる。これは本プロパティの検証対象外（OS 依存のファイル名
/// 正規化）なので、末尾ドット・末尾空白で終わる名前を除外する。
fn is_creatable(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.ends_with('.') && !name.ends_with(' ')
}

/// 参照述語: 名前が対象（Target）と判定されるべきか。
///
/// enumerate_targets の内部分類とは独立に、Property 本文の定義そのものを再実装する。
/// 「`.` で始まらず、末尾拡張子が大小無視で対応 4 種のいずれかへ完全一致」。
fn expected_is_target(name: &str) -> bool {
    if name.starts_with('.') {
        return false;
    }
    match name.rsplit_once('.') {
        Some((_, ext)) => SUPPORTED.iter().any(|s| ext.eq_ignore_ascii_case(s)),
        None => false,
    }
}

/// 参照述語: 除外される場合の理由（Target のときは None）。
///
/// 優先順位は Hidden > Video > UnsupportedExtension（enumerate_targets の分類と同一の
/// 仕様）。ここでも Property 本文の定義から独立に導出する。
fn expected_reason(name: &str) -> Option<ExclusionReason> {
    if expected_is_target(name) {
        return None;
    }
    if name.starts_with('.') {
        return Some(ExclusionReason::Hidden);
    }
    match name.rsplit_once('.') {
        Some((_, ext)) if ext.eq_ignore_ascii_case("mp4") => Some(ExclusionReason::Video),
        _ => Some(ExclusionReason::UnsupportedExtension),
    }
}

/// エントリ集合から、名前重複を除いた作成可能なファイル/フォルダの一覧を作る。
///
/// 同名衝突（同じ名前をファイルとフォルダ両方で作る等）を避けるため、名前で
/// 一意化する（先勝ち）。
/// 名前で一意化する（先勝ち）。
///
/// Windows / macOS の既定ファイルシステムは大文字小文字を区別しないため、`a.jpg`
/// と `A.JPG` を別エントリとして作ろうとすると片方しか作られず、生成名集合と列挙
/// 結果が食い違う。これは OS 依存の挙動で本プロパティの対象外なので、大小無視で
/// 一意化して衝突自体を避ける。
fn dedup_entries(entries: Vec<Entry>) -> Vec<Entry> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut result = Vec::new();
    for e in entries {
        if !is_creatable(&e.name) {
            continue;
        }
        // 大小無視のキーで一意化（OS のケース非依存 FS に合わせる）。
        if seen.insert(e.name.to_lowercase()) {
            result.push(e);
        }
    }
    result
}

/// パスから basename を取り出す。
fn basename(path: &str) -> String {
    Path::new(path)
        .file_name()
        .expect("列挙結果のパスは basename を持つ")
        .to_string_lossy()
        .into_owned()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    /// 対象判定は参照述語と同値であり、対象/除外は交差せず和が直下の全ファイルに
    /// 一致し、除外理由は名前から導かれる理由と一致する。サブフォルダは走査されない。
    #[test]
    fn enumerate_matches_predicate_and_partitions(entries in prop::collection::vec(entry_strategy(), 0..14)) {
        let entries = dedup_entries(entries);

        let dir = tempdir().expect("一時ディレクトリ作成");
        // 直下へファイル/サブフォルダを作成する。
        for e in &entries {
            let path = dir.path().join(&e.name);
            if e.is_dir {
                fs::create_dir(&path).expect("サブフォルダ作成");
            } else {
                fs::write(&path, b"").expect("ファイル作成");
            }
        }

        let result = enumerate_targets(dir.path()).expect("列挙に成功する");

        // 直下ファイル（サブフォルダを除く）の名前集合。
        let file_names: HashSet<String> = entries
            .iter()
            .filter(|e| !e.is_dir)
            .map(|e| e.name.clone())
            .collect();
        let dir_names: HashSet<String> = entries
            .iter()
            .filter(|e| e.is_dir)
            .map(|e| e.name.clone())
            .collect();

        let target_names: HashSet<String> =
            result.targets.iter().map(|p| basename(p)).collect();
        let excluded_names: HashSet<String> =
            result.excluded.iter().map(|e| basename(&e.path)).collect();

        // (1) 同値: 対象へ含まれる ⇔ 参照述語が Target と判定する（ファイルのみ）。
        for name in &file_names {
            let in_targets = target_names.contains(name);
            let expected = expected_is_target(name);
            prop_assert_eq!(
                in_targets,
                expected,
                "対象判定が述語と不一致: name={:?}, in_targets={}, expected={}",
                name, in_targets, expected
            );
        }

        // (2) 交差なし: 対象集合と除外集合は交差しない。
        prop_assert!(
            target_names.is_disjoint(&excluded_names),
            "対象集合と除外集合が交差した: {:?}",
            target_names.intersection(&excluded_names).collect::<Vec<_>>()
        );

        // (3) 和は直下の全ファイルに一致（サブフォルダを含まない）。
        let mut union: HashSet<String> = target_names.clone();
        union.extend(excluded_names.iter().cloned());
        prop_assert_eq!(
            &union,
            &file_names,
            "対象+除外の和が直下ファイル集合と不一致"
        );

        // (4) サブフォルダは対象にも除外にも含まれない（非走査・非記録）。
        for d in &dir_names {
            prop_assert!(
                !target_names.contains(d),
                "サブフォルダが対象に含まれた: {:?}", d
            );
            prop_assert!(
                !excluded_names.contains(d),
                "サブフォルダが除外に含まれた: {:?}", d
            );
        }

        // (5) 各除外理由が名前から導かれる理由と一致する。
        for excluded in &result.excluded {
            let name = basename(&excluded.path);
            let expected = expected_reason(&name)
                .expect("除外一覧の要素は除外理由を持つべき");
            prop_assert_eq!(
                excluded.reason,
                expected,
                "除外理由が名前から導かれる理由と不一致: name={:?}, actual={:?}, expected={:?}",
                name, excluded.reason, expected
            );
        }
    }
}
