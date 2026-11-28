# Requirements Document

## Introduction

本機能は、既存 TagEditor（Tauri v2 + Rust Core `tag_editor_core` + 静的フロントエンド）の ONNX 推論を GPU（Windows の DirectML）で実行できるようにし、フォルダ単位アップスケールの実変換を ONNX 版モデルと既存の ONNX Runtime（`ort`）で実現する。

現状は次の 2 点が課題である。

1. `app.rs` が登録する Registry は `EmptyUpscalerRegistry`（空）であり、カタログの Downloadable_Upscaler は `.pth` を取得できても全件「変換未対応」になる。`.pth`（PyTorch pickle）は `ort` で読めない。
2. `ort` のセッションは実行プロバイダ未指定（CPU）で構築されており、Tagger（WD14 系）も GPU を使えない。

本機能は、次の方針で課題を解消する。

1. **共通モジュール**: `model_service.rs` の private 関数（ONNX Runtime 共有ライブラリの解決、`ort` の一度きりの初期化、セッション構築）を共通モジュール `services::ort_runtime` へ移し、DirectML の登録と CPU へのフォールバックを一元化する。Tagger と Upscaler は同じ初期化・同じ実行プロバイダ設定を使う。
2. **GPU 推論**: Windows で DirectML 実行プロバイダを最優先で登録する。登録できない環境（DirectML 非対応 GPU、DirectML 版でない `onnxruntime.dll`、Linux CI）では CPU へフォールバックする。CUDA は対象外だが、実行プロバイダの候補を優先順の列で表し、後から追加できる構造にする。
3. **カタログの ONNX 化**: Downloadable_Upscaler を `.pth` から ONNX 版（fp32）へ切り替える。取得元は Hugging Face の固定リビジョンの URL とし、取得物の SHA-256 を検証する。
4. **実変換**: ONNX 版モデルを `ort` で実行する Onnx_Upscaler を実装し、Builtin_Upscaler（None / Lanczos / Nearest）も実変換にする。大画像はタイル分割で推論する。
5. **既存 spec の設計判断の継承**: 既存の `pth-upscaler-inference` spec（未実装）の設計判断（Target_Dims 契約、None は Lanczos3 で Target_Dims へ、alpha はモデルに通さず Lanczos3、Main / Secondary の混合、Prepare_Step、1 画像処理中の Heartbeat_Event、画像境界のみのキャンセル、出力画素数の上限、Registry は Tauri の `setup` で構築）のうち、ONNX 化で不要になる部分（`pth_loader`、`sr_models` の順伝播の自前実装、`candle` 依存）を除いて引き継ぐ。`pth-upscaler-inference` は本 spec により置換され、未実装のまま廃止される。

本機能のスコープ外は次のとおり。

- CUDA / TensorRT / WinML など DirectML 以外の実行プロバイダ（構造のみ拡張可能にする）。
- fp16 版モデルの利用（調査の結果、fp32 の単一ファイルを採用する。判断は design.md に記す）。
- 推論デバイスの選択 UI、タイルサイズの設定 UI（強制 CPU は環境変数で提供する）。
- GPU のアダプタ名の取得と表示。
- 実行中のタイル境界でのキャンセル。現行の画像境界のみのキャンセル（folder-upscaling 要件 12.2〜12.4）を維持する。
- モデル倍率が必要倍率より小さい場合の繰り返し適用。1 回適用後にリサイズで補う。
- Tagger の GPU 実行時エラーに対する CPU への自動再試行。
- `esrgan-4x` の ONNX 化（取得元の同一性・ライセンスを確認できないためカタログから外す。判断は design.md に記す）。

本ドキュメントは、既存の folder-upscaling spec（Upscaler / Upscaler_Registry / 寸法計算 / 進捗 / キャンセル）、upscaler-model-management spec（カタログ / 重み配置 / 取得状態 / 遅延ダウンロード）、local-model-management spec と inference-model-wiring spec（Tagger のセッション構築と推論）を前提とし、それらの用語を流用する。

## Glossary

