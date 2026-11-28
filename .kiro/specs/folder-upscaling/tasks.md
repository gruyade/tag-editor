# Implementation Plan: Folder_Upscaling

## Overview

design.md の 3 層構成（純粋ロジック `logic::` → サービス `services::upscale_service` → コマンドアダプタ `commands::adapters`）に沿って、依存順に段階実装する。各タスクは前タスクの成果へ積み上げ、最後に UI・コマンド境界へ結線して孤立コードを残さない。

実装言語は既存 Core と同じ Rust（`src-tauri/src` 配下の `logic/` `services/` `commands/` モジュール）と静的 JavaScript UI（`frontend/`）。design.md の Data Models・Components を DTO・トレイト・関数として写す。

PBT は `proptest` を採用し、既存慣習どおり `src-tauri/tests/pbt_*.rs` へ 1 プロパティ = 1 ファイルで配置、各ファイル冒頭へタグ `Feature: folder-upscaling, Property {N}: {本文}` を付す。最低 100 反復（`ProptestConfig::with_cases(100)` 以上）で実行する。UI 表示・実画像デコード・スレッド起動・時間依存進捗は snapshot / 手動 / 統合スモークで確認する（design.md「Testing Strategy」）。

コメント・docstring は日本語で記述する。

## Tasks

- [x] 1. モジュール骨格と DTO/モデル定義
  - [x] 1.1 純粋ロジックモジュールの雛形を追加
    - `src-tauri/src/logic/upscale_geom.rs` と `src-tauri/src/logic/natural_order.rs` を新規作成し、関数シグネチャ（`scale_by_dims` / `scale_to_scale` / `scale_to_resize_dims` / `crop_to_fit_origin` / `blend_pixels` / `natural_cmp` / `natural_sort`）を `todo!()` 本体で定義する
    - `src-tauri/src/logic/mod.rs` へ `pub mod upscale_geom;` `pub mod natural_order;` を追加し、用途を日本語コメントで注記する
    - _Requirements: 4, 5, 6, 2.5, 15.5_
  - [x] 1.2 Folder_Upscaling の DTO・ドメインモデルを定義
    - design.md「Data Models」の型（`UpscaleMode` / `SourceSelection` / `UpscaleRequest` / `UpscaleSettings` / `ExclusionReason` / `Excluded` / `EnumerationResult` / `PlannedItem` / `Preflight` / `UpscaleProgress` / `ItemMessage` / `ItemOutcome` / `UpscaleReport` / `UpscalerReady` / `UpscalerInfo`）を `serde` 派生付きで定義する（配置は `models.rs` か新規 `src-tauri/src/services/upscale_service.rs` 内モジュール、既存 `models.rs` の流儀に合わせる）
    - 既存 `Progress` / `OperationReport` は変更しないことをコメントで明示する（設計判断参照）
    - _Requirements: 2.1, 2.2, 2.3, 3.1, 6.1, 7.4, 8.1, 11.2, 11.3, 14.1, 14.2_

