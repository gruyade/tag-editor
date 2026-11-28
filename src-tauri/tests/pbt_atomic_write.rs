// Feature: folder-upscaling, Property 13: Atomic_Write の全か無か
//
// Validates: Requirements 8.4, 10.1, 10.2, 10.3, 10.4, 10.6, 13.6
//
// 対象: `tag_editor_core::services::upscale_service::atomic_write`。
//
// プロパティ本文:
//   任意の個別画像保存の結末（成功／確定名が既存で衝突／親フォルダ不在による
//   保存失敗）について、成功時のみ確定名 Output_File が公開されて書き込んだバイト列と
//   完全一致し、それ以外では確定名 Output_File が公開されず（既存があれば衝突として
//   非上書きで内容不変）、当該操作が作成した未完了の一時ファイル（`.tmp`）は残らない。
//   一時ファイル名は同一 Output_Folder 内で一意であり、既存の同名一時ファイルを
//   壊さず別名を用いる。他画像の成功済み Output_File と入力画像は変更されない。
//
// ジェネレータ制約（本文が前提とする入力空間へ最小限に絞り、それぞれ正当化）:
//   - 結末（Outcome）は「新規成功」「既存 Output_File と衝突」「親フォルダ不在で失敗」の
//     3 種を等確率で踏み、成功公開・非上書き衝突・保存失敗の全分岐を網羅する。
//   - ファイル名は `.jpg`/`.png` 等の実在しうる basename プールから選び、拡張子の
//     大小混在も含めて Output_File 名の導出には影響しない（atomic_write は与えられた
//     確定名をそのまま用いる）ことを踏まえ、名前は分類に無関係な自由変数とする。
//   - バイト列は空〜数百バイトの任意列とし、書き込み内容の完全一致（成功時）と
//     既存内容の不変（衝突時）を検証できるようにする。
//   - 実体をファイルシステム上に作る必要があるため、毎回新規の一時ディレクトリを
//     Output_Folder として用いる。
//   - 「既存の一時ファイルを壊さない」ことを確認するため、各ケースで無関係な
//     `.tmp` ファイルを 1 つ先に置き、保存後もその内容が保持されることを検証する。

use proptest::prelude::*;
use std::fs;
use std::path::Path;
use tag_editor_core::error::AppErrorKind;
use tag_editor_core::services::upscale_service::atomic_write;
use tempfile::tempdir;

/// 個別画像保存の結末を表す生成器の 1 要素。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// 新規成功（Output_File 未存在 → 公開成功）。
    FreshSuccess,
    /// 確定名 Output_File が既存で衝突（非上書き・AlreadyExists）。
    ExistingCollision,
    /// 親フォルダ不在で保存失敗（一時ファイル作成に失敗）。
    MissingParent,
}

fn outcome_strategy() -> impl Strategy<Value = Outcome> {
    prop_oneof![
        Just(Outcome::FreshSuccess),
        Just(Outcome::ExistingCollision),
        Just(Outcome::MissingParent),
    ]
}

/// 確定名 Output_File のファイル名プール（拡張子の大小混在を含む）。
fn file_name_strategy() -> impl Strategy<Value = String> {
    prop::sample::select(vec![
        "photo.png",
        "image.JPG",
        "a.jpeg",
        "frame.GIF",
        "out.png",
        "pic.Jpg",
    ])
    .prop_map(str::to_owned)
}

/// 書き込むバイト列（空を含む任意長）。
fn bytes_strategy() -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(any::<u8>(), 0..256)
}