- **TagEditor**: 本アプリケーション全体。Tauri ベースのデスクトップアプリ。
- **Core**: Rust で実装されるコアロジック層（`tag_editor_core`）。
- **ORT_Runtime**: 本機能で新設する共通モジュール `services::ort_runtime`。共有ライブラリの解決、`ort` の初期化、実行プロバイダの登録、セッション構築を担う。
- **Runtime_Library**: ONNX Runtime の共有ライブラリ（Windows は `onnxruntime.dll`、Linux は `libonnxruntime.so`）。
- **DirectML_Library**: DirectML の実行時ライブラリ（`DirectML.dll`）。
- **Execution_Provider**: ONNX Runtime が演算を実行するバックエンド実装（略称 EP）。
- **DirectML_EP**: DirectX 12 対応 GPU で演算を実行する EP。Windows 専用。
- **EP_Candidate**: セッション構築時に試す EP の 1 候補。優先順の列（EP_Plan）として表す。最後の候補は常に CPU。
- **EP_Plan**: EP_Candidate の優先順の列。
- **Inference_Backend**: セッションが実際に使うバックエンド。`GPU_DirectML` または `CPU`。
- **Backend_Info**: 構築したセッションの Inference_Backend と、上位候補が失敗した理由（Fallback_Reason）の列。
- **Fallback_Reason**: 上位の EP_Candidate が使えなかった理由を示す文字列。
- **Device_Policy**: EP_Plan の作り方を決める方針。`Auto`（既定）または `Cpu_Only`（環境変数 `TAGEDITOR_ORT_DEVICE` が `cpu`）。
- **Tagger**: ONNX 推論で画像へタグを付与する既存機能（WD14 系 / ML-Danbooru 系）。
- **Tagger_Session**: Tagger の `LoadedModel` が保持する ONNX セッション。
- **Upscaler**: 画像を拡大変換する実装の抽象境界（folder-upscaling の `Upscaler` トレイト）。
- **Upscaler_Registry**: 利用可能な Upscaler を一覧・名称解決する境界（folder-upscaling の `UpscalerRegistry` トレイト）。
- **Engine_Registry**: 本機能で実装する、カタログ全体に対応した Upscaler_Registry の実装。登録名はカタログの識別子（id）である。
- **Upscaler_Catalog / Upscaler_Variant / Builtin_Upscaler / Downloadable_Upscaler**: upscaler-model-management spec の定義を流用する。
- **Onnx_Weight**: Downloadable_Upscaler の重みを保持する ONNX ファイル。`<Model_Dir>/upscaler/<id>/<file_name>` に保存される。
- **Weight_Digest**: Onnx_Weight の SHA-256（64 桁の小文字 16 進数）。カタログが期待値を保持する。
- **Pinned_Revision**: Hugging Face のリポジトリのコミット識別子（40 桁の 16 進数）。取得 URL に含め、取得内容を固定する。
- **Onnx_Upscaler**: Onnx_Weight を `ort` で実行する Upscaler 実装。Weight を遅延読込する。
- **Builtin_Engine**: Builtin_Upscaler に対応する Upscaler 実装（リサイズのみ）。
- **Dynamic_Input_Model**: 入力の高さと幅が可変の ONNX モデル。
- **Fixed_Input_Model**: 入力の高さと幅が固定の ONNX モデル。
- **Native_Scale**: モデルが 1 回の推論で拡大する整数倍率。カタログの倍率と一致する。
- **Tile_Core**: タイル推論で 1 回の推論が担当する、入力画像上の矩形領域。
- **Tile_Pad**: Tile_Core の周囲へ追加で与える文脈画素の幅。推論後に出力から取り除く。
- **Tile_Frame**: 1 回の推論に与えるテンソルの空間寸法。1 つの画像のすべてのタイルで同一にする。
- **Target_Dims**: Upscaler が出力すべき寸法。Scale_By の出力寸法、または Scale_To の Resize 寸法（Crop_To_Fit の切り出し前）であり、`logic::upscale_geom` が決める。
- **Prepare_Step**: Upscale_Operation の画像処理前に、Upscaler が Onnx_Weight を読み込んで使用可能にする段階。
- **Heartbeat_Event**: 1 画像の処理が継続している間、定期的に通知する Progress_Event。処理済み数は増やさない。
- **Release_Package**: Windows 向けに、実行ファイルと DirectML 対応の Runtime_Library、DirectML_Library、ライセンス文書を同梱した zip。
- **Progress_Event / Upscale_Operation / Operation_Report / CancelRegistry / Output_Folder / Crop_To_Fit / Scale_By / Scale_To / Model_Dir**: folder-upscaling spec と local-model-management spec の用語集の定義をそのまま流用する。

## Requirements

### Requirement 1: 共通モジュールによる ONNX Runtime の初期化

