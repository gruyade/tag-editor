//! ファイル名の自然順比較・ソートを担う純粋ロジック。
//!
//! 数値部分を数値として比較し、その他の部分を大文字小文字を区別せず比較する。

use std::cmp::Ordering;

/// 名前を数値チャンクと文字チャンクへ分割した1要素。
#[derive(Clone, Copy)]
struct Chunk<'a> {
    text: &'a str,
    is_numeric: bool,
}

/// 文字列を連続する数字／非数字のチャンクへ分割する。
fn split_chunks(value: &str) -> Vec<Chunk<'_>> {
    let mut chunks = Vec::new();
    let mut start = 0;
    let mut is_numeric = None;

    for (index, character) in value.char_indices() {
        let character_is_numeric = character.is_ascii_digit();
        match is_numeric {
            Some(current_kind) if current_kind != character_is_numeric => {
                chunks.push(Chunk {
                    text: &value[start..index],
                    is_numeric: current_kind,
                });
                start = index;
                is_numeric = Some(character_is_numeric);
            }
            None => is_numeric = Some(character_is_numeric),
            _ => {}
        }
    }

    if let Some(current_kind) = is_numeric {
        chunks.push(Chunk {
            text: &value[start..],
            is_numeric: current_kind,
        });
    }

    chunks
}

/// 大文字小文字を区別しない Unicode 文字列比較を行う。
fn case_insensitive_cmp(a: &str, b: &str) -> Ordering {
    let a_lower: String = a.chars().flat_map(char::to_lowercase).collect();
    let b_lower: String = b.chars().flat_map(char::to_lowercase).collect();
    a_lower.cmp(&b_lower)
}

/// 数値チャンクを桁あふれなしで数値として比較する。
fn numeric_cmp(a: &str, b: &str) -> Ordering {
    let a_normalized = a.trim_start_matches('0');
    let b_normalized = b.trim_start_matches('0');
    let a_normalized = if a_normalized.is_empty() {
        "0"
    } else {
        a_normalized
    };
    let b_normalized = if b_normalized.is_empty() {
        "0"
    } else {
        b_normalized
    };

    a_normalized
        .len()
        .cmp(&b_normalized.len())
        .then_with(|| a_normalized.as_bytes().cmp(b_normalized.as_bytes()))
}

/// 2 つのチャンクを Natural_Name_Order の規則で比較する。
fn chunk_cmp(a: Chunk<'_>, b: Chunk<'_>) -> Ordering {
    match (a.is_numeric, b.is_numeric) {
        (true, true) => numeric_cmp(a.text, b.text),
        _ => case_insensitive_cmp(a.text, b.text),
    }
}

/// 2 つの名前を Natural_Name_Order の規則で比較する。
///
/// 数値チャンクは整数値として比較するため、任意長の数字でも扱える。
/// 同じ大小無視文字列または同じ数値のチャンクは `Equal` とし、安定ソートで
/// 入力順を保持する。
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let a_chunks = split_chunks(a);
    let b_chunks = split_chunks(b);

    for (a_chunk, b_chunk) in a_chunks.iter().zip(b_chunks.iter()) {
        let ordering = chunk_cmp(*a_chunk, *b_chunk);
        if ordering != Ordering::Equal {
            return ordering;
        }
    }

    a_chunks.len().cmp(&b_chunks.len())
}

/// 名前列を Natural_Name_Order の安定な順序でソートする。
pub fn natural_sort(names: &mut [String]) {
    names.sort_by(|a, b| natural_cmp(a, b));
}

#[cfg(test)]
mod tests {
    use super::{natural_cmp, natural_sort};
    use std::cmp::Ordering;

    #[test]
    fn compares_numeric_chunks_by_value() {
        assert_eq!(natural_cmp("image2.png", "image10.png"), Ordering::Less);
        assert_eq!(natural_cmp("image10.png", "image2.png"), Ordering::Greater);
    }

    #[test]
    fn compares_text_chunks_without_case_sensitivity() {
        assert_eq!(natural_cmp("PhotoA.png", "photoa.png"), Ordering::Equal);
        assert_eq!(natural_cmp("Ä2.png", "ä10.png"), Ordering::Less);
    }

    #[test]
    fn natural_sort_is_stable_and_idempotent() {
        let mut names = vec![
            "image10.png".to_owned(),
            "image2.png".to_owned(),
            "IMAGE02.png".to_owned(),
            "image1.png".to_owned(),
        ];
        natural_sort(&mut names);
        assert_eq!(
            names,
            vec!["image1.png", "image2.png", "IMAGE02.png", "image10.png"]
        );

        let sorted = names.clone();
        natural_sort(&mut names);
        assert_eq!(names, sorted);
    }

    #[test]
    fn handles_empty_and_prefix_names() {
        let mut names = vec!["file1a".to_owned(), "".to_owned(), "file1".to_owned()];
        natural_sort(&mut names);
        assert_eq!(names, vec!["", "file1", "file1a"]);
    }
}
