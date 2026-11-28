# Design Document

## Overview

本機能は既存 TagEditor（Tauri v2 + Rust Core + 静的 JavaScript UI）へ、フォルダ単位の画像アップスケール処理（Folder_Upscaling）を追加する。ユーザーは Current_Folder（メイン一覧）または明示した Input_Folder を入力元に選び、アップスケール方式（Scale_By / Scale_To）・アップスケーラー（Main / Secondary）・出力先（Output_Folder）を指定して、対応画像を同一設定で一括処理する。

設計の中核方針は次のとおり。

- **既存 3 層の踏襲**: 純粋ロジック層（`logic::`）へ寸法計算・中央切り出し座標・画素混合・自然順比較を純粋関数として置き、サービス層（`services::upscale_service`）へフォルダ列挙・Preflight・個別画像処理・Atomic_Write・結果集計の副作用を置く。コマンド層（`commands::adapters`）は薄い `#[tauri::command]` アダプタとして委譲する。既存 `inference_service::run_inference` と同じ骨格（`SessionRunner` トレイト境界・`&mut dyn FnMut(Progress)`・`CancelRegistry` の共有 `AtomicBool`）を踏襲する。
- **Upscaler をトレイト境界へ隔離**: アップスケーラーは `Upscaler` トレイト（名称・Upscaler_Ready 状態・画像変換）で抽象し、`Upscaler_Registry` が利用可能な実装の一覧と Ready 状態のみを提供する。ダウンロード・インストール・カタログの責務は持たない。local-model-management の Model_Catalog / Model_Dir / Download_Operation を流用しない（要件 6.11, 13.2）。`inference_service` の `SessionRunner` と同様、実変換をトレイト背後へ隔離することで、PBT はモックアップスケーラーで純粋に検証できる。
- **Preflight を独立フェーズ化**: 画像処理を開始する前に、入力フォルダ・出力フォルダ・設定・Upscaler・資源を検証し、対象一覧と衝突を確定する。Preflight が拒否した場合は Output_File も一時ファイルも作らず、Idle を維持する（要件 2.7, 2.8, 3.7, 6.9, 6.10, 7.8, 10.5, 11.10, 13.1〜13.4）。
- **Atomic_Write と非上書き**: 保存は同一 Output_Folder 内の一意な一時ファイルへ完全に書き、確定名の Output_File が存在しないことを確認してからリネームで公開する。既存 Output_File は決して上書きせず衝突として記録する。失敗・キャンセル時は一時ファイルを削除し、半端な Output_File を残さない（要件 8, 10）。
- **同一入出力の安全な拒否**: 正規化した Source_Folder と Output_Folder が同一なら Preflight で `InvalidInput` として拒否し、入力画像を変更しない（インプレース上書き非採用、要件 7.5）。
- **Progress ペイロードの拡張判断**: Progress_Event は現在ファイルパスを要する（要件 11.3, 11.4, 11.6）。既存 `Progress { operation_id, done, total }` は推論で使用中のため変更せず、本機能専用の `UpscaleProgress`（`Progress` 相当 + `current: Option<String>`）を新設する（後述の設計判断参照）。
- **専用結果 DTO**: 既存 `OperationReport { succeeded, conflicted, skipped, messages }` は要件の Operation_Report（対象総数・除外数・成功数・衝突数・失敗数・キャンセル数 + 入出力パス付きメッセージ）を満たさないため、`UpscaleReport` を新設する（既存 `OperationReport` は他機能で使用中のため流用しない）。

### 研究サマリ（参照実装 sd-webui-forge-classic — 挙動のみ引き継ぐ）

参照実装 `m:\repos\sd-webui-forge-classic` の該当挙動を要約する（ソースはコピーせず要点のみ言い換える）。

- **入力モード（`modules/ui_postprocessing.py`）**: Single Image / Batch Process（アップロード列）/ Batch from Directory の 3 モードを持つ。本機能は Batch from Directory 相当のみを採用し、単一画像専用画面・アップロード列・動画入力は採用しない（要件 1.4）。
- **フォルダ列挙（`modules/util.py` の `listfiles` 相当）**: 直下（非再帰）を隠し名（`.` 始まり）を除いて自然順で列挙する。本機能も直下のみ・`.` 始まりを除外・Natural_Name_Order を採用し、対応拡張子を `.jpg/.jpeg/.png/.gif` に限定する（要件 2.4, 2.5）。
- **寸法計算（`scripts/postprocessing_upscale.py`）**: Scale_To は `max(目標幅/入力幅, 目標高さ/入力高さ)` を倍率とし 1 未満へ補正しない。Scale_By は最大辺超過時に長辺制限へ切り替え、長辺を limit・短辺を比率で整数化する（`limit_size_by_one_dimension` 相当）。Crop_To_Fit は中央矩形の貼り付けで実現する。本機能はこれらを純粋関数として写像する（要件 4, 5）。TagEditor は参照実装に対し、出力寸法の 1 未満を 1 へ補正すること、Scale_To の目標寸法に 0（片方 0 で縦横比を保つフィット）を許容すること、Crop_To_Fit 無効時に目標寸法へ引き伸ばすことを固有仕様として追加する。
- **主/副混合**: 主・副の両アップスケーラーを同じ元画像へ個別適用し、副結果を `visibility`（= Secondary_Rate）で線形混合する（`Image.blend(main, secondary, v)` = `main*(1-v) + secondary*v`）。混合前に副結果を主結果のモードへ合わせる。本機能も同一の混合規約を採用する（要件 6.5, 6.7）。
- **失敗・進捗・停止（`modules/postprocessing.py`）**: 画像読込失敗は個別に継続し、共有状態で進捗と停止を管理する。本機能は個別失敗を継続し、`CancelRegistry` / Progress_Event で通知する（要件 9.7, 11, 12）。
- **モデル取得**: 参照実装は WebUI 側の Upscaler 一覧・モデル資産を用いる。本機能は Upscaler_Registry の利用可能資産のみを使い、取得・インストールは対象外とする（要件 6.11）。

*上記の外部情報はライセンス遵守のため要約・言い換えを行った。*

## Architecture

本機能は既存 3 層（UI / Tauri コマンド境界 / Core サービス・純粋ロジック）を踏襲する。新規・変更点は Core 側に集中し、UI へは JSON DTO とイベントで公開する。

### レイヤ構成

```mermaid
graph TB
    subgraph UI["UI層 (WebView / 静的JS)"]
        Panel[Folder_Upscaling パネル: 入力元/出力先/方式/倍率/Upscaler/実行・キャンセル]
        UList[Upscaler 一覧: 名称・Upscaler_Ready 表示]
        RView[結果表示: 進捗・現在ファイル・Operation_Report]
    end
    subgraph Core["Core層 (Rust)"]
        Cmd["Tauri コマンド境界: list_upscalers / start_upscale / cancel_operation"]
        subgraph Services["サービス層 (services::)"]
            UpSvc["upscale_service: enumerate_targets / preflight / run_upscale(オーケストレーション)"]
        end
        subgraph Logic["純粋ロジック (logic::upscale_geom, logic::natural_order)"]
            Geom["upscale_geom: scale_by_dims / scale_to_output_dims(resize・stretch・fit_one_side) / crop_to_fit_origin / blend_pixels"]
            NOrd["natural_order: natural_cmp / natural_sort"]
        end
        Reg["Upscaler_Registry + Upscaler トレイト（実変換を隔離）"]
        Infra["Infra: image / rayon / std::fs"]
    end
    Panel --> Cmd
    UList --> Cmd
    Cmd --> Services
    Services --> Logic
    Services --> Reg
    Services --> Infra
    Cmd -. UpscaleProgress / UpscaleReport .-> UI
```