**User Story:** As a 開発者, I want Tagger と Upscaler が同じ ONNX Runtime 初期化とセッション構築を使ってほしい, so that GPU 対応と異常終了対策を 1 か所で保守できる

#### Acceptance Criteria

1. THE Core SHALL Runtime_Library のパス解決、`ort` の初期化、実行プロバイダの登録、セッション構築を ORT_Runtime に集約し、Tagger と Onnx_Upscaler の双方が ORT_Runtime の同じ関数でセッションを構築する
2. WHEN 環境変数 `ORT_DYLIB_PATH` が既存のファイルまたはディレクトリを指す, THE ORT_Runtime SHALL そのパス（ディレクトリの場合は OS ごとの Runtime_Library のファイル名を結合したパス）を最優先で採用する
3. WHEN `ORT_DYLIB_PATH` が採用できず、実行ファイルと同じフォルダに Runtime_Library が存在する, THE ORT_Runtime SHALL そのパスを採用する
4. WHEN Runtime_Library のパスが採用できる, THE ORT_Runtime SHALL `ort` の初期化をプロセス内で 1 回だけ実行する
5. WHEN 複数スレッドが同時にセッション構築を要求する, THE ORT_Runtime SHALL 初期化を 1 回だけ実行し、すべての要求が初期化の完了後に続行する
6. IF Runtime_Library のパスが採用できない, THEN THE ORT_Runtime SHALL 明示的な初期化を行わず、`ort` の既定の探索に委ねる
7. THE Core SHALL `model_service.rs` から `resolve_ort_dylib_path`、`ensure_ort_initialized`、`build_session` の定義を取り除き、ORT_Runtime の同名機能へ置き換える
8. THE Core SHALL Runtime_Library が存在しない環境で、`cargo test --workspace --release` のテストがプロセスを異常終了させない状態を維持する

### Requirement 2: DirectML 実行プロバイダの登録と CPU へのフォールバック

**User Story:** As a ユーザー, I want 対応環境では GPU で推論してほしく、非対応環境では何も設定せず CPU で動いてほしい, so that 環境を問わず使え、対応環境では高速になる

#### Acceptance Criteria

1. WHERE ビルド対象が Windows である, THE ORT_Runtime SHALL EP_Plan の先頭に DirectML_EP を置く
2. WHERE ビルド対象が Windows 以外である, THE ORT_Runtime SHALL DirectML_EP を EP_Plan に含めず、CPU のみで構築する
3. WHEN DirectML_EP を登録する, THE ORT_Runtime SHALL メモリパターン最適化を無効にし、実行モードを逐次にしてから登録する
4. WHEN DirectML_EP を登録する, THE ORT_Runtime SHALL デバイスフィルタを GPU、性能選好を高性能に指定し、アダプタの番号を指定しない
5. IF DirectML_EP の登録が失敗する（DirectML 非対応の Runtime_Library、DirectML 非対応 GPU、DirectML_Library の読込失敗を含む）, THEN THE ORT_Runtime SHALL CPU のみのセッションを新たに構築し、登録失敗の原因を Fallback_Reason として Backend_Info に記録する
6. IF EP_Plan のすべての EP_Candidate でセッション構築が失敗する, THEN THE ORT_Runtime SHALL すべての失敗理由とモデルファイルのパスを含む `ModelLoad` エラーを返す
7. WHERE 環境変数 `TAGEDITOR_ORT_DEVICE` が `cpu`（大文字小文字を区別しない）である, THE ORT_Runtime SHALL Device_Policy を `Cpu_Only` とし、DirectML_EP を EP_Plan に含めない
8. THE ORT_Runtime SHALL EP_Plan を EP_Candidate の優先順の列として表し、新しい EP の追加を、候補の追加、その EP の登録関数 1 つ、Cargo の feature の追加だけで行える構造にする
9. FOR ALL EP_Candidate の成否の組合せ, THE ORT_Runtime SHALL 最初に成功した EP_Candidate でセッションを構築し、それより前の失敗理由のすべてを順序どおり Backend_Info に保持する
10. THE Core SHALL `ort` の `directml` feature を Windows 向けの依存にだけ有効にし、Windows 以外のビルドに DirectML 向けのコードと依存を含めない

### Requirement 3: 推論バックエンドの報告

**User Story:** As a ユーザー, I want 実際に GPU で動いたのか CPU で動いたのかを確認したい, so that 設定や配置の誤りに気づける

