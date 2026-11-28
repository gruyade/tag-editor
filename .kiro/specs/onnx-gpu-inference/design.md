# Design Document

## Overview

本機能は、(1) ONNX Runtime の初期化とセッション構築を共通モジュール `services::ort_runtime` に集約して DirectML による GPU 推論と CPU へのフォールバックを一元化し、(2) カタログの Downloadable_Upscaler を `.pth` から ONNX 版へ切り替えて `ort` で実際に画像を変換する Onnx_Upscaler を実装し、(3) Tagger（WD14 系）も同じ仕組みで GPU 化する。

`pth-upscaler-inference` spec（`candle` による `.pth` 推論、未実装）は本 spec により置換する。ONNX 化で不要になった `pth_loader`、`sr_models` の順伝播の自前実装、`candle-core` / `zip` の依存は採用せず、Target_Dims 契約・Prepare_Step・Heartbeat・Registry など実行基盤側の設計判断を引き継ぐ。

### 設計判断サマリ

| # | 論点 | 決定 | 根拠 |
|---|------|------|------|
| 1 | GPU バックエンド | DirectML EP（Windows）。CUDA は対象外だが EP_Plan の拡張点を用意する | 追加ランタイムを同梱せず、DirectX 12 対応 GPU（NVIDIA / AMD / Intel）で動く。実機（RTX 4070 Ti SUPER）で ort rc.13 + ONNX Runtime 1.24.4 DirectML の動作を実測した。CUDA は CUDA Toolkit / cuDNN の配布が重い |
| 2 | DirectML の開発状況 | 公式ドキュメントは「sustained engineering（継続サポート、新機能開発は Windows ML へ移行）」と明記する。採用を継続し、リスクとして記録する | ONNX Runtime の DirectML EP は引き続きサポートされ、`ort` が API を提供する。EP_Plan を候補の列にしておけば、将来 WinML などへ差し替えられる |
| 3 | `directml` feature の有効化範囲 | `[target.'cfg(windows)'.dependencies]` で `ort` に `directml` を足す。コード側も `#[cfg(windows)]` で限定する | `directml.rs` に OS 依存コードはないが、Linux ターゲットのビルドは本調査で未確認（ターゲット未導入）。Windows 限定にすれば Linux CI のビルド経路が変わらない |
| 4 | `ort` の版 | `ort = "=2.0.0-rc.13"` へ固定する（現状は `2.0.0-rc.10` で Cargo.lock が rc.13） | rc 系は版ごとに API が変わる。`ep::DirectML` の API は rc.13 で確認した。`^2.0.0-rc.10` のままでは `cargo update` で rc.14 以降へ動き得る |
| 5 | ONNX Runtime の版 | 同梱する DLL は `Microsoft.ML.OnnxRuntime.DirectML` 1.24.4。`ort` は `api-N` feature を有効にしないため要求 API 版は最小の 17（ONNX Runtime 1.17）以上 | rc.13 の `ORT_API_VERSION` は `17 + 有効な api-N の数`。現状 feature なしのため 17。1.24.4 で実測した |
| 6 | EP 登録の失敗の扱い | `error_on_failure()` で登録し、失敗したらビルダーを作り直して CPU のみで構築する。理由を `Backend_Info` に残す | `ort` の既定は失敗を握りつぶして CPU 継続するが、GPU で動いたか分からなくなる。DirectML 非対応の Runtime_Library では `is_available()` が false になり、登録は「DirectML is not supported in this build of ONNX Runtime」で失敗することを実測した |
| 7 | DirectML のセッション設定 | メモリパターン無効、逐次実行（公式の必須条件）。`ort` は自動設定しない（ソースで確認） | DirectML EP はメモリパターン最適化と並列実行をサポートしない。設定しないとセッション作成が失敗し得る |
| 8 | デバイス選択 | DML2 API（デバイスフィルタ GPU、性能選好 HighPerformance）。アダプタ番号は指定しない | 実測で、アダプタ 0 = NVIDIA（37 ms）、1 = Intel 内蔵（619 ms）、2 もエラーにならず NVIDIA と同等の速度だった（番号と実アダプタの対応は不明）。番号は DXGI の列挙順で環境ごとに意味が変わる。HighPerformance は NVIDIA を選んだ。複数 GPU のノート PC での選択は未確認 |
| 9 | 強制 CPU | 環境変数 `TAGEDITOR_ORT_DEVICE=cpu` | 不具合時の切り分けと GPU を使いたくない利用者向け。UI の切替えは対象外 |
| 10 | 精度 | fp32 の `model.onnx` を採用。fp16 は採用しない | DirectML での fp16 は 256² で 85 ms と fp32 の 131 ms より約 1.5 倍速いが、CPU フォールバックでは fp16 が 2.27 s と fp32 の 1.84 s より遅い。1 ファイルで GPU / CPU の結果が一致する単純さを優先する。GPU が CPU の約 50 倍速いため fp16 の追加の速度向上は必須でない |
| 11 | モデルの取得元 | `skillsafe-ai/*`（Real-ESRGAN 5 件）と `Heliosoph/swinir-onnx`（SwinIR）の Hugging Face。URL に 40 桁のコミットを含める | 実重みの変換元（公式 `.pth` の SHA-256 を manifest に記録）が明記され、BSD-3 / Apache-2.0。`resolve/main/` は可変のため固定リビジョンにする |
| 12 | 取得物の検証 | SHA-256 を検証してから確定する。期待値をカタログが保持する | 第三者の Hugging Face リポジトリを取得元にするため、改変や差し替えを検知する。6 件すべてを実際に取得して manifest / LFS のハッシュと一致を確認した |
| 13 | `esrgan-4x` | カタログから外す | 下記「`esrgan-4x` の扱い」 |
| 14 | `swinir-4x` | `Heliosoph/swinir-onnx` の `swinir_realsr_x4.onnx` を採用。入力 64×64 固定として扱う | 変換スクリプトが現カタログと同じ `003_realSR_BSRGAN_DFOWMFC_s64w8_SwinIR-L_x4_GAN.pth` を使うことを確認した。DirectML で 33 ms、CPU で約 1.3 s の実行を確認した |
| 15 | タイルの形 | 1 つの画像の全タイルを同一の Tile_Frame にそろえ、端は端画素の複製で埋める | DirectML は入力形状が変わるたびに約 140〜190 ms の再計画を払う（実測）。形状を固定すると 288² で 148 ms が続く。固定入力モデルは元々この形が必須 |
| 16 | タイルサイズ | Dynamic: GPU の Tile_Core 256、CPU の Tile_Core 128、Tile_Pad 16。Fixed: Tile_Frame = モデル入力、Tile_Pad 8 | GPU は 1 画素あたりの時間が 128² / 256² / 512² で 2.0〜2.2 µs/px とほぼ一定で、512² は VRAM +3.3 GB、1024² は 13.7 GB を使い 72 s に劣化した（VRAM 超過）。256+32=288² は VRAM +1.7 GB。CPU も 64² / 128² / 256² で 80〜110 µs/px と一定のため、メモリが小さい 128 を使う |
| 17 | 偶数アライン | Dynamic_Input_Model の Tile_Frame を偶数にする | `r-esrgan-2x-plus` は PixelUnshuffle を持ち、奇数寸法で CPU はエラー、DirectML は誤った寸法（260×192）を黙って返した（実測）。全 Dynamic モデルに適用して害がない |
| 18 | GPU 実行失敗 | 画像単位で CPU のセッションを新設し、画像を最初から再実行して以降 CPU を使う | VRAM 不足やデバイス喪失で `Run` がエラーを返すことを 2048² で確認した（クラッシュではなく `Err`）。画像を落とさず処理を続ける |
| 19 | Tagger の GPU 実行失敗 | 従来どおり画像の個別失敗（CPU への自動再試行なし） | 入力は 448² 固定で VRAM が小さく、実測の eva02-large でも問題がなかった。再試行機構を足す利得が小さい |
| 20 | 推論デバイスの表示 | 結果 DTO に `InferenceDevice`（`backend`、`label`、`fallback_reasons`）を足し、完了表示に「GPU (DirectML)」/「CPU」を出す。アダプタ名は出さない | アダプタ名の取得は `ort` の `api-22` 以上（ONNX Runtime 1.22 以上）が必要で最小 API 版を上げる、または DXGI の追加依存が必要になる。どの EP で動いたかは確認できる |
| 21 | 既存 `.pth` | 自動削除しない。カタログの保存名が変わるため未取得として表示される。README に移行メモを書く | ユーザーデータを黙って消さない。重みは数十 MB で、削除しなくても動作に影響しない |
| 22 | 配布 | Windows に Release_Package（zip）を追加し、素の exe も維持する | 素の exe は DLL を同梱できない。Linux は変更しない |
| 23 | 実行の同時性 | 1 セッションへの `run` を `Mutex` で直列化する | DirectML は同一セッションへの複数スレッドからの `Run` を許さない（公式）。`Session::run` は `&mut self` |

### 調査結果

調査は 2026-11-12、Windows 11（System32 の DirectML.dll は 1.15.6）、Intel Core Ultra 7 265K（20 スレッド）、NVIDIA GeForce RTX 4070 Ti SUPER 16 GB（ドライバ 617.42）と Intel 内蔵 GPU、`cargo 1.94.0`、`ort 2.0.0-rc.13`（`load-dynamic` + `directml`）、`Microsoft.ML.OnnxRuntime.DirectML 1.24.4` の `onnxruntime.dll`（ファイル版 1.24.20260316.9）を使い、リポジトリ外の使い捨てプロジェクト（`%TEMP%` 配下、調査後に削除）で実施した。リポジトリのコードは変更していない。時間は `Session::run` の壁時計時間で、特記しない限り 2 回目以降（初回はグラフの計画で遅い）。

**確認できたこと**

- `ort` rc.13 の `directml` feature は `ep::DirectML`（`with_device_id` / `with_performance_preference` / `with_device_filter`）を提供し、`load-dynamic` と併用できる。`ort-sys` の `directml` feature はダウンロード / 静的リンクの選択にだけ使われ、`disable-linking`（`load-dynamic` が有効にする）では参照されない。`ep/directml.rs` に OS 依存コードはない。
- 登録処理は `SessionOptionsAppendExecutionProvider_DML2`（デバイス番号なしの場合）を呼ぶ。`ort` はメモリパターンと並列実行を自動では設定しない。`with_memory_pattern(false)` と `with_parallel_execution(false)` を呼ぶ必要がある（公式ドキュメントも必須とする）。
- DirectML EP の制約（公式）: DirectML 1.15.2 を使い ONNX opset 20 まで。同一セッションへの `Run` は 1 スレッドずつ。入力形状が固定だと性能が良い。採用モデルは opset 17。
- `Microsoft.ML.OnnxRuntime.DirectML 1.24.4` の nupkg（12,458,649 バイト）の `runtimes/win-x64/native/` は `onnxruntime.dll`（17,328,152 バイト）、`onnxruntime_providers_shared.dll`（22,040 バイト）、`onnxruntime.lib` で、`DirectML.dll` は含まれない。nuspec は `Microsoft.AI.DirectML 1.15.4` に依存する。DirectML.dll は同 nupkg（202,292,617 バイト）の `bin/x64-win/DirectML.dll`（18,527,776 バイト）。ライセンスは ONNX Runtime が MIT、DirectML 再頒布物は「Microsoft ソフトウェアライセンス条項」（Windows 向けアプリへの同梱再頒布を許可）。
- 上記の `onnxruntime.dll`（DirectML 版）と ort rc.13 の組合せで、WD14 を含む全モデルが DirectML で動作し、RTX 4070 Ti SUPER で GPU 使用率 100 %（`nvidia-smi`）を確認した。プロセスの終了コードは 0。
- DirectML 非対応の `Microsoft.ML.OnnxRuntime 1.24.4`（CPU 版）の `onnxruntime.dll` では、`is_available()` が `Ok(false)`、`error_on_failure` 付きの登録が `DirectML is not supported in this build of ONNX Runtime` で `Err` になり、クラッシュしない。
- アプリ側に `DirectML.dll` を置かなくても、OS の `System32\DirectML.dll`（1.15.6）で動作した。

