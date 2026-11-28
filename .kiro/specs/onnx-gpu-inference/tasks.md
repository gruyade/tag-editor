# Implementation Plan: ONNX_GPU_Inference

## Overview

design.md の構成に沿って、依存順に段階実装する。基盤（`ort` の版固定・DTO）→ 共通モジュール `services::ort_runtime` と Tagger の置換 → カタログの ONNX 化と SHA-256 検証 → 純粋ロジック（`logic::upscale_tiles`、`resize_dims_for_mode`）→ Onnx_Upscaler とタイル推論・Registry・GPU から CPU への切替え → Prepare_Step と Heartbeat → `app.rs` 配線・フロントエンド → E2E・配布・ドキュメント・既存 spec への追記、の順に進める。各タスクは前タスクの成果へ積み上げ、最後に `app.rs` で空 Registry を実 Registry へ置き換えて孤立コードを残さない。

実装言語は既存 Core と同じ Rust（`src-tauri/src` 配下の `logic/` / `services/` / `commands/` / `app.rs`）。フロントエンドは静的 JS（`frontend/main.js`）、配布は GitHub Actions（`.github/workflows/release.yml`）。

PBT は `proptest` を採用し、既存慣習どおり `src-tauri/tests/pbt_*.rs` へ配置する。1 プロパティ = 1 テスト（1 つの `proptest!`）とし、ファイルは design.md「プロパティテスト」の表に従う。各テストにはタグ `Feature: onnx-gpu-inference, Property {N}: {タイトル}` を付し、最低 100 反復（`ProptestConfig::with_cases(100)` 以上）で実行する。画像を扱うテストは 1〜40 画素程度の小さな画像に限定する。実モデル・GPU・Runtime_Library は CI で使わず、実機の確認は `#[ignore]` の E2E に限る。

CI の安全性を保つため、実 `ort::Session` の構築に到達するテストは `#[ignore]` を維持する。`ort_runtime` の単体テストは純粋部分（`ep_plan` / `parse_device_policy` / `build_with_plan`）だけを対象にする。

コメント・docstring は日本語で記述する。コミットは `.kiro/steering` の開発ルールに従い、ソース変更と対応するテストを同じコミットに含める。

## Tasks

- [x] 1. 依存・DTO・基盤
  - [x] 1.1 `Cargo.toml` の依存を更新
    - `src-tauri/Cargo.toml` の `ort` を `=2.0.0-rc.13`（`default-features = false`、`load-dynamic`）へ固定する。`api-N` feature は有効にしない。`[target.'cfg(windows)'.dependencies]` に同じ `ort`（`load-dynamic`、`directml`）を追加する。`sha2 = "=0.10.9"` を追加する。コメントに、版を固定する理由（rc 系は API が変わる）、`directml` を Windows 限定にする理由（Linux ターゲットでのビルドは未確認）、`candle` を使わない理由（ONNX 化）を日本語で記す
    - `cargo build` で `Cargo.lock` の変更が `sha2` を直接依存にしたことだけであることを確認する（`ort` は既に rc.13）。`cargo clippy --lib -- -D warnings` と `cargo test --workspace --release` の既存テストが影響を受けないことを確認する
    - _Requirements: 2.10, 14.7_
  - [x] 1.2 `models.rs` に DTO と `InferenceBackend` を追加
    - `InferenceBackend { GpuDirectMl, Cpu }`（serde: snake_case）、`InferenceDevice { backend, label, fallback_reasons }`、`UpscalerDevice { upscaler, device }` を追加する。`InferBatchResult` に `device: Option<InferenceDevice>`（`#[serde(default, skip_serializing_if = "Option::is_none")]`）、`UpscaleReport` に `devices: Vec<UpscalerDevice>`（`#[serde(default, skip_serializing_if = "Vec::is_empty")]`）を追加する。`LoadedModel` に `backend` を追加する前段として、`BackendInfo`（`ort_runtime` で定義）から `InferenceDevice` を作る `From<&BackendInfo>`（`label`: 「GPU (DirectML)」/「CPU」）は 2.1 で実装する
    - 既存のリテラル（`inference_service.rs`、`adapters.rs`、`upscale_service.rs`）を新フィールドに追従させる
    - _Requirements: 3.2, 3.3, 3.6_
  - [x] 1.3 結果 DTO のシリアライズ往復のプロパティテスト
    - `src-tauri/tests/pbt_result_dto_roundtrip.rs`
    - **Property 3: 結果 DTO のシリアライズの往復**
    - 旧形式 JSON（新フィールドなし）の復元は同ファイルの例示テストで確認する
    - **Validates: Requirements 3.6**