#### Acceptance Criteria

1. THE ORT_Runtime SHALL 構築した各セッションの Backend_Info（Inference_Backend と Fallback_Reason の列）を呼び出し元へ返す
2. WHEN Tagger のバッチ推論が完了する, THE Core SHALL 完了通知の `InferBatchResult` に、使用した Inference_Backend と Fallback_Reason を含める
3. WHEN Upscale_Operation が完了する, THE Core SHALL `UpscaleReport` に、Main_Upscaler と Secondary_Upscaler のうち Onnx_Upscaler であるものについて、Upscaler の識別子と使用した Inference_Backend と Fallback_Reason を含める
4. WHEN UI がバッチ推論またはアップスケールの完了を表示する, THE UI SHALL 使用した Inference_Backend を「GPU (DirectML)」または「CPU」の短い文字列で表示する
5. WHEN 使用した Inference_Backend が CPU であり Fallback_Reason が 1 件以上ある, THE UI SHALL Fallback_Reason を確認できる補足表示を提供する
6. THE Core SHALL 既存の結果 DTO（`InferBatchResult`、`UpscaleReport`）の既存フィールドの名称と型を変えず、追加するフィールドを省略可能として直列化する

### Requirement 4: Tagger の GPU 化

**User Story:** As a ユーザー, I want Tagger の推論も GPU で高速に動いてほしい, so that 大量の画像へのタグ付けが短時間で終わる

#### Acceptance Criteria

1. WHEN `load_variant` が `.onnx` からセッションを構築する, THE Core SHALL ORT_Runtime のセッション構築関数を使い、Tagger_Session に Backend_Info を保持する
2. THE Tagger SHALL 前処理（NHWC、0〜255 のレンジ、チャンネル順）、入出力テンソルの契約、確信度とラベル定義の 1 対 1 の対応付けを本機能の前後で変えない
3. THE Core SHALL `SessionRunner` トレイトの既存のメソッドのシグネチャと `OwnedOrtRunner` の `Send` 境界を維持する
4. IF GPU 上のセッション実行が 1 画像で失敗する, THEN THE Tagger SHALL 従来どおり当該画像の個別失敗として扱い、CPU への自動再試行を行わない
5. WHEN `OwnedOrtRunner` が Tagger_Session を保持する, THE Core SHALL 推論後に Tagger_Session を `ModelSessionState` へ戻し、同じ Inference_Backend のまま次の推論に再利用する
6. THE Core SHALL 実際の `ort::Session` の構築に到達するテストを `#[ignore]` のまま維持し、既定のテスト実行で Runtime_Library と GPU を要求しない

### Requirement 5: アップスケーラーカタログの ONNX 化

**User Story:** As a ユーザー, I want カタログのモデルを取得したらそのまま使える状態にしたい, so that 「変換未対応」にならずアップスケールできる

#### Acceptance Criteria

1. THE Upscaler_Catalog SHALL Builtin_Upscaler の 3 件（none / lanczos / nearest）の後に、Downloadable_Upscaler の 6 件（`r-esrgan-general-4xv3` / `r-esrgan-animevideo` / `r-esrgan-4x-plus` / `r-esrgan-4x-plus-anime6b` / `r-esrgan-2x-plus` / `swinir-4x`）をこの順で含める
2. THE Upscaler_Catalog SHALL 各 Downloadable_Upscaler の識別子、表示名、倍率を本機能の前後で変えない
3. THE Upscaler_Catalog SHALL `esrgan-4x` を含めない
4. THE Upscaler_Catalog SHALL 各 Downloadable_Upscaler の取得 URL を Hugging Face の Pinned_Revision を含む HTTPS の URL とし、保存名を `.onnx` の拡張子にする
5. THE Upscaler_Catalog SHALL 各 Downloadable_Upscaler に fp32 の ONNX ファイルを割り当てる
6. THE Upscaler_Catalog SHALL 各 Downloadable_Upscaler に Weight_Digest の期待値を保持する
7. IF Downloadable_Upscaler の候補の Weight_Digest が 64 桁の小文字 16 進数でない, THEN THE Upscaler_Catalog SHALL 当該候補を登録せず除外集合へ回す
8. THE Upscaler_Catalog SHALL 取得 URL の末尾要素を保存名とする既存の規則を維持する
9. THE UI SHALL 取得元 URL と Weight_Digest の期待値をカタログの一覧応答に含めない

