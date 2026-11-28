# Requirements Document

## Introduction

本機能は、TagEditorへフォルダ単位の画像アップスケール処理を追加する。ユーザーは現在のフォルダまたは明示した入力フォルダから対象画像を選び、アップスケール方法・アップスケーラー・出力先を指定して一括処理する。

参照調査の対象は、`m:\\repos\\sd-webui-forge-classic` の次の実ファイル。

- `modules/ui_postprocessing.py`: Single Image、Batch Process、Batch from Directory の入力モード、入力/出力先、結果表示
- `scripts/postprocessing_upscale.py`: Scale by / Scale to、倍率、最大辺、目標幅/高さ、Crop to fit、主/副アップスケーラー、副適用率、長辺制限、画像処理
- `modules/postprocessing.py`: フォルダ直下の入力列挙、出力先、元名保存、個別読込失敗、進捗状態、停止処理
- `modules/api/models.py` / `modules/api/api.py`: アップスケールパラメータの型、範囲、意味、アップスケーラー一覧
- `modules/util.py`: `listfiles` の非再帰列挙と自然順

TagEditor側では、参照実装のフォルダ処理の考え方を採用し、TagEditorの既存フォルダ選択・選択モード・バックグラウンド処理・進捗・キャンセル・エラーDTOと整合させる。local-model-managementで定義済みのタグ推論モデルの `Model_Catalog`、`Model_Dir`、`Download_Operation` はアップスケーラー取得へ流用せず、アップスケーラーの取得機能を本仕様で重複定義しない。

> **注記（置換）**: Upscaler取得のModel_Dir・Download_Operation流用禁止、およびアップスケーラー専用カタログ・ダウンロードを対象外とする規定は upscaler-model-management spec により置換された（Model_Dir・ensure_model_dir・CancelRegistry は共有、Model_Catalog / ModelDownloader は Tagger 専用のまま）。

## 採用範囲と対象外

### 採用する範囲

- Folder_Upscaling パネルから実行するフォルダ単位の一括処理
- Current_Folder の全件処理または既存 Selection_Mode による選択画像処理
- 明示した Input_Folder の直下画像を全件処理
- Scale_By、Scale_To、Max_Side_Length、Crop_To_Fit
- Upscaler_Registry に登録済みの Main_Upscaler と任意の Secondary_Upscaler の混合
- Output_Folder への元ファイル名・元拡張子での保存
- 既存出力の非上書き、入力と出力が同一の場合の安全な拒否
- 入力画像の透過・色モードの扱い、Metadata の扱い、Atomic_Write
- 進捗、現在ファイル、キャンセル、個別失敗、全体失敗、部分成功、結果概要、再実行

### TagEditor固有に確定する範囲

- Current_Folder の処理対象は、現在のメイン一覧に存在する画像とする。選択モードが有効な場合は選択画像だけを対象とする。
- 明示した Input_Folder の処理対象は、Input_Folder 直下の対応画像全件とする。メイン一覧の選択状態は明示した Input_Folder の処理へ影響しない。
- Input_Folder は再帰走査しない。サブフォルダ内の画像は対象外とする。
- Output_Folder がSource_Folderと同一の場合は処理開始前に拒否する。入力画像の安全な保持を優先し、インプレース上書きは採用しない。
- Output_Folder 内の既存 Output_File は上書きせず、衝突として記録する。
- アップスケーラーは既存の Upscaler_Registry から選択する。アップスケーラー専用のダウンロード・インストール・カタログは本機能の対象外とする。（注記: 本規定は upscaler-model-management spec により置換された。Model_Dir・ensure_model_dir・CancelRegistry は共有、Model_Catalog / ModelDownloader は Tagger 専用のまま）
- 参照実装の `enable_pnginfo` に相当する任意のメタデータ設定は設けない。任意 Metadata の完全な引き継ぎは保証せず、画像画素・寸法・透過の扱いを本仕様で保証する。

### 参照実装から採用しない範囲

- Single Image の単一画像専用画面
- Batch Process のアップロードファイル列
- Video 入力、動画フレーム処理、MP4出力
- GFPGAN、CodeFormer、顔復元などの後処理
- Web API のBase64入出力、サーバー既定出力先、WebUI固有の連番出力
- local-model-managementのタグ推論モデルをアップスケーラーとして扱う機能

## Glossary