- [x] 2. 共通モジュール `ort_runtime` と Tagger の置換
  - [x] 2.1 `services::ort_runtime` を実装
    - 新規 `src-tauri/src/services/ort_runtime.rs` を作成し `services/mod.rs` へ登録する
    - `model_service.rs` の `ORT_DYLIB_FILENAME`、`resolve_ort_dylib_path`（環境変数の値と exe のフォルダを引数にとる純粋部分を切り出す）、`ensure_ort_initialized` を移す。docstring の異常終了対策の説明（Runtime_Library 不在時に `init_from` を呼ばない理由）をそのまま引き継ぐ
    - `EpKind`（`#[cfg(windows)] DirectMl`、`Cpu`）、`DevicePolicy`、`BackendInfo`、`OrtSession`、`parse_device_policy`、`device_policy_from_env`、`ep_plan`、`build_with_plan<S>`（候補を順に試し、最初の成功と前の失敗理由を返す。全失敗は全理由を返す）を実装する
    - `build_session(onnx_path, policy)` と `build_cpu_session(onnx_path)` を実装する。DirectML 候補は design.md「Components and Interfaces 1」のとおり、メモリパターン無効・逐次実行・`DeviceFilter::Gpu`・`PerformancePreference::HighPerformance`・`error_on_failure()` で登録し、`#[cfg(windows)]` で限定する。失敗は `ModelLoad`（モデルのパスと全理由）にする
    - `From<&BackendInfo> for InferenceDevice` を実装する
    - CUDA を足す手順（design.md「拡張点」）を docstring に記す
    - _Requirements: 1.1, 1.2, 1.3, 1.4, 1.5, 1.6, 2.1, 2.2, 2.3, 2.4, 2.5, 2.6, 2.7, 2.8, 3.1_
  - [x] 2.2 `model_service` を `ort_runtime` へ置き換え
    - `model_service.rs` から `ORT_DYLIB_FILENAME`、`resolve_ort_dylib_path`、`ensure_ort_initialized`、`build_session` を削除し、`load_variant` が `ort_runtime::build_session(&onnx_path, device_policy_from_env())` を使うようにする。`LoadedModel` に `backend: BackendInfo` を追加する
    - 構築失敗は従来どおり `ModelLoad` を返す。`#[ignore]` の実セッション構築テストの `#[ignore]` を維持し、`ort_runtime` 経由に追従させる
    - _Requirements: 1.7, 4.1, 4.6_
  - [x] 2.3 `SessionRunner::device()` と結果への反映
    - `inference_service.rs` の `SessionRunner` に `fn device(&self) -> Option<InferenceDevice> { None }` を追加する（既存実装・モックは変更しない）。`OwnedOrtRunner::device()` は `LoadedModel::backend` から作る。`run_inference` が終了時に `result.device = runner.device()` を設定する
    - `OwnedOrtRunner` の `Send + 'static` を確認する既存テストが通ることを確認する
    - _Requirements: 3.2, 4.2, 4.3, 4.4, 4.5_
  - [x] 2.4 EP 選択のプロパティテストと単体テスト
    - `src-tauri/tests/pbt_ort_runtime.rs`
    - **Property 1: EP 候補の選択とフォールバック理由の保持**
    - **Property 2: Device_Policy の解析**
    - `ort_runtime.rs` の `#[cfg(test)]` に、`ep_plan` の `cfg(windows)` / `cfg(not(windows))` の期待列、`resolve_ort_dylib_path` の純粋部分（ファイル / ディレクトリ / 不在 / exe のフォルダの優先順）、`TAGEDITOR_ORT_DEVICE` の例（`cpu`、`CPU`、` Cpu `、`gpu`、空）、構造の文字列検査（`model_service.rs` に 3 定義がない、`Cargo.toml` の `directml` が `cfg(windows)` の依存だけにある、`ort` が `=2.0.0-rc.13`）を追加する
    - `run_inference` の結果に模擬 `SessionRunner::device()` の値が入ること（`Some` / `None`）を `inference_service.rs` のテストに追加する
    - **Validates: Requirements 1.1, 1.2, 1.3, 1.6, 1.7, 2.1, 2.2, 2.5, 2.6, 2.7, 2.9, 2.10, 3.1, 3.2**