### Requirement 6: 取得物の完全性検証と既存データの扱い

**User Story:** As a ユーザー, I want ダウンロードした重みが想定どおりのものだと確かめてから使いたい, so that 第三者のホスティングが改変されても影響を受けない

#### Acceptance Criteria

1. WHEN Onnx_Weight の取得が完了する, THE Core SHALL 一時ファイルの SHA-256 を計算し、カタログの Weight_Digest の期待値と一致した場合に限り確定名へ配置する
2. IF 取得した Onnx_Weight の SHA-256 がカタログの期待値と一致しない, THEN THE Core SHALL 一時ファイルを削除し、期待値と実際の値の先頭 12 桁を含む `Download` エラーを返す
3. IF 取得した Onnx_Weight の SHA-256 が一致せず、同じ保存先に確定済みの Onnx_Weight が存在する, THEN THE Core SHALL 既存の確定済みファイルを変更しない
4. FOR ALL 取得内容と期待値の組合せ, THE Core SHALL 取得内容の SHA-256 が期待値と等しいとき、かつそのときに限り取得を成功とする
5. THE Core SHALL 取得の再試行、キャンセル、原子的な確定、二重取得の防止、遅延ダウンロード、明示ダウンロードの既存の挙動を変えず、カタログの取得 URL と保存名の変更だけで流用する
6. WHEN Model_Dir に旧カタログの `.pth` が残っている, THE Core SHALL `.pth` を自動で削除せず、Present 判定には新しい保存名のファイルだけを用いる
7. WHEN 旧カタログの `.pth` だけが存在する, THE TagEditor SHALL 当該 Downloadable_Upscaler を未取得として表示する
8. THE TagEditor SHALL 旧 `.pth` の残存と、削除しても影響がないことを README の移行メモに記載する

### Requirement 7: Onnx_Upscaler の入出力契約とロード

**User Story:** As a ユーザー, I want 取得したモデルを正しい形式で実行してほしい, so that モデルが期待どおりの結果を出す

#### Acceptance Criteria

1. THE Onnx_Upscaler SHALL モデルの最初の入力へ、形状 `[1, 3, 高さ, 幅]` の 32 ビット浮動小数点テンソル（RGB、各成分 0 以上 1 以下）を与え、最初の出力を形状 `[1, 3, 高さ × Native_Scale, 幅 × Native_Scale]` の 32 ビット浮動小数点テンソルとして読む
2. WHEN モデルの最初の入力の空間次元（高さと幅）がともに固定値である, THE Onnx_Upscaler SHALL そのモデルを Fixed_Input_Model として扱う
3. WHEN モデルの最初の入力の空間次元が可変である, THE Onnx_Upscaler SHALL そのモデルを Dynamic_Input_Model として扱う
4. IF モデルの最初の入力が 4 次元の 32 ビット浮動小数点でない、または空間次元の一方だけが固定である, THEN THE Onnx_Upscaler SHALL 原因を含む `ModelLoad` エラーを返す
5. IF 推論結果の寸法が入力寸法 × Native_Scale と一致しない, THEN THE Onnx_Upscaler SHALL 期待寸法と実際の寸法を含む `ModelLoad` エラーを返す
6. WHEN 出力を 8 ビット画像へ変換する, THE Onnx_Upscaler SHALL 各成分を 0 以上 1 以下へ収め、255 倍して四捨五入する
7. WHEN Onnx_Upscaler が最初に変換または Prepare_Step を要求される, THE Onnx_Upscaler SHALL Onnx_Weight を読み込んでセッションを構築する
8. WHILE Onnx_Weight のサイズと更新時刻が前回の読み込み時から変わらない, THE Onnx_Upscaler SHALL 構築したセッションを再利用し、再構築しない
9. WHEN Onnx_Weight のサイズまたは更新時刻が前回の読み込み時から変化する, THE Onnx_Upscaler SHALL 次の使用時にセッションを再構築する
10. IF セッションの構築に失敗する, THEN THE Onnx_Upscaler SHALL Onnx_Weight のサイズと更新時刻が変わらない間は再構築せず、同じエラーを返す
11. WHEN 複数スレッドが同時に同一 Onnx_Upscaler のセッションを要求する, THE Onnx_Upscaler SHALL 構築を 1 回だけ実行する
12. IF Onnx_Weight が存在しない、通常ファイルでない、またはサイズが 0 である, THEN THE Onnx_Upscaler SHALL 未取得である旨と対象パスを含む `ModelLoad` エラーを返す
13. WHEN 複数スレッドが同一セッションで推論を要求する, THE Onnx_Upscaler SHALL 同一セッションへの実行を同時に 1 つだけにする