### 処理フェーズ（Preflight → 処理 → 集計）

Upscale_Operation は「Preflight（画像を一切変換しない検証・確定フェーズ）」と「処理フェーズ（1 画像ずつ変換・保存）」に明確に分ける。

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Preflight: start_upscale 受理
    Preflight --> Idle: 拒否（全体失敗・対象0件） 画像処理せず
    Preflight --> Running: 受理（対象一覧・衝突を確定）
    Running --> Running: 1画像ごと 変換→Atomic_Write / 衝突・失敗記録
    Running --> Cancelled: キャンセル要求（画像境界で確認）
    Running --> Done: 全対象を終端
    Cancelled --> [*]: UpscaleReport 作成
    Done --> [*]: UpscaleReport 作成
```

- **Preflight で確定するもの**: 正規化済み Source_Folder / Output_Folder、同一性判定、Output_Folder の作成と書込権限、Upscaler_Ready、設定の妥当性、Natural_Name_Order で固定した対象一覧、除外一覧、Preflight 時点の衝突（既存 Output_File）。Preflight を通過して初めて処理フェーズへ入る（要件 8.1, 11.10）。
- **処理フェーズで確定するもの**: 各画像の成功 / 衝突 / 個別失敗 / キャンセル。衝突は Preflight で固定記録し、処理直前・保存直前に再確認して上書きを避ける（要件 8.1, 8.4）。

### 個別画像処理シーケンス

```mermaid
sequenceDiagram
    participant Core as run_upscale
    participant Reg as Upscaler_Registry
    participant Main as Main_Upscaler
    participant Sec as Secondary_Upscaler
    participant FS as Output_Folder
    Note over Core: 画像開始直前にキャンセル確認（要件12.2）
    Core->>Core: 元画像を読込・RGB/RGBA へ正規化（要件9.2,9.3）
    Core->>Core: 確定名 Output_File 存在再確認（衝突なら記録しスキップ, 要件8.4）
    Core->>Main: 元画像 + 設定で変換
    alt Secondary_Rate == 0.0
        Note over Core: Secondary 未呼出（要件6.3）
    else Secondary_Rate > 0.0
        Core->>Sec: 同じ元画像 + 同じ設定で変換（要件6.5,6.6）
        Core->>Core: 画素を Secondary_Rate で混合（要件6.7,6.8）
    end
    Core->>Core: JPEG 出力なら透過を黒背景へ合成（要件9.5）
    Core->>FS: 一時ファイルへ完全書込 → 確定名へ rename（要件10.1,10.2）
    Note over Core,FS: 失敗時は一時ファイル削除・Output_File 非公開（要件10.3）
```

### スレッド・進捗・キャンセル

既存 `inference_service::run_inference` の配線を踏襲する。

- **スレッド**: Upscale_Operation はアプリ層で別スレッド（`std::thread::spawn`）上の同期コア `run_upscale` として実行し、UI スレッドを塞がない（要件 11.1）。バッチ内の画像読込はデータ並列（`rayon`）に行える設計余地を残すが、進捗と Atomic_Write の決定性のため保存・進捗通知は入力順に逐次で行う。
- **進捗**: 本機能専用の `UpscaleProgress`（後述）を進捗イベントへ emit する。処理開始前に初期イベント（`done=0` / `current=None`）、最初の画像開始時に開始イベント（`current=Some(path)`）を通知し、各画像の終端で `done` を 1 増やす（要件 11.3, 11.4, 11.5）。1 画像の処理が 1 秒を超える場合は 1 秒以内間隔で同じ `current` を通知する（要件 11.6）。
- **キャンセル**: 既存 `CancelRegistry` が発行する共有 `Arc<AtomicBool>` を、各画像の開始直前で確認する（要件 12.1, 12.2）。確認後に立ったキャンセルは現在画像を終端まで処理し、次の画像を開始しない（要件 12.4）。未開始の対象はキャンセルとして記録し、未完了の一時ファイルを削除する（要件 12.3, 12.5）。

### Progress ペイロードに関する設計判断

要件 11.3 / 11.4 / 11.6 は Progress_Event に「現在の入力パス」を要求する。既存 `models::Progress { operation_id, done, total }` は `inference_service` が使用中であり、フィールド追加は推論側イベントへ影響する。

- **採用案**: 本機能専用に `UpscaleProgress { operation_id, done, total, current: Option<String> }` を新設し、`upscale://progress` イベント名で emit する。既存 `Progress` と推論イベントは不変に保つ。
- **不採用案**: 既存 `Progress` に `current: Option<String>` を追加する案は、推論経路のイベント形状・テスト・UI へ波及するため採らない。

## Components and Interfaces

各サービスは Rust のモジュール／trait として定義し、Tauri コマンドは薄いアダプタとしてサービスへ委譲する。以下はコマンド境界・サービス・純粋ロジックの論理インターフェース（言語非依存の擬似シグネチャ）。各項目に対応要件番号を付す。

### logic::upscale_geom / 寸法計算・中央切り出し・画素混合（要件 4, 5, 6）

すべて I/O を持たない決定的な純粋関数。PBT の主対象。

- `scale_by_dims(input_w, input_h, scale, max_side_length) -> (out_w, out_h)`
  - Scale_By の出力寸法を求める（要件 4）。`max_side_length == 0` または「指定倍率適用後の長辺 ≤ max_side_length」のとき実効倍率 = 指定倍率で `out = max(1, floor(dim × scale))`（要件 4.1, 4.2）。「指定倍率適用後の長辺 > max_side_length」のとき実効倍率 = `max_side_length / 入力長辺`、出力長辺 = `max_side_length`、出力短辺 = `max(1, floor(max_side_length × 入力短辺 / 入力長辺))`（要件 4.3, 4.4）。max_side_length が入力長辺より小さければ縮小結果になる（要件 4.5）。Crop_To_Fit は適用しない。出力の幅・高さは常に 1 以上で、1 への補正を適用した場合はアスペクト比が厳密には保たれない（要件 4.6, 4.7。例: 1×201, scale 1.0, max 8 → (1, 8)）。
  - 経緯: 旧仕様の短辺 `floor(…)` は極端な縦横比で 0 となり得た（反例 w=1, h=201, scale=1.0, max_side_length=8 → (0, 8)）。全経路で `max(1, …)` を適用して解消する。
- `scale_to_scale(input_w, input_h, target_w, target_h) -> f64`
  - 目標幅・目標高さがともに非 0 かつ Crop_To_Fit 有効の経路専用。Scale_To の倍率 = `max(target_w/input_w, target_h/input_h)`。1 未満でも 1 へ補正しない（要件 5.1）。