- [x] 3. カタログの ONNX 化と SHA-256 検証
  - [x] 3.1 カタログと `UpscalerSource` を更新
    - `models.rs` の `UpscalerSource` に `sha256: String` を追加する。`upscaler_catalog.rs` の `downloadable(id, name, scale, url, sha256)` を更新し、`builtin_upscaler_catalog` を design.md「Data Models」の 6 件（定義順：`r-esrgan-general-4xv3`、`r-esrgan-animevideo`、`r-esrgan-4x-plus`、`r-esrgan-4x-plus-anime6b`、`r-esrgan-2x-plus`、`swinir-4x`）にする。`esrgan-4x` を削除する。URL は Pinned_Revision 付き、sha256 は表の値
    - `is_valid` に「Downloadable の `sha256` が 64 桁の小文字 16 進数」を追加する
    - 既存の単体テスト（件数 9、順序、表示名と倍率、保存名の規則、`swinir-4x` の保存名 `swinir_realsr_x4.onnx`、URL は `https://huggingface.co/<repo>/resolve/<40桁16進>/`、保存名に `fp16` を含まない、sha256 の形式）を更新する。`UpscalerSource` を使う既存テスト（`upscaler_catalog.rs`、`adapters.rs`、`tests/`）と、`list_upscalers_core` の出力に URL と sha256 が含まれないことの確認を更新する
    - `.pth` のみが存在するディレクトリで `present == false` になる単体テストを追加する
    - _Requirements: 5.1, 5.2, 5.3, 5.4, 5.5, 5.6, 5.7, 5.8, 5.9, 6.7_
  - [x] 3.2 取得時の SHA-256 検証を実装
    - `upscaler_download.rs` に `sha256_hex(path)`（64 KiB チャンクのストリーム）と `digest_matches(actual, expected)` を追加する。`download_upscaler_weight` の `fetch_to_tmp` 成功後・`rename` の前に検証し、不一致は期待値と実際の値の先頭 12 桁と URL を含む `Download` エラーにして既存の失敗処理（一時ファイル削除、新規ディレクトリ削除）に合流させる。不一致は再試行しない
    - 既存の `upscaler_download` のテスト（模擬 `WeightFetcher` を使うもの）を、内容に一致する sha256 を持つカタログに追従させる。`.pth` が残るディレクトリへ取得しても `.pth` が残ることの単体テストを追加する
    - _Requirements: 6.1, 6.2, 6.3, 6.5, 6.6_
  - [x] 3.3 カタログと取得のプロパティテスト
    - `src-tauri/tests/pbt_upscaler_catalog_sha256.rs`: **Property 4: カタログの sha256 検証**
    - `src-tauri/tests/pbt_upscaler_download_sha256.rs`: **Property 5: SHA-256 検証付きの取得**
    - **Validates: Requirements 5.7, 6.1, 6.2, 6.3, 6.4**

- [x] 4. タイル計画と寸法関数
  - [x] 4.1 `logic::upscale_tiles` を実装
    - 新規 `src-tauri/src/logic/upscale_tiles.rs` を作成し `logic/mod.rs` へ `pub mod upscale_tiles;` を追加する
    - `Rect`、`TileWindow`、`FramePlan`、`frame_plan_dynamic`、`frame_plan_fixed`、`plan_windows` を design.md「Components and Interfaces 5」のとおり実装する（行優先順、各軸の `core = min(…, 画像寸法)`、窓の左上は `core` の左上から `pad` を引いた座標で負になり得る、幅・高さ・`core` のいずれかが 0 なら空）
    - 例示の単体テストとして、1 タイル・端の部分タイル・画像が `tile_core` より小さい場合・奇数寸法・幅 1 の薄い画像・`frame_plan_fixed` の 64/8 を追加する
    - _Requirements: 8.3, 8.5, 8.7_
  - [x] 4.2 `resize_dims_for_mode` を `upscale_geom` へ追加
    - `logic/upscale_geom.rs` に `pub fn resize_dims_for_mode(input_w, input_h, mode: &UpscaleMode) -> (u32, u32)` を追加する（Scale_By は `scale_by_dims`、Scale_To は `scale_to_output_dims(...).resize`）。既存の `MockUpscaler` の寸法計算と同じ結果になることを単体テストで確認する。モックの実装は変更しない
    - _Requirements: 9.1, 9.2_
  - [x] 4.3 タイル計画のプロパティテスト
    - `src-tauri/tests/pbt_upscale_tiles.rs`
    - **Property 9: Tile_Frame の計算**
    - **Property 10: タイル窓の被覆**
    - **Validates: Requirements 8.3, 8.5, 8.7**