- **TagEditor**: Tauri v2、Rust Core、静的JavaScript UIで構成されるデスクトップアプリケーション。
- **Core**: TagEditorのRust層。画像読込、画像変換、アップスケーラー呼出、ファイル保存、進捗、キャンセル、エラー集計を担う。
- **UI**: TagEditorのWebView上の静的JavaScript画面。Folder_Upscalingの設定入力と結果表示を担う。
- **Folder_Upscaling**: Input_FolderまたはCurrent_Folderの複数画像を同一設定で処理する機能。
- **Current_Folder**: TagEditorのメイン画面で現在開いているフォルダ。
- **Input_Folder**: Folder_Upscalingの入力元として明示的に指定したフォルダ。
- **Source_Folder**: Folder_Upscalingの処理元フォルダ。Current_FolderまたはInput_Folderのいずれか。
- **Output_Folder**: Folder_Upscalingで生成したOutput_Fileを保存するフォルダ。
- **Model_Catalog**: local-model-managementで定義するタグ推論用Model_Variantの集合。Upscalerの一覧には使用しない。（注記: 「Upscaler取得への流用禁止」は upscaler-model-management spec により置換。Model_Catalog は Tagger 専用のまま、Upscaler は専用の Upscaler_Catalog を持つ）
- **Model_Dir**: local-model-managementで定義するタグ推論モデルの固定保存先。Upscaler資産の保存先には使用しない。（注記: 本規定は upscaler-model-management spec により置換。Model_Dir・ensure_model_dir は Upscaler 資産の保存先としても共有する）
- **Download_Operation**: local-model-managementで定義するタグ推論モデルの取得処理。Upscaler資産の取得には使用しない。（注記: 本規定は upscaler-model-management spec により置換。Upscaler の取得は同specのDownload_Operationで行い、CancelRegistry は共有、ModelDownloader は Tagger 専用のまま）
- **Image_File**: TagEditorが画像一覧の対象として扱うファイル。現在の基本対応拡張子は`.jpg`、`.jpeg`、`.png`、`.gif`、`.mp4`で、拡張子判定は大文字小文字を区別しない。
- **Supported_Upscale_Image**: Folder_Upscalingが画像データとして処理するImage_File。`.jpg`、`.jpeg`、`.png`、`.gif`を対象とし、`.mp4`とその他の拡張子を対象外とする。
- **Selection_Mode**: TagEditor上部の既存選択モード。Current_Folderの一覧画像に対する選択集合を一括操作の対象へ切り替える機能。
- **Selected_Image**: Selection_Modeが有効なときにユーザーが選択したCurrent_Folder内の画像。
- **Scale_By**: 入力画像の幅と高さへ同一の倍率を適用する拡大方式。
- **Scale_To**: 目標幅と目標高さで出力寸法を指定する拡大方式。目標幅・目標高さはそれぞれ`0`（未指定）または64以上8192以下の8刻みの整数を取る。両方が`0`でない場合は目標幅×目標高さへ合わせ（Crop_To_Fit有効時は倍率計算と中央切り出し、無効時は縦横比を無視した引き伸ばし）、片方だけが`0`の場合は縦横比を保って`0`でない側の目標寸法へ合わせる。
- **Max_Side_Length**: Scale_Byで適用後の幅または高さの上限とする長辺値。`0`は上限なしを表す。
- **Crop_To_Fit**: Scale_Toで目標幅と目標高さの両方が`0`でない場合に、拡大後画像の中央から目標矩形を切り出す設定。目標幅または目標高さが`0`の場合は適用しない。
- **Main_Upscaler**: 各画像の主変換に必ず使用するUpscaler。
- **Secondary_Upscaler**: Main_Upscalerの出力と混合する任意のUpscaler。
- **Secondary_Rate**: Main_Upscalerの出力に対するSecondary_Upscaler出力の混合率。`0.0`から`1.0`の範囲で指定する。
- **Upscaler**: 入力画像を拡大変換する実装。名称、利用可能状態、画像変換処理を持つ。
- **Upscaler_Registry**: TagEditor実行環境で利用可能なUpscalerの一覧を提供する既存または新設のCore境界。モデルの取得処理は含まない。
- **Upscaler_Ready**: UpscalerがRegistryへ登録され、必要な実行資産を読み込める状態。
- **Upscale_Operation**: 一つの設定、対象集合、operation_idで実行するFolder_Upscalingの処理単位。
- **Output_File**: Output_Folderに生成する画像ファイル。元画像のbasenameと拡張子を保持する。
- **Metadata**: 画素値・幅・高さ・透過情報以外のEXIF、ICC、PNGテキストなどの画像付随情報。
- **Atomic_Write**: 同一Output_Folder内の一時ファイルへ完全な出力を書き、成功時だけOutput_Fileへ確定名で置き換える保存方式。
- **Progress_Event**: Upscale_Operationのoperation_id、対象総数、処理済み数、現在ファイルをUIへ通知するイベント。
- **operation_id**: Upscale_Operationを他の処理から識別する一意な文字列。
- **Operation_Report**: Upscale_Operationの対象総数、除外数、成功数、衝突数、失敗数、キャンセル数、メッセージを含む結果概要。
- **AppErrorKind**: CoreとUIが共有するエラー分類。InvalidInput、NotFound、AccessDenied、ModelLoad、Unsupported、Io、Cancelledなどを含む。
- **InvalidInput**: 入力値または入力関係が仕様範囲外であるエラー分類。
- **ModelLoad**: Upscalerまたは画像変換に必要なモデル資産の読込に失敗したエラー分類。
- **Unsupported**: 実行環境または選択機能が対象外であるエラー分類。
- **Preflight**: 画像処理を開始する前に、入力、出力、設定、Upscaler、必要資源を検証する段階。
- **Natural_Name_Order**: ファイル名を数値部分は数値として、その他の部分は大文字小文字を区別しない文字列として比較する決定的な順序。参照実装のフォルダ列挙順に相当する。

