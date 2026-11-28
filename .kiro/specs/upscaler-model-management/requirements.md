# Requirements Document

## Introduction

本機能は、既存 TagEditor（Tauri v2 + Rust Core + 静的フロントエンド）のアップスケール機能（folder-upscaling spec 実装済み）に対して、アップスケールモデルの「選択・取得状態表示・取得」を、既に実装済みの推論モデル管理（local-model-management spec）と対称的な方式へ整える。

再設計の柱は次の 4 点である。

1. **アップスケーラーの固定カタログ化**: 選択可能なアップスケーラーを、コードに固定で持つカタログ（Upscaler_Catalog）として提供する。Model_Dir 配下のフォルダ走査でアップスケーラーを発見する方式は採らない。カタログは AUTOMATIC1111 / Forge の Extra タブ由来のアップスケーラー定義を取り込む。
2. **未取得モデルの選択肢表示**: 取得済み（Upscaler_Present）か未取得（Upscaler_Not_Present）かに関わらず、Upscaler_Catalog の全アップスケーラーを選択肢および一覧に提示する。ダウンロード不要の組み込みアップスケーラー（None / Lanczos / Nearest）も選択肢に含める。
3. **実行時の遅延ダウンロード**: アップスケール実行時に、選択されたアップスケーラーが Upscaler_Not_Present なら、変換に先立って Model_Dir へダウンロードしてから変換する（推論モデルの遅延ダウンロードと同じ挙動）。
4. **モデル管理タブのサブタブ分離**: 既存のモデル管理タブ（`data-panel="model"`）内にサブタブを設け、「Tagger（推論）用モデル」と「アップスケール用モデル」を分けて、一覧・取得状態表示・ダウンロードできるようにする。

Upscaler_Catalog の初期収録対象は、AUTOMATIC1111 / Forge のアップスケーラー定義を調査した次の集合とする。

- 組み込み（ダウンロード不要・モデル管理の取得対象外）: None / Lanczos / Nearest
- ダウンロード対象（固定カタログ）:
  - ESRGAN 4x（倍率 4）
  - R-ESRGAN General 4xV3（倍率 4）
  - R-ESRGAN AnimeVideo（倍率 4）
  - R-ESRGAN 4x+（倍率 4）
  - R-ESRGAN 4x+ Anime6B（倍率 4）
  - R-ESRGAN 2x+（倍率 2）
  - SwinIR 4x（倍率 4）

本機能のスコープは「アップスケールモデルのカタログ化・選択肢表示・取得状態表示・遅延ダウンロード・モデル管理タブのサブタブ分離 UI」である。ダウンロードした重みファイル（`.pth`／`.safetensors`／`.onnx` 等）を用いて実際に画像を変換するエンジン（実変換・実推論）の実装は、本機能のスコープ境界を要件 7 で明示的に規定する（本機能では実変換エンジンそのものを完成させない）。

本ドキュメントは、既存 folder-upscaling spec の Upscaler / Upscaler_Registry（現状 EmptyUpscalerRegistry により空）と、local-model-management spec の Model_Dir・Download_Operation・取得状態判定の仕組みを前提とし、それらと対称的にアップスケールモデル管理を規定する位置づけである。

なお以下は本要件では確定させず、設計フェーズで詰める前提とする。

- ダウンロード対象アップスケーラーの重み形式（`.pth`／`.safetensors`／`.onnx`）を実変換でどう扱うか（PyTorch/spandrel 依存か ONNX 変換か）の技術選定
- Upscaler_Catalog に最終的に載せる具体的アップスケーラー集合の増減
- 遅延ダウンロードの取得元 URL のうち、リダイレクトやミラーの扱い

要件レベルでは「固定カタログに定義されたアップスケーラーを、取得状態に関わらず選択肢へ提示し、実行時に Model_Dir へ遅延ダウンロードする」「モデル管理タブ内でサブタブにより Tagger 用とアップスケール用を分離する」という水準で記述する。

## Glossary