- `scale_to_resize_dims(input_w, input_h, target_w, target_h) -> (resize_w, resize_h)`
  - 目標幅・目標高さがともに非 0 かつ Crop_To_Fit 有効の経路専用。`resize_w = ceil(input_w × scale)`, `resize_h = ceil(input_h × scale)`（要件 5.2）。リサイズ寸法は目標寸法以上になり、`crop_to_fit_origin` が中央切り出しで目標寸法へ揃える（要件 5.3）。
- `scale_to_stretch_dims(target_w, target_h) -> (out_w, out_h)`
  - 目標幅・目標高さがともに非 0 かつ Crop_To_Fit 無効の経路。縦横比を無視し出力 = `(target_w, target_h)`（要件 5.4）。実リサイズは画像全体を目標寸法へ引き伸ばす。
- `scale_to_fit_one_side_dims(input_w, input_h, target_w, target_h) -> (out_w, out_h)`
  - 目標幅・目標高さのちょうど一方が 0 の経路（前提: 両方 0 は Preflight で `InvalidInput` 済み）。`target_w != 0` のとき `out_w = target_w`, `out_h = max(1, floor(target_w × input_h / input_w))`。`target_h != 0` のとき `out_h = target_h`, `out_w = max(1, floor(target_h × input_w / input_h))`（要件 5.5, 5.6）。整数化は floor を基本とし、算出側が 1 未満なら 1 へ補正する（補正時はアスペクト比が厳密には保たれない）。Crop_To_Fit は適用しない（要件 5.7）。
- `scale_to_output_dims(input_w, input_h, target_w, target_h, crop_to_fit) -> ScaleToPlan`
  - Scale_To の分岐を一元化する。`ScaleToPlan { resize: (w, h), crop: Option<(x, y, w, h)> }` を返す。分岐:
    1. 両方非 0 かつ `crop_to_fit == true`: `resize = scale_to_resize_dims`、`crop = Some(crop_to_fit_origin(...) + 目標寸法)`（要件 5.1〜5.3）。
    2. 両方非 0 かつ `crop_to_fit == false`: `resize = scale_to_stretch_dims`、`crop = None`（要件 5.4）。
    3. ちょうど一方が 0: `resize = scale_to_fit_one_side_dims`、`crop = None`（要件 5.5〜5.7）。
  - 片方 0 のとき `crop_to_fit` の入力値は **実効値 false として扱う（適用しない）**。UI は片方 0 で Crop_To_Fit を無効化して false を送る（要件 1.8）が、true が送信されても `InvalidInput` にせず無視もせず、本関数の分岐 3 が一貫して非適用とする。この扱いは設定検証（Property 8）でも受理側に含める。
- `crop_to_fit_origin(resize_w, resize_h, target_w, target_h) -> (x, y)`
  - 中央矩形の左上座標 `x = floor((resize_w - target_w)/2)`, `y = floor((resize_h - target_h)/2)`。切り出し後の出力は `target_w × target_h`（要件 5.3）。`resize >= target`（両方非 0 の Scale_To の性質）を前提に非負を保つ。
- `blend_pixels(main: &[u8], secondary: &[u8], rate: f64) -> Vec<u8>`
  - 対応画素を `round(main*(1-rate) + secondary*rate)` で混合する（RGBA チャンネルごと、要件 6.7）。`rate == 0.0` は main と一致、`rate == 1.0` は secondary と一致（要件 6.3, 6.8）。両入力は同一長（同一寸法・同一チャンネル）であることを前提とし、呼び出し側が寸法・モードを揃える。

### logic::natural_order / 自然順比較（要件 2.5, 15.5）

- `natural_cmp(a: &str, b: &str) -> Ordering`
  - ファイル名を「数値部分は数値として、その他は大文字小文字を区別しない文字列として」比較する決定的な全順序。参照実装のフォルダ列挙順（`listfiles` の自然順）に相当する。
- `natural_sort(names: &mut Vec<String>)`
  - `natural_cmp` で安定ソートする。列挙結果の対象順を固定する（要件 2.5, 15.5）。

### services::upscale_service / フォルダ列挙・Preflight・オーケストレーション（要件 2, 7, 8, 9, 10, 11, 12, 13, 14, 15）

副作用を持つサービス層。純粋ロジックと Upscaler トレイトを結線する。

- `enumerate_targets(source_folder) -> Result<EnumerationResult>`
  - Source_Folder 直下（非再帰）を走査し、サブフォルダを走査せず、名前が `.` で始まらないファイルの拡張子を大小無視で `.jpg/.jpeg/.png/.gif` と完全一致させて対象へ含める（要件 2.4, 9.1）。`.mp4`・`.` 始まり・対応外拡張子は除外一覧（パス + 理由）へ記録する（要件 2.6, 9.8）。対象は Natural_Name_Order で固定する（要件 2.5）。フォルダが存在しない・フォルダでない・読めない場合は `Err`（`NotFound` / `AccessDenied`）を返す（要件 2.7, 2.8）。
  - Current_Folder が入力元で対象がメイン一覧・選択集合の場合、対象パス列はコマンド境界から渡す（Selection_Mode 解決は UI/コマンド層の責務、要件 2.1, 2.2, 2.3）。この関数は「フォルダ直下列挙」の共通ロジックを提供し、Input_Folder 経路と Current_Folder 全件経路が共有する。
- `preflight(request) -> Result<Preflight, AppError>`
  - 画像を一切変換せずに検証・確定する（要件 8.1, 11.10, 13.4）。手順:
    1. Source_Folder / Output_Folder を正規化した絶対パスへ確定（要件 7.1）。
    2. 正規化後に一致すれば `InvalidInput` で拒否（同一入出力、要件 7.5）。
    3. 設定を検証（Scale_By/Scale_To 排他・数値範囲・刻み・Scale_To の目標幅/高さは 0 または 64〜8192 の 8 刻み・両方 0 は不可・Secondary_Rate・Main_Upscaler 必須・Scale_To での Max_Side_Length 無効）。不正は `InvalidInput`（要件 3.1〜3.10, 6.2）。
    4. Upscaler_Registry が空なら全体エラー（要件 6.10）。Main / 指定 Secondary が Upscaler_Ready でなければ `ModelLoad` / `Unsupported`（要件 6.9, 13.1, 13.2）。
    5. Output_Folder を作成しディレクトリ確認・読取確認・検証用ファイルの作成/削除で書込権限を確認。失敗は Preflight 失敗（要件 7.2, 7.3, 7.8）。
    6. 対象を列挙・確定（Natural_Name_Order）。対象 0 件なら「画像処理を開始しない」印を付けて返す（要件 2.9, 14.7）。
    7. 各対象の Output_File パス（元 basename + 元拡張子）を確定し、既存 Output_File を衝突として固定記録（要件 7.4, 8.1, 8.2）。
    8. メモリ不足を検出したら全体エラー（要件 13.3）。
  - Preflight が確定した対象一覧だけを処理し、生成中の Output_File を入力対象へ足さない（要件 7.6）。