- [x] 5. Onnx_Upscaler・タイル推論・Registry
  - [x] 5.1 入力形状の分類・8 ビット変換・組み込みエンジンを実装
    - 新規 `src-tauri/src/services/onnx_upscaler.rs` を作成し `services/mod.rs` へ登録する
    - 定数（`GPU_TILE_CORE` 256、`CPU_TILE_CORE` 128、`DYNAMIC_TILE_PAD` 16、`FIXED_TILE_PAD` 8、`MAX_NATIVE_OUTPUT_PIXELS` 100,000,000）、`InputKind`、`classify_input(dims, dtype)`（4 次元の f32 で高さと幅がともに固定なら `Fixed`、ともに可変なら `Dynamic`、それ以外は原因付き `ModelLoad`）、`quantize_unit_f32`（`round(clamp(v, 0, 1) × 255)`）、出力画素数の上限判定の純粋関数を実装する
    - `BuiltinKind` / `BuiltinUpscaler`（`resize_dims_for_mode` で Target_Dims を求め、None は寸法一致なら複製・不一致なら Lanczos3、Lanczos は Lanczos3、Nearest は最近傍。`ready` は常に `Ready`、`backend` は `None`）を実装する
    - _Requirements: 7.2, 7.3, 7.4, 7.6, 8.11, 9.7, 9.8, 9.9, 9.10_
  - [x] 5.2 `TileRunner` とタイル推論を実装
    - `TileRunner` トレイト、`TileOutput`、`infer_tiled`（`plan_windows` の各タイルで窓を画像外は端画素へクランプして `[1,3,fh,fw]`（値 / 255）へ並べ、`run`、出力寸法を `frame × scale` と照合、`quantize_unit_f32`、`core` に対応する領域だけを書く）を実装する
    - `OrtTileRunner`（先頭の入力名へ束ねて `Session::run`、先頭の出力を f32 で取り出す。4 次元でなければ `ModelLoad`）を実装する。実 ort を使うため単体テストは `#[ignore]` のローカル E2E で行う
    - _Requirements: 7.1, 7.5, 8.4, 8.6, 8.12_
  - [x] 5.3 `OnnxUpscaler`・`ModelSource`・Registry・GPU から CPU への切替えを実装
    - `WeightSignature`、`ModelSource`（`signature`、`load(cpu_only)`）、`FileModelSource`（`ort_runtime::build_session` / `build_cpu_session`、最初の入力の形状から `classify_input`、`LoadedOnnx`）、`OnnxModel`（`Mutex<ModelState>`）、`OnnxUpscaler`（`ready` / `prepare` / `backend` / `upscale`、`model()` の署名キャッシュ・失敗のキャッシュ・ロードの合流・汚染の回復、未取得の `ModelLoad`）、`upscale_rgba`（出力画素数の上限判定を確保前に行い、RGB / alpha 分離、backend に応じた `FramePlan`、タイル推論、GPU の失敗時の CPU セッション構築と最初からの再実行、必要なら Lanczos3 で Target_Dims、alpha の結合）を design.md「Components and Interfaces 6」のとおり実装する
    - `CatalogUpscalerRegistry::new(base_dir, catalog)`（Builtin は id から `BuiltinKind`、Downloadable は `upscaler_weight_path` を使う `OnnxUpscaler`）と `UpscalerRegistry` の `list` / `get` を実装する
    - _Requirements: 7.7, 7.8, 7.9, 7.10, 7.11, 7.12, 7.13, 8.1, 8.2, 8.3, 9.1, 9.3, 9.4, 9.5, 9.6, 10.1, 10.2, 10.3, 10.6, 12.1, 12.2, 12.3, 12.4_
  - [x] 5.4 入力形状・8 ビット変換・ロードのプロパティテスト
    - `src-tauri/tests/pbt_onnx_model_io.rs`: **Property 6: 入力形状の分類**、**Property 7: 8 ビット変換規則**
    - `src-tauri/tests/pbt_onnx_registry.rs`: **Property 8: モデルのロード回数**、**Property 17: Registry の登録集合と準備状態**（偽 `ModelSource` はテスト内で定義する）
    - **Validates: Requirements 7.2, 7.3, 7.4, 7.6, 7.7, 7.8, 7.9, 7.10, 10.1, 10.2, 10.3, 10.6**
  - [x] 5.5 タイル推論のプロパティテスト
    - `src-tauri/tests/pbt_tiled_inference.rs`（模擬 `TileRunner` はテスト内で定義する。`core` は 3〜9 程度の小さな値を含める）
    - **Property 11: 全タイルの Tile_Frame と入力テンソル**
    - **Property 12: 最近傍の模擬でのタイル合成の一致**
    - **Property 13: 局所演算でのタイル不変性**
    - **Validates: Requirements 7.1, 8.4, 8.6, 8.8, 8.9, 8.10**
  - [x] 5.6 エンジン出力と GPU から CPU への切替えのプロパティテスト
    - `src-tauri/tests/pbt_onnx_engine_output.rs`: **Property 14: 出力寸法は Target_Dims に一致する**、**Property 15: 透過の扱い**、**Property 16: 組み込みアップスケーラーの変換**
    - `src-tauri/tests/pbt_gpu_cpu_fallback.rs`: **Property 18: GPU 実行失敗時の CPU への切替え**
    - **Validates: Requirements 9.1, 9.2, 9.4, 9.5, 9.6, 9.7, 9.8, 9.9, 12.1, 12.2, 12.3, 12.5**
  - [x] 5.7 エンジンの単体テスト
    - `src-tauri/tests/unit_onnx_upscaler.rs`: 組み込みカタログから構築した Registry で全 id を解決できること、重みなしの一時ディレクトリで `list_upscalers_core` を呼ぶと全 entries が `converter_available == true` であること、3 種の Builtin の `ready` が `Ready` で `prepare` が `Ok` であること、不在・ディレクトリ・空ファイルの Onnx_Weight が「未取得」の `ModelLoad` になること、出力画素数上限の境界（`1e8`・`1e8 + 1`・`u32` 最大の積）、バリアで N スレッドを同時開始してもロードが 1 回であること、`prepare` が `load` を 1 回だけ呼び推論しないこと、4 倍モデルに Scale_By 2.0 / 8.0 を与えたときの出力寸法とタイル数（繰り返し適用しない）、誤った出力寸法を返す模擬 runner で期待と実際の寸法を含む `ModelLoad`、CPU の失敗が個別失敗で再ロードしないこと
    - `InferenceDevice::from(&BackendInfo)` のラベル、`OnnxUpscaler::backend()` が未ロードで `None`・ロード後に `Some` であること
    - _Requirements: 7.5, 7.11, 7.12, 8.11, 8.12, 9.3, 9.10, 10.4, 11.5, 12.4_

