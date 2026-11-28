# Implementation Plan: PTH_Upscaler_Inference

> **【廃止】** 本 spec は onnx-gpu-inference spec により置換され、未実装のまま廃止された。文書は経緯として残す。

## Overview

design.md の構成（純粋ロジック `logic::upscale_tiles` → 読込 `services::pth_loader` → モデル `services::sr_models` → エンジンと Registry `services::upscaler_engine` → Prepare_Step と Heartbeat（`upscale_service` / `adapters`）→ `app.rs` 配線）に沿って、依存順に段階実装する。各タスクは前タスクの成果へ積み上げ、最後に `app.rs` で空 Registry を実 Registry へ置き換えて孤立コードを残さない。

実装言語は既存 Core と同じ Rust（`src-tauri/src` 配下の `logic/` / `services/` / `commands/` / `app.rs`）。推論ライブラリは `candle-core =0.11.1`（CPU のみ、feature なし）。フロントエンドの変更はない。

PBT は `proptest` を採用し、既存慣習どおり `src-tauri/tests/pbt_*.rs` へ配置する。1 プロパティ = 1 テスト（1 つの `proptest!`）とし、ファイルは design.md「プロパティテスト」の表に従う。各テストにはタグ `Feature: pth-upscaler-inference, Property {N}: {タイトル}` を付し、最低 100 反復（`ProptestConfig::with_cases(100)` 以上）で実行する。モデルを構築するテストは小さな構成と 20 画素以下の入力に限定する。実重みは CI で使わず、実重みの確認は `#[ignore]` の E2E に限る。

テストは「Weight_File の読み書き」に限りテスト専用の書き出し関数（`tests/support/pth_writer.rs`）を使い、本番コードに書き出し機能を持ち込まない。

コメント・docstring は日本語で記述する。

## Tasks

- [ ] 1. 依存追加・タイル計画・寸法関数
  - [ ] 1.1 `candle-core` と `zip`（dev）を依存へ追加
    - `src-tauri/Cargo.toml` の `[dependencies]` へ `candle-core = "=0.11.1"`（feature 指定なし）、`[dev-dependencies]` へ `zip = { version = "=9.5.1", default-features = false }` を追加する。コメントに、`.pth` 推論用であること、ONNX Runtime（`ort`）は `.pth` を読めないため併用しないこと、GPU feature は有効にしないことを日本語で記す
    - `cargo build` で `Cargo.lock` が更新されることを確認し、`cargo tree -i zip` で `candle-core` と dev-dependency の `zip` が同一版（9.5.1）であることを確認する
    - `cargo test --workspace --release` の既存テストが影響を受けないこと、`cargo clippy --lib -- -D warnings` が通ることを確認する
    - _Requirements: 12.1, 12.2, 12.3_
  - [ ] 1.2 `logic::upscale_tiles` を実装
    - 新規 `src-tauri/src/logic/upscale_tiles.rs` を作成し `logic/mod.rs` へ `pub mod upscale_tiles;` を追加する
    - `Rect` / `TilePlan` と `plan_tiles(width, height, tile_core, pad) -> Vec<TilePlan>` を design.md「Components and Interfaces 1」のとおり実装する（行優先順、幅・高さがともに `tile_core` 以下なら全体 1 タイル、`padded` は `core` を各方向 `pad` だけ拡張して画像内へクランプ、いずれかが 0 なら空）
    - 例示の単体テスト（`#[cfg(test)]`）として、1 タイル・端のタイル・`pad` が画像より大きい場合・幅 1 の薄いタイルを追加する
    - _Requirements: 5.2, 5.3, 5.4_
  - [ ] 1.3 `resize_dims_for_mode` を `upscale_geom` へ追加
    - `logic/upscale_geom.rs` に `pub fn resize_dims_for_mode(input_w, input_h, mode: &UpscaleMode) -> (u32, u32)` を追加する（Scale_By は `scale_by_dims`、Scale_To は `scale_to_output_dims(...).resize`）
    - 既存の `MockUpscaler` の寸法計算（`upscale_service.rs` のモック内）と同じ結果になることを単体テストで確認する。モックの実装は変更しない
    - _Requirements: 6.1, 6.2_
  - [ ] 1.4 タイル計画のプロパティテスト
    - `src-tauri/tests/pbt_upscale_tiles.rs`（Property 11 と 12 を各 1 つの `proptest!` で実装）
    - **Property 11: タイル計画の被覆**
    - **Property 12: タイル計画の拡張**
    - **Validates: Requirements 5.2, 5.3, 5.4**