## Requirements

### Requirement 1: Folder_Upscalingの入口と設定画面

**User Story:** As a ユーザー, I want フォルダ単位アップスケールの設定画面を使いたい, so that 複数画像を同じ条件で処理できる

#### Acceptance Criteria

1. WHEN ユーザーがFolder_Upscalingを開く, THE UI SHALL Current_FolderまたはInput_Folderのいずれか一方を入力元として選択できる入力、Output_Folderの入力欄、および実行とキャンセルの操作を提示する
2. WHEN ユーザーがCurrent_Folderを入力元に選択する, THE UI SHALL Current_Folderのパスを表示し、Input_Folderを入力元として選択できない状態にする
3. WHEN ユーザーがInput_Folderを入力元に選択する, THE UI SHALL Input_Folderのフォルダ選択操作と選択後のInput_Folderのパスを表示し、Current_Folderを入力元として選択できない状態にする
4. THE UI SHALL Folder_UpscalingにSingle Image専用入力、アップロードファイル列、動画入力を表示しない
5. WHEN ユーザーがScale_Byを選択する, THE UI SHALL Scale_Byに対応する倍率とMax_Side_Lengthの入力を表示する
6. WHEN ユーザーがScale_Toを選択する, THE UI SHALL Scale_Toに対応する目標幅、目標高さ、Crop_To_Fitの入力を表示し、目標幅と目標高さに`0`を入力できるようにする
7. THE UI SHALL Main_Upscaler、Secondary_Upscaler、Secondary_Rate、選択した設定方式に対応する入力、Output_Folder、実行、キャンセルの入力要素を提示する
8. WHILE Scale_Toの目標幅または目標高さが`0`である, THE UI SHALL Crop_To_Fitの入力を無効化し、Crop_To_Fitを無効値として扱う

### Requirement 2: 処理対象の解決

**User Story:** As a ユーザー, I want 現在の一覧または指定フォルダを処理対象にしたい, so that 必要な画像だけを選べる

#### Acceptance Criteria

1. WHEN Current_Folderが入力元でSelection_Modeが無効である, THE TagEditor SHALL Current_Folderのメイン一覧に存在するSupported_Upscale_Imageをすべて対象へ含める
2. WHEN Current_Folderが入力元でSelection_Modeが有効である, THE TagEditor SHALL Selected_Imageだけを対象へ含める
3. WHEN Input_Folderが入力元である, THE TagEditor SHALL Selection_Modeの選択状態を無視し、Input_Folder直下のSupported_Upscale_Imageをすべて対象へ含める
4. WHEN Coreがフォルダ直下を列挙する, THE Core SHALL サブフォルダを走査せず、名前が`.`で始まらないファイルの拡張子を大文字小文字を区別せず`.jpg`、`.jpeg`、`.png`、`.gif`と完全一致させる
5. WHEN 対象画像を列挙する, THE Core SHALL Natural_Name_Orderで対象順を固定する
6. WHEN `.mp4`、名前が`.`で始まるファイル、または対応拡張子以外のファイルが入力元の直下に存在する, THE TagEditor SHALL ファイルをアップスケール対象から除外し、除外数と除外理由へ記録する
7. IF Current_Folderが存在しない、フォルダではない、または読み取れない, THEN THE TagEditor SHALL Preflightを全体失敗させ、画像処理を開始せずCurrent_Folderのパスを含むエラーを表示する
8. IF Input_Folderが存在しない、フォルダではない、または読み取れない, THEN THE TagEditor SHALL Preflightを全体失敗させ、画像処理を開始せずInput_Folderのパスを含むエラーを表示する
9. WHEN 対象画像が0件である, THE TagEditor SHALL 画像処理を開始せず、対象0件を示すOperation_Reportを表示する

### Requirement 3: アップスケール設定の妥当性

**User Story:** As a ユーザー, I want 倍率と目標寸法を明確な範囲で指定したい, so that 予想外の画像サイズを生成しない

#### Acceptance Criteria

1. THE TagEditor SHALL Scale_ByまたはScale_Toのいずれか1つだけを設定方式として受け付ける
2. THE TagEditor SHALL Scale_Byの倍率を1.00以上8.00以下、0.05刻みの値として受け付ける
3. THE TagEditor SHALL Scale_Toの目標幅と目標高さをそれぞれ`0`、または64以上8192以下、8刻みの整数として受け付ける
4. WHEN Scale_Byが選択されている, THE TagEditor SHALL Max_Side_Lengthを0以上8192以下、8刻みの整数として受け付ける
5. WHEN Scale_Toが選択されている, THE UI SHALL Max_Side_Lengthを無効化する
6. THE TagEditor SHALL Secondary_Rateを0.00以上1.00以下、0.05刻みの値として受け付ける
7. IF 必須入力が欠落している、設定方式が1つでない、数値が範囲外である、または刻み値に一致しない, THEN THE TagEditor SHALL InvalidInputとしてPreflightを失敗させ、画像処理を開始しない
8. IF Secondary_Rateが0.00より大きくSecondary_Upscalerが未指定である, THEN THE TagEditor SHALL InvalidInputとしてPreflightを失敗させ、画像処理を開始しない
9. IF Scale_ToでMax_Side_Lengthが適用対象として送信される, THEN THE TagEditor SHALL InvalidInputとしてPreflightを失敗させ、画像処理を開始しない
10. IF Main_Upscalerが未指定である, THEN THE TagEditor SHALL InvalidInputとしてPreflightを失敗させ、画像処理を開始しない
11. IF Scale_Toの目標幅と目標高さがともに`0`である, THEN THE TagEditor SHALL InvalidInputとしてPreflightを失敗させ、画像処理を開始しない

