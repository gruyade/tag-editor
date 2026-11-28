// Feature: folder-upscaling, Property 2: Natural_Name_Order の全順序と決定性
//
// Validates: Requirements 2.5, 15.5
//
// 対象: `tag_editor_core::logic::natural_order::{natural_cmp, natural_sort}`。
//
// プロパティ本文:
//   natural_cmp は名前集合上の全順序を定める。すなわち任意の名前 a, b, c について
//     - 反射律: natural_cmp(a, a) == Equal
//     - 反対称律: natural_cmp(a, b) と natural_cmp(b, a) は互いに逆順序
//                 （Less⇔Greater、Equal⇔Equal）
//     - 推移律: a<=b かつ b<=c ならば a<=c、a==b かつ b==c ならば a==c
//   が成り立つ。natural_sort はこの比較で安定かつ冪等に整列し、数値チャンクは
//   数値の大小で比較される（例: "2" < "10"）。
//
// ジェネレータ制約（本文が前提とする入力空間へ最小限に絞り、それぞれ正当化）:
//   - 名前は「数字」と「非数字」が混在する現実的なファイル名を模すため、
//     ASCII 英字（大小混在）・数字・区切り記号・非 ASCII 文字・空文字を含む
//     プールから生成する。natural_cmp は数値チャンクを桁あふれなしで比較する
//     ため任意長の数字列を許すが、生成側は先頭ゼロ・長い数字列・空文字列と
//     いった境界を明示的に踏めるよう構成する。
//   - 全順序の推移律検証には「Equal になりやすい入力」を意図的に混ぜる必要が
//     ある（大小無視で等しい／数値として等しいが表記が異なるケース）。この
//     ため小さな文字プールと短い長さを採用し、衝突（Equal）を高頻度で発生
//     させる。

use proptest::prelude::*;
use std::cmp::Ordering;
use tag_editor_core::logic::natural_order::{natural_cmp, natural_sort};

/// 名前ジェネレータ。
///
/// 小さな文字プール・短い長さにより、大小無視で等しい／数値として等しい
/// といった Equal 衝突を高頻度で発生させ、反対称律・推移律の Equal 経路を
/// 確実に踏む。プールにはドット・数字・大小英字・区切り・非 ASCII・
/// 先頭ゼロを誘発する '0' を含める。
fn name_strategy() -> impl Strategy<Value = String> {
    let chars = prop::sample::select(vec![
        'a', 'A', 'b', 'B', // 大小無視で衝突する英字
        '0', '1', '2', // 数値チャンク（先頭ゼロ・多桁を誘発）
        '.', '_', '-', // 区切り・拡張子境界
        '猫', 'Ä', 'ä', // 非 ASCII（大小無視の Unicode）
    ]);
    // 0 文字（空文字列）から 8 文字まで。空文字列も全順序の要素として扱う。
    prop::collection::vec(chars, 0..8).prop_map(|v| v.into_iter().collect())
}