- [x] 2. 純粋ロジック: 寸法計算・中央切り出し・画素混合（upscale_geom）
  - [x] 2.1 Scale_By 寸法計算を実装
    - `scale_by_dims` を実装。`max_side_length==0` または長辺 ≤ 制限なら指定倍率で `floor` 拡大、超過時は長辺 = `max_side_length`・短辺 = `floor(max_side_length × 入力短辺 / 入力長辺)`。Crop_To_Fit は生成しない
    - _Requirements: 4.1, 4.2, 4.3, 4.4, 4.5, 4.6_
  - [x] 2.2 Scale_By 寸法計算のプロパティテスト
    - **Property 3: Scale_By の寸法計算と長辺制限**
    - **Validates: Requirements 4.1, 4.2, 4.3, 4.4, 4.5, 4.6**
  - [x] 2.3 Scale_To の倍率・リサイズ寸法を実装
    - `scale_to_scale`（`max(target_w/input_w, target_h/input_h)`、1 未満補正なし）と `scale_to_resize_dims`（`ceil` 拡大、目標以上）を実装
    - _Requirements: 5.1, 5.2, 5.4, 5.5_
  - [x] 2.4 Scale_To 倍率のプロパティテスト
    - **Property 4: Scale_To の倍率（1 未満を補正しない）**
    - **Validates: Requirements 5.1**
  - [x] 2.5 Scale_To リサイズ寸法のプロパティテスト
    - **Property 5: Scale_To のリサイズ寸法と目標下限**
    - **Validates: Requirements 5.2, 5.4, 5.5**
  - [x] 2.6 Crop_To_Fit 中央切り出し座標を実装
    - `crop_to_fit_origin`（`floor((resize - target)/2)`、非負・矩形内包・出力 = 目標寸法）を実装
    - _Requirements: 5.3, 5.6_
  - [x] 2.7 Crop_To_Fit 座標のプロパティテスト
    - **Property 6: Crop_To_Fit の中央切り出し座標**
    - **Validates: Requirements 5.3, 5.6**
  - [x] 2.8 画素混合を実装
    - `blend_pixels`（各チャンネル `round(main*(1-rate)+secondary*rate)`、0〜255、rate=0 で main・rate=1 で secondary、同一長前提）を実装
    - _Requirements: 6.3, 6.7, 6.8_
  - [x] 2.9 画素混合のプロパティテスト
    - **Property 7: 画素混合と Secondary_Rate の境界**
    - **Validates: Requirements 6.3, 6.7, 6.8**

- [x] 3. 純粋ロジック: 自然順比較（natural_order）
  - [x] 3.1 Natural_Name_Order を実装
    - `natural_cmp`（数値部は数値・非数値部は大小無視で比較する全順序）と `natural_sort`（安定・冪等ソート）を実装
    - _Requirements: 2.5, 15.5_
  - [x] 3.2 自然順のプロパティテスト
    - **Property 2: Natural_Name_Order の全順序と決定性**
    - **Validates: Requirements 2.5, 15.5**

- [x] 4. 設定検証とパス導出（純粋関数）
  - [x] 4.1 設定妥当性検証を実装
    - Scale_By/Scale_To 排他・数値範囲・刻み・Secondary_Rate・Secondary 必須条件・Main 必須・Scale_To での Max_Side_Length 不送信を判定し、崩れたら `InvalidInput` を返す純粋述語を `upscale_service`（または `logic`）へ実装する
    - _Requirements: 3.1, 3.2, 3.3, 3.4, 3.5, 3.6, 3.7, 3.8, 3.9, 3.10, 6.2_
  - [x] 4.2 設定妥当性のプロパティテスト
    - **Property 8: 設定妥当性の同値条件**
    - **Validates: Requirements 3.1, 3.2, 3.3, 3.4, 3.5, 3.6, 3.7, 3.8, 3.9, 3.10, 6.2**
  - [x] 4.3 パス正規化と Output_File 名導出を実装
    - Source_Folder / Output_Folder を正規化した絶対パスへ確定（冪等）する関数と、入力画像から `元 basename + 元拡張子` の Output_File パスを導出する関数を実装する（自動連番・別名なし）
    - _Requirements: 7.1, 7.4, 8.3_
  - [x] 4.4 パス正規化・同一入出力拒否のプロパティテスト
    - **Property 9: パス正規化の冪等性と同一入出力の拒否**
    - **Validates: Requirements 7.1, 7.5**
  - [x] 4.5 Output_File 名導出のプロパティテスト
    - **Property 10: Output_File 名の導出**
    - **Validates: Requirements 7.4, 8.3**