### Requirement 4: Scale_Byの寸法計算と最大辺制限

**User Story:** As a ユーザー, I want 倍率と最大辺を組み合わせたい, so that 大きすぎる出力を防ぎたい

#### Acceptance Criteria

1. WHEN Scale_ByでMax_Side_Lengthが0である, THE Core SHALL 実効倍率を指定倍率とし、出力幅を`max(1, floor(入力幅 × 実効倍率))`、出力高さを`max(1, floor(入力高さ × 実効倍率))`として画像全体を処理する
2. WHEN Scale_ByでMax_Side_Lengthが0より大きく、指定倍率適用後の入力長辺がMax_Side_Length以下である, THE Core SHALL 実効倍率を指定倍率とし、幅と高さをそれぞれ`max(1, floor(入力寸法 × 実効倍率))`として画像全体を処理する
3. WHEN Scale_Byで指定倍率適用後の入力長辺がMax_Side_Lengthを超える, THE Core SHALL 実効倍率を`Max_Side_Length / 入力長辺`として使用し、出力長辺をMax_Side_Lengthとする
4. WHEN Max_Side_Lengthによる長辺制限を適用する, THE Core SHALL 出力短辺を`max(1, floor(Max_Side_Length × 入力短辺 / 入力長辺))`として整数化する
5. WHEN Scale_ByでMax_Side_Lengthが入力画像の長辺より小さい, THE Core SHALL Max_Side_Lengthを長辺とする縮小結果を生成する
6. WHEN Scale_Byで画像を処理する, THE Core SHALL Crop_To_Fitを適用せず、画像全体を出力する。ただし要件4.7の補正を適用した場合を除き、幅と高さのアスペクト比を保つ
7. WHEN Scale_Byの計算結果である出力幅または出力高さが1未満になる, THE Core SHALL 該当する寸法を1へ補正する。この補正を適用した出力ではアスペクト比が厳密には保たれない（例: 入力1×201、倍率1.00、Max_Side_Length 8の出力は1×8）

### Requirement 5: Scale_ToとCrop_To_Fit

**User Story:** As a ユーザー, I want 目標幅・目標高さへ合わせる方法を選びたい, so that 出力寸法またはアスペクト比を用途に合わせられる

#### Acceptance Criteria

1. WHEN Scale_Toで目標幅と目標高さがともに`0`でなくCrop_To_Fitが有効である, THE Core SHALL 拡大倍率を`max(目標幅 / 入力幅, 目標高さ / 入力高さ)`として計算し、倍率が1未満であっても1へ補正しない
2. WHEN Scale_Toで目標幅と目標高さがともに`0`でなくCrop_To_Fitが有効である, THE Core SHALL リサイズ幅を`ceil(入力幅 × 拡大倍率)`、リサイズ高さを`ceil(入力高さ × 拡大倍率)`として整数化する
3. WHEN Scale_Toで目標幅と目標高さがともに`0`でなくCrop_To_Fitが有効である, THE Core SHALL 中央矩形の左上座標を`x=floor((リサイズ幅 - 目標幅) / 2)`、`y=floor((リサイズ高さ - 目標高さ) / 2)`として切り出し、出力を目標幅×目標高さにする
4. WHEN Scale_Toで目標幅と目標高さがともに`0`でなくCrop_To_Fitが無効である, THE Core SHALL 入力画像の縦横比を無視し、画像全体を目標幅×目標高さへリサイズ（引き伸ばし）して出力する
5. WHEN Scale_Toで目標幅と目標高さのいずれか一方だけが`0`である, THE Core SHALL 入力画像の縦横比を保ち、`0`でない側の寸法を目標値とし、他方の寸法を`floor(目標値 × 入力の他方の寸法 / 入力の対応する寸法)`として算出して出力する（例: 目標幅512・目標高さ0・入力1000×500の出力は512×256）
6. WHEN 要件5.5で算出した寸法が1未満になる, THE Core SHALL 算出した寸法を1へ補正する。この補正を適用した出力ではアスペクト比が厳密には保たれない
7. WHEN Scale_Toで目標幅と目標高さのいずれか一方が`0`である, THE Core SHALL Crop_To_Fitの設定値にかかわらずCrop_To_Fitを適用せず、画像全体を出力する

### Requirement 6: Upscaler_Registryと主/副混合