- `run_upscale(registry, request, preflight, cancel, on_progress) -> UpscaleReport`
  - 確定した Preflight をもとに処理フェーズを実行するオーケストレーション（`inference_service::run_inference` に相当）。初期・開始・終端の Progress を通知し（要件 11.3〜11.6）、各画像を `process_one_image` で処理し、成功/衝突/個別失敗/キャンセルを相互排他に集計して `UpscaleReport` を返す（要件 12.6, 14.1, 14.2）。画像開始直前でキャンセルを確認する（要件 12.2〜12.5）。
- `process_one_image(registry, main, secondary, settings, input_path, output_path) -> ItemOutcome`
  - 1 画像を処理する。読込・`.gif` は先頭フレームのみ・RGB/RGBA 正規化（要件 9.1〜9.3）。確定名 Output_File の再確認（存在すれば衝突、要件 8.4）。Main 変換、`Secondary_Rate > 0` なら同じ元画像へ Secondary 変換して `blend_pixels` で混合（要件 6.3, 6.5〜6.8）。透過入力を JPEG 保存する場合は黒背景へ合成（要件 9.5）、同形式保存はアルファ保持（要件 9.4）。Atomic_Write で保存（要件 10.1〜10.3）。読込・デコード・変換・エンコード・保存の失敗は個別失敗（入力/出力パス + 理由）として返し、他画像へ影響しない（要件 9.7, 10.4, 13.5, 13.6）。
- `atomic_write(output_folder, final_name, encoded_bytes) -> Result<()>`
  - 同一 Output_Folder 内に一意な一時ファイル名を作る（既存同名一時ファイルは壊さず別名、要件 10.1）。一時ファイルへ完全書込後、確定名 Output_File が存在しないことを確認してから rename で公開する（要件 10.2）。いずれかの失敗で一時ファイルを削除し Output_File を公開しない（要件 10.3）。

### Upscaler / Upscaler_Registry（要件 6, 13.2）

- `trait Upscaler`
  - `fn name(&self) -> &str`（表示名・識別に使う）。
  - `fn ready(&self) -> UpscalerReady`（Upscaler_Ready 状態。必要資産を読み込めるか）。
  - `fn upscale(&self, image: &RgbaImageView, settings: &UpscaleSettings) -> AppResult<RgbaImage>`（元画像を設定に従って変換。Scale_By/Scale_To・Max_Side_Length・Crop_To_Fit は `logic::upscale_geom` の結果に従って寸法・切り出しを行う）。実変換（Lanczos/bicubic ビルトイン、または ONNX ベース ESRGAN 系）はトレイト背後に隔離する。`SessionRunner` と同様、PBT はモック実装で検証する。
- `trait UpscalerRegistry`
  - `fn list(&self) -> Vec<UpscalerInfo>`（登録済み全 Upscaler の名称と Upscaler_Ready 状態を返す、要件 6.1）。ダウンロード・インストール・カタログの API は持たない（要件 6.11）。
  - `fn get(&self, name: &str) -> Option<&dyn Upscaler>`（名称解決）。
  - Registry が空（`list()` が空）なら Preflight が全体エラーにする（要件 6.10）。

### コマンド境界（要件 1, 2, 6, 11, 12, 15）

- `list_upscalers() -> Vec<UpscalerInfo>`
  - Upscaler_Registry の一覧と Ready 状態を返す（要件 6.1）。UI の一覧更新指示でも同じ経路。
- `start_upscale(request: UpscaleRequest, operation_id) -> Result<()>`
  - Selection_Mode 由来の対象解決（Current_Folder の全件 / 選択集合、Input_Folder は選択無視で直下全件）を行い（要件 2.1〜2.3）、別スレッドで `preflight` → `run_upscale` を起動する。Preflight 拒否時は Running へ遷移せず全体エラー / 対象 0 件 Report を返す（要件 11.10, 14.7）。進捗は `upscale://progress`、完了は `UpscaleReport` を返す。再実行は毎回新しい operation_id（要件 15.6）で、入力を再列挙する（要件 15.2）。
- `cancel_operation(operation_id)`
  - 既存 `CancelRegistry::request_cancel` へ委譲する（要件 12.1）。既存コマンドを再利用する。

## Data Models

Rust 側のドメインモデル（UI へは JSON DTO として公開）。既存モデルとの関係を明記する。