- [x] 5. Upscaler トレイト・モック・Registry
  - [x] 5.1 Upscaler / UpscalerRegistry トレイトを定義
    - `trait Upscaler`（`name` / `ready` / `upscale`）と `trait UpscalerRegistry`（`list` / `get`）を定義する。ダウンロード・インストール・カタログ API は持たせず、local-model-management の `Model_Catalog` / `Model_Dir` / `Download_Operation` へ依存しない（型設計で担保）
    - _Requirements: 6.1, 6.11, 13.2_
  - [x] 5.2 テスト用モック Upscaler と Registry を実装
    - 呼出記録・遅延注入・変換失敗注入・Ready 状態切替が可能なモック `Upscaler` と、空/非空を切り替えられるモック `UpscalerRegistry` を実装する（PBT・統合テストで再利用）
    - _Requirements: 6.5, 6.6, 6.9, 6.10, 13.1_

- [x] 6. フォルダ列挙（enumerate_targets）
  - [x] 6.1 enumerate_targets を実装
    - Source_Folder 直下のみ（非再帰）を走査し、`.` 始まり除外・大小無視で `.jpg/.jpeg/.png/.gif` 一致を対象へ、`.mp4`・隠し名・対応外を除外一覧（パス + 理由）へ記録し、Natural_Name_Order で固定する。フォルダ不在・非フォルダ・読取不可は `NotFound`/`AccessDenied` を返す
    - _Requirements: 2.4, 2.5, 2.6, 2.7, 2.8, 9.1, 9.8, 14.3_
  - [x] 6.2 列挙述語のプロパティテスト
    - **Property 1: 列挙述語の同値と分割**
    - **Validates: Requirements 2.4, 2.6, 9.1, 9.8, 14.3**
  - [x] 6.3 列挙のエラー系ユニットテスト
    - フォルダ不在・非フォルダ・読取不可で `NotFound`/`AccessDenied` を返し対象を作らないこと
    - _Requirements: 2.7, 2.8_

- [x] 7. Preflight フェーズ
  - [x] 7.1 preflight を実装
    - 正規化 → 同一入出力拒否（`InvalidInput`）→ 設定検証 → Registry 空/Ready 検証（`ModelLoad`/`Unsupported`）→ Output_Folder 作成・ディレクトリ/読取/書込検証（検証用ファイル作成削除）→ 対象確定（Natural_Name_Order・0 件印）→ Output_File 衝突固定記録 → メモリ不足検出、を画像非変換で実行し `Preflight`/`AppError` を返す
    - タスク 4・6 の純粋関数と Registry を結線する
    - _Requirements: 2.9, 6.9, 6.10, 7.1, 7.2, 7.3, 7.5, 7.6, 7.8, 8.1, 8.2, 11.10, 13.1, 13.3, 13.4, 14.7_
  - [x] 7.2 対象確定（生成物を入力へ足さない）のプロパティテスト
    - **Property 11: Preflight の対象確定（生成物を入力へ足さない）**
    - **Validates: Requirements 7.6**
  - [x] 7.3 衝突固定・再実行安全のプロパティテスト
    - **Property 12: 既存 Output_File の衝突固定（非上書き・再実行安全）**
    - **Validates: Requirements 8.1, 8.2, 8.3, 8.5, 8.6, 15.3, 15.4**
  - [x] 7.4 Preflight 失敗の副作用ゼロのプロパティテスト
    - **Property 14: Preflight 失敗の副作用ゼロ**
    - **Validates: Requirements 10.5, 13.4**
  - [x] 7.5 Preflight のエッジ・エラー系ユニットテスト
    - 対象 0 件で `empty=true`・処理非開始、Registry 空/not ready で全体エラー、メモリ不足で Report を作らないこと
    - _Requirements: 2.9, 6.9, 6.10, 13.1, 13.3, 14.7_

- [x] 8. Atomic_Write
  - [x] 8.1 atomic_write を実装
    - 同一 Output_Folder 内へ一意な一時ファイル名（既存同名を壊さず別名）を作り、完全書込後に確定名 Output_File 非存在を確認して rename で公開。いずれかの失敗で一時ファイル削除・Output_File 非公開
    - _Requirements: 8.4, 10.1, 10.2, 10.3, 10.6, 13.6_
  - [x] 8.2 Atomic_Write 全か無かのプロパティテスト
    - **Property 13: Atomic_Write の全か無か**
    - **Validates: Requirements 8.4, 10.1, 10.2, 10.3, 10.4, 10.6, 13.6**

