# Requirements Document

> **【廃止】** 本 spec は onnx-gpu-inference spec により置換され、未実装のまま廃止された。文書は経緯として残す。

## Introduction

本機能は、既存 TagEditor（Tauri v2 + Rust Core `tag_editor_core` + 静的フロントエンド）のフォルダ単位アップスケールに対して、実際に画像を変換する Conversion_Engine を実装する。

現状、upscaler-model-management spec によりアップスケーラーの固定カタログ、`.pth` 重みのダウンロード、取得状態の表示までは実装済みである。しかし `app.rs` が登録する Registry は `EmptyUpscalerRegistry`（空）であるため、全エントリが「変換未対応」として表示され、実行しても全画像が変換未対応の個別失敗になる。ダウンロードできても使えない状態を解消し、取得済みの `.pth` を用いて実際にアップスケールできるようにすることが本機能の目的である。

実装方針の要点は次のとおり。

1. **推論ライブラリ**: 既存の ONNX Runtime（`ort`）は `.pth`（PyTorch pickle）を読めないため、純 Rust の `candle-core`（CPU）を用いる。`.pth` を直接読み込み、PyTorch や Python を要しない。
2. **対応アーキテクチャ**: カタログの Downloadable のうち、RRDBNet 系（ESRGAN 4x / R-ESRGAN 4x+ / 4x+ Anime6B / 2x+）と SRVGGNetCompact 系（R-ESRGAN General 4xV3 / AnimeVideo）の 6 件を実変換に対応させる。SwinIR 4x は実装量が大きいため本機能の対象外とし、従来どおり「変換未対応」のまま残す。
3. **組み込みアップスケーラー**: None / Lanczos / Nearest も実変換を実装する（`image` クレートのリサイズ）。
4. **大画像対応**: タイル分割（周辺文脈付き）で推論し、メモリ使用量を有界にする。
5. **進捗と全体エラー**: 推論は 1 画像あたり数十秒から数分に及び得るため、1 画像処理中の進捗通知（folder-upscaling 要件 11.6）と、モデル読込失敗の画像処理前の全体エラー化（folder-upscaling 要件 13.1、upscaler-model-management 要件 4.6）を実際に機能させる。

本機能のスコープ外は次のとおり。

- SwinIR 4x の推論（別 spec）。
- GPU（CUDA / Metal）推論。将来のオプション feature とする。
- タイルサイズ等の設定 UI。
- タイル境界でのキャンセル確認。現行の画像境界のみのキャンセル（folder-upscaling 要件 12.2〜12.4）を維持する。
- モデル倍率が必要倍率より小さい場合の繰り返し適用。1 回適用後にリサイズで補う。

本ドキュメントは、既存の folder-upscaling spec（Upscaler / Upscaler_Registry / 寸法計算 / 進捗 / キャンセル）と upscaler-model-management spec（カタログ / 重み配置 / 取得状態 / 遅延ダウンロード）を前提とし、それらの用語を流用する。

## Glossary