```rust
// --- 設定・要求（新規） ---

/// アップスケール方式。Scale_By と Scale_To は排他（要件 3.1）。
enum UpscaleMode {
    /// 倍率指定。Max_Side_Length を伴う（要件 4）。
    ScaleBy { scale: f64, max_side_length: u32 },
    /// 目標寸法指定。Crop_To_Fit を伴う（要件 5）。Max_Side_Length は持たない（要件 3.5, 3.9）。
    /// target_w / target_h はそれぞれ 0 または 64〜8192 の 8 刻み（要件 3.3）。両方 0 は不正（要件 3.11）。
    /// 片方が 0 のとき crop_to_fit は実効 false として扱う（要件 5.7）。
    ScaleTo { target_w: u32, target_h: u32, crop_to_fit: bool },
}

/// 入力元の指定（要件 2.1〜2.3）。
enum SourceSelection {
    /// Current_Folder 全件（Selection_Mode 無効時、対象パスはコマンド層が一覧から解決）。
    CurrentAll { folder: String, images: Vec<String> },
    /// Current_Folder の選択集合（Selection_Mode 有効時）。
    CurrentSelected { folder: String, images: Vec<String> },
    /// 明示 Input_Folder（選択無視・直下全件を列挙）。
    InputFolder { folder: String },
}

/// Upscale_Operation の要求（UI → Core、DTO 境界）。
struct UpscaleRequest {
    /// 入力元（要件 2）。
    source: SourceSelection,
    /// 出力先（要件 7）。
    output_folder: String,
    /// 方式・倍率・目標寸法（要件 3, 4, 5）。
    mode: UpscaleMode,
    /// Main_Upscaler 名称（必須、要件 6.2）。
    main_upscaler: String,
    /// Secondary_Upscaler 名称（任意。Secondary_Rate>0 なら必須、要件 3.8, 6.4）。
    secondary_upscaler: Option<String>,
    /// Secondary_Rate 0.00〜1.00・0.05 刻み（要件 3.6, 6.7）。
    secondary_rate: f64,
}

/// process_one_image / Upscaler へ渡す確定済み設定（正規化後）。
struct UpscaleSettings {
    mode: UpscaleMode,
    secondary_rate: f64,
}

// --- 列挙・Preflight（新規） ---

/// 除外理由（要件 2.6, 9.8, 14.3）。
enum ExclusionReason {
    /// `.mp4`。
    Video,
    /// `.` で始まる隠し名。
    Hidden,
    /// 対応外拡張子。
    UnsupportedExtension,
}

/// 除外エントリ（Operation_Report の除外数・理由の根拠、要件 14.3）。
struct Excluded { path: String, reason: ExclusionReason }

/// フォルダ直下列挙の結果（要件 2.4〜2.6）。
struct EnumerationResult {
    /// 対応画像（Natural_Name_Order で固定、要件 2.5）。
    targets: Vec<String>,
    /// 除外エントリ（要件 2.6）。
    excluded: Vec<Excluded>,
}

/// 対象 1 件の入出力対応と Preflight 時点の衝突（要件 7.4, 8.1）。
struct PlannedItem {
    /// 入力画像の絶対パス。
    input_path: String,
    /// Output_Folder 直下の確定 Output_File パス（元 basename + 元拡張子、要件 7.4）。
    output_path: String,
    /// Preflight 時点で既存 Output_File が存在するか（true=衝突固定、要件 8.1）。
    preexisting: bool,
}

/// Preflight の確定結果。処理フェーズはこれだけを見る（要件 7.6, 8.1）。
struct Preflight {
    /// 正規化済み Source_Folder 絶対パス（要件 7.1）。
    source_folder: String,
    /// 正規化済み Output_Folder 絶対パス（要件 7.1）。
    output_folder: String,
    /// 確定した対象と入出力対応・衝突印（Natural_Name_Order 順、要件 2.5, 8.1）。
    planned: Vec<PlannedItem>,
    /// 除外エントリ（要件 2.6, 14.3）。
    excluded: Vec<Excluded>,
    /// 対象 0 件か（true なら処理を開始しない、要件 2.9, 14.7）。
    empty: bool,
}

// --- 進捗（新規、既存 Progress は不変） ---

/// アップスケール進捗イベント（要件 11.3, 11.4, 11.6）。
///
/// 既存 `Progress { operation_id, done, total }` は推論で使用中のため変更せず、
/// 現在ファイルパスを持つ本ペイロードを新設する（設計判断参照）。
struct UpscaleProgress {
    /// Upscale_Operation の識別子（要件 11.2）。
    operation_id: String,
    /// 終端した画像数（成功/衝突/失敗/キャンセルの終端で 1 増加、要件 11.5）。
    done: usize,
    /// 対象総数（0 件なら UI は進捗率 0%、要件 11.7）。
    total: usize,
    /// 現在処理中の入力パス。初期イベントは None（要件 11.3, 11.4, 11.6）。
    current: Option<String>,
}

// --- 結果（新規、既存 OperationReport は流用しない） ---

/// 画像単位のメッセージ（入出力パスと理由を関連付ける、要件 14.4, 14.6）。
struct ItemMessage {
    /// 入力パス。
    input_path: String,
    /// 出力パス（衝突・失敗時。None もあり得る）。
    output_path: Option<String>,
    /// 個別理由（衝突/失敗の説明）。
    reason: String,
}

/// 1 画像の終端分類（相互排他、要件 14.2）。
enum ItemOutcome {
    /// 成功（Output_File 公開）。
    Succeeded { input_path: String, output_path: String },
    /// 衝突（既存 Output_File・非上書き）。
    Conflicted(ItemMessage),
    /// 個別失敗（読込/変換/保存失敗）。
    Failed(ItemMessage),
    /// キャンセル（未処理のまま中止）。
    Cancelled { input_path: String },
}

/// Operation_Report（要件 14.1, 14.2）。
///
/// 既存 `models::OperationReport { succeeded, conflicted, skipped, messages }` は
/// 除外数・失敗数・キャンセル数・入出力パス付きメッセージを持たず要件を満たさない
/// ため、本 DTO を新設する（既存は他機能で使用中のため流用しない）。
struct UpscaleReport {
    /// 対象総数（= 成功 + 衝突 + 失敗 + キャンセル、要件 14.2）。
    total: usize,
    /// 除外数（対応外・隠し名・mp4、要件 14.1, 14.3）。
    excluded: usize,
    /// 成功数。
    succeeded: usize,
    /// 衝突数。
    conflicted: usize,
    /// 失敗数。
    failed: usize,
    /// キャンセル数。
    cancelled: usize,
    /// 画像単位メッセージ（衝突・失敗・除外を入出力パスへ関連付け、要件 14.4, 14.6）。
    messages: Vec<ItemMessage>,
}

// --- Upscaler（新規） ---

/// Upscaler_Ready 状態（要件 6.1, 6.9）。
enum UpscalerReady {
    /// 必要資産を読み込め、変換可能。
    Ready,
    /// 資産未導入・読込失敗（Preflight で ModelLoad/Unsupported の根拠）。
    NotReady { reason: String },
}

/// UI へ返す 1 Upscaler の情報（要件 6.1）。
struct UpscalerInfo {
    /// 表示名・識別名。
    name: String,
    /// Ready 状態。
    ready: UpscalerReady,
}
```

### 型・エンコードの規約（既存流儀に整合）

- パス正規化は Source_Folder / Output_Folder / 各 Output_File に対し「正規化した絶対パス」で統一し、以後の入力・出力・同一性・衝突判定に同じ表現を使う（要件 7.1）。
- 画像読込・リサイズ・エンコードは既存依存の `image` クレートを再利用する（`image::open` / `DynamicImage` / `RgbaImage` / `image::codecs::png::PngEncoder` / JPEG エンコーダ）。既存 `file_service` の `encode_png` に相当する経路を踏襲する。
- 出力形式は元拡張子に従う（`.png`/`.gif` はアルファ保持、`.jpg`/`.jpeg` は RGB・透過は黒背景合成、要件 9.4, 9.5）。`.gif` は先頭フレームのみを 1 枚として扱いアニメーションを引き継がない（要件 9.2）。
- Metadata の完全な引き継ぎは保証せず、欠落だけでは失敗にしない（要件 9.6）。

### 既存モデルとの関係まとめ

| 対象 | 既存 | 本機能 |
|------|------|--------|
| 進捗ペイロード | `Progress { operation_id, done, total }`（推論で使用中） | 不変。`UpscaleProgress`（+ `current`）を新設 |
| 結果 DTO | `OperationReport { succeeded, conflicted, skipped, messages }` | 流用せず `UpscaleReport`（total/excluded/…/入出力パス付きメッセージ）を新設 |
| キャンセル | `CancelRegistry`（operation_id → `Arc<AtomicBool>`） | そのまま再利用（要件 12） |
| 進捗ブリッジ | `ProgressEmitter` / `RecordingEmitter` / `FnEmitter` | 同型で `UpscaleProgress` を通す（`&mut dyn FnMut(UpscaleProgress)`） |
| 変換境界 | `SessionRunner` トレイト（実 ort を隔離） | 同思想の `Upscaler` トレイト（実変換を隔離、PBT はモック） |
| フォルダ列挙 | `file_service::list_images`（直下・大小無視・`sort()`・mp4 含む） | `enumerate_targets`（直下・`.` 除外・mp4 除外・`.jpg/.jpeg/.png/.gif`・Natural_Name_Order） |
| エラー型 | `AppError` / `AppErrorKind`（既存種別で充足） | 新規種別追加なし（InvalidInput/NotFound/AccessDenied/ModelLoad/Unsupported/Io/Cancelled） |

## Correctness Properties

*プロパティとは、システムの全ての妥当な実行にわたって真であるべき特性・振る舞いであり、システムが何をすべきかを形式的に述べたもの。人間可読な仕様と機械検証可能な正しさ保証の橋渡しとなる。*