### Requirement 8: タイル推論

**User Story:** As a ユーザー, I want 大きな画像も VRAM やメモリを使い切らずに高速にアップスケールしたい, so that 実用的なサイズの画像を処理できる

#### Acceptance Criteria

1. WHILE Inference_Backend が `GPU_DirectML` である, THE Onnx_Upscaler SHALL Dynamic_Input_Model の Tile_Core の一辺を 256 画素、Tile_Pad を 16 画素とする
2. WHILE Inference_Backend が `CPU` である, THE Onnx_Upscaler SHALL Dynamic_Input_Model の Tile_Core の一辺を 128 画素、Tile_Pad を 16 画素とする
3. WHEN モデルが Fixed_Input_Model である, THE Onnx_Upscaler SHALL Tile_Frame をモデルの入力寸法、Tile_Pad を 8 画素とし、Tile_Core を Tile_Frame から Tile_Pad の 2 倍を引いた寸法にする
4. THE Onnx_Upscaler SHALL 1 つの画像のすべてのタイルで Tile_Frame を同一寸法にする
5. WHEN モデルが Dynamic_Input_Model である, THE Onnx_Upscaler SHALL Tile_Frame の高さと幅を、Tile_Core の最大寸法に Tile_Pad の 2 倍を加えた値と、画像の寸法を偶数へ切り上げた値に Tile_Pad の 2 倍を加えた値のうち小さい方の偶数にする
6. WHEN Tile_Frame が Tile_Core に Tile_Pad を加えた領域より大きい、または領域が画像の外側にはみ出す, THE Onnx_Upscaler SHALL 画像の外側の画素を最も近い端画素の複製で埋める
7. FOR ALL 入力寸法と Tile_Core と Tile_Pad, THE Core SHALL Tile_Core の集合で入力画像を隙間なく、重複なく覆う
8. FOR ALL 入力画像と Tile_Frame の設定, THE Onnx_Upscaler SHALL 入力を最近傍補間で Native_Scale 倍する模擬のモデルを与えたとき、タイル合成後の出力を入力の最近傍補間による Native_Scale 倍と全画素で一致させる
9. FOR ALL 入力画像、受容野の半径が Tile_Pad 以下の局所演算を行う模擬のモデル、Tile_Frame の設定, THE Onnx_Upscaler SHALL タイル合成後の出力を分割せず推論した出力と全画素で一致させる
10. FOR ALL 入力寸法, THE Onnx_Upscaler SHALL タイル合成後の出力寸法を入力寸法 × Native_Scale に一致させる
11. IF 出力（Native_Scale 倍の画像）の画素数が 100,000,000 を超える, THEN THE Onnx_Upscaler SHALL メモリを確保せず、当該画像を出力が大きすぎる旨の個別失敗として扱う
12. THE Onnx_Upscaler SHALL Native_Scale がカタログの倍率と一致することをタイル推論の結果の寸法で検証する

### Requirement 9: 最終寸法・透過・組み込みアップスケーラー

**User Story:** As a ユーザー, I want 設定した倍率や目標寸法どおりの画像を得たい, so that モデルの固定倍率に関係なく予測できる出力になる

#### Acceptance Criteria

1. THE Onnx_Upscaler SHALL 出力を Target_Dims に一致させる
2. THE Core SHALL Target_Dims を `logic::upscale_geom` の関数だけで決定する
3. WHEN Native_Scale 倍の寸法が Target_Dims と異なる, THE Onnx_Upscaler SHALL モデルを 1 回だけ適用し、その結果を Lanczos3 で Target_Dims へリサイズする
4. WHEN 入力画像が透過画素を含む, THE Onnx_Upscaler SHALL RGB 成分のみをモデルへ与え、元の alpha 成分を Lanczos3 で Target_Dims へリサイズして結合する
5. WHEN 入力画像の全画素が不透明である, THE Onnx_Upscaler SHALL 出力の alpha 成分を全画素 255 とする
6. THE Onnx_Upscaler SHALL Scale_To の Crop_To_Fit による切り出しを行わず、既存パイプラインの切り出し処理に委ねる
7. WHEN Lanczos の Builtin_Engine が画像を変換する, THE Builtin_Engine SHALL Lanczos3 フィルタで Target_Dims へリサイズした RGBA 画像を返す
8. WHEN Nearest の Builtin_Engine が画像を変換する, THE Builtin_Engine SHALL 最近傍フィルタで Target_Dims へリサイズした RGBA 画像を返す
9. WHEN None の Builtin_Engine が画像を変換する, THE Builtin_Engine SHALL モデルを適用せず、Lanczos3 フィルタで Target_Dims へリサイズした RGBA 画像を返し、画像の寸法が Target_Dims と一致する場合は入力と同一の画素を返す
10. THE Builtin_Engine SHALL 重みの読み込みを行わず、常に利用可能な状態として報告する