- [ ] 2. Weight_File の読み込み
  - [ ] 2.1 テスト専用の `.pth` 書き出し関数を作成
    - 新規 `src-tauri/tests/support/pth_writer.rs`。最小の pickle（protocol 2）を手書きして Zip_Format（`archive/data.pkl` と `archive/data/<key>`、無圧縮、`zip` crate）と Legacy_Format（マジック数・プロトコル版・システム情報・本体・ストレージ鍵一覧・各ストレージの要素数 + 生データ）の Weight_File を書き出す
    - テンソルは `torch._utils._rebuild_tensor_v2` + `torch.FloatStorage` / `HalfStorage`、辞書は `collections.OrderedDict` 相当で出力する。採用キー（`params_ema` / `params` / なし）を指定でき、他方のキーにダミーの State_Dict を併記できる
    - 構成（RRDBNet の `nf` / `gc` / `blocks` / `in_ch`、SRVGGNetCompact の `nf` / `num_conv` / `scale`）から決定的なランダム重みの State_Dict を作る関数と、旧形式キー名への変換関数も置く
    - 実調査で確認した実ファイルの構造（`RealESRGAN_x4plus_anime_6B.pth` の `params_ema` + `OrderedDict`、`ESRGAN.pth` の protocol 1001 ヘッダ）と同じ構造を出力することを、writer 自身の単体テストで確認する
    - _Requirements: 1.1, 1.2, 1.10_
  - [ ] 2.2 `services::pth_loader` を実装
    - 新規 `src-tauri/src/services/pth_loader.rs` を作成し `services/mod.rs` へ登録する
    - `MAX_WEIGHT_FILE_BYTES`（512 MiB）、`StateDict`、`load_state_dict(path)` を design.md「Components and Interfaces 2」のとおり実装する。サイズ検査 → 先頭 4 バイトで形式判別 → Zip_Format は `candle_core::pickle::read_all_with_key` を `params_ema` → `params` → `None` の順に試行 → Legacy_Format は `Stack` / `Object::into_tensor_info` を再利用した自前読込（ストレージの要素数 × 要素サイズが残りサイズを超えたら `ModelLoad`）→ F16 / BF16 / F64 を F32 へ変換、整数型は除外 → 全体を `catch_unwind` で包む
    - State_Dict の選択規則を `Object` 上の純粋関数 `select_state_dict` に切り出し、Zip_Format と Legacy_Format で共有する。サイズ上限判定も純粋関数に切り出す
    - すべての失敗を対象パス付き `ModelLoad` にする
    - _Requirements: 1.1, 1.2, 1.3, 1.4, 1.5, 1.6, 1.7, 1.8, 1.9_
  - [ ] 2.3 Weight_File のプロパティテスト
    - `src-tauri/tests/pbt_pth_loader.rs`
    - **Property 1: Weight_File のラウンドトリップ**
    - **Property 2: 不正な入力でもパニックしない**
    - **Validates: Requirements 1.1, 1.2, 1.3, 1.4, 1.5, 1.6, 1.8, 1.10, 1.11**
  - [ ] 2.4 `pth_loader` の単体テスト
    - `pth_loader.rs` の `#[cfg(test)]`: 不在パス・空ファイル・テキスト・テンソルなしの辞書・ディレクトリが対象パス付き `ModelLoad` になること、サイズ上限判定の境界（ちょうど・+1・0）、`os.system` 相当の `GLOBAL` / `REDUCE` を含む悪意ある pickle で副作用（一時ファイル作成）が起きないこと
    - _Requirements: 1.7, 1.8, 1.9_