| 条件（RTX 4070 Ti SUPER、fp32 は特記以外） | CPU | DirectML |
|---|---|---|
| R-ESRGAN 4x+（RRDBNet 23 ブロック）128² 入力 | 1.74〜1.83 s | 33〜38 ms |
| 同 256² | 5.6〜6.8 s | 131 ms（固定形状指定 106 ms、fp16 83〜86 ms） |
| 同 288² | — | 148 ms（VRAM +1.7 GB） |
| 同 512² | — | 512 ms（VRAM +3.3 GB） |
| 同 1024²（単発） | — | 約 72 s（VRAM 13.7 GB、VRAM 超過で劣化） |
| 同 2048² | — | `Run` が `Err`（Resize ノードのパラメータエラー、0x80070057）。クラッシュしない |
| 同 128²（Intel 内蔵 GPU、アダプタ 1） | — | 617 ms |
| R-ESRGAN General 4xV3 512² | 1.34 s | 47 ms |
| R-ESRGAN AnimeVideo 256² | 200〜230 ms | 9〜13 ms |
| R-ESRGAN 4x+ Anime6B 256² | — | 42 ms |
| R-ESRGAN 2x+ 128² | — | 20〜22 ms |
| SwinIR-L 4x 64² | 1.3〜1.4 s | 33 ms（VRAM +0.4 GB） |
| WD14 ViT v3 448² | 340〜410 ms | 22 ms |
| WD14 EVA02 Large v3 448² | 1.47 s | 87 ms |

- GPU と CPU の出力は一致した（4x+ 128² の出力総和 364899.99 / 364900.11、WD14 ViT / EVA02 の確信度の総和は小数 3 桁まで同一）。
- CPU は入力 1 画素あたり 64² で約 80〜100 µs、128² で約 110 µs、256² で約 85〜100 µs とほぼ一定（`candle` の見積もり 0.45〜0.58 ms／画素より約 5 倍速い）。
- 入力形状が変わる実行は再計画のため遅い。288² / 288×120 / 120×288 / 120² を交互に実行すると、形状変更のたびに約 140〜190 ms が加わり、120² でも 167 ms かかった。同一形状の連続は 148 ms（288²）。
- `fp16` は DirectML で約 1.5 倍速く、CPU では約 1.2 倍遅い。fp16 の出力の総和は fp32 と約 0.1 % 違った（manifest の記録は PyTorch 参照に対し PSNR 72 dB 以上）。
- R-ESRGAN 2x+ に奇数寸法（131×97）を与えると、CPU は `Reshape` のエラー（`{1,3,131,97}` を `{1,3,65,2,48,2}` へ変形できない）、DirectML は出力 260×192（期待 262×194 と異なる）を黙って返した。
- 取得 URL の到達性とハッシュ: 6 件すべてを `https://huggingface.co/<repo>/resolve/<commit>/<file>` から取得し（TLS 検査環境で成功）、サイズと SHA-256 が LFS のメタデータおよび manifest と一致した。表は「Data Models」に記す。
- Tagger（WD14）の DirectML 実行: 入力 NHWC [1,448,448,3]、出力 [1,10861]。ViT v3 で約 16 倍、EVA02 Large v3 で約 17 倍高速。

**確認できなかったこと**

- Linux ターゲットで `directml` feature 付きの `ort` をビルドできるか（ターゲットの導入を避けた）。このため Windows 限定の依存にする（判断 3）。
- NVIDIA 以外の GPU（AMD、Intel の独立 GPU）での動作と性能。Intel 内蔵 GPU は動作したが 617 ms と低速だった。
- 複数 GPU のノート PC で HighPerformance 選好が期待どおりに高性能 GPU を選ぶか。この PC は NVIDIA + Intel 内蔵で、既定の選好と HighPerformance のどちらも NVIDIA を選んだ。
- OS 標準の `DirectML.dll` が古い Windows 10 での動作、`ORT_DYLIB_PATH` が実行ファイルと別のフォルダを指す場合に `onnxruntime.dll` と同じフォルダの `DirectML.dll` が使われるか（Windows の DLL 検索順では実行ファイルのフォルダと System32 が先）。サポートする配置は「全 DLL を実行ファイルと同じフォルダ」とする。
- Tauri の GUI プロセスで DirectML を使った場合の終了時の挙動（調査は CLI のプローブ。終了コード 0）。
- デバイス喪失（TDR）時の `Run` の挙動。
- SwinIR の見た目の品質（目視と PSNR は未実施）。CPU と GPU の全画素比較はローカル E2E で実施した（下記）。
- CI（Ubuntu / Windows）で本変更後のテストが通ること。実装時に確認する。
- （ローカル E2E で追加）アプリの取得機構（`download_upscaler_weight` / `UreqWeightFetcher`）による実取得。この PC では、Rust のプロセス（ureq も、`std::net::TcpStream` だけの使い捨てプローブも）から `huggingface.co` と `us.aws.cdn.hf.co` の IPv4 への TCP 接続がタイムアウトし、`curl.exe` と PowerShell（.NET）からは同じ URL に接続できた。原因（セキュリティソフトなどによるプロセス単位の遮断か）は特定できていない。E2E では同じカタログの固定 URL から `curl.exe` で取得し、SHA-256 はテスト 01 で全件一致を確認した。
- （ローカル E2E で追加）CPU 版 Runtime_Library で起きる 2 回目の DirectML 登録の異常終了（下記「ローカル E2E の実測」の 5）の根本原因。`ort` rc.13 と ONNX Runtime のどちらの問題かは切り分けていない。

### ローカル E2E の実測（タスク 9.3）

2026-11 に `src-tauri/tests/e2e_onnx_gpu.rs`（`#[ignore]`）を上記と同じ PC（RTX 4070 Ti SUPER、ドライバ 617.42）で実行した。Runtime_Library は nuget から取得した `Microsoft.ML.OnnxRuntime.DirectML` 1.24.4、`Microsoft.ML.OnnxRuntime` 1.24.4（CPU 版、nupkg の SHA-256 は `4b978d50…`、`onnxruntime.dll` は 14,203,464 バイト・`b95efb21…`）、`Microsoft.AI.DirectML` 1.15.4 で、DirectML 版の nupkg と展開した 3 DLL の SHA-256 は「配布物の固定値」と一致した。入力は決定的な合成画像（勾配・円・軽いノイズ）。時間は `Upscaler::upscale` / `SessionRunner::run` の壁時計時間（タイル分割・変換を含む）。VRAM は推論中に 150 ms 間隔で取った `nvidia-smi` の使用量の最大値と開始時の差で、GPU 使用率も同じ採取の最大値（短い推論は採取間隔より短く、低めに出る）。

1. **完全性**: 6 件の Onnx_Weight のサイズと SHA-256 はカタログの期待値と一致した。
2. **Upscaler（64² と 131×97、ネイティブ倍率ちょうどの Scale_To）**: 6 件すべてで GPU は `InferenceBackend::GpuDirectMl`（`fallback_reasons` は空）、`TAGEDITOR_ORT_DEVICE=cpu` は `Cpu`（理由は空）。出力寸法は全件で入力 × 倍率に一致した。`r-esrgan-2x-plus` の 131×97 は GPU・CPU とも 262×194 を返した（偶数アラインが有効。調査時の CPU のエラーと DirectML の 260×192 は再現しない）。

   | モデル | 64² GPU / CPU | 131×97 GPU / CPU | GPU と CPU の差の最大（8 ビット値）64² / 131×97 |
   |---|---|---|---|
   | General 4xV3 | 5 ms / 56 ms | 19 ms / 214 ms | 1 / 1 |
   | AnimeVideo | 3 ms / 68 ms | 17 ms / 173 ms | 1 / 1 |
   | 4x+ | 37 ms / 0.99 s | 0.28〜0.55 s / 3.4〜4.1 s | 1 / 9（2 を超える成分 1,232 / 813,248） |
   | 4x+ Anime6B | 10 ms / 252 ms | 55 ms / 1.38 s | 1 / 4（68 / 813,248） |
   | 2x+ | 28 ms / 261 ms | 185 ms / 1.48 s | 1 / 15（1,088 / 203,312） |
   | SwinIR 4x | 126 ms / 4.1 s | 275 ms / 12.1 s | 1 / 1 |

   1 タイルに収まる 64² は全モデルで差が 1 以内（数値誤差）。131×97 は GPU（Tile_Core 256）が 1 タイル、CPU（Tile_Core 128）が横 2 タイルになり、差は RRDBNet 系の CPU 側のタイル境界に集中した。固定入力で GPU と CPU が同じタイル分割になる SwinIR と、受容野が小さい SRVGGNetCompact では差が 1 以内のため、差の主因はデバイスではなく Tile_Pad 16 が RRDBNet の受容野より小さいことによるタイル境界の不連続と判断した（境界の画素を個別に確認したわけではない）。目安の「2 以内」は RRDBNet 系の複数タイルでは満たさない。
3. **大きな画像（1024×1024）**: 下記「性能の目安」の表に記す。GPU は 6 件とも `GpuDirectMl` のまま完走し、CPU への切替えは起きなかった。
4. **Tagger（640×480 の合成画像、448² へ前処理）**: `wd14-vit-v3` は GPU 21〜22 ms / CPU 293〜323 ms（約 14 倍）、確信度の最大絶対差 1×10⁻⁶、VRAM +0.6 GB。`wd14-eva02-large-v3` は GPU 97 ms / CPU 2.18 s（約 22 倍）、最大絶対差 4×10⁻⁶、VRAM +1.5 GB、使用率最大 78〜97 %。どちらも `LoadedModel::backend` は `GpuDirectMl`。
5. **フォールバック（`ORT_DYLIB_PATH` に CPU 版 DLL）**: Tagger の Auto は `Cpu` で、`fallback_reasons` は `["DirectML: DirectML is not supported in this build of ONNX Runtime"]`。`TAGEDITOR_ORT_DEVICE=cpu` は `Cpu` で理由は空。**ただし、同じプロセスで 2 回目の DirectML 登録を試みると `STATUS_ACCESS_VIOLATION`（0xc0000005）でプロセスが異常終了した**（Tagger の再ロード、Tagger の後の Upscaler の準備、`build_session` を 2 回続けて呼ぶ場合のいずれでも再現）。使い捨てのプローブで切り分けると、1 回目の登録は `Err` を返して正常に CPU へ切り替わり、2 回目以降の `with_execution_providers([DirectML…])` で落ちる。セッションの有無、`error_on_failure` の有無、エラー値を破棄しない場合のいずれでも落ちた。`ep::DirectML::default().is_available()`（`GetAvailableProviders` を使う）と `ep::directml::api()` の単独呼び出しは何回呼んでも落ちなかった。対処として `build_directml` の登録前に `ep::DirectML::default().is_available()` を確認し、`false` なら登録せずに「DirectML: DirectML is not supported in this build of ONNX Runtime」で失敗を返すようにした。適用後、CPU 版 DLL でテスト 05（Tagger の Auto → 強制 CPU → Upscaler の Auto と同一プロセスで 3 回構築）が通ることと、DirectML 版 DLL でテスト 02・04 が `GpuDirectMl` のまま通ることを確認した。登録の 2 回目の異常終了の根本原因（`ort` rc.13 か ONNX Runtime か）は未切り分けのまま、回避策で塞いでいる。
6. **配布物の配置**: テストの実行ファイルを `onnxruntime.dll`・`onnxruntime_providers_shared.dll`・`DirectML.dll` と同じフォルダに複製し、`ORT_DYLIB_PATH` なしで実行した。Tagger と Upscaler（AnimeVideo）はどちらも `GpuDirectMl` で、プロセスが読み込んだ `onnxruntime.dll` と `DirectML.dll` はどちらも実行ファイルのフォルダのものだった（System32 の DirectML.dll ではない）。Tauri の GUI 本体での確認ではない。