**User Story:** As a ユーザー, I want 利用可能なアップスケーラーを選択して混合したい, so that 画像ごとに変換品質を調整できる

#### Acceptance Criteria

1. WHEN ユーザーがFolder_Upscalingを開くまたは一覧更新を指示する, THE TagEditor SHALL Upscaler_Registryに登録されたすべてのUpscalerの名称とUpscaler_Ready状態を取得して表示する
2. IF Main_Upscalerが未指定である, THEN THE TagEditor SHALL InvalidInputとして処理を開始しない
3. WHEN Secondary_Rateが0.00である, THE Core SHALL Secondary_Upscalerを呼び出さずMain_Upscalerの出力を最終出力にする
4. WHEN Secondary_Rateが0.00より大きい, THE TagEditor SHALL Secondary_Upscalerの指定を必須とする
5. WHEN Secondary_Rateが0.00より大きくSecondary_Upscalerが指定されている, THE Core SHALL 同じ元入力画像へMain_UpscalerとSecondary_Upscalerを個別に適用する
6. WHEN Main_UpscalerとSecondary_Upscalerを個別に適用する, THE Core SHALL Scale_ByまたはScale_To、Max_Side_Length、Crop_To_Fitを同じ設定で両Upscalerへ渡す
7. WHEN Secondary_Rateが0.00より大きい, THE Core SHALL Main_Upscaler出力とSecondary_Upscaler出力の対応する画素をSecondary_Rateで混合する
8. WHEN Secondary_Rateが1.00である, THE Core SHALL Secondary_Upscaler出力を最終出力にする
9. IF Main_Upscalerまたは指定されたSecondary_UpscalerがUpscaler_Readyでない, THEN THE TagEditor SHALL AppErrorKindのModelLoadまたはUnsupportedとして原因とUpscaler名を表示し、画像処理を開始しない
10. IF Upscaler_Registryが空である, THEN THE TagEditor SHALL アップスケーラーが利用できない旨を全体エラーとして表示し、Folder_Upscalingを開始しない
11. THE TagEditor SHALL Upscaler_RegistryのUpscaler取得にlocal-model-managementのModel_Catalog、Model_Dir、Download_Operationを流用しない
    - 注記: 本規定（6.11）は upscaler-model-management spec により置換された（Model_Dir・ensure_model_dir・CancelRegistry は共有、Model_Catalog / ModelDownloader は Tagger 専用のまま）。元の規定文は経緯として残す

### Requirement 7: Output_Folderとファイル名

**User Story:** As a ユーザー, I want 生成画像を指定フォルダへ元の名前で保存したい, so that 入力と出力の対応を追跡できる

#### Acceptance Criteria

1. WHEN Source_FolderまたはOutput_Folderを受け付ける, THE Core SHALL 各パスを正規化した絶対パスとして確定し、以後の入力、出力、同一性、衝突の判定に同じパスを使用する
2. WHEN Output_Folderが存在しない, THE Core SHALL PreflightでOutput_Folderを作成してディレクトリであることを確認する
3. WHEN Output_Folderが存在するまたは作成された, THE Core SHALL ディレクトリ確認、読取確認、および検証用ファイルの作成と削除によってOutput_Folderの書込権限をPreflightで確認する
4. WHEN Output_Fileを生成する, THE Core SHALL Source_Folderの元画像と同じbasenameおよび大文字小文字を含む元拡張子を使用し、Output_Folder直下へ保存する
5. WHEN 正規化したSource_FolderとOutput_Folderが同一である, THE TagEditor SHALL InvalidInputとしてPreflightを失敗させ、入力画像を変更しない
6. WHEN Output_FolderがSource_Folderの子フォルダである, THE Core SHALL Preflightで確定した入力一覧だけを処理し、生成中のOutput_Fileを入力対象へ追加しない
7. WHEN 入力フォルダまたは出力フォルダにサブフォルダが存在する, THE Core SHALL 再帰走査せず、サブフォルダを出力構造として複製しない
8. IF Output_Folderの作成、ディレクトリ確認、読取確認、検証用ファイルの作成または削除に失敗する, THEN THE TagEditor SHALL Preflightを失敗させ、画像処理を開始せず出力パスを含むエラーを表示する

### Requirement 8: 既存Output_Fileと再実行時の安全性

**User Story:** As a ユーザー, I want 既存ファイルを誤って上書きしたくない, so that 元画像と過去の成果物を保護できる

#### Acceptance Criteria

1. WHEN PreflightでOutput_Fileが存在する, THE Core SHALL そのOutput_Fileを衝突として固定記録し、対象画像をUpscalerへ渡さない
2. WHEN Output_Fileを衝突として固定記録する, THE Core SHALL Output_Fileを上書きせず、入力画像も変更しない
3. THE TagEditor SHALL 既存Output_Fileに自動連番、別名、または別の保存先を割り当てない
4. WHEN Preflight後の処理開始前または保存中にOutput_Fileが存在する, THE Core SHALL 既存Output_Fileを上書きせず衝突として記録し、一時ファイルをOutput_Fileとして公開しない
5. WHEN 同じ入力、出力、設定でUpscale_Operationを再実行する, THE Core SHALL 前回結果の成功、失敗、キャンセルに関係なく存在するOutput_Fileを衝突として扱い、再生成しない
6. WHEN 失敗またはキャンセルした入力画像のOutput_Fileが存在しない, THE Core SHALL 同じ設定で入力画像を再処理できる状態を保持する