- **TagEditor**: 本アプリケーション全体。Tauri ベースのデスクトップアプリ。
- **Core**: Rust で実装されるコアロジック層（ファイル操作、タグ処理、推論、アップスケール、モデル取得を担う）。
- **UI**: WebView 上で動作するフロントエンド層。ユーザー操作を受け付け Core を呼び出す。
- **Upscaler**: 画像を拡大変換する実装の抽象境界（既存 folder-upscaling の `Upscaler` トレイトに対応）。
- **Upscaler_Variant**: Upscaler_Catalog に登録された、選択可能な個別のアップスケーラーの定義。識別子・表示名・倍率・種別（組み込みか取得対象か）・取得元を持つ。
- **Upscaler_Catalog**: 選択可能な Upscaler_Variant の集合。コードに固定で保持する。AUTOMATIC1111 / Forge の Extra タブ由来のアップスケーラー定義を取り込む。
- **Builtin_Upscaler**: ダウンロードを要しない Upscaler_Variant（None / Lanczos / Nearest）。モデル管理の取得対象外であり、常に Upscaler_Present とみなす。
- **Downloadable_Upscaler**: 重みファイルのダウンロードを要する Upscaler_Variant（ESRGAN / R-ESRGAN 各種 / SwinIR 等）。
- **Upscaler_Weight**: 1 つの Downloadable_Upscaler を変換に用いるために必要な重みファイル（`.pth`／`.safetensors`／`.onnx` 等）。
- **Upscaler_Source**: Downloadable_Upscaler の取得元（重みファイルのダウンロード URL）。取得（Download_Operation）にのみ用い、変換には用いない。
- **Model_Dir**: アプリのインストールディレクトリ配下に置かれる、固定のモデル配置フォルダ（local-model-management と共有する既存概念）。取得済みの Upscaler_Weight はこのフォルダ配下に保存される。
- **Upscaler_Present**: ある Upscaler_Variant が利用可能な状態。Builtin_Upscaler は常に Upscaler_Present。Downloadable_Upscaler は Upscaler_Weight が Model_Dir 配下に揃っている場合に Upscaler_Present。
- **Upscaler_Not_Present**: ある Downloadable_Upscaler が Upscaler_Present でない状態。Upscaler_Weight が Model_Dir 配下に揃っておらずローカルから読み込めない。
- **Download_Operation**: 特定の Downloadable_Upscaler の Upscaler_Weight を Upscaler_Source から Model_Dir へ取得する処理。遅延ダウンロードと明示ダウンロードの双方を含む（local-model-management と共通の仕組み）。
- **Model_Management_Tab**: UI 上でモデルの一覧・取得状態・ダウンロード操作を提供する画面（既存 `data-panel="model"`）。
- **Tagger_Sub_Tab**: Model_Management_Tab 内のサブタブのうち、推論（Tagger）用モデルを扱うもの。
- **Upscaler_Sub_Tab**: Model_Management_Tab 内のサブタブのうち、アップスケール用モデル（Upscaler_Catalog）を扱うもの。
- **Upscale_Run**: ユーザーが指定した Upscaler_Variant と設定でフォルダ内画像を変換する実行（既存 folder-upscaling の start_upscale / run_upscale に対応）。
- **Conversion_Engine**: ダウンロード済みの Upscaler_Weight を読み込み、実際に画像を変換する実装（実推論）。本機能ではスコープ境界を要件 7 で規定する。

## Requirements

### Requirement 1: アップスケーラーの固定カタログ提供

**User Story:** As a ユーザー, I want 利用可能なアップスケーラーの一覧を見たい, so that アップスケールに使うモデルを選べる

#### Acceptance Criteria

1. WHEN ユーザーが Upscaler_Sub_Tab を開く, THE TagEditor SHALL Upscaler_Catalog に登録された全 Upscaler_Variant の一覧を、各項目の表示名を含めて提示する
2. WHEN ユーザーが Upscaler_Sub_Tab を開く, THE TagEditor SHALL 一覧内の Upscaler_Variant を Upscaler_Catalog における定義順（criterion 7 の Builtin_Upscaler を先頭に、続けて criterion 8 の Downloadable_Upscaler を記載順）で提示する
3. THE TagEditor SHALL Upscaler_Catalog を、Model_Dir 配下のフォルダ走査で構築するのではなく、Core 内に固定で定義された Upscaler_Variant の集合として構築する
4. THE TagEditor SHALL Upscaler_Catalog の各 Upscaler_Variant に対し、識別子・表示名・倍率・種別（Builtin_Upscaler または Downloadable_Upscaler の区別）の 4 つのフィールドをいずれも有効な値として保持する
5. THE TagEditor SHALL 各 Upscaler_Variant の識別子および表示名として、空でない文字列を保持する
6. THE TagEditor SHALL 各 Upscaler_Variant の倍率として、拡大を伴わない None を表す 1 倍、または 2 倍以上かつ 4 倍以下の整数倍のいずれかを保持する
7. THE Upscaler_Catalog SHALL Builtin_Upscaler として None・Lanczos・Nearest を含む
8. THE Upscaler_Catalog SHALL Downloadable_Upscaler として ESRGAN 4x・R-ESRGAN General 4xV3・R-ESRGAN AnimeVideo・R-ESRGAN 4x+・R-ESRGAN 4x+ Anime6B・R-ESRGAN 2x+・SwinIR 4x を含む
9. THE TagEditor SHALL Upscaler_Catalog の全 Upscaler_Variant にわたり識別子を一意に割り当てる
10. IF 2 つ以上の Upscaler_Variant に対して同一の識別子が生成される, THEN THE TagEditor SHALL 当該識別子に区別用の接尾辞を付与して一意化し、Upscaler_Catalog 内に重複する識別子が残らないようにする
11. THE TagEditor SHALL 各 Downloadable_Upscaler に対し、空でない文字列である Upscaler_Source（取得元 URL）を保持する
12. IF Upscaler_Catalog に登録された Upscaler_Variant が 1 件も存在しない, THEN THE TagEditor SHALL 利用可能なアップスケーラーが無いことを示す表示を Upscaler_Sub_Tab に提示する