### 性能の目安（ローカル E2E の実測）

1024×1024 の合成画像をネイティブ倍率（2x+ は 2 倍、他は 4 倍）で変換した 1 回の所要時間（セッション構築を除き、タイル分割・合成を含む）。VRAM は推論中の増加の最大値。

| モデル | GPU（DirectML） | GPU の VRAM 増加 | CPU（20 スレッド） | GPU と CPU の差の最大（8 ビット値） |
|---|---|---|---|---|
| R-ESRGAN 4x+（RRDBNet 23 ブロック） | 3.1 秒（使用率 100 %） | 約 1.75 GB | 102 秒 | 9（2 を超える成分 0.12 %） |
| R-ESRGAN 2x+（RRDBNet 23 ブロック、2 倍） | 1.1 秒 | 約 0.58 GB | 27 秒 | 14（同 0.47 %） |
| R-ESRGAN 4x+ Anime6B（RRDBNet 6 ブロック） | 1.4 秒 | 約 1.7 GB | 29〜36 秒 | 3 |
| R-ESRGAN General 4xV3（SRVGGNetCompact） | 0.56 秒 | 約 0.2 GB | 6.1〜6.3 秒 | 2 |
| R-ESRGAN AnimeVideo（SRVGGNetCompact） | 0.53 秒 | 約 0.2 GB | 3.4〜4.3 秒 | 1 |
| SwinIR 4x（64² 固定、Tile_Core 48） | 14.6〜14.8 秒（使用率 98 %） | 約 0.4〜0.5 GB | 555 秒（約 9 分） | 1 |

調査時の外挿（4x+ は GPU 約 3 秒・CPU 約 3 分、Anime6B は約 1 秒・約 1 分、SRVGGNetCompact は 1 秒未満・約 5〜10 秒、SwinIR は約 16 秒・約 11 分）に対し、GPU はほぼ一致し、CPU は外挿より 4x+ で約 1.8 倍、Anime6B で約 1.7〜2 倍速かった。GPU は CPU の約 6〜38 倍速い（AnimeVideo で約 6〜8 倍、4x+ で約 33 倍、SwinIR で約 38 倍）。VRAM の増加は 4x+ で約 1.75 GB と、Tile_Frame 288² の見積もり（+1.7 GB）どおりだった。`candle` による CPU 推論の見積もり（RRDBNet 23 ブロックで 12〜15 分）に対し、ONNX Runtime の CPU は約 7〜9 倍速い。

### `esrgan-4x` の扱い

候補として調査した `qualcomm/ESRGAN`（チェックポイント `ESRGAN_x4`、入力 128×128 固定、63.9 MB、パラメータ 16.7 M）を採用せず、`esrgan-4x` をカタログから外す。

- 配布物は Hugging Face のファイルではなく、S3（`qaihub-public-assets`）の zip（`esrgan-onnx-float.zip`）。現在の取得機構は単一ファイルの取得で、zip の展開を持たない。展開機構と別ドメインの許可を足すと、取得基盤の変更が本機能の範囲を超える。
- 現カタログの KAIR `ESRGAN.pth` と同一の重みかを確認できなかった（Qualcomm の変換元は xinntao/ESRGAN と記載するが、ファイルのハッシュの突合ができない）。
- ライセンス表記が揃っていない（Hugging Face のメタデータは apache-2.0、README は元実装のライセンスを参照）。
- 同じ RRDBNet 構造（16.7 M パラメータ）の R-ESRGAN 4x+ が代替として残る。

`.pth` のまま残して「変換未対応」にする案は、取得しても使えない 67 MB をユーザーに取得させるため採用しない。再導入の条件は、固定リビジョン・ハッシュ・ライセンスを確認できる動的入力の ONNX 配布が見つかること。

### 既存 spec との関係

- **pth-upscaler-inference**: 本 spec により置換し、未実装のまま廃止する（各文書の冒頭に注記し、文書自体は残す）。引き継ぐ設計判断は下表のとおり。

| pth-upscaler-inference の判断 | 本 spec での扱い |
|------|------|
| Target_Dims 契約（`resize_dims_for_mode`、出力は常に Target_Dims） | 引き継ぐ |
| None は Lanczos3 で Target_Dims へ、alpha はモデルに通さず Lanczos3 | 引き継ぐ |
| Main / Secondary の混合 | 引き継ぐ（既存の `run_upscale` の混合処理は変更しない） |
| Prepare_Step（`Upscaler::prepare`、読込失敗を画像処理前の全体エラーに） | 引き継ぐ |
| Heartbeat_Event（500 ms 周期、`process_with_heartbeat`） | 引き継ぐ |
| キャンセルは画像境界のまま | 引き継ぐ |
| 出力画素数の上限 100,000,000 | 引き継ぐ |
| Registry は Tauri の `setup` で構築（`CatalogUpscalerRegistry`） | 引き継ぐ。`family_for_id` の対応表は不要（全 Downloadable が Onnx_Upscaler） |
| 署名（サイズ + 更新時刻）でのロードキャッシュ、失敗のキャッシュ | 引き継ぐ |
| Tile_Core 128、Tile_Pad は受容野依存、`plan_tiles`（`padded` をクランプ） | 置換する。全タイル同一フレームの `plan_windows` に変更（判断 15） |
| `pth_loader`、`sr_models`、`candle-core`、テスト用 `.pth` writer、`zip` の dev 依存 | 不要 |
| 実重みの E2E（`#[ignore]`） | 引き継ぐ（ONNX 版・GPU / CPU 比較に変更） |

- **upscaler-model-management**: 要件 7（実変換エンジンのスコープ境界）は本 spec で解消する。カタログの取得元は ONNX 版へ変わり、保存名が変わる。`esrgan-4x` が消え、「変換未対応」の表示は `EmptyUpscalerRegistry` を使うテストの経路にだけ残る。遅延ダウンロード・明示ダウンロード（要件 4・5）は、取得 URL・保存名・SHA-256 検証の追加だけで流用できることを確認した（`download_upscaler_weight` は URL と保存先をカタログから得て、一時ファイル → `rename` で確定する）。
- **folder-upscaling**: 要件 11.6（1 秒超の画像で 1 秒以内の通知）と 13.1（モデル読込失敗の全体エラー）は実エンジンがなく機能していなかった。本 spec の要件 13 と 11 で機能させる。要件 12.2〜12.4（キャンセルは画像境界）は変更しない。
- **local-model-management / inference-model-wiring**: `load_variant` が `ort_runtime` のセッション構築を使うように変わる。`LoadedModel` に `backend` を足す。遅延ダウンロード・`OwnedOrtRunner`・`ModelSessionState` の契約は変えない。

## Architecture

### レイヤ構成

```mermaid
flowchart TB
    subgraph APP["app.rs"]
        SETUP["setup: CatalogUpscalerRegistry::new(base_dir, catalog)\n→ manage Arc<dyn UpscalerRegistry>"]
    end
    subgraph CMD["commands::adapters"]
        LU["list_upscalers (変更なし)"]
        JOB["upscale_job_inner\n…DL(+SHA-256) → prepare → run_upscale → devices 付与"]
        INF["start_inference (変更なし)\nInferBatchResult.device"]
    end
    subgraph SVC["services"]
        RT["ort_runtime (新規)\nresolve/init/EP_Plan/build_session\nBackendInfo"]
        MS["model_service\nload_variant → ort_runtime::build_session"]
        IS["inference_service\nSessionRunner::device()"]
        OU["onnx_upscaler (新規)\nBuiltinUpscaler / OnnxUpscaler\nCatalogUpscalerRegistry / infer_tiled"]
        US["upscale_service\nUpscaler::prepare / backend\nHeartbeat 付き run_upscale"]
        UD["upscaler_download\nSHA-256 検証を追加"]
        CAT["upscaler_catalog\nONNX 版 6 件 + sha256 検証"]
    end
    subgraph LOGIC["logic (純粋)"]
        TILE["upscale_tiles (新規)\nplan_windows / frame_plan_*"]
        GEOM["upscale_geom\nresize_dims_for_mode"]
    end
    ORT[("ort 2.0.0-rc.13\nload-dynamic + directml(Windows)")]
    DLL[("onnxruntime.dll (DirectML 版)\n+ DirectML.dll")]
    SETUP --> OU
    LU --> OU
    JOB --> US
    JOB --> UD
    US --> OU
    INF --> IS
    MS --> RT
    OU --> RT
    OU --> TILE
    OU --> GEOM
    OU --> CAT
    UD --> CAT
    RT --> ORT --> DLL
```

### セッション構築のシーケンス

```mermaid
sequenceDiagram
    participant C as 呼び出し元(load_variant / OnnxUpscaler)
    participant R as ort_runtime
    participant O as ort / onnxruntime.dll
    C->>R: build_session(onnx_path, policy)
    R->>R: ensure_ort_initialized() (一度だけ)
    R->>R: ep_plan(policy) = [DirectMl, Cpu] (Windows, Auto)
    R->>O: builder + memory_pattern(false) + sequential
    R->>O: register DirectML (HighPerformance, error_on_failure)
    alt 登録・構築に成功
        O-->>R: Session
        R-->>C: OrtSession{ GPU_DirectML, reasons: [] }
    else 失敗
        R->>R: reason を記録
        R->>O: 新しいビルダーで CPU のみ構築
        O-->>R: Session
        R-->>C: OrtSession{ CPU, reasons: [DirectML の失敗理由] }
    end
```

### 変換と GPU 失敗時の切替えのシーケンス

```mermaid
sequenceDiagram
    participant RU as run_upscale
    participant OU as OnnxUpscaler
    participant M as OnnxModel(Mutex)
    participant S as ModelSource
    RU->>OU: upscale(image, settings)
    OU->>M: model() (署名比較・キャッシュ)
    OU->>M: lock → infer_tiled(GPU フレーム)
    alt タイルの run が Err かつ backend=GPU
        OU->>S: load(cpu_only=true)
        S-->>OU: CPU セッション
        OU->>M: runner 置換・reasons 追記・backend=CPU
        OU->>M: infer_tiled(CPU フレーム) を最初から
    end
    OU-->>RU: RgbaImage(Target_Dims)
```

### 設計の要点