- [x] 6. Checkpoint - Ensure all tests pass
  - Ensure all tests pass, ask the user if questions arise.

- [x] 7. Prepare_Step・デバイス報告・Heartbeat
  - [x] 7.1 `Upscaler::prepare` / `backend` を追加
    - `services/upscale_service.rs` の `Upscaler` トレイトへ `fn prepare(&self) -> AppResult<()> { Ok(()) }` と `fn backend(&self) -> Option<BackendInfo> { None }` を追加する（docstring に既定の挙動を記す）。`OnnxUpscaler` が両方をオーバーライドする（5.3 で実装済みのメソッドをトレイトの実装へ接続）。`MockUpscaler` と各テスト内の実装は変更しない
    - _Requirements: 11.1, 11.5_
  - [x] 7.2 ジョブへ Prepare_Step とデバイス報告を配線
    - `commands/adapters.rs` の `upscale_job_inner` の「重みの再確認」の後、`run_upscale` の前に、Main → Secondary の順で `registry.get(id)` が `Some` の Upscaler の `prepare()` を呼ぶ。失敗は「`<Upscaler 名> の読み込みに失敗しました: <原因>`」の `ModelLoad`（`kind` を保つ）として返し、`run_upscale` を呼ばない。`registry.get(id)` が `None` の場合は何もしない（従来どおり画像ごとの変換未対応）
    - `run_upscale` の後に、Main と Secondary（Main と同一ならまとめる）の `backend()` を `UpscaleReport.devices` へ格納する（`InferenceDevice::from`）。`resolve_base_dir` を `pub(crate)` にする
    - _Requirements: 3.3, 11.2, 11.3, 11.4_
  - [x] 7.3 Prepare_Step のプロパティテストと単体テスト
    - `src-tauri/tests/pbt_prepare_flow.rs`（`run_upscale_job` と、呼び出し順を記録して `prepare` を失敗させられるテスト内モックを使う）
    - **Property 19: Prepare_Step の順序と失敗時の全体エラー**
    - 単体テスト: 空 Registry でジョブを実行しても全体エラーにならず Report の `unsupported` が全件になること。模擬 `Upscaler::backend()` が Report の `devices` に入ること（Main のみ / Main と Secondary / 同一 / Builtin のみ）
    - **Validates: Requirements 3.3, 11.2, 11.3, 11.4**
  - [x] 7.4 `run_upscale` へ Heartbeat を実装
    - `services/upscale_service.rs` に `PROGRESS_HEARTBEAT_INTERVAL`（500 ms）と `process_with_heartbeat`（`std::thread::scope` で `process_one_image` を別スレッドで実行し、呼び出しスレッドが `recv_timeout(interval)` のたびに `on_beat` を呼ぶ。チャネル切断時は `join` の `Err` を回収して「内部エラーで変換が中断されました」の個別失敗を返す）を実装する
    - `run_upscale` の公開シグネチャは変えず、内部関数 `run_upscale_with_heartbeat(..., interval)` へ処理を移して `run_upscale` が定数で委譲する。`on_beat` は開始イベントと同じ内容（`operation_id` / `done` / `total` / `current = Some(入力パス)`）を `on_progress` へ渡す。終端イベント・キャンセル確認・集計の挙動は変えない
    - _Requirements: 13.1, 13.2, 13.3, 13.4, 13.5, 13.6_
  - [x] 7.5 Heartbeat のプロパティテストと単体テスト
    - `src-tauri/tests/pbt_run_upscale_heartbeat.rs`（`run_upscale_with_heartbeat` を短い間隔で呼ぶ。内部関数は `#[doc(hidden)] pub` で公開する）
    - **Property 20: Heartbeat 導入後の進捗イベントの不変条件**
    - **Property 21: 変換のパニックは個別失敗になる**
    - `src-tauri/tests/unit_heartbeat.rs`: 注入間隔 50 ms・遅延 400 ms のモックで Heartbeat が 3 回以上通知され、内容が開始イベントと同一であること。変換中にキャンセルしても現在の画像が終端まで処理され、その後の画像が開始されないこと。既存の `pbt_run_upscale_*`・`pbt_upscale_unsupported.rs` とキャンセル関連テストが通ることを確認する
    - **Validates: Requirements 13.1, 13.2, 13.3, 13.5, 13.6**