- [ ] 3. モデル構造と順伝播
  - [ ] 3.1 `services::sr_models` のキー検証とモデル構築を実装
    - 新規 `src-tauri/src/services/sr_models.rs` を作成し `services/mod.rs` へ登録する
    - `ModelFamily`、`family_for_id`（design.md「Data Models」の対応表）、`RrdbConfig` / `SrvggConfig`、`rename_legacy_rrdb_key`、`infer_rrdb_config`、`infer_srvgg_config`（期待キー集合との完全一致、形状検証、Native_Scale 導出、メッセージに欠落・不整合のキー名を含める）、`SrModel::from_state_dict`（宣言倍率との一致検証、旧形式キー変換の適用、`SrModel` の構築。`tile_pad()` は RRDBNet が 16、SRVGGNetCompact が `num_conv + 2`）を実装する。順伝播は 3.2 で実装するため、本タスクでは `forward` の枠のみ置く
    - _Requirements: 2.1, 2.2, 2.3, 2.4, 2.5, 2.6, 2.7, 2.8, 2.9, 2.10, 5.6_
  - [ ] 3.2 順伝播とテンソル補助関数を実装
    - `sr_models.rs` に RRDBNet（RDB / RRDB / `conv_first` → body → `conv_body` → 最近傍 2 倍 × 2 → `conv_hr` → `conv_last`、LeakyReLU 0.2 は `relu(x) + 0.2 × (x − relu(x))`、残差係数 0.2）、Native_Scale 2 の PixelUnshuffle 前処理と奇数寸法の複製パディング・切り詰め（`pad_with_same` / `narrow`）、SRVGGNetCompact（PReLU は `relu(x) + w × (x − relu(x))`、PixelShuffle、入力の最近傍拡大の加算）を実装する
    - `pixel_shuffle` / `pixel_unshuffle`（`reshape` → `permute` → `contiguous` → `reshape`）と、F32 → 8 ビット変換 `quantize_unit_f32`（`round(clamp(v, 0, 1) × 255)`）を `pub(crate)` で公開する。テンソル演算エラーは「推論に失敗」の `AppError` へ変換する
    - _Requirements: 3.1, 3.2, 3.3, 3.4, 3.5, 4.1, 4.2, 4.3, 4.4_
  - [ ] 3.3 キー検証のプロパティテスト
    - `src-tauri/tests/pbt_sr_model_keys.rs`（Property 3〜6 を各 1 つの `proptest!` で実装。構成は `tests/support/pth_writer.rs` の生成関数を使う）
    - **Property 3: RRDBNet 構成の復元と変異検出**
    - **Property 4: SRVGGNetCompact 構成の復元と変異検出**
    - **Property 5: 旧形式キー変換のラウンドトリップ**
    - **Property 6: Native_Scale とカタログ倍率の一致検証**
    - **Validates: Requirements 2.3, 2.4, 2.5, 2.6, 2.7, 2.8, 2.9**
  - [ ] 3.4 順伝播のプロパティテスト
    - `src-tauri/tests/pbt_sr_forward.rs`（Property 7〜10 を各 1 つの `proptest!` で実装）
    - **Property 7: PixelShuffle / PixelUnshuffle の PyTorch 一致**
    - **Property 8: 順伝播の出力寸法**
    - **Property 9: SRVGGNetCompact の残差経路**
    - **Property 10: 8 ビット変換規則**
    - **Validates: Requirements 3.1, 3.2, 3.3, 3.5, 4.1, 4.2, 4.3, 4.4**
  - [ ] 3.5 `sr_models` の単体テスト
    - `src-tauri/tests/unit_sr_models.rs`: カタログの全 Downloadable id について `family_for_id` が対応表どおり（`swinir-4x` のみ `None`）、全重みゼロの RRDBNet の出力が `conv_last` のバイアスのみで決まること、1×1 画素入力（Native_Scale 2 / 4）の出力寸法、未対応の入力チャネル数（48）が欠落でなく「未対応」として拒否されること
    - _Requirements: 2.1, 2.2, 2.9, 2.10, 3.3, 3.4_