### Requirement 9: 入力形式、透過、色モード、Metadata

**User Story:** As a ユーザー, I want 対応画像の色と透過を予測可能な形で扱いたい, so that 画像の見た目を不意に変えたくない

#### Acceptance Criteria

1. WHEN Coreが入力ファイルを判定する, THE Core SHALL ファイル名末尾の拡張子を大文字小文字を区別せず`.jpg`、`.jpeg`、`.png`、`.gif`のいずれかへ完全一致させ、Supported_Upscale_Imageとして扱う
2. WHEN `.gif`を読み込む, THE Core SHALL GIFの先頭フレームだけを1枚の画像として処理し、アニメーションをOutput_Fileへ引き継がない
3. WHEN 入力画像の色モードがRGBまたはRGBA以外である, THE Core SHALL Upscalerへ渡す前にRGBまたはRGBAへ変換し、透明情報が存在する場合はRGBAへ変換する
4. WHEN 透過PNGまたは透過GIFを同じ形式のOutput_Fileへ保存する, THE Core SHALL 透過画素のアルファ値を保持する
5. WHEN 透過入力をJPEG形式のOutput_Fileへ保存する, THE Core SHALL 透過部分を黒色の不透明背景へ合成してRGB画像として保存する
6. WHEN Output_Fileを保存する, THE Core SHALL Metadataの完全な引き継ぎを保証せず、Metadataの欠落だけでは画像処理失敗にしない
7. IF Supported_Upscale_Imageの読込またはデコードに失敗する, THEN THE TagEditor SHALL 入力パスと失敗理由を個別失敗として記録し、他の対象画像の処理を継続する
8. IF `.mp4`または未対応拡張子が入力元の選択集合に含まれる, THEN THE TagEditor SHALL ファイルをUpscalerへ渡さず除外として記録する

### Requirement 10: Atomic_Writeと部分出力

**User Story:** As a ユーザー, I want 書き込み途中の壊れたファイルを残したくない, so that 出力フォルダを安全に再利用できる

#### Acceptance Criteria

1. WHEN CoreがOutput_Fileを保存する, THE Core SHALL Output_Folderと同じフォルダ内に一意な一時ファイルを作成し、同じ一時ファイル名が既に存在する場合は既存一時ファイルを壊さず別名を使用する
2. WHEN Atomic_Writeを実行する, THE Core SHALL 一時ファイルへ画像データを完全に書き込んだ後、確定名のOutput_Fileが存在しないことを確認してからOutput_Fileとして公開する
3. IF 画像変換、エンコード、一時ファイル書き込み、または確定名への移動に失敗する, THEN THE Core SHALL 一時ファイルを削除し、未完成のOutput_Fileを公開しない
4. IF 個別画像の保存に失敗する, THEN THE Core SHALL 入力画像を変更せず、失敗した画像以外の成功済みOutput_Fileを保持する
5. IF Preflightが画像処理開始前に失敗する, THEN THE Core SHALL 新規のOutput_Fileまたは一時ファイルを作成せず、既存ファイルを変更しない
6. WHEN Upscale_Operationが複数画像の途中で終了する, THE Core SHALL Atomic_Writeが完了したOutput_Fileだけを保持し、未処理画像の出力を作成せず、未完了の一時ファイルを削除する

### Requirement 11: バックグラウンド実行とProgress_Event

**User Story:** As a ユーザー, I want フォルダ処理中も画面を操作したい, so that 長時間処理の状態を確認できる

#### Acceptance Criteria

1. WHEN Upscale_Operationが受理される, THE Core SHALL UIスレッドをブロックせずバックグラウンドで画像処理を実行する
2. WHEN 同時にUpscale_Operationが開始される, THE Core SHALL 各Operationへ相互に一意なoperation_idを割り当てる
3. WHEN Upscale_Operationの処理開始前である, THE Core SHALL operation_id、対象総数、処理済み数0、現在の入力パスなしを含む初期Progress_Eventを通知する
4. WHEN Upscale_Operationが最初の対象画像の処理を開始する, THE Core SHALL operation_id、対象総数、処理済み数0、現在の入力パスを含む開始時Progress_Eventを通知する
5. WHEN 対象画像が成功、衝突、個別失敗、またはキャンセルで終端する, THE Core SHALL 対応する終端Progress_Eventを1回だけ通知し、処理済み数をその画像について一度だけ1増加させる
6. WHILE 1つの対象画像の処理が1秒を超えて継続する, THE Core SHALL 1秒以内の間隔で同じoperation_idと現在の入力パスを含むProgress_Eventを通知する
    - 注記: 本規定（11.6）は onnx-gpu-inference spec の要件 13（Heartbeat_Event、パニックの隔離）で実装された。キャンセルは従来どおり画像境界のみ（要件 12.2〜12.4 は変更しない）であり、大きな画像では反映に最大で 1 画像分の処理時間がかかる（既知の制約）。元の規定文は経緯として残す