- [x] 8. アプリへの配線とフロントエンド
  - [x] 8.1 `app.rs` の Registry を実 Registry へ置き換え
    - `default_upscaler_registry()` と `.manage::<Arc<dyn UpscalerRegistry>>(...)` を削除し、`tauri::Builder` の `.setup(...)` で `resolve_base_dir(app.handle())` を基準に `CatalogUpscalerRegistry::new(&base_dir, &builtin_upscaler_catalog())` を構築して `app.manage(Arc<dyn UpscalerRegistry>)` する。`EmptyUpscalerRegistry` の `use` を外す（型は残す）
    - 「実変換エンジンが未提供の現段階」というコメントを現状に合わせて修正する（`app.rs`、`adapters.rs` の `list_upscalers` の docstring）
    - _Requirements: 10.5, 10.7_
  - [x] 8.2 起動配線の確認
    - `tests/smoke_app.rs` に、`CatalogUpscalerRegistry` が組み込みカタログから構築でき全 id を解決できることの確認を追加し、既存のハンドラ登録確認が通ることを確認する。`cargo build --workspace --release` が通ることを確認する
    - _Requirements: 10.4, 10.5_
  - [x] 8.3 フロントエンドの推論デバイス表示
    - `frontend/main.js` の `inference://complete` 受信処理に `result.device` の表示（「推論: GPU (DirectML)」/「推論: CPU」、`fallback_reasons` を `title` に）を追加する。アップスケールのレポート表示に `report.devices` の表示（`list_upscalers` の `entries` から表示名を引く）を追加する。`device` / `devices` がない応答では何も表示しない。`esrgan-4x` を選択値として保存していないか確認し、保存していれば存在しない id のときの既定値へのフォールバックを追加する
    - `tests/gui` の Playwright テストへ、GPU / CPU の表示、`fallback_reasons` の `title`、`device` なしの応答を追加し、`esrgan-4x` を含むモックを新カタログに更新する
    - _Requirements: 3.4, 3.5_