### Requirement 10: Engine_Registry とアプリへの登録

**User Story:** As a ユーザー, I want 取得したモデルが選択肢から実際に使える状態になってほしい, so that 「変換未対応」と表示されずに実行できる

#### Acceptance Criteria

1. THE Engine_Registry SHALL すべての Builtin_Upscaler と、すべての Downloadable_Upscaler を、カタログの識別子を名称として登録する
2. WHEN 登録済みの識別子で解決を要求される, THE Engine_Registry SHALL 対応する Upscaler を返し、未登録の識別子には何も返さない
3. WHEN Engine_Registry が一覧を返す, THE Engine_Registry SHALL Builtin_Engine を利用可能、Onnx_Weight が取得済みの Onnx_Upscaler を利用可能、未取得の Onnx_Upscaler を未取得の理由付きの利用不可として報告する
4. THE TagEditor SHALL 変換エンジンの登録有無（`converter_available`）を重みの取得状態と独立に報告し、カタログのすべての Upscaler_Variant で登録ありと報告する
5. WHEN アプリが起動する, THE TagEditor SHALL アプリデータディレクトリを基準に Engine_Registry を構築し、`list_upscalers` と `start_upscale` が参照する Registry として管理する
6. THE Engine_Registry SHALL Onnx_Weight の保存先を `upscaler_weight_path` で解決する
7. THE Core SHALL `EmptyUpscalerRegistry` の型を削除せず、変換未対応の経路のテストに引き続き用いる

### Requirement 11: Prepare_Step と全体エラー

**User Story:** As a ユーザー, I want 壊れたモデルを選んだときに全画像が個別に失敗するのではなく最初にエラーを知りたい, so that 無駄な待ち時間なく原因を直せる

#### Acceptance Criteria

1. THE Upscaler SHALL 何もしない既定の Prepare_Step を持ち、既存の Upscaler 実装とテスト用モックは変更なしで動作する
2. WHEN 遅延ダウンロードが完了し重みの再確認を通過する, THE Core SHALL 画像処理の開始前に Main、Secondary の順で、Registry が解決できた Upscaler の Prepare_Step を実行する
3. IF Prepare_Step が失敗する, THEN THE Core SHALL Upscaler の名称（カタログの識別子）と原因を含む全体エラーとして `start_upscale` の完了を通知し、画像処理を開始せず Output_Folder にファイルを作成しない
4. WHEN Main または Secondary が Registry で解決できない, THE Core SHALL Prepare_Step を実行せず従来どおり画像ごとの変換未対応として扱う
5. THE Onnx_Upscaler SHALL Prepare_Step でセッションの構築までを行い、画像の推論を行わない

### Requirement 12: GPU 実行失敗時の CPU への切替え

**User Story:** As a ユーザー, I want VRAM 不足などで GPU の推論が失敗しても処理を続けたい, so that 大きな画像でも結果を得られる

#### Acceptance Criteria

1. IF Inference_Backend が `GPU_DirectML` の Onnx_Upscaler でタイルの推論が失敗する, THEN THE Onnx_Upscaler SHALL 同じ Onnx_Weight から CPU のみのセッションを構築し、当該画像を最初から CPU のタイル設定で再実行する
2. WHEN GPU から CPU への切替えが発生する, THE Onnx_Upscaler SHALL 失敗の原因を Fallback_Reason として Backend_Info に追記し、Inference_Backend を `CPU` に更新する
3. WHILE Onnx_Weight のサイズと更新時刻が変わらない, THE Onnx_Upscaler SHALL 切替え後の後続の画像を CPU のセッションで実行する
4. IF Inference_Backend が `CPU` のセッションでタイルの推論が失敗する, THEN THE Onnx_Upscaler SHALL 当該画像を原因付きの個別失敗として扱い、再試行しない
5. FOR ALL 画像と GPU の失敗位置, THE Onnx_Upscaler SHALL 切替え後の出力を、最初から CPU で実行した出力と全画素で一致させ、CPU セッションの構築を 1 回だけにする