- **TagEditor**: 本アプリケーション全体。Tauri ベースのデスクトップアプリ。
- **Core**: Rust で実装されるコアロジック層（`tag_editor_core`）。
- **Conversion_Engine**: 重みを読み込んで画像を変換する実装の総称。Builtin_Engine と Model_Engine を含む。
- **Upscaler**: 画像を拡大変換する実装の抽象境界（folder-upscaling の `Upscaler` トレイト）。
- **Upscaler_Registry**: 利用可能な Upscaler を一覧・名称解決する境界（folder-upscaling の `UpscalerRegistry` トレイト）。
- **Engine_Registry**: 本機能で実装する、カタログ全体に対応した Upscaler_Registry の実装。登録名はカタログの識別子（id）である。
- **Upscaler_Variant**: Upscaler_Catalog に登録された個別のアップスケーラー定義（upscaler-model-management で定義済み）。
- **Upscaler_Catalog**: 選択可能な Upscaler_Variant の固定集合（upscaler-model-management で定義済み）。
- **Builtin_Upscaler**: ダウンロードを要しない Upscaler_Variant（None / Lanczos / Nearest）。
- **Downloadable_Upscaler**: 重みファイルのダウンロードを要する Upscaler_Variant。
- **Weight_File**: Downloadable_Upscaler の重みを保持する `.pth` ファイル。`<Model_Dir>/upscaler/<id>/<file_name>` に保存される。
- **Model_Dir**: アプリのデータディレクトリ配下の固定モデル配置フォルダ（local-model-management で定義済み）。
- **State_Dict**: テンソル名（文字列）から多次元浮動小数点テンソルへの対応表。モデルの学習済み重み全体を表す。
- **Pth_Loader**: Weight_File から State_Dict を取り出す読み込み処理。
- **Zip_Format**: ZIP コンテナ内に `data.pkl` と各テンソルの生データを持つ `.pth` の保存形式（PyTorch 1.6 以降の既定）。
- **Legacy_Format**: ZIP を用いず、複数の pickle とテンソルの生データを連結した `.pth` の旧保存形式（PyTorch 1.6 より前の既定）。
- **Model_Family**: ネットワーク構造の分類。RRDBNet または SRVGGNetCompact。
- **RRDBNet**: ESRGAN / Real-ESRGAN で用いられる、残差中残差密結合ブロック（RRDB）を積んだネットワーク。
- **SRVGGNetCompact**: Real-ESRGAN の軽量ネットワーク。畳み込みと PReLU の列を持ち、最後に PixelShuffle で拡大する。
- **Native_Scale**: モデルが 1 回の推論で拡大する整数倍率。State_Dict の形状から導出する。
- **Model_Engine**: Model_Family のネットワークを用いる Upscaler 実装。Weight_File を遅延読込する。
- **Builtin_Engine**: Builtin_Upscaler に対応する Upscaler 実装（リサイズのみ）。
- **Target_Dims**: Upscaler が出力すべき寸法。Scale_By の出力寸法、または Scale_To の Resize 寸法（Crop_To_Fit の切り出し前）であり、`logic::upscale_geom` が決める。
- **Tile_Core**: タイル推論で 1 回の推論が担当する、入力画像上の矩形領域。
- **Tile_Pad**: Tile_Core の周囲へ追加で与える文脈画素の幅。推論後に出力から取り除く。
- **Receptive_Field_Radius**: ネットワーク出力の 1 画素が依存する入力画素の最大距離（入力画素単位）。
- **Prepare_Step**: Upscale_Operation の画像処理前に、Upscaler が重みを読み込んで使用可能にする段階。
- **Heartbeat_Event**: 1 画像の処理が継続している間、定期的に通知する Progress_Event。処理済み数は増やさない。
- **Progress_Event / Upscale_Operation / Operation_Report / CancelRegistry / Output_Folder / Crop_To_Fit / Scale_By / Scale_To**: folder-upscaling spec の用語集の定義をそのまま流用する。

## Requirements

### Requirement 1: Weight_File の読み込み

**User Story:** As a ユーザー, I want ダウンロード済みの `.pth` ファイルを Python や PyTorch なしで読み込んでほしい, so that 取得したモデルがそのまま使える

#### Acceptance Criteria