- [x] 9. 配布・README・ローカル E2E
  - [x] 9.1 リリースワークフローに Release_Package を追加
    - `.github/workflows/release.yml` の Windows ビルドに、design.md「Components and Interfaces 12」の工程（nupkg の取得、SHA-256 の検証、DLL とライセンス文書の配置、zip 化、アーティファクトへの追加）を追加し、`release` ジョブの `files:` に `dist/tag-editor-windows-x86_64-directml.zip` を足す。既存の素の exe と Linux の添付は維持する。固定値（版と SHA-256）は design.md「配布物の固定値」と一致させ、不一致でジョブが失敗するようにする
    - YAML の構文を確認する（`gh workflow` が使えなければ手元の YAML パーサで読み込む）。タグ push による実行はマージ後のリリース時に確認する
    - _Requirements: 14.1, 14.2, 14.3, 14.4, 14.7_
  - [x] 9.2 README を更新
    - `README.md` に、Release_Package の使い方（zip を展開して実行）、DirectML 非対応の Runtime_Library では CPU で動作すること、`TAGEDITOR_ORT_DEVICE=cpu` で強制 CPU にできること、`ORT_DYLIB_PATH` の指定方法、ONNX Runtime の最小版（1.17 以上）を追記する。アップスケールモデルの取得元とライセンス（Real-ESRGAN は BSD-3-Clause、SwinIR は Apache-2.0）、CPU と GPU の所要時間の目安、`esrgan-4x` を外したこと、旧 `.pth` の移行メモ（自動削除しない、未取得として表示される、削除しても影響がない）を追記する。`readme-guidelines.md` の方針（概要とリンクに留める）に従い、詳細は `project-ci-config.md` に置く
    - `.kiro/steering/project-ci-config.md` の「リリース」の節に Release_Package の生成と、`RELEASE_NOTES.md` のダウンロード欄へ zip を足す手順を追記する
    - _Requirements: 6.8, 14.5, 14.6_
  - [x] 9.3 ローカル E2E（`#[ignore]`）を追加し、この PC で実行する
    - 新規 `src-tauri/tests/e2e_onnx_gpu.rs`（design.md「ローカル E2E」の 1〜6）。`cargo test --release -- --ignored e2e_onnx_gpu` で実行する。`ORT_DYLIB_PATH` は DirectML 版 `onnxruntime.dll` を指す。モデルは Tagger（`wd14-vit-v3`、取得済みなら `wd14-eva02-large-v3`）と、取得済みの Onnx_Weight
    - この PC（RTX 4070 Ti SUPER）で、DirectML が使われること（`InferenceBackend::GpuDirectMl`、`nvidia-smi` で使用率）、速度、GPU と CPU の出力差、`r-esrgan-2x-plus` の奇数寸法、CPU 版 DLL でのフォールバック理由、1024×1024 相当のタイル推論の所要時間と VRAM を測定し、design.md の「性能の目安」と「確認できなかったこと」を実測値に更新する。未取得のモデルは明示ダウンロード（アプリまたは `download_upscaler_weight`）で取得してから実行する
    - _Requirements: 15.2, 15.3, 15.4, 15.5_