以下は prework 分析でテスト可能（property）と判定した受入基準を、冗長性を排除して統合したプロパティ。寸法計算・中央切り出し・画素混合・自然順・列挙述語・設定検証・パス導出は純粋ロジックとして網羅的に検証し、Preflight の計画・衝突・Atomic_Write・キャンセル境界・集計はモック Upscaler ＋一時ディレクトリで検証する（実画像デコード／実アップスケーラー／スレッド・時間依存の進捗は統合テストで別途 1〜3 例）。プロパティ間の統合方針:

- 4.5 は 4.3/4.4（Property 3）へ、4.6・4.7 は Property 3 へ、5.7 は Property 19 へ含意されるため個別に立てない。Scale_To の 5.1〜5.3 は Property 4〜6、5.4 は Property 18、5.5・5.6 は Property 19 が担う。
- 6.3（rate=0）・6.8（rate=1）は混合式（Property 7）の境界として 1 つに統合する。
- 8.3・8.5・8.6・15.3・15.4 は Preflight の衝突分類（Property 12）へ、9.1・9.8・14.3 は列挙（Property 1）へ、10.2・10.6・13.6 は Atomic の全か無か（Property 13）へ統合する。
- 12.6・14.1・14.2・14.4・14.6・13.5 は分類網羅・集計（Property 15）へ統合する。

### Property 1: 列挙述語の同値と分割

*任意の* フォルダ直下のファイル名集合（隠し名・`.mp4`・対応/非対応拡張子・大文字混在・サブフォルダを含む）について、`enumerate_targets` が対象へ含めることは「名前が `.` で始まらず、末尾拡張子が大小無視で `.jpg`／`.jpeg`／`.png`／`.gif` のいずれかに完全一致し、ディレクトリでない」ことと同値であり、対象集合と除外集合は交差せず、その和は直下の全ファイルに一致し、各除外エントリの理由（Video／Hidden／UnsupportedExtension）は名前から導かれる理由と一致する。サブフォルダは走査されない。

**Validates: Requirements 2.4, 2.6, 9.1, 9.8, 14.3**

### Property 2: Natural_Name_Order の全順序と決定性

*任意の* ファイル名列について、`natural_cmp` は全順序（反射・反対称・推移）を満たし、`natural_sort` は冪等（2 回適用で不変）であり、数値部分は数値として（例 `img2 < img10`）、非数値部分は大文字小文字を区別しない文字列として比較される。同一入力に対し常に同一順序を返す。

**Validates: Requirements 2.5, 15.5**

### Property 3: Scale_By の寸法計算・長辺制限・1 未満補正

*任意の* 入力寸法（幅・高さとも 1 以上）・指定倍率・Max_Side_Length について、`scale_by_dims` の出力は次と一致する。`max_side_length == 0` または「`floor(入力長辺 × 倍率) ≤ max_side_length`」のとき、出力 = `(max(1, floor(入力幅 × 倍率)), max(1, floor(入力高さ × 倍率)))`。「`floor(入力長辺 × 倍率) > max_side_length`」のとき、出力長辺 = `max_side_length`、出力短辺 = `max(1, floor(max_side_length × 入力短辺 / 入力長辺))`（したがって `max_side_length < 入力長辺` なら縮小となる）。いずれの場合も出力の幅・高さは 1 以上である（反例 `(1, 201, 1.0, 8)` は `(1, 8)`）。Scale_By 経路は中央切り出し座標を生成しない。

**Validates: Requirements 4.1, 4.2, 4.3, 4.4, 4.5, 4.6, 4.7**

### Property 4: Scale_To の倍率（1 未満を補正しない）

*任意の* 入力寸法と、ともに非 0 の目標寸法について、`scale_to_scale` は `max(目標幅 / 入力幅, 目標高さ / 入力高さ)` に等しく、入力が目標より大きく倍率が 1 未満になる場合でも 1 へ補正しない。

**Validates: Requirements 5.1**

### Property 5: Crop_To_Fit 有効時のリサイズ寸法と目標下限

*任意の* 入力寸法と、ともに非 0 の目標寸法について、`scale_to_resize_dims`（および `crop_to_fit == true` の `scale_to_output_dims` の `resize`）は `(ceil(入力幅 × 倍率), ceil(入力高さ × 倍率))` に等しく、リサイズ幅は目標幅以上、リサイズ高さは目標高さ以上である。

**Validates: Requirements 5.2**

### Property 6: Crop_To_Fit の中央切り出し座標

*任意の* リサイズ寸法（≥ 目標寸法）と目標寸法について、`crop_to_fit_origin` は `(floor((リサイズ幅 - 目標幅) / 2), floor((リサイズ高さ - 目標高さ) / 2))` を返し、座標は非負かつ切り出し矩形はリサイズ画像内に収まり（`x + 目標幅 ≤ リサイズ幅`、`y + 目標高さ ≤ リサイズ高さ`）、切り出し後の出力寸法は目標幅×目標高さである。

**Validates: Requirements 5.3**

### Property 7: 画素混合と Secondary_Rate の境界

*任意の* 同一寸法の Main 出力・Secondary 出力と `0.0 ≤ rate ≤ 1.0` について、`blend_pixels` の各チャンネル値は `round(main × (1 - rate) + secondary × rate)` に等しく 0〜255 に収まる。`rate == 0.0` のとき出力は Main 出力に一致し、`rate == 1.0` のとき出力は Secondary 出力に一致する。

**Validates: Requirements 6.3, 6.7, 6.8**

### Property 8: 設定妥当性の同値条件

*任意の* アップスケール設定について、Preflight が設定を受理することは、次の連言と同値である。すなわち「Scale_By と Scale_To のいずれか 1 つだけが指定され」、「Scale_By の倍率が 1.00〜8.00 かつ 0.05 刻み」、「Scale_To の目標幅・目標高さがそれぞれ 0、または 64〜8192 かつ 8 刻み」、「Scale_To の目標幅と目標高さがともに 0 ではない」、「Scale_By のとき Max_Side_Length が 0〜8192 かつ 8 刻み」、「Scale_To のとき Max_Side_Length が適用対象として送信されない」、「Secondary_Rate が 0.00〜1.00 かつ 0.05 刻み」、「Secondary_Rate > 0 なら Secondary_Upscaler が指定される」、「Main_Upscaler が指定される」がすべて成り立つこと。いずれかが崩れると `InvalidInput` として拒否し、画像処理を開始しない。

**Validates: Requirements 3.1, 3.2, 3.3, 3.4, 3.5, 3.6, 3.7, 3.8, 3.9, 3.10, 3.11, 6.2**

### Property 9: パス正規化の冪等性と同一入出力の拒否

*任意の* Source_Folder / Output_Folder パスについて、正規化は冪等（`normalize(normalize(p)) == normalize(p)`）であり絶対パスを返す。正規化した Source_Folder と Output_Folder が等しいことは、Preflight が `InvalidInput` として同一入出力を拒否することと同値である。

**Validates: Requirements 7.1, 7.5**

### Property 10: Output_File 名の導出

*任意の* 入力画像パスと Output_Folder について、確定 Output_File はファイル名（元の basename と大文字小文字を含む元拡張子）が入力のファイル名と一致し、親ディレクトリが正規化済み Output_Folder に一致する。自動連番・別名・別保存先を割り当てない。