### Requirement 13: 長時間画像の進捗通知とパニックの隔離

**User Story:** As a ユーザー, I want 1 枚の処理に時間がかかっても進捗が止まって見えないでほしい, so that 固まったのか処理中なのかを判断できる

#### Acceptance Criteria

1. WHILE 1 つの対象画像の処理が継続している, THE Core SHALL 1 秒以内の間隔で、同じ operation_id・対象総数・処理済み数・現在の入力パスを持つ Heartbeat_Event を通知する
2. THE Core SHALL Heartbeat_Event で処理済み数を増加させず、対象画像の終端 Progress_Event を従来どおり画像ごとに 1 回だけ通知する
3. WHEN 対象画像の処理が完了する, THE Core SHALL Heartbeat_Event の通知を停止し、終端 Progress_Event を通知する
4. WHILE 対象画像の処理が継続している, THE Core SHALL 進捗通知のために画像の変換を中断または遅延させない
5. IF 画像の変換処理が内部エラーでパニックする, THEN THE Core SHALL 当該画像を個別失敗として記録し、残りの画像の処理を継続する
6. WHILE Upscale_Operation の対象画像が処理されている, THE Core SHALL キャンセル状態を従来どおり各画像の開始直前にのみ確認する

### Requirement 14: 配布と利用手順

**User Story:** As a ユーザー, I want 追加の準備なしに GPU で動く配布物を入手したい, so that DLL の入手と配置の手間なく GPU 推論を使える

#### Acceptance Criteria

1. WHEN バージョンタグが push される, THE リリースワークフロー SHALL Windows 向けに Release_Package を生成して GitHub Release へ添付する
2. THE Release_Package SHALL 実行ファイル、DirectML 対応の `onnxruntime.dll`、`onnxruntime_providers_shared.dll`、`DirectML.dll`、これらのライセンス文書と第三者通知を同一のフォルダに含める
3. THE リリースワークフロー SHALL Release_Package に含める Runtime_Library と DirectML_Library の配布元アーカイブを、版を固定して取得し、SHA-256 を検証してから展開する
4. THE リリースワークフロー SHALL 既存の素の実行ファイル（`tag-editor-windows-x86_64.exe`）と Linux 向けの実行ファイルの添付を維持する
5. THE TagEditor SHALL README に、Release_Package の使い方、DirectML 非対応の Runtime_Library を使うと CPU で動作すること、`TAGEDITOR_ORT_DEVICE=cpu` で強制的に CPU を使えること、`ORT_DYLIB_PATH` の指定方法を記載する
6. THE TagEditor SHALL README に、アップスケールモデルの取得元、ライセンス、CPU と GPU の所要時間の目安を記載する
7. THE リリースワークフロー SHALL ONNX Runtime の版を、`ort` の要求する最小の API 版（17、すなわち ONNX Runtime 1.17）以上で、検証済みの版（1.24.4）に固定する

### Requirement 15: 検証の境界

**User Story:** As a 開発者, I want CI を実モデルや GPU に依存させず、実機でだけ GPU 動作を確かめたい, so that CI が安定し、速度と動作を実測で確認できる

#### Acceptance Criteria

1. THE Core SHALL 既定のテスト実行（`cargo test --workspace --release`）で、実モデルのダウンロード、GPU、Runtime_Library を使用しない
2. THE Core SHALL 実モデルと実 GPU を使う検証を `#[ignore]` のテストとして用意し、ローカルで `--ignored` を指定して実行できるようにする
3. WHEN ローカルの E2E テストが実行される, THE E2E テスト SHALL カタログの取得済み Onnx_Weight の SHA-256 を期待値と照合する
4. WHEN ローカルの E2E テストが実行される, THE E2E テスト SHALL Onnx_Upscaler の各モデルについて、出力寸法、GPU と CPU の出力の差、所要時間、使用した Inference_Backend を標準出力へ記録する
5. WHEN ローカルの E2E テストが実行される, THE E2E テスト SHALL Tagger の GPU と CPU の確信度の最大絶対差が 0.01 以下であることを確認する