- **寸法契約**: `Upscaler::upscale` は常に Target_Dims の RGBA 画像を返す。Crop_To_Fit の切り出しは既存の `apply_crop_to_fit` が担う。
- **選択可否・取得状態・変換可否の 3 軸**: カタログ選択は取得状態に関わらず可能（既存）。`present` は重みの有無、`converter_available` はエンジン登録の有無（本機能で全件 true）、`Upscaler::ready()` は「登録済みで重みが取得済みか」。
- **GPU / CPU の同居**: Tagger と Onnx_Upscaler は別々のセッションを持つ。同一モデルでも Main と Secondary で同じ Onnx_Upscaler を共有する（二重ロードしない）。DirectML のセッションは `Mutex` で保護し、逐次に実行する。
- **VRAM**: Tile_Frame の上限（288²）で、RRDBNet 23 ブロックのセッションは約 1.7 GB（実測）。ロード済みモデルは Registry の存続期間中保持し解放しない（最大 6 セッション）。

## Components and Interfaces

### 1. `services::ort_runtime`（新規）

`model_service.rs` の `ORT_DYLIB_FILENAME`、`resolve_ort_dylib_path`、`ensure_ort_initialized`、`build_session` を移し、DirectML の登録を足す。

```rust
// セッションが実際に使うバックエンド `InferenceBackend { GpuDirectMl, Cpu }`（serde: snake_case）は
// DTO と共有するため `models.rs` に定義し、ここでは `use crate::models::InferenceBackend` する。

/// 実行プロバイダの候補。Windows 以外では DirectMl を持たない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EpKind {
    #[cfg(windows)] DirectMl,
    Cpu,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevicePolicy { Auto, CpuOnly }

/// 構築結果のバックエンド情報。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendInfo { pub backend: InferenceBackend, pub fallback_reasons: Vec<String> }

pub struct OrtSession { pub session: ort::session::Session, pub backend: BackendInfo }

/// 環境変数 `TAGEDITOR_ORT_DEVICE` の値を方針に変換する純粋関数。trim 後に大小無視で "cpu" なら CpuOnly。
pub fn parse_device_policy(value: Option<&str>) -> DevicePolicy;
pub fn device_policy_from_env() -> DevicePolicy;

/// 方針から EP_Plan を作る純粋関数。Auto: Windows は [DirectMl, Cpu]、それ以外は [Cpu]。CpuOnly: [Cpu]。
pub fn ep_plan(policy: DevicePolicy) -> Vec<EpKind>;

/// 候補を順に試し、最初に成功したものでセッションを得る。失敗理由を順序どおり保持する。
/// すべて失敗なら全理由を返す。実 ort に依存しないため単体・PBT でテストできる。
pub fn build_with_plan<S>(
    plan: &[EpKind],
    build: impl FnMut(EpKind) -> Result<S, String>,
) -> Result<(S, BackendInfo), Vec<String>>;

pub fn resolve_ort_dylib_path() -> Option<PathBuf>;   // ORT_DYLIB_PATH → exe と同じフォルダ
pub fn ensure_ort_initialized();                      // OnceLock、一度だけ
/// EP_Plan に従い .onnx からセッションを構築する。全候補が失敗したら ModelLoad。
pub fn build_session(onnx_path: &Path, policy: DevicePolicy) -> AppResult<OrtSession>;
/// CPU のみで構築する（GPU 実行失敗後の再構築用）。
pub fn build_cpu_session(onnx_path: &Path) -> AppResult<OrtSession>;
```

`BackendInfo::backend` は成功した候補から決まる（`DirectMl` → `GpuDirectMl`、`Cpu` → `Cpu`）。`fallback_reasons` は `build_with_plan` が成功までの失敗理由を集める。

**DirectML 候補の構築**（`#[cfg(windows)]`、実 ort を使うため CI では呼ばない）:

```rust
fn build_directml(path: &Path) -> Result<Session, String> {
    use ort::ep::{self, directml::{DeviceFilter, PerformancePreference}};
    let builder = Session::builder().map_err(fmt)?
        .with_memory_pattern(false).map_err(fmt)?
        .with_parallel_execution(false).map_err(fmt)?
        .with_execution_providers([ep::DirectML::default()
            .with_device_filter(DeviceFilter::Gpu)
            .with_performance_preference(PerformancePreference::HighPerformance)
            .build()
            .error_on_failure()]).map_err(fmt)?;
    builder.commit_from_file(path).map_err(fmt)
}
```

CPU 候補は従来どおり `Session::builder()?.commit_from_file(path)`。DirectML の `commit_from_file` が失敗した場合（未対応の演算など）も、候補の失敗として CPU へフォールバックする。

**拡張点（CUDA を足す場合）**: (1) `ort` の `cuda` feature を追加、(2) `EpKind::Cuda` を追加、(3) `build_cuda` を追加、(4) `ep_plan` の `Auto` に `[Cuda, DirectMl, Cpu]` などの順序を入れる。`build_with_plan`・`BackendInfo`・結果 DTO は変えない（`InferenceBackend` に `GpuCuda` を足す）。

`ensure_ort_initialized` は従来の理由（Runtime_Library が見つからない環境でのプロセスの異常終了を避けるため、見つかったときだけ `ort::init_from(...).commit()`）を維持する。`ort_runtime` の単体テストは `ep_plan` / `parse_device_policy` / `build_with_plan` の純粋部分だけを対象にし、実セッションを作らない。

### 2. `services::model_service`（変更）

`load_variant` が `ort_runtime::build_session(&onnx_path, device_policy_from_env())` を使い、`LoadedModel` に `backend: BackendInfo` を保持する。`resolve_ort_dylib_path` / `ensure_ort_initialized` / `build_session` / `ORT_DYLIB_FILENAME` の定義を削除する。`#[ignore]` の実セッション構築テストは `ort_runtime` 経由の呼び出しに追従する（`#[ignore]` は維持）。

```rust
pub struct LoadedModel {
    pub session: ort::session::Session,
    pub backend: BackendInfo,        // 追加
    pub input_size: u32,
    pub channel_order: ChannelOrder,
    pub labels: Vec<LabelDef>,
}
```

### 3. `services::inference_service`（変更）

`SessionRunner` に既定実装付きのメソッドを足す（既存の実装・モックは変更不要）。

```rust
pub trait SessionRunner {
    fn run(&self, input: &[f32]) -> AppResult<Vec<f32>>;
    /// 使用したバックエンド。実セッションを持たない実装は None。
    fn device(&self) -> Option<InferenceDevice> { None }
}
```

`OwnedOrtRunner::device()` は `LoadedModel::backend` から `InferenceDevice` を作る。`run_inference` は終了時に `result.device = runner.device()` を設定する。`OrtSessionRunner`（借用版）は `run_inference` の経路で使われないため `device()` を実装しない。

### 4. `models.rs`（DTO の追加）

```rust
/// UI へ返す推論デバイスの情報。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InferenceDevice {
    pub backend: InferenceBackend,      // "gpu_directml" | "cpu"
    pub label: String,                  // "GPU (DirectML)" | "CPU"
    pub fallback_reasons: Vec<String>,
}

/// アップスケーラーごとの使用デバイス。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpscalerDevice { pub upscaler: String, pub device: InferenceDevice }

// InferBatchResult に追加:
#[serde(default, skip_serializing_if = "Option::is_none")]
pub device: Option<InferenceDevice>,

// UpscaleReport に追加:
#[serde(default, skip_serializing_if = "Vec::is_empty")]
pub devices: Vec<UpscalerDevice>,

// UpscalerSource に追加（シリアライズは UI へ出さない既存方針のまま）:
pub sha256: String,
```

`InferenceDevice::from(&BackendInfo)` が `label` を決める（`GpuDirectMl` → 「GPU (DirectML)」、`Cpu` → 「CPU」）。

### 5. `logic::upscale_tiles`（新規・純粋）

全タイルを同一フレームにそろえるため、`pth-upscaler-inference` の `plan_tiles`（`padded` をクランプ）ではなく、フレームの窓を返す `plan_windows` を使う。

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect { pub x: u32, pub y: u32, pub w: u32, pub h: u32 }

/// 1 タイルの窓。`core` は最終出力に寄与する領域。窓の左上は core の左上から pad だけ
/// 左上へずらした座標で、負になり得る（画像の外側は端画素の複製で埋める）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TileWindow { pub core: Rect, pub origin_x: i64, pub origin_y: i64 }

/// Tile_Frame の寸法とタイル格子の設定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FramePlan { pub core_w: u32, pub core_h: u32, pub pad: u32, pub frame_w: u32, pub frame_h: u32 }

/// Dynamic_Input_Model 用。各軸で core = min(tile_core, 画像寸法)、
/// frame = min(tile_core, 画像寸法を偶数へ切り上げ) + 2 × pad。
pub fn frame_plan_dynamic(width: u32, height: u32, tile_core: u32, pad: u32) -> FramePlan;

/// Fixed_Input_Model 用。frame = モデル入力、各軸で core = min(frame − 2 × pad, 画像寸法)。
/// frame が 2 × pad 以下になる設定は呼び出し側で除外する（pad は 8 固定、frame は 64 以上）。
pub fn frame_plan_fixed(width: u32, height: u32, frame_w: u32, frame_h: u32, pad: u32) -> FramePlan;

/// core_w × core_h の格子で画像を覆うタイルを行優先順で返す。幅・高さ・core のいずれかが 0 なら空。
pub fn plan_windows(width: u32, height: u32, plan: &FramePlan) -> Vec<TileWindow>;
```

`logic::upscale_geom` に `resize_dims_for_mode(input_w, input_h, mode) -> (u32, u32)`（Scale_By は `scale_by_dims`、Scale_To は `scale_to_output_dims(...).resize`）を足す。

### 6. `services::onnx_upscaler`（新規）

```rust
pub const GPU_TILE_CORE: u32 = 256;
pub const CPU_TILE_CORE: u32 = 128;
pub const DYNAMIC_TILE_PAD: u32 = 16;
pub const FIXED_TILE_PAD: u32 = 8;
pub const MAX_NATIVE_OUTPUT_PIXELS: u64 = 100_000_000;

/// モデルの入力形状の種別。
pub enum InputKind { Dynamic, Fixed { h: u32, w: u32 } }

/// 1 フレームの推論。実装は ort のセッション、テストでは模擬。
pub trait TileRunner: Send {
    /// input は [1,3,fh,fw]（NCHW、RGB、0〜1）を行優先に並べた f32。
    /// 戻りは [1,3,oh,ow] を並べた f32 と (oh, ow)。
    fn run(&mut self, input: &[f32], fh: u32, fw: u32) -> AppResult<TileOutput>;
}
pub struct TileOutput { pub data: Vec<f32>, pub h: u32, pub w: u32 }

/// ort のセッションを包む実装。先頭の入力名を保持し、出力は先頭を f32 として取り出す。
pub struct OrtTileRunner { session: Session, input_name: String }

/// 読込済みモデル。
pub struct LoadedOnnx { pub runner: Box<dyn TileRunner>, pub backend: BackendInfo, pub input: InputKind }

/// モデルの供給元。テストでは読込回数・失敗・GPU/CPU を制御する偽実装に差し替える。
pub trait ModelSource: Send + Sync {
    fn signature(&self) -> std::io::Result<WeightSignature>;
    fn load(&self, cpu_only: bool) -> AppResult<LoadedOnnx>;
}
pub struct FileModelSource { path: PathBuf, declared_scale: u32 }  // ort_runtime + 入力形状の検証

pub struct OnnxUpscaler { id: String, source: Box<dyn ModelSource>, declared_scale: u32, cache: Mutex<Option<CacheEntry>> }
impl Upscaler for OnnxUpscaler { /* name = id, ready, prepare, backend, upscale */ }