- [ ] 4. 変換エンジンと Registry
  - [ ] 4.1 組み込みエンジンとタイル推論を実装
    - 新規 `src-tauri/src/services/upscaler_engine.rs` を作成し `services/mod.rs` へ登録する
    - 定数 `TILE_CORE`（128）、`RRDB_TILE_PAD`（16）、`MAX_NATIVE_OUTPUT_PIXELS`（100,000,000）、`BuiltinKind` / `BuiltinUpscaler`（`resize_dims_for_mode` で Target_Dims を求め、None は寸法一致なら複製・不一致なら Lanczos3、Lanczos は Lanczos3、Nearest は最近傍。`ready` は常に `Ready`）を実装する
    - `infer_tiled`（`plan_tiles` の各タイルを RGB テンソルへ変換 → `forward` → `quantize_unit_f32` → `core` 部分のみ出力へ配置）と `upscale_with_model`（出力画素数の上限判定を確保前に行い、RGB / alpha 分離 → タイル推論 → 寸法不一致なら RGB を Lanczos3 で Target_Dims へ → alpha は全不透明なら 255 固定、それ以外は Lanczos3 でリサイズ → RGBA 結合）を実装する。出力画素数の上限判定は純粋関数に切り出す
    - _Requirements: 5.1, 5.2, 5.3, 5.5, 5.8, 6.1, 6.3, 6.4, 6.5, 6.6, 7.1, 7.2, 7.3, 7.4, 7.5_
  - [ ] 4.2 `ModelUpscaler` と `CatalogUpscalerRegistry` を実装
    - `upscaler_engine.rs` に `WeightSignature`、`ModelSource` トレイト、`FileModelSource`（`pth_loader::load_state_dict` → `SrModel::from_state_dict`）、`ModelUpscaler`（`ready` は署名取得 + サイズ 1 以上でロードしない、`prepare` はモデル構築のみ、`upscale` は `resize_dims_for_mode` → `upscale_with_model`、`model()` は `Mutex` 内で署名比較・成功と失敗のキャッシュ・ロード中の合流、汚染は `into_inner` で回復、未取得は「未取得」と対象パスを含む `ModelLoad`）を実装する
    - `CatalogUpscalerRegistry::new(base_dir, catalog)`（Builtin は id から `BuiltinKind`、Downloadable は `family_for_id` が `Some` のとき `upscaler_weight_path` を使う `ModelUpscaler` として登録し、`None` は登録しない）と `UpscalerRegistry` の `list` / `get` を実装する
    - _Requirements: 2.10, 8.1, 8.2, 8.3, 8.4, 8.6, 9.1, 9.2, 9.3, 9.4, 9.5, 9.6, 10.5_
  - [ ] 4.3 タイル推論のプロパティテスト
    - `src-tauri/tests/pbt_tiled_inference.rs`（Property 13 と 14 を各 1 つの `proptest!` で実装。`tile_core` は 3〜9 程度の小さな値を含める）
    - **Property 13: タイル合成後の寸法と Tile_Pad**
    - **Property 14: SRVGGNetCompact のタイル分割の不変性**
    - **Validates: Requirements 5.5, 5.6, 5.7**
  - [ ] 4.4 エンジン出力のプロパティテスト
    - `src-tauri/tests/pbt_engine_output.rs`（Property 15〜17 を各 1 つの `proptest!` で実装）
    - **Property 15: 出力寸法は Target_Dims に一致する**
    - **Property 16: 透過の扱い**
    - **Property 17: 組み込みアップスケーラーの変換**
    - **Validates: Requirements 6.1, 6.2, 6.4, 6.5, 6.6, 7.1, 7.2, 7.3, 7.4**
  - [ ] 4.5 Registry とロードのプロパティテスト
    - `src-tauri/tests/pbt_engine_registry.rs`（Property 18 と 19 を各 1 つの `proptest!` で実装。偽 `ModelSource` はテスト内で定義する）
    - **Property 18: Registry の登録集合と準備状態**
    - **Property 19: モデルのロード回数**
    - **Validates: Requirements 8.1, 8.2, 8.3, 8.6, 9.1, 9.2, 9.3, 9.4**
  - [ ] 4.6 エンジンの単体テスト
    - `src-tauri/tests/unit_upscaler_engine.rs`: 組み込みカタログから構築した Registry で `swinir-4x` のみ未登録で他 9 件が登録されること、重みなしの一時ディレクトリで `list_upscalers_core` を呼ぶと `swinir-4x` のみ `converter_available == false` であること、3 種の Builtin の `ready` が `Ready` で `prepare` が `Ok` であること、不在・ディレクトリ・空ファイルの Weight_File が「未取得」の `ModelLoad` になること、出力画素数上限の境界（`1e8`・`1e8 + 1`・`u32` 最大の積）、バリアで N スレッドを同時開始してもロードが 1 回であること、`prepare` が `load` を 1 回だけ呼ぶこと、4 倍モデルに Scale_By 2.0 / 8.0 を与えたときの出力寸法
    - 新規ソースファイル（`pth_loader.rs` / `sr_models.rs` / `upscaler_engine.rs` / `upscale_tiles.rs`）が `ort` / `ureq` / `std::process` を参照しないこと、`src-tauri/Cargo.toml` が `candle-core = "=0.11.1"` を持ち GPU feature を有効にしないことを `include_str!` による文字列検査で確認する
    - _Requirements: 2.10, 5.8, 6.3, 7.5, 8.4, 9.5, 9.6, 10.5, 12.1, 12.2, 12.3, 12.5_