- [x] 9. 個別画像処理（process_one_image）
  - [x] 9.1 process_one_image を実装
    - 読込・`.gif` 先頭フレーム・RGB/RGBA 正規化 → 確定名 Output_File 再確認（衝突記録）→ Main 変換 → `Secondary_Rate>0` なら同一元画像へ Secondary 変換して `blend_pixels` 混合 → JPEG 出力時は透過を黒背景合成・同形式はアルファ保持 → `atomic_write` 保存。各失敗は個別失敗（入出力パス + 理由）として `ItemOutcome` を返す
    - タスク 2・5・8 を結線する
    - _Requirements: 6.3, 6.5, 6.6, 6.7, 6.8, 8.4, 9.1, 9.2, 9.3, 9.4, 9.5, 9.7, 10.4, 13.5, 13.6_
  - [x] 9.2 色モード正規化・アルファ扱いのプロパティテスト
    - **Property 17: 色モード正規化と保存経路のアルファ扱い**
    - **Validates: Requirements 9.3, 9.4, 9.5**
  - [x] 9.3 実画像デコードの統合ユニットテスト
    - `.gif` 先頭フレームのみ処理・アニメ非引継、Metadata 欠落だけでは失敗にしないこと（各 1〜3 例）
    - _Requirements: 9.2, 9.6_

- [x] 10. run_upscale オーケストレーション
  - [x] 10.1 run_upscale を実装
    - 確定 Preflight をもとに、初期（done=0/current=None）・開始（current=Some(先頭)）・各終端（done を 1 増加）の `UpscaleProgress` を通知しつつ、画像開始直前でキャンセル確認しながら `process_one_image` を入力順に実行し、成功/衝突/失敗/キャンセルを相互排他集計して `UpscaleReport` を返す（`&mut dyn FnMut(UpscaleProgress)` と `CancelRegistry` の共有 `AtomicBool` を踏襲）
    - _Requirements: 11.3, 11.4, 11.5, 12.2, 12.3, 12.4, 12.5, 12.6, 13.5, 14.1, 14.2, 14.4, 14.6_
  - [x] 10.2 結末分類・キャンセル境界のプロパティテスト
    - **Property 15: 結末分類の網羅・排他とキャンセル境界**
    - **Validates: Requirements 12.2, 12.3, 12.4, 12.6, 13.5, 14.1, 14.2, 14.4, 14.6**
  - [x] 10.3 進捗系列単調性のプロパティテスト
    - **Property 16: 進捗系列の単調性と各画像 1 回**
    - **Validates: Requirements 11.3, 11.4, 11.5**

- [x] 11. Checkpoint - Ensure all tests pass
  - Ensure all tests pass, ask the user if questions arise.

- [x] 12. コマンド境界アダプタ
  - [x] 12.1 list_upscalers コマンドを実装
    - `#[tauri::command] list_upscalers()` を Registry の `list()` へ委譲するアダプタとして実装し、`commands::mod` へ登録する
    - _Requirements: 6.1_
  - [x] 12.2 start_upscale コマンドを実装
    - Selection_Mode 由来の対象解決（Current_Folder 全件/選択集合、Input_Folder は選択無視で直下全件）を行い、別スレッド（`std::thread::spawn`）で `preflight` → `run_upscale` を起動し、`upscale://progress` で `UpscaleProgress` を emit、完了で `UpscaleReport` を返す。Preflight 拒否時は Running へ遷移させず全体エラー/0 件 Report を返す。再実行は毎回新しい operation_id で入力を再列挙する
    - タスク 6・7・10 を結線する
    - _Requirements: 2.1, 2.2, 2.3, 11.1, 11.2, 11.10, 14.7, 15.2, 15.6_
  - [x] 12.3 cancel_operation を再利用配線
    - 既存 `cancel_operation` / `CancelRegistry::request_cancel` を Folder_Upscaling の operation_id で使えるよう結線する（新規実装なし・配線のみ）
    - _Requirements: 12.1_
  - [x] 12.4 コマンド配線の統合スモークテスト
    - `start_upscale` が別スレッドで preflight→run_upscale を起動し UI を塞がないこと、`Secondary_Rate>0` で Main/Secondary が同一元画像・同一設定を受け rate=0 で Secondary 未呼出、1 秒超で 1 秒以内間隔の進捗通知、`cancel_operation` が画像境界で観測されること、再実行が新 operation_id で再列挙すること（モック Upscaler で各 1〜3 例）
    - _Requirements: 6.3, 6.5, 6.6, 11.1, 11.6, 12.1, 15.2, 15.6_