7. WHEN UIがProgress_EventまたはOperation_Reportを表示する, THE UI SHALL 同じoperation_idのイベントだけを表示し、対象総数が0件の場合は進捗率を0%として表示する
8. WHILE Upscale_OperationがRunningである, THE UI SHALL 実行ボタンを無効化しキャンセル操作を有効化する
9. WHEN Upscale_Operationが完了、全体失敗、またはキャンセルされる, THE UI SHALL 実行ボタンを再度有効化しキャンセル操作を無効化する
10. IF Preflightが拒否する, THEN THE UI SHALL Upscale_OperationをRunningへ遷移させずIdle状態を維持する

### Requirement 12: キャンセル

**User Story:** As a ユーザー, I want フォルダ処理を途中で停止したい, so that 時間やメモリの消費を制御できる

#### Acceptance Criteria

1. WHEN ユーザーが実行中のUpscale_Operationをキャンセルする, THE Core SHALL 既存のCancelRegistryへoperation_id単位でキャンセル要求を登録する
2. WHEN Coreが次の対象画像を開始する直前である, THE Core SHALL 対応するoperation_idのキャンセル状態を確認する
3. WHEN 次の対象画像の開始直前にキャンセル状態が有効である, THE Core SHALL すべての未開始対象画像を処理せずキャンセルとして記録する
4. WHEN 現在の画像の開始直前の確認後にキャンセル要求が登録される, THE Core SHALL 現在の画像を成功、衝突、または個別失敗のいずれかの終端まで処理し、その後は次の画像を開始しない
5. WHEN Upscale_Operationがキャンセルされる, THE Core SHALL 未完了の一時ファイルを削除する
6. WHEN キャンセル後にOperation_Reportを作成する, THE Core SHALL 成功、衝突、個別失敗、キャンセルを相互排他的な分類として集計する

### Requirement 13: 個別失敗、全体失敗、資源異常

**User Story:** As a ユーザー, I want 失敗原因と処理範囲を把握したい, so that 成功した出力を残しながら問題を解決できる

#### Acceptance Criteria

1. IF Main_UpscalerまたはSecondary_Upscalerの初期化またはモデル読込に失敗する, THEN THE TagEditor SHALL 画像処理前の全体エラーとして原因とUpscaler名を表示し、Operation_Reportを作成せず画像処理を開始しない
    - 注記: 本規定（13.1）は onnx-gpu-inference spec の要件 11（Prepare_Step と全体エラー）で実装された。キャンセルの画像境界（要件 12.2〜12.4）は変更しない。元の規定文は経緯として残す
2. IF Upscalerが必要な資産を利用できない, THEN THE TagEditor SHALL モデル未導入またはモデル読込失敗を識別できる全体エラーを表示し、Upscaler資産をlocal-model-managementのModel_Dirへ保存しない
3. IF CoreがPreflightでメモリ不足を検出する, THEN THE TagEditor SHALL 画像処理前の全体エラーとしてメモリ不足を表示し、Operation_Reportを作成せず画像処理を開始しない
4. IF 入力フォルダ、出力フォルダ、設定、またはUpscalerの全体検証に失敗する, THEN THE TagEditor SHALL 画像処理前の全体エラーとして表示し、Operation_Reportを作成せず画像処理を開始しない
5. IF 画像処理開始後に画像変換、エンコード、または保存が失敗する、または回復可能なメモリ不足が発生する, THEN THE Core SHALL 入力パス、出力パス、失敗理由を個別失敗へ記録し、他の対象画像の処理を継続する
6. IF 個別画像のアップスケールまたは保存に失敗する, THEN THE Core SHALL 失敗画像のOutput_Fileを公開せず、成功済みの他のOutput_Fileを削除しない

### Requirement 14: Operation_Reportと結果表示

**User Story:** As a ユーザー, I want フォルダ処理の全体結果を確認したい, so that 成否と再実行対象を判断できる

#### Acceptance Criteria

1. WHEN Upscale_Operationが完了する, THE Core SHALL Operation_Reportへ対象総数、除外数、成功数、衝突数、失敗数、キャンセル数を記録する
2. THE Core SHALL 処理対象を成功、衝突、失敗、キャンセルの4分類へ相互排他的に分類し、対象総数を4分類の合計として記録する
3. WHEN 対応画像が除外される, THE Core SHALL 除外数と除外理由をOperation_Reportへ記録する
4. WHEN 画像単位の衝突または失敗が発生する, THE Core SHALL 入力パス、出力パス、および個別理由をOperation_Reportのメッセージへ記録する
5. WHEN UIがOperation_Reportを受信する, THE UI SHALL 対象、除外、成功、衝突、失敗、キャンセルを別々の件数として表示する
6. WHEN Operation_Reportにメッセージが存在する, THE UI SHALL 各メッセージを入力パスまたは出力パスと関連付けて表示する
7. WHEN 対象画像が0件である, THE UI SHALL 選択0件、空フォルダ、対応画像の除外のみを区別して表示し、成功処理として表示しない