- [ ] 5. Checkpoint - Ensure all tests pass
  - Ensure all tests pass, ask the user if questions arise.

- [ ] 6. Prepare_Step と全体エラー
  - [ ] 6.1 `Upscaler::prepare` を追加
    - `services/upscale_service.rs` の `Upscaler` トレイトへ `fn prepare(&self) -> AppResult<()> { Ok(()) }` を追加する（docstring に、画像処理前に重みを読み込んで使用可能にする段階であり、既定は何もしないことを記す）。`MockUpscaler` と各テスト内の実装は変更しない
    - _Requirements: 10.1_
  - [ ] 6.2 ジョブへ Prepare_Step を配線
    - `commands/adapters.rs` の `upscale_job_inner` の「重みの再確認」の後、`run_upscale` の前に、Main → Secondary の順で `registry.get(id)` が `Some` の Upscaler の `prepare()` を呼ぶ。失敗は「`<Upscaler 名> の読み込みに失敗しました: <原因>`」の `ModelLoad`（`kind` を保つ）として返し、`run_upscale` を呼ばない。`registry.get(id)` が `None` の場合は何もしない（従来どおり画像ごとの変換未対応）
    - `resolve_base_dir` を `pub(crate)` にする（8.1 で `app.rs` から使う）。既存の `run_upscale_job` テストを更新する必要があれば同じ波で更新する
    - _Requirements: 10.2, 10.3, 10.4_
  - [ ] 6.3 Prepare_Step のプロパティテストと単体テスト
    - `src-tauri/tests/pbt_prepare_flow.rs`（`run_upscale_job` と、呼び出し順を記録して `prepare` を失敗させられるテスト内モックを使う）
    - **Property 20: Prepare_Step の順序と失敗時の全体エラー**
    - 単体テスト: 空 Registry でジョブを実行しても全体エラーにならず Report の `unsupported` が全件になること（要件 10.4）
    - **Validates: Requirements 10.2, 10.3, 10.4**