- [x] 13. フロントエンド UI（frontend/）
  - [x] 13.1 Folder_Upscaling パネルを実装
    - `frontend/` へ入力元切替（Current_Folder / Input_Folder 排他）、Output_Folder 入力、Scale_By（倍率・Max_Side_Length）/ Scale_To（目標幅・高さ・Crop_To_Fit）切替表示、Main/Secondary_Upscaler・Secondary_Rate、実行/キャンセルの UI 要素を追加する。Single Image / アップロード列 / 動画入力は出さない
    - _Requirements: 1.1, 1.2, 1.3, 1.4, 1.5, 1.6, 1.7, 3.5_
  - [x] 13.2 Upscaler 一覧と Ready 表示を実装
    - `list_upscalers` を呼び、名称と Upscaler_Ready 状態を表示・一覧更新できるようにする
    - _Requirements: 6.1_
  - [x] 13.3 進捗・現在ファイル・実行状態遷移を実装
    - `upscale://progress` を購読し進捗率（0 件は 0%）と現在ファイルを表示、Running 中は実行無効・キャンセル有効、完了/失敗/キャンセルで実行有効・キャンセル無効へ遷移し、同一 operation_id のイベントのみ表示する
    - _Requirements: 11.7, 11.8, 11.9, 11.10_
  - [x] 13.4 Operation_Report 表示と再実行状態保持を実装
    - 対象/除外/成功/衝突/失敗/キャンセルを別件数で表示し、各メッセージを入出力パスへ関連付け、0 件（選択0/空/全除外）を成功と区別、再実行 Report を新 operation_id で前回と区別する。最後の入力元・出力先・全設定・Upscaler・Secondary_Rate を保持する
    - _Requirements: 14.5, 14.6, 14.7, 15.1, 15.7_

- [x] 14. Final checkpoint - Ensure all tests pass
  - Ensure all tests pass, ask the user if questions arise.

- [x] 15. Scale_By の出力寸法 1 未満補正（仕様変更）
  - [x] 15.1 scale_by_dims に max(1, …) 補正を実装
    - `src-tauri/src/logic/upscale_geom.rs` の `scale_by_dims` で、4.1/4.2 の `floor(入力寸法 × 倍率)` と 4.4 の短辺 `floor(Max_Side_Length × 入力短辺 / 入力長辺)` を `max(1, …)` に変更し、出力の幅・高さを常に 1 以上にする（反例 `(1, 201, 1.0, 8) → (1, 8)`）
    - 関数の docstring を現仕様（1 補正時はアスペクト比が厳密には保たれない）へ更新する
    - _Requirements: 4.1, 4.2, 4.4, 4.6, 4.7_
  - [x] 15.2 pbt_scale_by_dims.rs のプロパティテストと回帰ファイルを更新
    - `src-tauri/tests/pbt_scale_by_dims.rs` の 2 プロパティ（`output_is_positive_and_not_cropped` ほか）の期待式を `max(1, floor(…))` に合わせ、出力が常に 1 以上であることを検証する。タグを Property 3 の現本文へ更新する
    - 反例 `(w=1, h=201, scale=1.0, max_side_length=8)` を固定例の単体テスト（期待値 `(1, 8)`）として追加する
    - 既存の `proptest-regressions` ファイルは削除せず保持し、保存済みシードが新仕様で通ることを確認する（ファイルは変更せずコミット対象に含める）
    - **Property 3: Scale_By の寸法計算・長辺制限・1 未満補正**
    - **Validates: Requirements 4.1, 4.2, 4.3, 4.4, 4.5, 4.6, 4.7**