1. WHEN Zip_Format の Weight_File が与えられる, THE Pth_Loader SHALL State_Dict の全ての浮動小数点テンソルを名前・形状・値を保って取り出す
2. WHEN Legacy_Format の Weight_File が与えられる, THE Pth_Loader SHALL State_Dict の全ての浮動小数点テンソルを名前・形状・値を保って取り出す
3. WHEN Weight_File のトップレベル辞書が `params_ema` を持つ, THE Pth_Loader SHALL `params_ema` の内容を State_Dict として採用する
4. WHEN Weight_File のトップレベル辞書が `params_ema` を持たず `params` を持つ, THE Pth_Loader SHALL `params` の内容を State_Dict として採用する
5. WHEN Weight_File のトップレベル辞書が `params_ema` も `params` も持たない, THE Pth_Loader SHALL トップレベル辞書そのものを State_Dict として採用する
6. WHEN 16 ビット浮動小数点のテンソルを読み込む, THE Pth_Loader SHALL 32 ビット浮動小数点へ変換して State_Dict に格納する
7. THE Pth_Loader SHALL Weight_File 内の pickle に含まれるコードを実行しない
8. IF Weight_File が存在しない、読み取れない、Zip_Format でも Legacy_Format でもない、破損している、または浮動小数点テンソルを 1 つも含まない, THEN THE Pth_Loader SHALL 対象パスを含む `ModelLoad` エラーを返す
9. IF Weight_File のサイズが 512 MiB を超える, THEN THE Pth_Loader SHALL 読み込みを行わず対象パスを含む `ModelLoad` エラーを返す
10. FOR ALL 有効な State_Dict と保存形式（Zip_Format / Legacy_Format）と採用キー（`params_ema` / `params` / なし）, THE Pth_Loader SHALL 書き出した Weight_File を読み込んで元と等価な State_Dict を得る（ラウンドトリップ）
11. FOR ALL 任意のバイト列, THE Pth_Loader SHALL パニックせず State_Dict または `ModelLoad` エラーのいずれかを返す

### Requirement 2: Model_Family の決定と State_Dict の検証

**User Story:** As a ユーザー, I want モデルの種類を正しく判別して変換に使ってほしい, so that 取得したモデルが期待どおりの結果を出す

#### Acceptance Criteria

1. THE Core SHALL Downloadable_Upscaler の Model_Family をカタログの識別子から決定し、Weight_File のファイル名を判別に用いない
2. THE Core SHALL `esrgan-4x`・`r-esrgan-4x-plus`・`r-esrgan-4x-plus-anime6b`・`r-esrgan-2x-plus` を RRDBNet、`r-esrgan-general-4xv3`・`r-esrgan-animevideo` を SRVGGNetCompact に対応付ける
3. WHEN RRDBNet の State_Dict が与えられる, THE Core SHALL `conv_first`・`body.<N>.rdb<K>.conv<J>`・`conv_body`・`conv_up1`・`conv_up2`・`conv_hr`・`conv_last` の全キーを、特徴チャネル数・成長チャネル数・ブロック数が一貫した構成として検証する
4. WHEN RRDBNet の State_Dict のキーが旧形式（`RRDB_trunk.<N>.RDB<K>.conv<J>`・`trunk_conv`・`upconv1`・`upconv2`・`HRconv`）である, THE Core SHALL 新形式のキー名へ変換してから検証する
5. WHEN SRVGGNetCompact の State_Dict が与えられる, THE Core SHALL `body.0` から `body.<2n+2>` までの畳み込みと PReLU の列を、畳み込み数 n が一貫した構成として検証する
6. THE Core SHALL RRDBNet の Native_Scale を `conv_first` の入力チャネル数から導出する（3 チャネルは 4 倍、12 チャネルは 2 倍）
7. THE Core SHALL SRVGGNetCompact の Native_Scale を最終畳み込みの出力チャネル数 `3 × s²` から導出する
8. IF 導出した Native_Scale が Upscaler_Variant の倍率と一致しない, THEN THE Core SHALL 両者の値を含む `ModelLoad` エラーを返す
9. IF State_Dict に必須キーの欠落、テンソル形状の不整合、または未対応の入力チャネル数がある, THEN THE Core SHALL 欠落または不整合のキー名を含む `ModelLoad` エラーを返す
10. WHEN Downloadable_Upscaler に Model_Family が対応付けられていない（`swinir-4x`）, THE Engine_Registry SHALL 当該 Upscaler_Variant を登録せず、実行時は従来どおり変換未対応の個別失敗として扱われる

### Requirement 3: RRDBNet の推論

**User Story:** As a ユーザー, I want ESRGAN 系のモデルで画像を拡大したい, so that 高品質なアップスケール結果を得られる