### Requirement 2: 未取得アップスケーラーの選択肢表示

**User Story:** As a ユーザー, I want 未取得のアップスケーラーも選択肢に出してほしい, so that 事前にダウンロードしなくても使いたいモデルを選べる

#### Acceptance Criteria

1. WHEN ユーザーがアップスケール実行の Upscaler 選択肢を開く, THE TagEditor SHALL Upscaler_Catalog に登録された全 Upscaler_Variant を、Upscaler_Present か Upscaler_Not_Present かに関わらず選択肢として提示し、提示順を Natural_Name_Order による決定的な一意順に固定する
2. WHEN ユーザーが Upscaler 選択肢を開く, THE TagEditor SHALL 各 Upscaler_Variant の選択肢に、当該 Upscaler_Variant が Upscaler_Present であるか Upscaler_Not_Present であるかを相互に区別できる観測可能なインジケータを伴わせる
3. THE TagEditor SHALL Builtin_Upscaler を常に Upscaler_Present として、かつ Upscaler_Not_Present のインジケータを付与せずに選択肢として提示する
4. WHEN ユーザーが Upscaler_Not_Present である Downloadable_Upscaler を選択する, THE TagEditor SHALL 当該選択を受け付けて選択状態として保持し、未取得であることだけを理由に選択を拒否しない
5. IF Upscaler_Catalog に Upscaler_Variant が 1 件も存在しない, THEN THE TagEditor SHALL 選択可能な Upscaler_Variant が存在しない旨を提示し、Upscaler_Variant の選択操作を提示しない

### Requirement 3: アップスケーラーのローカル取得状態判定

**User Story:** As a ユーザー, I want どのアップスケーラーが取得済みかを知りたい, so that 事前ダウンロードやダウンロードの要否を判断できる

#### Acceptance Criteria

1. WHEN ユーザーが Upscaler_Sub_Tab を開く, THE TagEditor SHALL 各 Upscaler_Variant について Upscaler_Present または Upscaler_Not_Present のいずれか一意の状態を表示する
2. THE TagEditor SHALL 各 Builtin_Upscaler を常に Upscaler_Present と判定する
3. THE TagEditor SHALL ある Downloadable_Upscaler の Upscaler_Weight が Model_Dir 配下に存在し、かつファイルサイズが 1 バイト以上である場合に限り、当該 Downloadable_Upscaler を Upscaler_Present と判定する
4. IF ある Downloadable_Upscaler の Upscaler_Weight が Model_Dir 配下に欠落している、またはファイルサイズが 0 バイトである, THEN THE TagEditor SHALL 当該 Downloadable_Upscaler を Upscaler_Not_Present と判定する
5. IF Model_Dir が存在しない, THEN THE TagEditor SHALL すべての Downloadable_Upscaler を Upscaler_Not_Present として表示する
6. THE TagEditor SHALL 各 Downloadable_Upscaler の Upscaler_Weight を、Upscaler_Variant ごとに一意な配置となるよう Model_Dir 配下に保存する
7. IF Model_Dir 配下の Upscaler_Weight 存在確認に失敗する（アクセス権限不足または入出力エラー）, THEN THE TagEditor SHALL 当該 Downloadable_Upscaler を Upscaler_Not_Present として表示し、判定不能である旨を示すエラー表示を提示する

### Requirement 4: アップスケール実行時の遅延ダウンロード

**User Story:** As a ユーザー, I want 選んだアップスケーラーが未取得でもアップスケールを実行したい, so that 事前準備なしに拡大処理を始められる