pub enum BuiltinKind { None, Lanczos, Nearest }
pub struct BuiltinUpscaler { id: String, kind: BuiltinKind }

pub struct CatalogUpscalerRegistry { engines: Vec<Box<dyn Upscaler>> }
impl CatalogUpscalerRegistry { pub fn new(base_dir: &Path, catalog: &[UpscalerVariant]) -> Self; }

/// 1 枚の RGB をタイル推論して Native_Scale 倍の RGB を得る。テストから直接呼ぶ。
pub fn infer_tiled(runner: &mut dyn TileRunner, rgb: &RgbImage, plan: &FramePlan, scale: u32) -> AppResult<RgbImage>;
pub fn upscale_rgba(model: &mut ModelState, image: &RgbaImage, target: (u32, u32), scale: u32) -> AppResult<RgbaImage>;
```

**`FileModelSource::load(cpu_only)`**: `cpu_only` が偽なら `ort_runtime::build_session(path, device_policy_from_env())`、真なら `build_cpu_session`。得たセッションの最初の入力の形状を調べ、4 次元の f32 でなければ `ModelLoad`、空間次元が両方正（固定）なら `Fixed{h,w}`、両方 -1（可変）なら `Dynamic`、片方だけ固定なら `ModelLoad`（要件 7.2〜7.4）。バッチ次元と 3 チャネルは検査しない（モデルに依存）。

**`OrtTileRunner::run`**: `TensorRef::from_array_view(([1,3,fh,fw], input))` を最初の入力名へ束ね、`session.run` の最初の出力を `try_extract_tensor::<f32>()` で取り出す。形状は 4 次元でなければ `ModelLoad`。`Session::run` は `&mut self` のため `&mut self` で受け、共有は `Mutex` で行う。

**`OnnxUpscaler` の動作**:

- `ready()`: `signature()` が成功し `len >= 1` なら `Ready`、それ以外は `NotReady { reason: "重みが未取得です: <パス>" }`。ロードしない。
- `prepare()`: `model()` を呼んで成功すれば `Ok(())`。推論しない。
- `backend()`: キャッシュ済みで成功していればそのモデルの現在の `BackendInfo`、それ以外は `None`。
- `model()`: `cache` の `Mutex` を取得し、`signature()` を取る（失敗は `ModelLoad`、`NotFound` / 空は「未取得」メッセージ）。キャッシュの署名と一致すればキャッシュ（成功は `Arc<OnnxModel>`、失敗は同じ `AppError` の複製）を返す。不一致または未キャッシュなら `source.load(false)` を実行し、結果（成功 / 失敗）を署名付きで保持する。ロード中は `Mutex` を保持するため、同時要求は 1 回のロードに合流する。汚染は `into_inner` で回復する。
- `upscale()`: `target = resize_dims_for_mode(...)`、`model()` を取得し、`OnnxModel` の `Mutex<ModelState>` を保持して `upscale_rgba` を呼ぶ。

**`upscale_rgba` の手順**:

1. `(nw, nh)` = 入力寸法 × `scale`。`nw × nh` が `MAX_NATIVE_OUTPUT_PIXELS` を超えるなら確保前に `AppError::invalid_input("出力が大きすぎます: …")`。
2. RGBA を RGB と alpha に分離する。
3. `FramePlan` を決める。`Dynamic` なら backend に応じ `frame_plan_dynamic(w, h, GPU_TILE_CORE または CPU_TILE_CORE, DYNAMIC_TILE_PAD)`、`Fixed{h,w}` なら `frame_plan_fixed(w, h, fw, fh, FIXED_TILE_PAD)`。
4. `infer_tiled` で Native_Scale 倍の RGB を得る。タイルの推論が `Err` で、かつ backend が `GpuDirectMl` なら、`source.load(true)` で CPU のセッションを得て `ModelState` を置換し（`fallback_reasons` へ原因を追記、backend を `Cpu` へ）、CPU の `FramePlan` で最初から再実行する。backend が `Cpu` の失敗は個別失敗として返す。
5. `(nw, nh)` が `target` と異なれば RGB を `FilterType::Lanczos3` で `target` へリサイズする。
6. alpha が全画素 255 なら出力 alpha を全画素 255、そうでなければ元の alpha を Lanczos3 で `target` へリサイズする。
7. RGB と alpha を結合して RGBA で返す。

**`infer_tiled` の手順**: `plan_windows` の各タイルについて、窓（`origin` から `frame_w × frame_h`）の画素を、画像の外側は端画素へ座標をクランプして読み、`[1,3,fh,fw]` の f32（値 / 255）へ並べる。`runner.run` の出力の寸法が `frame × scale` と一致しなければ `ModelLoad`（要件 7.5, 8.12）。出力は `clamp(0, 1)` → ×255 → 四捨五入で U8 にし、窓内の `core`（窓内オフセット `pad`）に対応する領域 `[pad×scale, (pad+core_w)×scale) × [pad×scale, (pad+core_h)×scale)` だけを出力画像の `core × scale` の位置へ書く。

**`BuiltinUpscaler::upscale`**: `target = resize_dims_for_mode(...)`。`None` は `target` が入力寸法と等しければ入力の複製、異なれば Lanczos3。`Lanczos` は常に Lanczos3、`Nearest` は常に最近傍で `image::imageops::resize` を RGBA 画像に適用する。`backend()` は `None`。

**`CatalogUpscalerRegistry::new`**: カタログを順に走査し、Builtin は id から `BuiltinKind`、Downloadable は `upscaler_weight_path(base_dir, v)` を使う `FileModelSource` を持つ `OnnxUpscaler` として登録する。`list()` は登録順に `UpscalerInfo { name: id, ready }`。

### 7. `services::upscale_service`（変更）

```rust
pub trait Upscaler: Send + Sync {
    fn name(&self) -> &str;
    fn ready(&self) -> UpscalerReady;
    /// 画像処理の前に重みを読み込んで使用可能にする。既定は何もしない。
    fn prepare(&self) -> AppResult<()> { Ok(()) }
    /// 直近に使ったバックエンド。モデルを持たない実装は None。
    fn backend(&self) -> Option<BackendInfo> { None }
    fn upscale(&self, image: &RgbaImage, settings: &UpscaleSettings) -> AppResult<RgbaImage>;
}

pub const PROGRESS_HEARTBEAT_INTERVAL: Duration = Duration::from_millis(500);
```

`run_upscale` の公開シグネチャは変えず、内部関数 `run_upscale_with_heartbeat(…, interval)` へ処理を移し、`run_upscale` は定数で委譲する（テストが短い間隔を注入できる）。1 画像の処理を `process_with_heartbeat(interval, work, on_beat, fallback)` で包む。`std::thread::scope` で `work` を別スレッドへ渡し、呼び出しスレッドが `recv_timeout(interval)` で待ち、タイムアウトのたびに `on_beat`（開始イベントと同じ内容の `UpscaleProgress`）を `on_progress` へ渡す。`work` がパニックしたら `fallback()`（理由「内部エラーで変換が中断されました」の個別失敗）を返す。

### 8. `commands::adapters`（変更）

`upscale_job_inner` の「重みの再確認」の後、`run_upscale` の前に Prepare_Step を追加する（Main → Secondary の順、`registry.get(id)` が `Some` のものだけ）。失敗は「`<名称> の読み込みに失敗しました: <原因>`」の `ModelLoad`（`kind` を保つ）として返し、画像処理を開始しない。`run_upscale` の後、`report.devices` に Main と Secondary（Main と同一ならまとめる）の `backend()` を `UpscalerDevice` として格納する。`resolve_base_dir` は `app.rs` から使うため `pub(crate)` にする。

### 9. `services::upscaler_download` / `upscaler_catalog`（変更）

**カタログ**: `downloadable(id, name, scale, url, sha256)` へ変更する。保存名は URL の末尾要素（既存の規則）。`is_valid` に「`sha256` が 64 桁の小文字 16 進数」を足す（Builtin は対象外）。`builtin_upscaler_catalog` は Data Models の 6 件を定義順で返す。

**取得**: `download_upscaler_weight` の `fetch_to_tmp` の成功後、`rename` の前に `verify_sha256(&tmp, expected)` を実行する。

```rust
/// ファイルの SHA-256 を計算し小文字 16 進で返す（64 KiB チャンクのストリーム）。
pub fn sha256_hex(path: &Path) -> AppResult<String>;
/// 計算値と期待値（小文字 16 進）が等しいか。純粋関数。
pub fn digest_matches(actual: &str, expected: &str) -> bool;
```

不一致は `AppError::download("取得物の SHA-256 が一致しません（期待 <先頭12桁>… / 実際 <先頭12桁>…）: <URL>")` を返し、既存の失敗処理（一時ファイルの削除、新規作成した空ディレクトリの削除）に合流する。既存の確定済みファイルは `rename` まで変更されない。不一致は再試行しない（同じ内容を再取得しても変わらない）。依存に `sha2 = "=0.10.9"` を足す（`Cargo.lock` に推移的依存として既に 0.10.9 がある。版は変わらない）。

### 10. `app.rs`（変更）

`default_upscaler_registry()` と `.manage::<Arc<dyn UpscalerRegistry>>(...)` を削除し、`.setup(...)` で構築する。

```rust
.setup(|app| {
    let base_dir = crate::commands::adapters::resolve_base_dir(app.handle());
    let registry: Arc<dyn UpscalerRegistry> = Arc::new(CatalogUpscalerRegistry::new(
        &base_dir, &builtin_upscaler_catalog()));
    app.manage(registry);
    Ok(())
})
```

`EmptyUpscalerRegistry` は型として残し、`app.rs` の `use` だけ外す。

### 11. フロントエンド

`frontend/main.js` の 2 箇所に推論デバイスの表示を足す。

- バッチ推論の完了（`inference://complete` の受信）: `result.device` があれば、完了メッセージに「推論: GPU (DirectML)」または「推論: CPU」を足す。`fallback_reasons` があれば `title` 属性に改行区切りで入れる。
- アップスケールのレポート表示（件数チップの近く）: `report.devices` の各要素を「<表示名>: GPU (DirectML)」の形で 1 行ずつ表示し、`fallback_reasons` を `title` に入れる。表示名は取得済みの `list_upscalers` の `entries` から引き、なければ id を使う。

`device` / `devices` がない応答（旧応答、Builtin のみの実行）では何も表示しない。

### 12. 配布物とリリースワークフロー

`.github/workflows/release.yml` の Windows ビルドに次の工程を足す（Linux は変更しない）。

1. `Microsoft.ML.OnnxRuntime.DirectML` 1.24.4 と `Microsoft.AI.DirectML` 1.15.4 の nupkg を `https://api.nuget.org/v3-flatcontainer/…` から取得する。
2. nupkg の SHA-256 を固定値と比較する（不一致でジョブを失敗させる）。固定値は Data Models に記す。
3. `onnxruntime.dll`、`onnxruntime_providers_shared.dll`（前者の nupkg の `runtimes/win-x64/native/`）、`DirectML.dll`（後者の `bin/x64-win/`）、各 nupkg の `LICENSE` と `ThirdPartyNotices.txt` を、`tag-editor.exe` と同じ `dist/tag-editor-windows-x86_64-directml/` に配置する。ライセンス文書は `LICENSE-onnxruntime.txt`、`ThirdPartyNotices-onnxruntime.txt`、`LICENSE-DirectML.txt`、`ThirdPartyNotices-DirectML.txt` と名付ける。
4. そのフォルダを `tag-editor-windows-x86_64-directml.zip` に圧縮し、アーティファクトに加える。
5. `release` ジョブの `files:` に zip を足す（素の exe は維持）。