- [ ] 7. 長時間画像の進捗通知（Heartbeat）
  - [ ] 7.1 `run_upscale` へ Heartbeat を実装
    - `services/upscale_service.rs` に `PROGRESS_HEARTBEAT_INTERVAL`（500 ms）と `process_with_heartbeat`（`std::thread::scope` で `process_one_image` を別スレッドで実行し、呼び出しスレッドが `recv_timeout(interval)` のたびに `on_beat` を呼ぶ。チャネル切断時は `join` の `Err` を回収して「内部エラーで変換が中断されました」の個別失敗を返す）を実装する
    - `run_upscale` の公開シグネチャは変えず、内部関数 `run_upscale_with_heartbeat(..., interval)` へ処理を移して `run_upscale` が定数で委譲する。`on_beat` は開始イベントと同じ内容（`operation_id` / `done` / `total` / `current = Some(入力パス)`）を `on_progress` へ渡す。終端イベント・キャンセル確認・集計の挙動は変えない
    - _Requirements: 11.1, 11.2, 11.3, 11.4, 11.5, 12.4_
  - [ ] 7.2 Heartbeat のプロパティテスト
    - `src-tauri/tests/pbt_run_upscale_heartbeat.rs`（`run_upscale_with_heartbeat` を短い間隔で呼ぶ。内部関数は `#[doc(hidden)] pub` で公開する）
    - **Property 21: Heartbeat 導入後の進捗イベントの不変条件**
    - **Property 22: 変換のパニックは個別失敗になる**
    - **Validates: Requirements 11.2, 11.3, 11.5**
  - [ ] 7.3 Heartbeat の単体テストと既存テストの回帰確認
    - `src-tauri/tests/unit_heartbeat.rs`: 注入間隔 50 ms・遅延 400 ms のモックで Heartbeat が 3 回以上通知され、内容が開始イベントと同一であること。変換中にキャンセルしても現在の画像が終端まで処理され、その後の画像が開始されないこと
    - 既存の `pbt_run_upscale_outcomes.rs` / `pbt_run_upscale_progress.rs` / `pbt_upscale_unsupported.rs` とキャンセル関連テストが Heartbeat 導入後も通ることを確認する
    - _Requirements: 11.1, 12.4_

- [ ] 8. アプリへの配線
  - [ ] 8.1 `app.rs` の Registry を実 Registry へ置き換え
    - `default_upscaler_registry()` と `.manage::<Arc<dyn UpscalerRegistry>>(...)` を削除し、`tauri::Builder` の `.setup(...)` で `resolve_base_dir(app.handle())` を基準に `CatalogUpscalerRegistry::new(&base_dir, &builtin_upscaler_catalog())` を構築して `app.manage(Arc<dyn UpscalerRegistry>)` する。`EmptyUpscalerRegistry` の `use` を外す（型は残す）
    - 関連するコメント（「実変換エンジンが未提供の現段階」）を現状に合わせて修正する。`adapters.rs` の `list_upscalers` の docstring の同記述も更新する
    - _Requirements: 8.5_
  - [ ] 8.2 起動配線の確認
    - `tests/smoke_app.rs` に、`CatalogUpscalerRegistry` が組み込みカタログから構築でき `swinir-4x` 以外を解決できることの確認を追加し、既存のハンドラ登録確認が通ることを確認する。`cargo build --workspace --release` が通ることを確認する
    - _Requirements: 8.4, 8.5, 12.5_

- [ ] 9. 実重みでの E2E
  - [ ] 9.1 実重みの E2E テスト（`#[ignore]`）を追加し、ローカルで実行する
    - 新規 `src-tauri/tests/e2e_real_weights.rs`。環境変数 `TAGEDITOR_UPSCALER_WEIGHTS_DIR`（既定は `%APPDATA%/com.tageditor.app/models/upscaler`）配下に存在するカタログ各件について、合成画像（48×48）を `CatalogUpscalerRegistry` 経由で変換し、出力寸法と、出力を入力の倍率へ平均プーリングで戻した画像との PSNR が 28 dB 以上であることを確認し、所要時間を標準出力へ記録する
    - ローカルで `cargo test --release -- --ignored e2e_real_weights` を実行する（取得済みの `r-esrgan-4x-plus-anime6b` は必ず対象）。可能なら残りの重みを取得して実行し、1024×1024 相当の画像でピークメモリ（Tile_Core 128 + Tile_Pad 16）を測り、design.md の「確認できなかったこと」と「性能の制約」の見積もりを実測値に更新する
    - _Requirements: 3.4, 4.2, 5.1, 6.1_