#### Acceptance Criteria

1. WHEN 高さ H・幅 W の RGB 入力（各成分 0 以上 1 以下）が与えられる, THE Model_Engine SHALL 高さ H × Native_Scale・幅 W × Native_Scale の RGB 出力を返す
2. WHERE RRDBNet の Native_Scale が 2 である, THE Model_Engine SHALL 入力を PixelUnshuffle（係数 2）してからネットワークへ与える
3. WHERE RRDBNet の Native_Scale が 2 であり入力の高さまたは幅が奇数である, THE Model_Engine SHALL 端画素の複製で偶数寸法へ拡張して推論し、出力を H × 2・W × 2 に切り詰める
4. THE Model_Engine SHALL RRDBNet の活性化に傾き 0.2 の LeakyReLU、RRDB および RDB の残差係数に 0.2、拡大に最近傍補間 2 倍を 2 回用いる
5. WHEN 出力を 8 ビット画像へ変換する, THE Model_Engine SHALL 各成分を 0 以上 1 以下へ収め、255 倍して四捨五入する

### Requirement 4: SRVGGNetCompact の推論

**User Story:** As a ユーザー, I want 軽量な Real-ESRGAN モデルで画像を拡大したい, so that 短時間でアップスケールできる

#### Acceptance Criteria

1. WHEN 高さ H・幅 W の RGB 入力（各成分 0 以上 1 以下）が与えられる, THE Model_Engine SHALL 高さ H × Native_Scale・幅 W × Native_Scale の RGB 出力を返す
2. THE Model_Engine SHALL 畳み込みと PReLU の列、最終畳み込み、PixelShuffle（係数 Native_Scale）の出力に、入力を最近傍補間で Native_Scale 倍した画像を加算して出力とする
3. THE Model_Engine SHALL PixelShuffle をチャネル `c × s² + i × s + j` を出力位置 `(h × s + i, w × s + j)` のチャネル `c` へ対応させる PyTorch と同じ規則で行う
4. WHEN 出力を 8 ビット画像へ変換する, THE Model_Engine SHALL 要件 3.5 と同じ規則で変換する

### Requirement 5: タイル推論

**User Story:** As a ユーザー, I want 大きな画像もメモリ不足にならずにアップスケールしたい, so that 実用的なサイズの画像を処理できる

#### Acceptance Criteria

1. THE Core SHALL Tile_Core の一辺を 128 画素とする
2. WHEN 入力画像の幅と高さがともに Tile_Core の一辺以下である, THE Model_Engine SHALL 分割せず画像全体を 1 回の推論で変換する
3. WHEN 入力画像の幅または高さが Tile_Core の一辺を超える, THE Model_Engine SHALL 画像を Tile_Core の格子へ分割し、各 Tile_Core を Tile_Pad だけ周囲へ拡張（画像外へははみ出さない）して推論し、拡張部を除いた Tile_Core に対応する出力を最終出力へ配置する
4. FOR ALL 入力寸法, THE Core SHALL Tile_Core の集合で入力画像を隙間なく、重複なく覆う
5. FOR ALL 入力寸法, THE Model_Engine SHALL タイル合成後の出力寸法を入力寸法 × Native_Scale に一致させる
6. THE Model_Engine SHALL RRDBNet の Tile_Pad を 16 画素、SRVGGNetCompact の Tile_Pad を Receptive_Field_Radius（畳み込み数 n に対し n + 2 画素）とする
7. FOR ALL SRVGGNetCompact の入力画像, THE Model_Engine SHALL タイル分割した出力を、分割せず推論した出力と 8 ビット値で 1 以内の差に一致させる
8. IF 出力（Native_Scale 倍の画像）の画素数が 100,000,000 を超える, THEN THE Model_Engine SHALL メモリを確保せず、当該画像を出力が大きすぎる旨の個別失敗として扱う

### Requirement 6: 最終寸法・透過・クロップの責務