CI（`ci.yml`）は変更しない。`Microsoft.AI.DirectML` の nupkg は 202 MB あるため、取得に時間がかかる。

## Data Models

### カタログ（Downloadable_Upscaler 6 件、定義順）

| id | 表示名 | 倍率 | 取得元（`https://huggingface.co/<repo>/resolve/<commit>/<file>`） | サイズ（バイト） | SHA-256 |
|----|--------|------|------|------|------|
| `r-esrgan-general-4xv3` | R-ESRGAN General 4xV3 | 4 | `skillsafe-ai/realesr-general-x4v3` / `042a40bc4c918349ad3e2e607a68ae509a4c27b5` / `model.onnx` | 4,866,428 | `a946f7a9397021b9b6b7e71df3d2821b04cc09ff244423b7ca79cb191ce4a00e` |
| `r-esrgan-animevideo` | R-ESRGAN AnimeVideo | 4 | `skillsafe-ai/realesr-animevideov3` / `185e9142d439d17e3fb99395600fb7d08af09de5` / `model.onnx` | 2,492,908 | `78baa685a1a92cac6e14ab2af2a8ad0ef56fa48629563b1414e3a7acc54d86e2` |
| `r-esrgan-4x-plus` | R-ESRGAN 4x+ | 4 | `skillsafe-ai/realesrgan-x4plus` / `107475e49b7d46412cc966481efccc3500955801` / `model.onnx` | 67,051,650 | `4851ec156207d271f5328605d0582eeb851e656227da8aca093ced9e60789291` |
| `r-esrgan-4x-plus-anime6b` | R-ESRGAN 4x+ Anime6B | 4 | `skillsafe-ai/realesrgan-x4plus-anime-6b` / `c001be50fae1c7a2bae8b2b4dec5e6fcbdbcca96` / `model.onnx` | 17,939,975 | `9a029dae374b2cd4c3eb2dbbed857e22e6d785687c767aa12828e7356b9fb378` |
| `r-esrgan-2x-plus` | R-ESRGAN 2x+ | 2 | `skillsafe-ai/realesrgan-x2plus` / `8166b63ed4baafea3c2867a01050c6af919527d7` / `model.onnx` | 67,076,136 | `7eb5e9eb507df603c0c04b49b23c86a362e0a01575bfbbac891d970f9c331888` |
| `swinir-4x` | SwinIR 4x | 4 | `Heliosoph/swinir-onnx` / `a4a77e2c33c32cfa4f39953b2aa87afec7f34aef` / `swinir_realsr_x4.onnx` | 121,756,205 | `5505e2d8baceac077a0978cdad5174f4d1eba28dcd417607aed6a4fcd271fae3` |

- 保存先は `<Model_Dir>/upscaler/<id>/<保存名>`（既存の `upscaler_weight_path`）。`model.onnx` が 5 件で同名だが `<id>` が異なるため衝突しない。
- ライセンス: Real-ESRGAN の 5 件は BSD-3-Clause（Copyright (c) 2021 Xintao Wang。変換物のモデルカードも同じ）。SwinIR は Apache-2.0（上流 JingyunLiang/SwinIR と同じ。リポジトリに LICENSE 同梱）。README に出典とライセンスを記す。
- 入出力: Real-ESRGAN 5 件は入力 `input` `[batch,3,height,width]`、出力 `[batch,3,height_x{s},width_x{s}]`（opset 17、Dynamic_Input_Model）。SwinIR は入力 `image` `[batch,3,64,64]`、出力 `upscaled` `[batch,3,256,256]`（Fixed_Input_Model）。入力名は実装がモデルから取得するため、表に依存しない。
- 変換元（SkillSafe の manifest に記録）: `RealESRGAN_x4plus.pth` `4fa0d389…`、`RealESRGAN_x4plus_anime_6B.pth` `f872d837…`、`RealESRGAN_x2plus.pth` `49fafd45…`、`realesr-general-x4v3.pth` `8dc7edb9…`、`realesr-animevideov3.pth` `b8a83768…`（いずれも公式リリースの SHA-256）。
- 旧 `esrgan-4x` は削除。保存済みの選択に `esrgan-4x` が残っていても、一覧に無い id として既存の挙動（選択肢が無く、実行時は Registry で解決できず個別失敗）になる。実装時に `frontend/main.js` が選択値を保存していないか確認する。

### 配布物の固定値

| 配布元 | 版 | SHA-256 | サイズ（バイト） |
|--------|----|---------|------|
| `Microsoft.ML.OnnxRuntime.DirectML` nupkg | 1.24.4 | `57e9f11b73437bef7a309496135d4c1f96b1a8e9ddba60013fa27bfc1d788681` | 12,458,649 |
| `Microsoft.AI.DirectML` nupkg | 1.15.4 | `4e7cb7ddce8cf837a7a75dc029209b520ca0101470fcdf275c1f49736a3615b9` | 202,292,617 |
| 展開した `onnxruntime.dll` | 1.24.4 | `e7eedec6a6f26dc39dc948276a75ef6d2bee3fff944d874ceed0bbd3b97bff40` | 17,328,152 |
| 展開した `onnxruntime_providers_shared.dll` | 1.24.4 | `265c8daf29637cb259cac8be9f08f2cd45f3883f0f0e4949cbfddd5b4cbec3b6` | 22,040 |
| 展開した `DirectML.dll`（x64） | 1.15.4 | `9c9e6d822561c6c41b90e6994b3e8857cf1d66dbfb1e0c4c799c7c89b4e92da1` | 18,527,776 |

### Cargo.toml の変更

```toml
# 版を固定する（rc 系は版ごとに API が変わる。rc.13 で ep::DirectML の API を確認した）。
ort = { version = "=2.0.0-rc.13", default-features = false, features = ["load-dynamic"] }
sha2 = "=0.10.9"

# DirectML は Windows 専用。Windows 以外のビルドには含めない。
[target.'cfg(windows)'.dependencies]
ort = { version = "=2.0.0-rc.13", default-features = false, features = ["load-dynamic", "directml"] }
```

`ort` の `api-N` feature は有効にしない（最小 API 版 17 を維持し、1.17 以降の Runtime_Library を受け付ける）。

### 追加・変更する型

| 型 | 場所 | 用途 |
|----|------|------|
| `EpKind` / `DevicePolicy` / `BackendInfo` / `OrtSession` | `services::ort_runtime` | EP 選択とセッション |
| `InferenceBackend` / `InferenceDevice` / `UpscalerDevice` | `models.rs` | バックエンド種別と UI への結果 DTO（serde） |
| `Rect` / `TileWindow` / `FramePlan` | `logic::upscale_tiles` | タイル計画 |
| `InputKind` / `TileRunner` / `TileOutput` / `LoadedOnnx` / `ModelSource` / `WeightSignature` | `services::onnx_upscaler` | 変換エンジン内部 |

## Correctness Properties

*A property is a characteristic or behavior that should hold true across all valid executions of a system-essentially, a formal statement about what the system should do. Properties serve as the bridge between human-readable specifications and machine-verifiable correctness guarantees.*

プロパティテストは、実 ONNX Runtime・GPU・実モデルを使わず、`TileRunner` / `ModelSource` / `WeightFetcher` の模擬実装、小さな画像（1〜40 画素程度）、小さな `FramePlan` で実行する。

### 事前分析の統合（リフレクション）

事前分析のうち、次を統合した。

- 2.5 / 2.6 / 2.9 / 3.1 は `build_with_plan` の同一の性質（最初の成功、失敗理由の保持、全失敗）にまとめた。
- 6.1〜6.4 は取得の検証 1 つにまとめた（一致のとき、かつそのときに限り成功、失敗側の副作用なし）。
- 7.2〜7.4 は入力形状の分類 1 つにまとめた。7.7〜7.10 はロード回数の操作列 1 つにまとめた。
- 8.3 と 8.5 は `FramePlan` の計算の 1 つにまとめた。8.8 と 8.10 は最近傍の模擬でのタイル合成の 1 つにまとめた。
- 9.1 / 9.2 / 9.6 は出力寸法の 1 つにまとめた。9.4 と 9.5 は透過の 1 つ、9.7〜9.9 は組み込み変換の 1 つにまとめた。
- 10.1〜10.3 / 10.6 は Registry の 1 つにまとめた。11.2 と 11.3 は Prepare_Step の 1 つ、12.1〜12.3 / 12.5 は GPU から CPU への切替えの 1 つにまとめた。13.2 と 13.3 は進捗イベントの不変条件の 1 つにまとめた。
- 実 ort を要する 1.4 / 1.5 / 2.3 / 2.4 / 4.1 / 4.5 / 15.3〜15.5、構造・設定・ドキュメントの 1.1 / 1.7 / 2.8 / 2.10 / 4.3 / 4.6 / 6.8 / 7.13 / 10.7 / 11.1 / 13.4 / 14.x / 15.1 / 15.2、固定カタログの 5.1〜5.6 / 5.8 / 5.9、固定値の 8.1 / 8.2、実時間依存の 13.1、並行の 7.11、境界の 7.5 / 7.12 / 8.11 / 8.12 / 12.4 は、プロパティではなく単体テストまたはローカル E2E で検証する（Testing Strategy 参照）。

### Property 1: EP 候補の選択とフォールバック理由の保持

*For any* EP_Plan（長さ 1〜4、最後は CPU）と各候補の成否の組合せに対し、`build_with_plan` は成功する候補が 1 つ以上あれば、最初に成功した候補でセッションを返し、`BackendInfo` の `fallback_reasons` にはそれより前の失敗理由が順序どおりすべて含まれ、バックエンドは成功した候補に対応する。すべての候補が失敗すれば、すべての失敗理由を順序どおり含む `Err` を返す。

**Validates: Requirements 2.5, 2.6, 2.9, 3.1**

### Property 2: Device_Policy の解析

*For any* 文字列と未設定の値に対し、`parse_device_policy` は、trim して大文字小文字を区別せず `cpu` に一致する場合に限り `CpuOnly`、それ以外は `Auto` を返す。*For any* 方針に対し、`CpuOnly` の `ep_plan` は CPU だけの列を返す。

**Validates: Requirements 2.7**

### Property 3: 結果 DTO のシリアライズの往復

*For any* `InferBatchResult`（`device` が有無）と `UpscaleReport`（`devices` が空または非空）に対し、JSON へ直列化して復元すると元の値と等しい。*For any* 追加フィールドを持たない旧形式の JSON に対し、復元は成功し、追加フィールドは `None` または空になる。

**Validates: Requirements 3.6**

### Property 4: カタログの sha256 検証

*For any* Downloadable_Upscaler の候補（他のフィールドは妥当）と任意の `sha256` 文字列に対し、`validate_upscaler_catalog` は、`sha256` が 64 桁の小文字 16 進数であるときに限り候補を登録集合に入れ、それ以外は除外集合に入れる。登録集合と除外集合の和は入力全体に一致する。

**Validates: Requirements 5.7**

### Property 5: SHA-256 検証付きの取得

*For any* 取得内容（バイト列）と期待値、および取得先に既存の確定済みファイルがあるかどうかに対し、`download_upscaler_weight` は、取得内容の SHA-256 が期待値と等しいときに限り成功して確定名のファイルの内容が取得内容と一致する。等しくないときは `Download` エラーを返し、エラーメッセージに期待値と実際の値の先頭 12 桁を含み、一時ファイルが残らず、既存の確定済みファイルは内容を含めて変化しない。