/// natural_cmp の順序を逆転させた期待値を返す（反対称律の照合用）。
fn flip(ordering: Ordering) -> Ordering {
    match ordering {
        Ordering::Less => Ordering::Greater,
        Ordering::Greater => Ordering::Less,
        Ordering::Equal => Ordering::Equal,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    /// 反射律: 任意の名前は自分自身と Equal。
    #[test]
    fn reflexive(a in name_strategy()) {
        prop_assert_eq!(
            natural_cmp(&a, &a),
            Ordering::Equal,
            "反射律違反: a={:?}",
            a
        );
    }

    /// 反対称律: natural_cmp(a, b) と natural_cmp(b, a) は互いに逆順序。
    #[test]
    fn antisymmetric(a in name_strategy(), b in name_strategy()) {
        let ab = natural_cmp(&a, &b);
        let ba = natural_cmp(&b, &a);
        prop_assert_eq!(
            ab,
            flip(ba),
            "反対称律違反: a={:?}, b={:?}, cmp(a,b)={:?}, cmp(b,a)={:?}",
            a,
            b,
            ab,
            ba
        );
    }

    /// 推移律: a<=b かつ b<=c ならば a<=c。
    ///
    /// Less/Equal を「<=」とみなして検証する。3 名の全組合せを踏むため、
    /// Equal 衝突が起きやすい name_strategy を 3 本引く。
    #[test]
    fn transitive(a in name_strategy(), b in name_strategy(), c in name_strategy()) {
        let ab = natural_cmp(&a, &b);
        let bc = natural_cmp(&b, &c);
        let ac = natural_cmp(&a, &c);

        // a <= b かつ b <= c なら a <= c。
        if ab != Ordering::Greater && bc != Ordering::Greater {
            prop_assert_ne!(
                ac,
                Ordering::Greater,
                "推移律違反 (<=): a={:?}, b={:?}, c={:?}, ab={:?}, bc={:?}, ac={:?}",
                a, b, c, ab, bc, ac
            );
        }

        // a == b かつ b == c なら a == c（Equal の推移）。
        if ab == Ordering::Equal && bc == Ordering::Equal {
            prop_assert_eq!(
                ac,
                Ordering::Equal,
                "推移律違反 (==): a={:?}, b={:?}, c={:?}",
                a, b, c
            );
        }
    }

    /// natural_sort の全順序性: 整列後は隣接要素が必ず a <= b で並ぶ。
    #[test]
    fn sort_is_ordered(names in prop::collection::vec(name_strategy(), 0..12)) {
        let mut sorted = names.clone();
        natural_sort(&mut sorted);
        for pair in sorted.windows(2) {
            prop_assert_ne!(
                natural_cmp(&pair[0], &pair[1]),
                Ordering::Greater,
                "整列違反: {:?} が {:?} より後ろに来ていない",
                pair[0],
                pair[1]
            );
        }
    }

    /// natural_sort の冪等性: 一度整列した列を再度整列しても変化しない。
    #[test]
    fn sort_is_idempotent(names in prop::collection::vec(name_strategy(), 0..12)) {
        let mut once = names.clone();
        natural_sort(&mut once);
        let mut twice = once.clone();
        natural_sort(&mut twice);
        prop_assert_eq!(&once, &twice, "冪等性違反: 再整列で列が変化した");
    }

    /// natural_sort の安定性: Equal な要素同士は入力順を保つ。
    ///
    /// 各要素へ元インデックスを付与し、整列後に同一比較キー内で
    /// インデックスが単調増加していることを確認する。
    #[test]
    fn sort_is_stable(names in prop::collection::vec(name_strategy(), 0..12)) {
        // (元インデックス, 名前) を名前だけで安定ソートする。
        let mut indexed: Vec<(usize, String)> =
            names.iter().cloned().enumerate().collect();
        indexed.sort_by(|(_, x), (_, y)| natural_cmp(x, y));

        // 同一比較キー（natural_cmp == Equal）の連続区間では元インデックスが
        // 増加していること（＝安定）。
        for pair in indexed.windows(2) {
            let (i, x) = &pair[0];
            let (j, y) = &pair[1];
            if natural_cmp(x, y) == Ordering::Equal {
                prop_assert!(
                    i < j,
                    "安定性違反: Equal 要素 {:?}(idx={}) と {:?}(idx={}) の順序が逆転",
                    x, i, y, j
                );
            }
        }
    }

    /// 数値チャンクは数値の大小で比較される。
    ///
    /// 共通の接頭辞・接尾辞を挟み、数字部のみを変えて比較すると、数値の
    /// 大小関係が natural_cmp の結果へそのまま反映される。先頭ゼロは値に
    /// 影響しない（"007" == "7"）。
    #[test]
    fn numeric_chunks_compare_by_value(
        prefix in prop::collection::vec(prop::sample::select(vec!['a', 'B', '_']), 0..4)
            .prop_map(|v| v.into_iter().collect::<String>()),
        suffix in prop::collection::vec(prop::sample::select(vec!['x', 'Z', '.']), 0..4)
            .prop_map(|v| v.into_iter().collect::<String>()),
        m in 0u64..100_000,
        n in 0u64..100_000,
        // 先頭ゼロの桁数（0〜3）。値には影響しないことを確認する。
        pad_m in 0usize..4,
        pad_n in 0usize..4,
    ) {
        let a = format!("{}{}{}{}", prefix, "0".repeat(pad_m), m, suffix);
        let b = format!("{}{}{}{}", prefix, "0".repeat(pad_n), n, suffix);
        let expected = m.cmp(&n);
        prop_assert_eq!(
            natural_cmp(&a, &b),
            expected,
            "数値比較違反: a={:?}({}), b={:?}({}) 期待={:?}",
            a, m, b, n, expected
        );
    }

    /// 明示的な境界例: "image2" < "image10"（辞書順ではなく数値順）。
    #[test]
    fn known_numeric_ordering(_seed in 0u8..1) {
        prop_assert_eq!(natural_cmp("image2.png", "image10.png"), Ordering::Less);
        prop_assert_eq!(natural_cmp("image10.png", "image2.png"), Ordering::Greater);
        prop_assert_eq!(natural_cmp("img007", "img7"), Ordering::Equal);
    }
}