- [x] 10. 既存 spec への注記
  - [x] 10.1 `pth-upscaler-inference` の廃止注記
    - `.kiro/specs/pth-upscaler-inference/` の `requirements.md`、`design.md`、`tasks.md` の冒頭に「本 spec は onnx-gpu-inference spec により置換され、未実装のまま廃止された。文書は経緯として残す」という注記を追加する（文書本体は変更しない）
    - _Requirements: （ドキュメントの整合）_
  - [x] 10.2 `upscaler-model-management` / `folder-upscaling` / `local-model-management` / `inference-model-wiring` への注記
    - `upscaler-model-management` の `requirements.md` 要件 7 と `design.md`・`tasks.md` に、実変換エンジンは onnx-gpu-inference spec で実装されたこと、カタログの取得元が ONNX 版（固定リビジョン、SHA-256 検証）に変わったこと、`esrgan-4x` が除外されたこと、保存名の変更で旧 `.pth` が未取得扱いになることを注記する。元の規定文は経緯として残す
    - `folder-upscaling` の `requirements.md` 要件 11.6 と 13.1 に、onnx-gpu-inference spec の要件 13 と 11 で実装されたことを注記する。要件 12.2〜12.4（キャンセルは画像境界）は変更せず、大きな画像では反映に最大で 1 画像分の処理時間がかかる既知の制約を併記する
    - `local-model-management` と `inference-model-wiring` の `design.md` に、`load_variant` のセッション構築が `ort_runtime` に移り GPU（DirectML）で動作すること、`LoadedModel` に `backend` が加わったことを注記する
    - _Requirements: （ドキュメントの整合）_

- [x] 11. マージ前整理
  - [x] 11.1 確定仕様に基づくコード・テストの整理
    - 未使用の変数・関数、定数名・コメント・docstring の実態との不一致、重複ヘルパー（`ort_runtime` の DirectML / CPU 構築の共通化、`onnx_upscaler` の画像⇄テンソル変換の補助）を整理する。動作は変えない
    - テストが整理後の実装構造を正しく参照していることを確認し、不要なインポート・暫定修正・`#[doc(hidden)]` の不要な公開を削除する
    - _Requirements: 1.1, 1.7_

- [x] 12. Final checkpoint - Ensure all tests pass
  - `cargo fmt --check`、`cargo clippy --lib -- -D warnings`、`cargo test --workspace --release`、`cargo build --workspace --release`、`pnpm test:e2e`（Playwright）を実行し、すべて通ることを確認する。通らない場合はユーザーに確認する。

## Notes

- 本 spec のテスト関連サブタスクは、folder-upscaling / upscaler-model-management の tasks.md の流儀に合わせ、`*` を付けず通常タスクとして扱う（MVP で省略する場合も、コア実装タスクは省略しない）。
- Property 1〜21 は 1 プロパティ = 1 テストで実装し、タグ `Feature: onnx-gpu-inference, Property {N}: {タイトル}`・最低 100 反復とする。
- 実モデル・GPU・Runtime_Library は CI で使わない。実機の確認は 9.3 の `#[ignore]` テストをローカルで実行して行う。実 `ort::Session` の構築に到達するテストは `#[ignore]` を維持する。
- CUDA / TensorRT / WinML、fp16、デバイス選択 UI、タイルサイズ設定 UI、アダプタ名の表示、タイル境界でのキャンセル、モデル倍率不足時の繰り返し適用、Tagger の CPU 自動再試行、`esrgan-4x` の ONNX 化は本 spec の対象外。
- DirectML は公式に sustained engineering（継続サポート、新機能は Windows ML へ）。`EpKind` / `ep_plan` が差し替えの拡張点。
- 同一ファイルを編集するタスクは依存グラフ上で別の波に置いている。
- 既存の `EmptyUpscalerRegistry` は削除しない（変換未対応経路のテストが使う）。
- Linux ターゲットでの `directml` feature 付きビルドは未確認のため、Windows 限定の依存にしている。1.1 の後に CI（Ubuntu）で既存テストが通ることを最初に確認する。

## Task Dependency Graph

```json
{
  "waves": [
    { "id": 0, "tasks": ["1.1", "10.1"] },
    { "id": 1, "tasks": ["1.2", "4.1", "4.2", "9.1"] },
    { "id": 2, "tasks": ["1.3", "2.1", "3.1", "4.3"] },
    { "id": 3, "tasks": ["2.2", "3.2", "5.1"] },
    { "id": 4, "tasks": ["2.3", "3.3", "5.2", "7.1"] },
    { "id": 5, "tasks": ["2.4", "5.3", "7.4"] },
    { "id": 6, "tasks": ["5.4", "5.5", "5.6", "5.7", "7.2", "7.5"] },
    { "id": 7, "tasks": ["7.3", "8.1"] },
    { "id": 8, "tasks": ["8.2", "8.3", "9.2"] },
    { "id": 9, "tasks": ["9.3", "10.2"] },
    { "id": 10, "tasks": ["11.1"] }
  ]
}
```