**User Story:** As a ユーザー, I want 設定した倍率や目標寸法どおりの画像を得たい, so that モデルの固定倍率に関係なく予測できる出力になる

#### Acceptance Criteria

1. THE Model_Engine SHALL 出力を Target_Dims に一致させる
2. THE Core SHALL Target_Dims を `logic::upscale_geom` の関数だけで決定する
3. WHEN Native_Scale 倍の寸法が Target_Dims と異なる, THE Model_Engine SHALL モデルを 1 回だけ適用し、その結果を Lanczos3 で Target_Dims へリサイズする
4. WHEN 入力画像が透過画素を含む, THE Model_Engine SHALL RGB 成分のみをモデルへ与え、元の alpha 成分を Lanczos3 で Target_Dims へリサイズして結合する
5. WHEN 入力画像の全画素が不透明である, THE Model_Engine SHALL 出力の alpha 成分を全画素 255 とする
6. THE Model_Engine SHALL Scale_To の Crop_To_Fit による切り出しを行わず、既存パイプラインの切り出し処理に委ねる

### Requirement 7: 組み込みアップスケーラーの実変換

**User Story:** As a ユーザー, I want ダウンロード不要の None / Lanczos / Nearest でも画像を変換したい, so that モデルを使わない単純な拡大・縮小もできる

#### Acceptance Criteria

1. WHEN Lanczos の Builtin_Engine が画像を変換する, THE Builtin_Engine SHALL Lanczos3 フィルタで Target_Dims へリサイズした RGBA 画像を返す
2. WHEN Nearest の Builtin_Engine が画像を変換する, THE Builtin_Engine SHALL 最近傍フィルタで Target_Dims へリサイズした RGBA 画像を返す
3. WHEN None の Builtin_Engine が画像を変換する, THE Builtin_Engine SHALL モデルを適用せず、Lanczos3 フィルタで Target_Dims へリサイズした RGBA 画像を返す
4. WHEN None の Builtin_Engine が変換する画像の寸法が Target_Dims と一致する, THE Builtin_Engine SHALL 入力と同一の画素を返す
5. THE Builtin_Engine SHALL 重みの読み込みを行わず、常に利用可能な状態として報告する

### Requirement 8: Engine_Registry とアプリへの登録

**User Story:** As a ユーザー, I want 取得したモデルが選択肢から実際に使える状態になってほしい, so that 「変換未対応」と表示されずに実行できる

#### Acceptance Criteria

1. THE Engine_Registry SHALL 全ての Builtin_Upscaler と、Model_Family が対応付けられた全ての Downloadable_Upscaler を、カタログの識別子を名称として登録する
2. WHEN 登録済みの識別子で解決を要求される, THE Engine_Registry SHALL 対応する Upscaler を返し、未登録の識別子には何も返さない
3. WHEN Engine_Registry が一覧を返す, THE Engine_Registry SHALL Builtin_Engine を利用可能、Weight_File が取得済みの Model_Engine を利用可能、未取得の Model_Engine を未取得の理由付きの利用不可として報告する
4. THE TagEditor SHALL 変換エンジンの登録有無（`converter_available`）を重みの取得状態と独立に報告し、重み未取得の Downloadable_Upscaler も登録済みなら登録ありと報告する
5. WHEN アプリが起動する, THE TagEditor SHALL アプリデータディレクトリを基準に Engine_Registry を構築し、`list_upscalers` と `start_upscale` が参照する Registry として管理する
6. THE Engine_Registry SHALL Weight_File の保存先を `upscaler_weight_path` で解決する

### Requirement 9: 重みの遅延読み込みとキャッシュ

**User Story:** As a ユーザー, I want 複数画像の処理でモデルの読み込みが毎回走らないでほしい, so that 処理時間を推論に使える

#### Acceptance Criteria