- [x] 16. Scale_To の 0 許容・片方 0 フィット・引き伸ばし（仕様変更）
  - [x] 16.1 Scale_To の寸法計算ロジックを実装
    - `src-tauri/src/logic/upscale_geom.rs` へ `scale_to_stretch_dims`、`scale_to_fit_one_side_dims`（floor・算出側 1 未満は 1）、`scale_to_output_dims`（`ScaleToPlan { resize, crop }`。両方非 0 かつ Crop_To_Fit 有効は ceil リサイズ＋中央切り出し、無効は引き伸ばし、片方 0 はフィットで crop なし）を実装する。既存の `scale_to_scale` / `scale_to_resize_dims` / `crop_to_fit_origin` は両方非 0・Crop_To_Fit 有効経路専用として維持し、docstring を更新する
    - _Requirements: 5.1, 5.2, 5.3, 5.4, 5.5, 5.6, 5.7_
  - [x] 16.2 設定検証で目標寸法の 0 を許容し両方 0 を拒否
    - `upscale_service`（または `logic`）の設定妥当性述語で、目標幅・目標高さを「0、または 64〜8192 の 8 刻み」として受理し、両方 0 を `InvalidInput` で拒否する。片方 0 で `crop_to_fit == true` が送信されても拒否せず受理する（実効 false として扱う）
    - _Requirements: 3.3, 3.7, 3.11, 5.7_
  - [x] 16.3 パイプラインとコマンド境界へ結線
    - `process_one_image` / `Upscaler` へ渡す寸法決定を `scale_to_output_dims` 経由に統一し、片方 0 では Crop_To_Fit を適用せず、両方非 0 かつ Crop_To_Fit 無効では目標寸法へ引き伸ばす。`UpscaleMode::ScaleTo` の docstring と `start_upscale` / `preflight` の経路を更新する
    - _Requirements: 5.1, 5.2, 5.3, 5.4, 5.5, 5.6, 5.7, 6.6_
  - [x] 16.4 Scale_To 倍率のプロパティテストを更新
    - 既存 `pbt_*` の Property 4 テストの入力生成を「ともに非 0 の目標寸法」に限定し、タグ本文を更新する
    - **Property 4: Scale_To の倍率（1 未満を補正しない）**
    - **Validates: Requirements 5.1**
  - [x] 16.5 Crop_To_Fit 有効時のリサイズ寸法・切り出し座標のプロパティテストを更新
    - 既存 Property 5 のテストを `scale_to_output_dims`（`crop_to_fit == true`）経由で ceil リサイズ・目標以上を検証する内容へ更新し、Property 6 のタグの Validates を要件 5.3 へ更新する
    - **Property 5: Crop_To_Fit 有効時のリサイズ寸法と目標下限**
    - **Property 6: Crop_To_Fit の中央切り出し座標**
    - **Validates: Requirements 5.2, 5.3**
  - [x] 16.6 Scale_To 引き伸ばしと片方 0 フィットのプロパティテストを追加
    - `src-tauri/tests/` へ 1 プロパティ = 1 ファイルで追加する（極端な縦横比・片方 0・片方 0 で `crop_to_fit == true` を含める）
    - **Property 18: Scale_To 引き伸ばし（Crop_To_Fit 無効・両方非 0）**
    - **Validates: Requirements 5.4**
    - **Property 19: Scale_To 片方 0 のフィット**
    - **Validates: Requirements 5.5, 5.6, 5.7**
  - [x] 16.7 設定妥当性のプロパティテストを更新
    - 既存 Property 8 のテストへ、目標寸法の 0（片方／両方）、1〜63 などの範囲外、刻み外しの生成を追加し、受理条件の同値判定を更新する。`scale_to_output_dims` の具体例（目標幅 512・目標高さ 0・入力 1000×500 → 512×256）を単体テストで追加する
    - **Property 8: 設定妥当性の同値条件**
    - **Validates: Requirements 3.1, 3.2, 3.3, 3.4, 3.5, 3.6, 3.7, 3.8, 3.9, 3.10, 3.11, 6.2**