/// Output_Folder 直下の `.tmp` ファイル一覧を返す。
fn leftover_temp_files(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .expect("Output_Folder を読み取れる")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".tmp"))
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    /// Property 13: 成功時のみ確定名を書き込んだバイト列で公開し、衝突・保存失敗では
    /// 公開せず（既存は非上書きで不変）、いずれの結末でも当該操作が作った一時ファイルは
    /// 残らない。既存の無関係な `.tmp` は壊されない。
    #[test]
    fn atomic_write_is_all_or_nothing(
        outcome in outcome_strategy(),
        file_name in file_name_strategy(),
        bytes in bytes_strategy(),
        existing in bytes_strategy(),
    ) {
        let dir = tempdir().expect("一時ディレクトリ作成");
        let output_folder = dir.path();

        // 「既存の一時ファイルを壊さない」ことを確認するための無関係な .tmp。
        // 実装が試す命名（.{final_name}.{pid}.{nanos}.{seq}.tmp）とは別名にして、
        // 別名生成で回避されることと内容保持を検証する。
        let squatter = output_folder.join(".unrelated.squatter.tmp");
        fs::write(&squatter, b"SQUATTER").expect("既存一時ファイル作成");

        // 他画像の成功済み Output_File を模した無関係ファイル（不変であることを確認）。
        let bystander = output_folder.join("bystander.keep");
        fs::write(&bystander, b"BYSTANDER").expect("無関係ファイル作成");

        let result = match outcome {
            Outcome::FreshSuccess => {
                let output_file = output_folder.join(&file_name);
                atomic_write(&output_file, &bytes)
            }
            Outcome::ExistingCollision => {
                // 確定名 Output_File を事前に用意し、非上書きを検証する。
                let output_file = output_folder.join(&file_name);
                fs::write(&output_file, &existing).expect("既存 Output_File 作成");
                atomic_write(&output_file, &bytes)
            }
            Outcome::MissingParent => {
                // 親フォルダが存在しない確定名を与え、保存失敗させる。
                let output_file = output_folder.join("missing-dir").join(&file_name);
                atomic_write(&output_file, &bytes)
            }
        };

        match outcome {
            Outcome::FreshSuccess => {
                let output_file = output_folder.join(&file_name);
                prop_assert!(result.is_ok(), "新規成功は Ok を返すべき: {:?}", result);
                prop_assert_eq!(
                    result.as_ref().unwrap(),
                    &output_file,
                    "公開パスは確定名 Output_File に一致すべき"
                );
                // 書き込んだバイト列と完全一致する（要件 10.2）。
                prop_assert_eq!(
                    fs::read(&output_file).expect("公開 Output_File を読み取れる"),
                    bytes,
                    "公開内容が書き込んだバイト列と不一致"
                );
            }
            Outcome::ExistingCollision => {
                let output_file = output_folder.join(&file_name);
                let error = result.unwrap_err();
                // 非上書きで AlreadyExists（要件 8.4）。
                prop_assert_eq!(
                    error.kind,
                    AppErrorKind::AlreadyExists,
                    "既存 Output_File との衝突は AlreadyExists であるべき"
                );
                // 既存内容は変更されない。
                prop_assert_eq!(
                    fs::read(&output_file).expect("既存 Output_File を読み取れる"),
                    existing,
                    "衝突時に既存 Output_File が変更された"
                );
            }
            Outcome::MissingParent => {
                let output_file = output_folder.join("missing-dir").join(&file_name);
                prop_assert!(
                    result.is_err(),
                    "親フォルダ不在の保存は Err を返すべき"
                );
                // 確定名 Output_File は公開されない（要件 10.3, 10.6, 13.6）。
                prop_assert!(
                    !output_file.exists(),
                    "保存失敗時に確定名 Output_File が公開された"
                );
            }
        }

        // いずれの結末でも、当該操作が作成した一時ファイル（.tmp）は残らない（全か無か）。
        // 事前に置いた無関係な squatter（.tmp）は数に含めず内容も保持されるべき。
        let leftovers = leftover_temp_files(output_folder);
        prop_assert_eq!(
            leftovers,
            vec![".unrelated.squatter.tmp".to_owned()],
            "当該操作の一時ファイルが残存、または既存一時ファイルが壊された: outcome={:?}",
            outcome
        );
        // 既存の無関係な一時ファイルは壊されない（要件 10.1）。
        prop_assert_eq!(
            fs::read(&squatter).expect("既存一時ファイルを読み取れる"),
            b"SQUATTER".to_vec(),
            "既存の無関係な一時ファイルが壊された"
        );
        // 無関係な既存ファイル（他画像の成功済み Output_File 相当）は不変。
        prop_assert_eq!(
            fs::read(&bystander).expect("無関係ファイルを読み取れる"),
            b"BYSTANDER".to_vec(),
            "無関係な既存ファイルが変更された"
        );
    }
}