**Validates: Requirements 7.4, 8.3**

### Property 11: Preflight の対象確定（生成物を入力へ足さない）

*任意の* Source_Folder 直下の画像集合について、Preflight が確定した対象一覧は、その後に Output_Folder（Source_Folder の子フォルダである場合を含む）へファイルが追加されても変化しない。処理フェーズは Preflight が確定した対象のみを処理し、生成中の Output_File を入力対象へ追加しない。

**Validates: Requirements 7.6**

### Property 12: 既存 Output_File の衝突固定（非上書き・再実行安全）

*任意の* Output_Folder 内の既存 Output_File 集合について、Preflight の各 `PlannedItem` の衝突印は「その確定 Output_File が既に存在する」ことと同値であり、衝突印の付いた対象は Upscaler へ渡されず、既存 Output_File と入力画像は変更されない。同一入力・出力・設定で再実行した場合、前回の成功／失敗／キャンセルに関わらず存在する Output_File はすべて衝突として扱われ再生成されず、Output_File が存在しない対象だけが再処理対象となる。

**Validates: Requirements 8.1, 8.2, 8.3, 8.5, 8.6, 15.3, 15.4**

### Property 13: Atomic_Write の全か無か

*任意の* 個別画像保存の結末（成功／変換失敗／エンコード失敗／一時ファイル書込失敗／確定名移動失敗／保存直前に確定名が出現）について、成功時のみ確定名 Output_File が公開され、それ以外では確定名 Output_File が公開されず（既存があれば衝突として非上書き）、当該操作が作成した未完了の一時ファイルは残らない。一時ファイル名は同一 Output_Folder 内で一意であり、既存の同名一時ファイルを壊さず別名を用いる。他画像の成功済み Output_File と入力画像は変更されない。

**Validates: Requirements 8.4, 10.1, 10.2, 10.3, 10.4, 10.6, 13.6**

### Property 14: Preflight 失敗の副作用ゼロ

*任意の* Preflight を失敗させる要求（同一入出力・不正設定・not ready・出力作成/権限失敗・メモリ不足）について、Preflight は新規の Output_File も一時ファイルも作成せず、Output_Folder 内の既存ファイルと入力画像を変更しない。

**Validates: Requirements 10.5, 13.4**

### Property 15: 結末分類の網羅・排他とキャンセル境界

*任意の* 対象列と、任意の画像インデックスで立てたキャンセル要求について、各対象は成功・衝突・個別失敗・キャンセルのちょうど 1 分類へ終端し、`UpscaleReport` の 4 分類件数の合計が対象総数に一致する。キャンセルが確認される直前までに開始された画像は終端まで処理され（成功・衝突・失敗のいずれか）、以降の未開始対象はキャンセルとして記録される（`終端数 + キャンセル数 == 対象総数`）。衝突・個別失敗の各メッセージは非空の入力パスを持ち、出力パスを関連付ける。

**Validates: Requirements 12.2, 12.3, 12.4, 12.6, 13.5, 14.1, 14.2, 14.4, 14.6**

### Property 16: 進捗系列の単調性と各画像 1 回

*任意の* 対象列について、`run_upscale` が通知する `UpscaleProgress` は、処理開始前に `done = 0` かつ `current = None` の初期イベントを、最初の対象開始時に `done = 0` かつ `current = Some(先頭パス)` の開始イベントを含み、以降 `done` は対象が終端するたびにちょうど 1 ずつ単調増加して最終的に対象総数へ達する。同一の対象総数がすべてのイベントで保たれ、各対象の終端は `done` を一度だけ増加させる（重複や飛びがない）。

**Validates: Requirements 11.3, 11.4, 11.5**

### Property 17: 色モード正規化と保存経路のアルファ扱い

*任意の* 入力画像（RGB／RGBA／パレット／グレースケール等）について、Upscaler へ渡す前の正規化結果は RGB または RGBA であり、透過情報が存在する場合は RGBA になる。透過を持つ RGBA を PNG（同形式）として保存し読み直すと各画素のアルファ値が保持され、透過入力を JPEG として保存する場合は透明画素が黒色の不透明背景へ合成された RGB になる。

**Validates: Requirements 9.3, 9.4, 9.5**

### Property 18: Scale_To 引き伸ばし（Crop_To_Fit 無効・両方非 0）

*任意の* 入力寸法と、ともに非 0 の目標寸法について、`crop_to_fit == false` のとき `scale_to_output_dims` は `resize = (目標幅, 目標高さ)`、`crop = None` を返す（縦横比を無視し、出力は目標幅×目標高さに完全一致する）。

**Validates: Requirements 5.4**

### Property 19: Scale_To 片方 0 のフィット

*任意の* 入力寸法（1 以上）と、ちょうど一方が 0 の目標寸法、および任意の `crop_to_fit` 値について、`scale_to_output_dims` は `crop = None` を返し、`target_w != 0` のとき `resize = (target_w, max(1, floor(target_w × 入力高さ / 入力幅)))`、`target_h != 0` のとき `resize = (max(1, floor(target_h × 入力幅 / 入力高さ)), target_h)` となる。0 でない側の出力寸法は目標値に完全一致し、両辺とも 1 以上である。

**Validates: Requirements 5.5, 5.6, 5.7**

## Error Handling

エラーは Core の統一型 `AppError`（種別 `AppErrorKind` ＋メッセージ＋対象パス）で表現し、Tauri コマンド境界で `Result<T, AppError>` として UI へ返す。UI は種別に応じた表示を行う。既存の種別で本機能の異常系はすべて充足するため、**新規のエラー種別追加は不要**である。

本機能での種別の割り当て:

- `InvalidInput`: 設定が範囲外・刻み不一致・方式が 1 つでない・必須入力欠落・Scale_To での Max_Side_Length 送信・Secondary_Rate>0 で Secondary 未指定・Main_Upscaler 未指定（要件 3.7〜3.11, 6.2）、および正規化した Source_Folder と Output_Folder の同一（要件 7.5）。いずれも Preflight を失敗させ画像処理を開始しない。
- `NotFound`: Source_Folder / Input_Folder が存在しない（要件 2.7, 2.8）。
- `AccessDenied`: Source_Folder が読めない、Output_Folder の書込権限がない（要件 2.7, 2.8, 7.8）。
- `Io`: Output_Folder 作成失敗・検証用ファイル作成/削除失敗・一時ファイル書込／リネーム失敗など一般 I/O（要件 7.8, 10.3）。`From<std::io::Error>` により `NotFound`／`AccessDenied`／`AlreadyExists`／`Io` へ写像される。
- `ModelLoad`: Main / Secondary_Upscaler が Upscaler_Ready でなく、必要資産の読込に失敗している（要件 6.9, 13.1, 13.2）。原因と Upscaler 名をメッセージに含める。Upscaler 資産を local-model-management の Model_Dir へ保存しない。
- `Unsupported`: 選択された Upscaler が当該実行環境で提供されない（要件 6.9）。
- `Cancelled`: ユーザー操作による Upscale_Operation の中止（要件 12）。個別対象の中止は `UpscaleReport` のキャンセル数として集計し、全体エラーとしては扱わない。