- [x] 17. フロントエンドの目標幅/高さ 0 許容
  - [x] 17.1 目標幅/高さ入力で 0 を許容し Crop_To_Fit を連動無効化
    - `frontend/` の Scale_To 目標幅・目標高さ入力の min を 0 にし、0 または 64〜8192 の 8 刻みを受け付ける。両方 0 の場合は実行前にインラインエラーを表示して送信しない。どちらかが 0 の間は Crop_To_Fit を無効化して `false` を送信する
    - _Requirements: 1.6, 1.8, 3.3, 3.11, 5.7_
  - [x] 17.2 Playwright テストを追加
    - `tests/gui/` へ、目標幅 0 入力で Crop_To_Fit が無効化されること、両方 0 で実行できないこと、0 を解除すると Crop_To_Fit が再び有効化されることを検証するテストを追加する
    - _Requirements: 1.6, 1.8, 3.3, 3.11_

- [x] 18. Final checkpoint - Ensure all tests pass
  - Ensure all tests pass, ask the user if questions arise.

## Notes

- `*` 付きサブタスクは任意（テスト）で、MVP では省略可。コア実装タスクは省略しない。
- 各タスクは design.md の Components / Data Models / Correctness Properties を参照し、要件 ID で追跡可能にしている。
- Property 1〜19 は 1 プロパティ = 1 テストで実装し、タグ `Feature: folder-upscaling, Property {N}: {本文}`・最低 100 反復とする。
- UI 表示・実画像デコード・スレッド起動・時間依存進捗・Upscaler 資産の不流用は snapshot / 手動 / 統合スモークで確認する（design.md「PBT を用いない領域」）。
- 既存 `Progress` / `OperationReport` / `CancelRegistry` / `ProgressEmitter` / `AppError` を踏襲し、進捗・結果 DTO のみ新設する。

## Task Dependency Graph

```json
{
  "waves": [
    { "id": 0, "tasks": ["1.1", "1.2"] },
    { "id": 1, "tasks": ["2.1", "2.3", "2.6", "2.8", "3.1", "4.1", "4.3", "5.1"] },
    { "id": 2, "tasks": ["2.2", "2.4", "2.5", "2.7", "2.9", "3.2", "4.2", "4.4", "4.5", "5.2", "6.1"] },
    { "id": 3, "tasks": ["6.2", "6.3", "7.1", "8.1"] },
    { "id": 4, "tasks": ["7.2", "7.3", "7.4", "7.5", "8.2", "9.1"] },
    { "id": 5, "tasks": ["9.2", "9.3", "10.1"] },
    { "id": 6, "tasks": ["10.2", "10.3", "12.1", "12.2", "12.3"] },
    { "id": 7, "tasks": ["12.4", "13.1", "13.2"] },
    { "id": 8, "tasks": ["13.3", "13.4"] },
    { "id": 9, "tasks": ["15.1"] },
    { "id": 10, "tasks": ["15.2", "16.1"] },
    { "id": 11, "tasks": ["16.2", "16.4", "16.5", "16.6"] },
    { "id": 12, "tasks": ["16.3", "16.7"] },
    { "id": 13, "tasks": ["17.1"] },
    { "id": 14, "tasks": ["17.2"] }
  ]
}
```