**Validates: Requirements 6.1, 6.2, 6.3, 6.4**

### Property 6: 入力形状の分類

*For any* 入力の次元数（4 以外を含む）、各次元（-1 の可変または正の固定値）、要素型に対し、`classify_input` は、次元数が 4 で型が f32 のとき、高さと幅がともに固定なら `Fixed`、ともに可変なら `Dynamic` を返し、それ以外（次元数が 4 でない、型が f32 でない、高さと幅の一方だけが固定）は原因を含む `ModelLoad` エラーを返す。

**Validates: Requirements 7.2, 7.3, 7.4**

### Property 7: 8 ビット変換規則

*For any* 有限の f32（0 未満と 1 超を含む）に対し、出力テンソルから 8 ビットへの変換結果は `round(clamp(v, 0, 1) × 255)` に等しい。

**Validates: Requirements 7.6**

### Property 8: モデルのロード回数

*For any* 偽 `ModelSource`（ロード成功または失敗）に対する `prepare` / `upscale` / 署名の変化の任意の操作列に対し、ロードの回数は「最初の使用 + 署名が変化した後の最初の使用」の回数に等しく、署名が変わらない間は成功も失敗も再ロードされず、失敗時は同じエラーを返す。

**Validates: Requirements 7.7, 7.8, 7.9, 7.10**

### Property 9: Tile_Frame の計算

*For any* 画像寸法（1 以上）、偶数の `tile_core`、偶数の `pad` に対し、`frame_plan_dynamic` の各軸は、`frame = min(tile_core, 画像寸法を偶数へ切り上げ) + 2 × pad`（偶数）、`core = min(tile_core, 画像寸法)` で、`core + 2 × pad ≤ frame` である。*For any* 画像寸法と `frame > 2 × pad` のモデル入力寸法に対し、`frame_plan_fixed` の `frame` はモデル入力寸法に等しく、各軸の `core` は `min(frame − 2 × pad, 画像寸法)` である。

**Validates: Requirements 8.3, 8.5**

### Property 10: タイル窓の被覆

*For any* 画像寸法（1 以上）と `FramePlan` に対し、`plan_windows` が返す `core` の集合は画像の全画素をちょうど 1 回ずつ覆い（面積の総和が画像面積に等しく、重複しない）、各タイルの窓の左上は `core` の左上から `pad` を引いた座標に等しい。幅・高さ・`core` のいずれかが 0 なら空を返す。

**Validates: Requirements 8.7**

### Property 11: 全タイルの Tile_Frame と入力テンソル

*For any* RGB 画像と `FramePlan`（Dynamic と Fixed）に対し、`infer_tiled` が `TileRunner` に渡す入力は、すべての呼び出しで同一の `(frame_h, frame_w)` を持ち、長さが `3 × frame_h × frame_w` で、全要素が 0 以上 1 以下であり、呼び出し回数は `plan_windows` のタイル数に等しい。

**Validates: Requirements 7.1, 8.4**

### Property 12: 最近傍の模擬でのタイル合成の一致

*For any* RGB 画像、`FramePlan`（Dynamic と Fixed、画像より小さい `core` を含む）、倍率（2〜4）に対し、入力を最近傍補間で倍率倍する模擬の `TileRunner` を与えたとき、`infer_tiled` の出力は入力の最近傍補間による倍率倍と全画素・全成分で一致し、出力寸法は入力寸法 × 倍率に等しい。

**Validates: Requirements 8.6, 8.8, 8.10**

### Property 13: 局所演算でのタイル不変性

*For any* RGB 画像、`pad` 以下の受容野の半径を持つ局所演算（端を複製する 3×3 平均の後に最近傍で倍率倍）を行う模擬の `TileRunner`、`FramePlan` に対し、`infer_tiled` の出力は、画像全体を 1 つのフレームとして推論した出力と全画素・全成分で一致する。

**Validates: Requirements 8.6, 8.9**

### Property 14: 出力寸法は Target_Dims に一致する

*For any* 入力寸法とアップスケール方式（Scale_By の任意の倍率・最大辺、Scale_To の任意の目標寸法・Crop_To_Fit）に対し、`resize_dims_for_mode` は Scale_By で `scale_by_dims`、Scale_To で `scale_to_output_dims(...).resize` と等しい。さらに、3 種の Builtin_Engine と、模擬の `TileRunner`（倍率 2〜4）を持つ Onnx_Upscaler の出力寸法は、いずれもこの Target_Dims に等しい。

**Validates: Requirements 9.1, 9.2, 9.6**

### Property 15: 透過の扱い

*For any* RGBA 入力と Target_Dims に対し、Onnx_Upscaler の出力の alpha 成分は、入力が透過画素を含むとき、入力の alpha 成分を Lanczos3 で Target_Dims へリサイズした結果に等しい。*For any* 全画素が不透明（alpha 255）の入力に対し、出力の alpha 成分は全画素 255 である。

**Validates: Requirements 9.4, 9.5**

### Property 16: 組み込みアップスケーラーの変換

*For any* RGBA 画像とアップスケール方式に対し、Lanczos の出力は `image::imageops::resize` の Lanczos3 による Target_Dims へのリサイズ結果、Nearest の出力は最近傍による結果、None の出力は Lanczos3 による結果にそれぞれ等しい。*For any* RGBA 画像に対し、Target_Dims が入力寸法と等しい場合の None の出力は入力と全画素が同一である。

**Validates: Requirements 9.7, 9.8, 9.9**

### Property 17: Registry の登録集合と準備状態

*For any* 検証済みカタログ（Builtin と Downloadable の混在）と各 Downloadable の重みの状態（不在 / 空ファイル / 1 バイト以上 / ディレクトリ）に対し、`CatalogUpscalerRegistry` の `list()` が返す名称の集合はカタログの id の集合に等しく、カタログに無い id に対する `get` は `None` を返す。`ready` は Builtin が `Ready`、Onnx_Upscaler が `upscaler_catalog_presence` の `present` に応じて `Ready` / `NotReady` となる。

**Validates: Requirements 10.1, 10.2, 10.3, 10.6**

### Property 18: GPU 実行失敗時の CPU への切替え

*For any* RGB 画像、GPU の模擬 runner が失敗するタイル位置、後続の画像の集合に対し、`OnnxUpscaler` が最初の画像で GPU の失敗を受けたとき、出力は最初から CPU の模擬 runner で実行した出力と全画素で一致し、CPU セッションの構築は全体で 1 回、`backend()` は `Cpu` で `fallback_reasons` に GPU の失敗の原因を含み、後続の画像では GPU の runner を呼ばない。

**Validates: Requirements 12.1, 12.2, 12.3, 12.5**

### Property 19: Prepare_Step の順序と失敗時の全体エラー

*For any* Main / Secondary の指定（Secondary なし、Main と同一、別）に対し、`upscale_job_inner` は DL フェーズと重み再確認の後・`run_upscale` の前に、Registry が解決できた Upscaler の `prepare` を Main、Secondary の順に 1 回ずつ呼ぶ。*For any* 画像の集合と失敗する位置（Main / Secondary）に対し、`prepare` が失敗した場合は `upscale` が 1 回も呼ばれず、Output_Folder にファイルが作られず、完了は `ModelLoad` の全体エラーで、メッセージに Upscaler の名称と原因を含む。

**Validates: Requirements 11.2, 11.3**

### Property 20: Heartbeat 導入後の進捗イベントの不変条件

*For any* 画像の集合（衝突を含む）と任意の短い注入間隔に対し、`run_upscale` が通知するイベント列で、`done` は単調非減少、全イベントで `done <= total`、`done` が増加するイベントはちょうど画像数だけ、最後のイベントは `done == total`、`operation_id` と `total` は全イベントで一定であり、`done` が増加したイベントの後、次の画像の開始イベントまでの間に同じ画像の Heartbeat は現れない。

**Validates: Requirements 13.2, 13.3**

### Property 21: 変換のパニックは個別失敗になる

*For any* 画像の集合と、任意の位置でパニックする Upscaler に対し、`run_upscale` はパニックしない。パニックした画像は個別失敗として記録され、他の画像は処理され、`succeeded + conflicted + failed + cancelled == total` が成り立つ。

**Validates: Requirements 13.5**

## Error Handling

| 事象 | 検出箇所 | `AppErrorKind` | 扱い |
|------|---------|----------------|------|
| Runtime_Library が見つからない | `ort_runtime::ensure_ort_initialized` | （明示初期化を行わない） | `ort` 既定の探索に委ね、従来の挙動を維持。後段のセッション構築が失敗すれば `ModelLoad` |
| DirectML 登録の失敗（非対応の Runtime_Library、非対応 GPU、DirectML_Library 読込失敗） | `ort_runtime::build_session` | — | 原因を `fallback_reasons` に記録して CPU で構築。`InferenceDevice` で UI に通知 |
| 全 EP_Candidate でセッション構築に失敗 | `build_session` | `ModelLoad`（モデルパスと全理由） | Tagger は推論せず、Onnx_Upscaler は Prepare_Step の全体エラー |
| Onnx_Weight の不在・ディレクトリ・サイズ 0 | `OnnxUpscaler::model` | `ModelLoad`（「未取得」と対象パス） | Prepare_Step で検出され全体エラー |
| 入力形状が想定外（次元数 / 型 / 片方だけ固定） | `FileModelSource::load` | `ModelLoad`（原因付き） | 全体エラー |
| 推論結果の寸法が期待と異なる | `infer_tiled` | `ModelLoad`（期待と実際の寸法） | 当該画像の個別失敗 |
| 取得物の SHA-256 不一致 | `download_upscaler_weight` | `Download`（期待・実際の先頭 12 桁） | 一時ファイルと新規ディレクトリを削除。既存の確定済みファイルは保持。再試行しない |
| 出力画素数が上限超過 | `upscale_rgba` | `InvalidInput`（「出力が大きすぎます」） | 確保前に判定し、当該画像のみ個別失敗 |
| GPU 上のタイル推論の失敗（VRAM 不足など） | `OnnxUpscaler::upscale` | （内部で処理） | CPU セッションを構築して当該画像を最初から再実行。以降 CPU。理由を `fallback_reasons` へ追記 |
| CPU 上のタイル推論の失敗 | `OnnxUpscaler::upscale` | `ModelLoad`（「推論に失敗」+ 原因） | 当該画像のみ個別失敗。再試行しない |
| GPU 切替え時の CPU セッション構築の失敗 | `OnnxUpscaler::upscale` | `ModelLoad`（GPU の失敗と CPU の失敗の両方） | 当該画像のみ個別失敗 |
| Tagger の GPU 推論の失敗 | `OwnedOrtRunner::run` | `ModelLoad` | 従来どおり当該画像の個別失敗 |
| Prepare_Step の失敗 | `upscale_job_inner` | `ModelLoad`（名称 + 原因） | `upscale://complete` へ全体エラーを通知。画像処理なし |
| 変換スレッドのパニック | `process_with_heartbeat` | （個別失敗の理由文字列「内部エラーで変換が中断されました」） | 当該画像のみ個別失敗。残りは継続 |
| `Mutex` の汚染 | `OnnxUpscaler::model` | — | `into_inner` で回復して再ロード |
| Registry で解決できない id（旧 `esrgan-4x` の保存設定など） | `run_upscale` | 個別失敗「変換未対応」 | 従来どおり |