#### Acceptance Criteria

1. WHEN ユーザーが Upscaler_Not_Present である Downloadable_Upscaler を指定して Upscale_Run を実行する, THE TagEditor SHALL 画像変換に先立って当該 Downloadable_Upscaler の Download_Operation を実行し、当該 Download_Operation の進行中である旨を 1 秒以内の間隔で更新しながら表示する
2. WHEN 遅延ダウンロードが完了して当該 Downloadable_Upscaler が Upscaler_Present になる, THE TagEditor SHALL Model_Dir 配下の Upscaler_Weight を用いて Upscale_Run を続行する
3. WHEN ユーザーが既に Upscaler_Present である Upscaler_Variant を指定して Upscale_Run を実行する, THE TagEditor SHALL Download_Operation を行わず Upscale_Run を続行する
4. WHEN ユーザーが Builtin_Upscaler を指定して Upscale_Run を実行する, THE TagEditor SHALL Download_Operation を行わず Upscale_Run を続行する
5. IF 遅延ダウンロードが失敗する, THEN THE TagEditor SHALL 失敗した旨のエラーメッセージを表示し、Upscale_Run の画像変換を実行せず、当該 Downloadable_Upscaler を Upscaler_Present にしないまま Model_Dir の状態を変更しない
6. IF 遅延ダウンロードは成功したが Model_Dir 配下の Upscaler_Weight の読み込みに失敗する, THEN THE TagEditor SHALL 読み込み失敗の旨のエラーメッセージを表示し、Upscale_Run の画像変換を実行しない
7. WHERE Upscale_Run が Main と Secondary の 2 つの Upscaler_Variant を用いる, THE TagEditor SHALL 画像変換に先立って Main、Secondary の順に、Upscaler_Not_Present である各 Downloadable_Upscaler の Download_Operation を実行する
8. IF Main と Secondary のいずれかの遅延ダウンロードが失敗する, THEN THE TagEditor SHALL Upscale_Run の画像変換を実行せず、Output_Folder に部分的な出力を残さない

### Requirement 5: モデル管理タブでのアップスケーラー明示ダウンロード

**User Story:** As a ユーザー, I want アップスケーラーを事前にダウンロードしたい, so that 実行時の待ち時間を避けオフラインでも使える状態にできる

#### Acceptance Criteria

1. THE Upscaler_Sub_Tab SHALL 各 Downloadable_Upscaler にダウンロード操作の要素を提示する
2. THE Upscaler_Sub_Tab SHALL 各 Builtin_Upscaler についてはダウンロード操作の要素を提示せず、取得不要である旨を示す表示を提示する
3. WHEN ユーザーがある Downloadable_Upscaler のダウンロードを指示する, THE TagEditor SHALL 当該 Downloadable_Upscaler の Download_Operation を Upscale_Run とは独立に（Upscale_Run を阻害せず）実行する
4. WHILE Download_Operation が進行中である, THE TagEditor SHALL 当該 Downloadable_Upscaler のダウンロード進捗を 0 以上 100 以下の完了割合として、1 秒以内の間隔で更新し UI に表示する
5. WHEN ユーザーが進行中の Download_Operation のキャンセルを指示する, THE TagEditor SHALL 当該 Download_Operation を中止し、Model_Dir 配下に当該 Download_Operation が生成した未完了の Upscaler_Weight を残さない
6. WHEN ある Downloadable_Upscaler の Download_Operation が正常に完了する, THE TagEditor SHALL 当該 Downloadable_Upscaler を Upscaler_Present として表示に反映する
7. IF Download_Operation がネットワーク到達不能・接続中断・保存先ディスク容量不足のいずれかにより失敗する, THEN THE TagEditor SHALL 当該 Download_Operation を中止し、Model_Dir 配下に当該操作が生成した未完了の Upscaler_Weight を残さず、失敗を示すエラー表示を UI に提示する
8. WHERE 既に Upscaler_Present である Downloadable_Upscaler に対してダウンロードが指示される, THE TagEditor SHALL 当該 Upscaler_Weight を再取得して上書きする
9. IF Upscaler_Present である Downloadable_Upscaler の上書き用 Download_Operation が失敗またはキャンセルされる, THEN THE TagEditor SHALL 上書き前の既存 Upscaler_Weight を保持し、当該 Downloadable_Upscaler の Upscaler_Present 状態を維持したうえで、失敗またはキャンセルを示す表示を UI に提示する

### Requirement 6: モデル管理タブのサブタブ分離