1. WHEN Model_Engine が最初に変換または Prepare_Step を要求される, THE Model_Engine SHALL Weight_File を読み込んでモデルを構築する
2. WHILE Weight_File のサイズと更新時刻が前回の読み込み時から変わらない, THE Model_Engine SHALL 読み込んだモデルを再利用し、Weight_File を再読込しない
3. WHEN Weight_File のサイズまたは更新時刻が前回の読み込み時から変化する, THE Model_Engine SHALL 次の使用時にモデルを再読込する
4. IF モデルの読み込みに失敗する, THEN THE Model_Engine SHALL Weight_File のサイズと更新時刻が変わらない間は再読込せず、同じエラーを返す
5. WHEN 複数スレッドが同時に同一 Model_Engine のモデルを要求する, THE Model_Engine SHALL 読み込みを 1 回だけ実行する
6. IF Weight_File が存在しない、通常ファイルでない、またはサイズが 0 である, THEN THE Model_Engine SHALL 未取得である旨と対象パスを含む `ModelLoad` エラーを返す

### Requirement 10: Prepare_Step と全体エラー

**User Story:** As a ユーザー, I want 壊れたモデルを選んだときに全画像が個別に失敗するのではなく最初にエラーを知りたい, so that 無駄な待ち時間なく原因を直せる

#### Acceptance Criteria

1. THE Upscaler SHALL 何もしない既定の Prepare_Step を持ち、既存の Upscaler 実装とテスト用モックは変更なしで動作する
2. WHEN 遅延ダウンロードが完了し重みの再確認を通過する, THE Core SHALL 画像処理の開始前に Main、Secondary の順で、Registry が解決できた Upscaler の Prepare_Step を実行する
3. IF Prepare_Step が失敗する, THEN THE Core SHALL Upscaler の名称（カタログの識別子）と原因を含む全体エラーとして `start_upscale` の完了を通知し、画像処理を開始せず Output_Folder にファイルを作成しない
4. WHEN Main または Secondary が Registry で解決できない, THE Core SHALL Prepare_Step を実行せず従来どおり画像ごとの変換未対応として扱う
5. THE Model_Engine SHALL Prepare_Step でモデルの読み込みと構築までを行い、画像の推論を行わない

### Requirement 11: 長時間画像の進捗通知

**User Story:** As a ユーザー, I want 1 枚の処理に時間がかかっても進捗が止まって見えないでほしい, so that 固まったのか処理中なのかを判断できる

#### Acceptance Criteria

1. WHILE 1 つの対象画像の処理が継続している, THE Core SHALL 1 秒以内の間隔で、同じ operation_id・対象総数・処理済み数・現在の入力パスを持つ Heartbeat_Event を通知する
2. THE Core SHALL Heartbeat_Event で処理済み数を増加させず、対象画像の終端 Progress_Event を従来どおり画像ごとに 1 回だけ通知する
3. WHEN 対象画像の処理が完了する, THE Core SHALL Heartbeat_Event の通知を停止し、終端 Progress_Event を通知する
4. WHILE 対象画像の処理が継続している, THE Core SHALL 進捗通知のために画像の変換を中断または遅延させない
5. IF 画像の変換処理が内部エラーでパニックする, THEN THE Core SHALL 当該画像を個別失敗として記録し、残りの画像の処理を継続する

### Requirement 12: 依存・実行環境・スコープ境界

**User Story:** As a 開発者, I want 推論の依存と対象範囲を明確にしたい, so that 保守と将来拡張の判断ができる

#### Acceptance Criteria

1. THE Core SHALL `.pth` の推論に `candle-core` の CPU 実装を用い、版を完全一致指定（`=0.11.1`）で固定する
2. THE Core SHALL `.pth` の推論に ONNX Runtime（`ort`）を用いず、推論時にネットワークアクセスおよび外部プロセスの起動を行わない
3. THE Core SHALL GPU 向けの Cargo feature を既定で有効にしない
4. WHILE Upscale_Operation の対象画像が処理されている, THE Core SHALL キャンセル状態を従来どおり各画像の開始直前にのみ確認する
5. THE TagEditor SHALL `swinir-4x` を従来どおり選択・ダウンロード可能とし、変換エンジン未登録として「変換未対応」と表示する