VRAM 不足でアロケータや GPU ドライバが異常終了する場合は捕捉できない。Tile_Frame の上限（288²、VRAM 約 1.7 GB）で発生確率を下げる。2048² での `Run` の失敗がクラッシュではなく `Err` だったこと（実測）が、CPU への切替えの前提である。

## Testing Strategy

### PBT の適用範囲

純粋ロジック（EP の選択、方針の解析、タイル計画、フレーム寸法、8 ビット変換、入力形状の分類、リサイズ寸法、SHA-256 検証、DTO の往復）、模擬 runner によるタイル合成、およびモックで検証できる制御フロー（キャッシュ、Prepare_Step、GPU から CPU への切替え、進捗）に PBT を適用する。次は PBT を使わない。

- ONNX Runtime・DirectML の挙動そのもの（演算結果、EP の登録、性能）は第三者のライブラリの挙動であり、実機のローカル E2E（`#[ignore]`）で確認する。
- 実時間依存の Heartbeat 間隔、並行ロード、Cargo.toml / ワークフロー / README の設定は単体テスト（例示）またはレビューにする。
- UI の表示は Playwright の例示にする。

### プロパティテスト

- ライブラリ: `proptest`（既存の dev-dependency）。各プロパティは 1 つの `proptest!` で実装し、最低 100 反復（`ProptestConfig::with_cases(100)` 以上）で実行する。画像を扱うものは 1〜40 画素程度の小さな画像に限定して実行時間を抑える。
- タグ: `Feature: onnx-gpu-inference, Property {N}: {タイトル}`。

| Property | ファイル | 生成するもの |
|----------|---------|-------------|
| 1, 2 | `pbt_ort_runtime.rs` | 候補列と成否、環境変数の文字列 |
| 3 | `pbt_result_dto_roundtrip.rs` | `InferBatchResult` / `UpscaleReport` / 旧形式 JSON |
| 4 | `pbt_upscaler_catalog_sha256.rs` | Downloadable の候補と sha256 文字列 |
| 5 | `pbt_upscaler_download_sha256.rs` | 取得内容、期待値、既存ファイルの有無（模擬 `WeightFetcher`） |
| 6, 7 | `pbt_onnx_model_io.rs` | 次元・型、f32 値 |
| 8, 17 | `pbt_onnx_registry.rs` | 操作列、偽 `ModelSource`、カタログ、重みの状態 |
| 9, 10 | `pbt_upscale_tiles.rs` | 画像寸法、`tile_core`、`pad`、モデル入力寸法 |
| 11, 12, 13 | `pbt_tiled_inference.rs` | RGB 画像、`FramePlan`、倍率、模擬 `TileRunner` |
| 14, 15, 16 | `pbt_onnx_engine_output.rs` | RGBA 画像、アップスケール方式、模擬 `TileRunner` |
| 18 | `pbt_gpu_cpu_fallback.rs` | 画像、失敗タイル位置、後続画像（偽 `ModelSource`） |
| 19 | `pbt_prepare_flow.rs` | 画像集合、Main / Secondary、失敗位置（`run_upscale_job` + モック） |
| 20, 21 | `pbt_run_upscale_heartbeat.rs` | 画像集合、注入間隔、パニック位置 |

### テストの支援コード

- 模擬 `TileRunner`: (a) 最近傍で倍率倍する、(b) 端を複製する 3×3 平均の後に最近傍で倍率倍する、(c) 呼び出しごとの入力寸法と値域を記録する、(d) 指定位置の呼び出しで `Err` を返す、(e) 誤った出力寸法を返す、の各実装。
- 偽 `ModelSource`: ロード回数・署名・成否・GPU / CPU を制御でき、`load(cpu_only)` の引数と回数を記録する。
- パニックする Upscaler と `prepare` が失敗する Upscaler: 既存の `MockUpscaler` を変えず、テスト内で別の構造体として定義する。
- 模擬 `WeightFetcher`: 既存の `test_support::MockWeightFetcher` を使う。

### 単体テスト（例示・境界）

- `ep_plan`: `cfg(windows)` で `[DirectMl, Cpu]`、`cfg(not(windows))` で `[Cpu]`（要件 2.1, 2.2）。
- `resolve_ort_dylib_path` の純粋部分（環境変数の値と exe のフォルダを引数にとる版）: ファイル / ディレクトリ / 不在 / exe のフォルダの優先順（要件 1.2, 1.3, 1.6）。
- 構造の文字列検査（`include_str!`）: `model_service.rs` に `resolve_ort_dylib_path` / `ensure_ort_initialized` / `fn build_session` の定義が無いこと、`Cargo.toml` の `directml` が `cfg(windows)` の依存にだけあり、共通の `ort` に無いこと、`ort` の版が `=2.0.0-rc.13` であること、`candle-core` が無いこと。
- 組み込みカタログ: id と順序（要件 5.1）、`esrgan-4x` が無いこと（5.3）、全 Downloadable の URL が `https://huggingface.co/<repo>/resolve/<40桁16進>/` 形式で保存名が `.onnx`（5.4）、保存名に `fp16` を含まない（5.5）、sha256 が 64 桁の小文字 16 進（5.6）、`UpscalerListing` の JSON に URL と sha256 を含まない（5.9）。
- 取得の回帰: 既存の `upscaler_download` のテストが sha256 付きカタログで通ること、`.pth` が残るディレクトリへ取得しても `.pth` が残ること（6.6）、`.pth` だけがあるとき `present == false`（6.7）。
- `exceeds_output_limit`: `1e8`・`1e8 + 1`・`u32` 最大の積（8.11）。
- 推論結果の寸法が期待と異なる模擬 runner で `ModelLoad`（7.5, 8.12）。
- `OnnxUpscaler`: 不在・ディレクトリ・空ファイルの Onnx_Weight が「未取得」の `ModelLoad`（7.12）、バリアで N スレッドを同時開始してもロードが 1 回（7.11）、`prepare` が `load` を 1 回だけ呼び推論しない（11.5）、4 倍モデルに Scale_By 2.0 / 8.0 を与えたときの出力寸法とタイル数（9.3）、CPU の失敗が個別失敗で再ロードしない（12.4）。
- `Registry`: 組み込みカタログから構築すると全 id を解決できる（10.5）。`list_upscalers_core` の全 entries で `converter_available == true`（10.4）。
- `InferenceDevice::from(&BackendInfo)` のラベル（3.4）。`SessionRunner::device()` が `Some` / `None` の模擬で `run_inference` の結果の `device`（3.2）。
- Heartbeat: 注入間隔 50 ms・遅延 400 ms のモックで Heartbeat が 3 回以上通知され、内容が開始イベントと同一（13.1）。既存のキャンセル関連テストが通る（13.6）。
- Playwright（`tests/gui`）: 完了表示に「GPU (DirectML)」「CPU」が出ること、`fallback_reasons` が `title` に入ること、`device` が無い応答では何も出ないこと（3.4, 3.5）。

### ローカル E2E（`#[ignore]`）

`src-tauri/tests/e2e_onnx_gpu.rs`。CI では実行せず、`cargo test --release -- --ignored e2e_onnx_gpu` でローカル実行する。環境変数 `ORT_DYLIB_PATH` は DirectML 版の `onnxruntime.dll` を指す。

1. **完全性**: `TAGEDITOR_UPSCALER_WEIGHTS_DIR`（既定は `%APPDATA%/com.tageditor.app/models/upscaler`）配下の取得済み Onnx_Weight の SHA-256 をカタログの期待値と照合する（15.3）。
2. **Upscaler**: 取得済みの各モデルについて、合成画像（64×64 と奇数寸法 131×97）を `CatalogUpscalerRegistry` 経由で GPU と CPU（`TAGEDITOR_ORT_DEVICE=cpu` 相当）で変換し、出力寸法、GPU と CPU の出力の最大差（8 ビット値で 2 以内を目安にし実測を記録）、所要時間、使用した Inference_Backend を標準出力に記録する（15.4）。`r-esrgan-2x-plus` の奇数寸法が正しい寸法で返ること（偶数アライン）を確認する。
3. **大きな画像**: 1024×1024 相当の画像でタイル推論の所要時間と VRAM（`nvidia-smi` の差）を記録し、「性能の目安」の外挿を実測値に更新する。
4. **Tagger**: `wd14-vit-v3`（取得済みなら `wd14-eva02-large-v3` も）で GPU と CPU の確信度の最大絶対差が 0.01 以下であること、`LoadedModel::backend` が `GpuDirectMl` であることを確認する（15.5）。
5. **フォールバック**: CPU 版の `onnxruntime.dll`（`Microsoft.ML.OnnxRuntime` 1.24.4）を `ORT_DYLIB_PATH` に指定して CPU へフォールバックし、`fallback_reasons` に「DirectML is not supported in this build of ONNX Runtime」を含むこと、`TAGEDITOR_ORT_DEVICE=cpu` で `fallback_reasons` が空の CPU になることを確認する。
6. **配布物の配置**: 生成した Release_Package のフォルダ構成（exe と同じフォルダに 3 つの DLL）で、アプリ（またはテスト用の同等の配置）から GPU 推論が動くことを確認する。

### 既存テストへの影響（同期ルール）

- `Upscaler` トレイトへの `prepare` / `backend` 追加と `SessionRunner` への `device` 追加は既定実装があるため、`MockUpscaler`・各テスト内の `TestUpscaler`・`MockRunner` は変更不要。
- `UpscalerSource` に `sha256` を足すため、構造体リテラルで `UpscalerSource` を作る既存テスト（`upscaler_catalog.rs`、`adapters.rs`、`tests/` 配下）を更新する。`InferBatchResult` / `UpscaleReport` / `LoadedModel` のリテラル（`inference_service.rs`、`adapters.rs`、`upscale_service.rs`、`model_service.rs`）も更新する。
- `builtin_upscaler_catalog` の件数（10 → 9）、`builtin_catalog_has_expected_order`、`builtin_catalog_kinds_and_swinir_file`（保存名が `swinir_realsr_x4.onnx`）、`builtin_catalog_downloadable_urls_https_and_file_name_matches` を更新する。`esrgan-4x` を参照するテストとフロントエンドのモックを更新する。
- `app.rs` の `default_upscaler_registry` 削除に伴い、同関数を参照するテストがないことを確認する（調査時点では `app.rs` 内のみ）。`smoke_app.rs` は `setup` 配線後も通ること。
- CI の `cargo test --workspace --release` は ONNX Runtime を配置しない前提のまま。本機能の既定のテストは `ort` のセッションを作らないため `#[ignore]` を要さない。`sha2` の追加によるビルド時間の増加は小さい（`Cargo.lock` の版は変わらない）。

### 実装順の指針（tasks への入力）

1. 依存（`ort` の版固定、`directml` の Windows 限定、`sha2`）と `models.rs` の DTO、`InferenceBackend`。
2. `ort_runtime`（純粋部分 → 実 ort 部分）と `model_service` の置換、`SessionRunner::device`、Property 1, 2, 3。
3. カタログの ONNX 化と SHA-256 検証、Property 4, 5。
4. `logic::upscale_tiles` と `resize_dims_for_mode`、Property 9, 10。
5. `onnx_upscaler`（入力形状の分類 → タイル推論 → `OnnxUpscaler` → Registry → GPU から CPU への切替え）、Property 6, 7, 8, 11〜18。
6. `Upscaler::prepare` / `backend`、ジョブへの配線、Property 19。Heartbeat、Property 20, 21。
7. `app.rs` の配線、フロントエンド、E2E、README、リリースワークフロー、既存 spec への追記、マージ前整理。