**User Story:** As a ユーザー, I want モデル管理画面で Tagger 用とアップスケール用を分けて管理したい, so that 用途ごとにモデルを把握しやすくなる

#### Acceptance Criteria

1. WHEN ユーザーが Model_Management_Tab を開く, THE TagEditor SHALL Tagger_Sub_Tab と Upscaler_Sub_Tab の 2 つのサブタブを提示し、Tagger_Sub_Tab を初期選択状態とする
2. WHEN ユーザーが Tagger_Sub_Tab を選択する, THE TagEditor SHALL 推論モデル（Model_Catalog の Model_Variant）の一覧・取得状態・ダウンロード操作を表示し、Upscaler_Catalog の内容を表示しない
3. WHEN ユーザーが Upscaler_Sub_Tab を選択する, THE TagEditor SHALL Upscaler_Catalog の Upscaler_Variant の一覧・取得状態・ダウンロード操作を表示し、Model_Catalog の内容を表示しない
4. THE TagEditor SHALL Tagger_Sub_Tab と Upscaler_Sub_Tab のうち常にちょうど 1 つだけを選択状態として表示し、同時に 2 つが選択状態となること、およびいずれも選択状態でないことを許容しない
5. WHEN ユーザーがサブタブを切り替える, THE TagEditor SHALL 切り替え前のサブタブで進行中の Download_Operation をすべて中止せずに継続させ、各 Download_Operation の進行状態を保持する
6. WHEN 進行中の Download_Operation を持つサブタブが再度選択される, THE TagEditor SHALL 当該 Download_Operation の現在の取得状態と進行状態を表示する

### Requirement 7: 実変換エンジンのスコープ境界

**User Story:** As a 開発者, I want 本機能で実装する範囲と実装しない範囲を明確にしたい, so that 取得済み重みをどう扱うかの前提を取り違えずに設計できる

#### Acceptance Criteria

1. THE TagEditor SHALL 本機能の実装対象を、Upscaler_Catalog の定義・取得状態判定・遅延ダウンロード・明示ダウンロード・Model_Management_Tab のサブタブ分離 UI の 5 項目に限定し、画像の実変換処理（Conversion_Engine による Upscale_Run の実行）を実装対象に含めない
2. WHERE ある Downloadable_Upscaler について Conversion_Engine が未実装である, THE TagEditor SHALL 当該 Upscaler_Variant を選択肢および一覧へ、取得状態（未取得／取得済みのいずれか）を付して提示し、かつダウンロード操作を可能にする
3. IF ユーザーが Conversion_Engine が未実装の Upscaler_Variant を指定して Upscale_Run の画像変換に到達する, THEN THE TagEditor SHALL 当該 Upscaler_Variant の変換が未対応である旨を示すエラーメッセージを表示し、かつ当該画像を変換せず元のまま保持する
4. WHILE 複数画像を対象とする Upscale_Run が進行中であり、かついずれかの画像で未実装の Upscaler_Variant による変換未対応が発生した状態である, THE TagEditor SHALL 処理全体を中断せず、残りの各画像の処理を継続し、実行完了時に変換未対応により変換されなかった画像の件数を提示する
5. THE TagEditor SHALL Upscaler_Source を Downloadable_Upscaler の取得（Download_Operation）の用途にのみ使用し、画像変換の入力・出力いずれにも使用しない

> 注記（onnx-gpu-inference spec による置換）: 本要件 7 のスコープ境界（実変換を実装対象に含めない）は、onnx-gpu-inference spec により置換された。上記の元の規定文は経緯として残す。
>
> - 実変換エンジン（Conversion_Engine）は onnx-gpu-inference spec で実装された（Onnx_Upscaler / Builtin_Engine / Engine_Registry）。このため 7.2〜7.4 の「変換未対応」は `EmptyUpscalerRegistry` を用いる経路でのみ生じる。
> - Upscaler_Catalog の取得元は `.pth` から ONNX 版（fp32、Hugging Face の固定リビジョン）に変わり、取得物は SHA-256 で検証される（onnx-gpu-inference 要件 5・6）。
> - `esrgan-4x` は取得元の同一性・ライセンスを確認できないためカタログから除外された（onnx-gpu-inference 要件 5.3）。
> - 保存名が `.onnx` に変わったため、旧カタログの `.pth` だけが残る環境では当該 Downloadable_Upscaler は Upscaler_Not_Present（未取得）として扱われる。旧 `.pth` は自動削除されず、削除しても影響はない（onnx-gpu-inference 要件 6.6〜6.8）。