### Requirement 15: 再実行性と処理状態の保持

**User Story:** As a ユーザー, I want 失敗分だけを安全に再実行したい, so that 大量処理を最初からやり直さずに済む

#### Acceptance Criteria

1. WHEN Upscale_Operationが完了する, THE UI SHALL 最後に使用したInput_FolderまたはCurrent_Folder、Output_Folder、Scale_ByまたはScale_Toの全設定、Main_Upscaler、Secondary_Upscaler、Secondary_Rateを保持する
2. WHEN ユーザーが保持した設定で再実行する, THE Core SHALL 再実行時点の入力フォルダ状態を再列挙して新しい入力一覧を作成し、前回の入力一覧を再利用しない
3. WHEN 再実行時にOutput_Fileが存在する, THE Core SHALL 前回の成功、失敗、キャンセルに関係なくOutput_Fileを衝突として扱い再生成しない
4. WHEN 再実行時に失敗またはキャンセル済みの入力画像のOutput_Fileが存在しない, THE Core SHALL 入力画像を再処理する
5. WHEN 再実行時の入力状態、設定、Upscaler実装が同じでOutput_Fileが存在しない, THE Core SHALL Natural_Name_Orderで対象を処理する
6. WHEN 再実行が開始される, THE Core SHALL 前回と異なる新しいoperation_idを割り当てる
7. WHEN 再実行が完了する, THE UI SHALL 新しいoperation_idに対応するOperation_Reportを前回Reportと区別して表示する

## 参照実装との対応整理

| 論点 | 参照実装で確認した挙動 | TagEditorでの採用・確定 |
|---|---|---|
| 入力モード | Single Image、Batch Process、Batch from Directory | Folder_UpscalingはBatch from Directory相当のみ。Single Image、アップロード列、動画は対象外 |
| フォルダ列挙 | `shared.listfiles`で隠し名を除き直下ファイルを自然順で列挙 | 直下のみ、Natural_Name_Order。TagEditorの選択モードはCurrent_Folderに限定 |
| Scale by | UIは1〜8、0.05刻み。最大辺は0〜8192、8刻み。最大辺超過時は長辺制限 | 同じ入力範囲と長辺制限。Max_Side_LengthはScale_Byだけで有効。出力の幅・高さが1未満になる場合は1へ補正（TagEditor固有、要件4.7） |
| Scale to | UIの目標幅/高さは64〜8192、8刻み。倍率は2辺を満たす大きい倍率 | 目標幅/高さは0または64〜8192の8刻み（TagEditor固有拡張）。両方0は拒否。両方非0はCrop_To_Fit有効時に中央切り抜き、無効時は縦横比を無視して目標寸法へ引き伸ばし。片方0は縦横比を保ち、0でない側へ合わせ、Crop_To_Fitは適用しない |
| 副アップスケーラー | 主処理と副処理を元画像から別々に行い、副結果をvisibilityで混合 | Main_Upscaler必須、Secondary_Upscaler任意、Secondary_Rate 0〜1 |
| 出力 | WebUI既定出力先、設定により元名、グローバル出力形式、連番保存 | Output_Folderを明示。元basename・拡張子保持、既存出力非上書き、同一入出力拒否 |
| 失敗 | 画像読込失敗を個別に継続、共有状態で進捗と停止を管理 | 個別失敗を継続、CancelRegistry/Progress_Eventで通知、失敗出力は公開しない |
| Metadata | PNG情報を設定に応じて引き継ぐ経路 | 任意Metadataの完全保持は保証せず、画素・寸法・透過を仕様化 |
| モデル取得 | WebUI側のUpscaler一覧・モデル資産を使用 | Upscaler_Registryの利用可能資産だけを使い、取得/インストールは対象外。local-model-managementと重複させない（注記: upscaler-model-management spec により置換。取得・カタログは同specが担う） |
| API範囲 | APIは倍率`>0`、目標幅/高さ`>=1`だが、UIはより狭い範囲 | TagEditorはUIの明示範囲を採用し、Scale_By 1〜8、Scale_To は 0 または 64〜8192 |

## 対象外

- 単一画像アップスケールの専用操作
- アップロードファイル列の処理
- MP4その他動画のフレーム処理
- 入力フォルダの再帰走査
- 入力画像のインプレース上書き
- Output_Fileの自動連番または自動別名化
- 既存Output_Fileを上書きするモード
- アップスケーラーのダウンロード、インストール、更新、専用Model_Catalog（注記: 本項は upscaler-model-management spec により置換された。Model_Dir・ensure_model_dir・CancelRegistry は共有、Model_Catalog / ModelDownloader は Tagger 専用のまま）
- GFPGAN、CodeFormer、顔復元、色補正などアップスケール以外の後処理
- Metadataの完全なコピー、Metadata編集
- WebUIのBase64 API、サーバー既定出力先、WebUI固有の共有ジョブキュー