全体エラー（Preflight 失敗）は `UpscaleReport` を作らず画像処理を開始しない（要件 13.1, 13.3, 13.4）。個別失敗・衝突・キャンセルは `UpscaleReport` へ相互排他に集計する（Property 15）。失敗・キャンセル時は Atomic_Write（一時ファイル → リネーム）と一時ファイル削除により、半端な Output_File を残さない（Property 13, 14）。

## Testing Strategy

### アプローチ

単体テスト（例示・エッジ・エラー）とプロパティテストを併用する。純粋ロジック（`upscale_geom` の寸法計算・中央切り出し・画素混合、`natural_order` の自然順、列挙述語、設定検証、パス導出）はランタイム非依存で網羅的に検証し、Preflight の計画・衝突・Atomic_Write・キャンセル境界・集計・進捗系列はモック `Upscaler` ＋一時ディレクトリで検証する。実画像デコード（`.gif` 先頭フレーム等）・実アップスケーラー変換・スレッド起動・時間依存の進捗（1 秒間隔）・UI 状態遷移は統合テストまたはスモークで 1〜3 例に絞って確認する。

### プロパティテストの構成

- ライブラリはゼロから実装せず、Rust の property-based testing ライブラリ（`proptest`）を採用する（既存 spec と同一）。
- 各プロパティテストは最低 **100 回**の反復（ケース生成）で実行する。
- 各プロパティテストには対応する設計プロパティを参照するコメントを付す。
  - タグ形式: **Feature: folder-upscaling, Property {番号}: {プロパティ本文}**
- 各 Correctness Property は単一のプロパティテストで実装する（Property 1〜19）。
- ジェネレータは以下のエッジを必ずカバーする:
  - ファイル名集合: 隠し名（`.` 始まり）・`.mp4`・大文字拡張子（`.JPG`/`.PNG`）・非対応拡張子・拡張子なし・サブフォルダ・重複 basename（Property 1）。
  - 自然順: 数値埋め込み（`img2`/`img10`/`img010`）・大小混在・非 ASCII・空文字・数値のみ（Property 2）。
  - 寸法: 正方形／横長／縦長・入力長辺 = Max_Side_Length ちょうど・`floor(long×scale)` が limit にちょうど一致／1 超過・倍率境界（1.00/8.00）・目標がアスペクト比一致／不一致（Property 3〜6）。極端な縦横比（1×201・201×1 など、floor 結果が 0 になる入力）と反例 `(1, 201, 1.0, 8) → (1, 8)`（Property 3）。目標寸法の片方 0（幅のみ／高さのみ）・算出側が 1 未満になる極端比・片方 0 で `crop_to_fit == true` を送信するケース・両方非 0 で Crop_To_Fit 有効／無効（Property 5, 18, 19）。
  - 混合: `rate` の境界（0.00/0.05/1.00）・同色／異色画素・全チャンネル境界値（0/255）（Property 7）。
  - 設定: 各パラメータの下限/上限/刻みちょうど/刻み外し・方式 0 個／2 個・rate>0 で secondary 有無・Main 有無・ScaleTo で max_side 送信・目標幅/高さの 0（片方／両方）と 1〜63 などの範囲外（Property 8）。
  - パス: 末尾区切り有無・相対/絶対・非 ASCII・大文字拡張子・Source==Output（Property 9, 10）。
  - Preflight/衝突: 既存 Output_File 部分集合・全件既存（再実行）・Output が Source 子フォルダ・処理後の追加ファイル（Property 11, 12）。
  - Atomic: 各失敗点注入（変換/エンコード/書込/移動/保存直前の確定名出現）・既存同名一時ファイル（Property 13, 14）。
  - 結末/キャンセル: 成功/衝突/失敗の混在列・任意インデックスでのキャンセル・全キャンセル・キャンセルなし（Property 15, 16）。
  - 色モード: RGB/RGBA/パレット/グレースケール・アルファ有無（Property 17）。

### 単体テスト（例示・エッジ・エラー）

- 寸法の具体例: `scale_by_dims(1, 201, 1.0, 8) == (1, 8)`、目標幅 512・目標高さ 0・入力 1000×500 で `512×256`、両方 0 の設定が `InvalidInput`（要件 3.11, 4.7, 5.5）。

- フォルダ不在・非フォルダ・読取不可で Preflight が `NotFound`／`AccessDenied` を返し planned を作らないこと（要件 2.7, 2.8）。
- 対象 0 件（空フォルダ／全件除外／選択 0 件）で `empty=true`・`total=0` の Report を返し処理を開始しないこと（要件 2.9, 14.7）。
- `.gif` の先頭フレームのみを 1 枚として処理しアニメーションを引き継がないこと（要件 9.2）。
- Metadata 欠落だけでは失敗にしないこと（要件 9.6）。
- Upscaler が not ready のとき `ModelLoad`／`Unsupported` で処理を開始しないこと、Registry 空で全体エラーになること（要件 6.9, 6.10, 13.1）。
- Preflight でメモリ不足を検出したとき全体エラーで Report を作らないこと（要件 13.3）。
- 再実行が新しい operation_id を割り当て、入力を再列挙すること（要件 11.2, 15.2, 15.6）。

### 統合テスト（PBT を用いない領域、各 1〜3 例）

- 主/副の呼出契約: `Secondary_Rate > 0` のとき Main / Secondary が同一元画像・同一設定を受けること、`Secondary_Rate == 0` のとき Secondary が呼ばれないこと（要件 6.3, 6.5, 6.6）。モック `Upscaler` の呼出記録で確認する。
- スレッド・非ブロッキング: `start_upscale` が別スレッドで `preflight`→`run_upscale` を起動し UI スレッドを塞がないこと（要件 11.1）。
- 時間依存進捗: 1 画像処理が 1 秒を超える場合に 1 秒以内間隔で同じ `current` を通知すること（要件 11.6）。遅延を注入したモック Upscaler で確認する。
- キャンセル配線: `cancel_operation` が既存 `CancelRegistry` へ operation_id 単位で登録し、画像境界で共有 `AtomicBool` を観測して中止すること（要件 12.1）。

### PBT を用いない領域

- Upscaler 取得の不流用（要件 6.11, 13.2）は型設計で担保する。`Upscaler` トレイト・`UpscalerRegistry` にダウンロード・インストール・カタログ API を持たせず、local-model-management の Model_Catalog / Model_Dir / Download_Operation へ依存しないことをコンパイル時に保証する（1 例で Model_Dir へ書き込まないことを確認）。
- UI 表示（Folder_Upscaling パネルのレイアウト、Upscaler 一覧・Ready 表示、進捗率・現在ファイル表示、実行/キャンセルボタンの状態遷移、Operation_Report の 6 件数表示、0 件と成功の区別、再実行 Report の区別）は snapshot／手動確認とする（要件 1.1〜1.7, 6.1, 11.7〜11.10, 14.5, 14.7, 15.1, 15.7）。
- スレッド起動・イベント emit・`AppHandle` 依存の配線は実行時ランタイムを要するため、同期コア（`run_upscale`）を単体・property で検証し、配線は統合スモークで確認する。