- [ ] 10. ドキュメントと既存 spec への追記
  - [ ] 10.1 README へ追記
    - `README.md` のアップスケール機能の記述へ、取得済みの `.pth` で実際に変換されること、CPU 推論でありモデルごとの所要時間が大きく異なること（design.md の目安表を要約。RRDBNet 23 ブロックは 1024×1024 で十数分）、SwinIR 4x が未対応であることを利用者視点で簡潔に追記する。`readme-guidelines.md` の方針（概要とリンクに留める）に従う
    - _Requirements: 12.5_
  - [ ] 10.2 既存 spec へ「本 spec で置換」を追記
    - `.kiro/specs/upscaler-model-management/requirements.md` の要件 7（実変換エンジンのスコープ境界）と、同 design.md の設計判断 6、tasks.md の Notes へ、実変換エンジンは pth-upscaler-inference spec で実装されたこと（`swinir-4x` を除く）を注記する。元の規定文は経緯として残す
    - `.kiro/specs/folder-upscaling/requirements.md` の要件 11.6 と 13.1 に、実エンジンの導入に伴い pth-upscaler-inference spec の要件 11 と 10 で実装されたことを注記する。要件 12.2〜12.4（キャンセルは画像境界）は変更せず、大きな画像では反映に最大で 1 画像分の処理時間がかかる既知の制約を併記する
    - _Requirements: 10.3, 11.1, 12.4_

- [ ] 11. マージ前整理
  - [ ] 11.1 確定仕様に基づくコード・テストの整理
    - 未使用の変数・関数、定数名・コメント・docstring の実態との不一致、重複ヘルパー（`pth_loader` の Zip / Legacy の共通化、`sr_models` の畳み込み補助）を整理する。動作は変えない
    - テストが整理後の実装構造を正しく参照していることを確認し、不要なインポート・暫定修正・`#[doc(hidden)]` の不要な公開を削除する
    - _Requirements: 12.1, 12.2_

- [ ] 12. Final checkpoint - Ensure all tests pass
  - `cargo fmt --check`、`cargo clippy --lib -- -D warnings`、`cargo test --workspace --release`、`cargo build --workspace --release`、`pnpm test:e2e`（Playwright）を実行し、すべて通ることを確認する。通らない場合はユーザーに確認する。

## Notes

- 本 spec のテスト関連サブタスクは、folder-upscaling / upscaler-model-management の tasks.md の流儀に合わせ、`*` を付けず通常タスクとして扱う（MVP で省略する場合も、コア実装タスクは省略しない）。
- Property 1〜22 は 1 プロパティ = 1 テストで実装し、タグ `Feature: pth-upscaler-inference, Property {N}: {タイトル}`・最低 100 反復とする。
- 実重みは CI で使わない。実重みの確認は 9.1 の `#[ignore]` テストをローカルで実行して行う。
- SwinIR 4x、GPU 推論、タイルサイズの設定 UI、タイル境界でのキャンセル、モデル倍率不足時の繰り返し適用は本 spec の対象外。
- 同一ファイルを編集するタスクは依存グラフ上で別の波に置いている。
- 既存の `EmptyUpscalerRegistry` は削除しない（変換未対応経路のテストが使う）。

## Task Dependency Graph

```json
{
  "waves": [
    { "id": 0, "tasks": ["1.1", "10.2"] },
    { "id": 1, "tasks": ["1.2", "1.3", "2.1", "2.2", "6.1"] },
    { "id": 2, "tasks": ["1.4", "2.3", "2.4", "3.1", "6.2", "7.1"] },
    { "id": 3, "tasks": ["3.2", "3.3", "6.3", "7.2", "7.3"] },
    { "id": 4, "tasks": ["3.4", "3.5", "4.1"] },
    { "id": 5, "tasks": ["4.2", "4.3", "4.4"] },
    { "id": 6, "tasks": ["4.5", "4.6", "8.1"] },
    { "id": 7, "tasks": ["8.2", "9.1", "10.1"] },
    { "id": 8, "tasks": ["11.1"] }
  ]
}
```
