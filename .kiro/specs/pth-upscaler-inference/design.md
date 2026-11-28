# Design Document

> **【廃止】** 本 spec は onnx-gpu-inference spec により置換され、未実装のまま廃止された。文書は経緯として残す。

## Overview

本機能は、取得済みの `.pth` 重みを用いて画像を実際に変換する Conversion_Engine を実装し、`app.rs` の空 Registry（`EmptyUpscalerRegistry`）を実 Registry に置き換える。推論は純 Rust の `candle-core`（CPU）で行い、PyTorch / Python / ONNX Runtime を要しない。

対象は RRDBNet 系 4 件（ESRGAN 4x / R-ESRGAN 4x+ / 4x+ Anime6B / 2x+）と SRVGGNetCompact 系 2 件（General 4xV3 / AnimeVideo）、および Builtin 3 件（None / Lanczos / Nearest）。SwinIR 4x は対象外で、従来どおり「変換未対応」のまま残す。

### 設計判断サマリ

| # | 論点 | 決定 | 根拠 |
|---|------|------|------|
| 1 | 推論ライブラリ | `candle-core =0.11.1` のみ（CPU、feature なし）。`candle-nn` は使わない | `.pth` を直接読める。調査で実重み 6 件の読込と順伝播を確認済み。PReLU / LeakyReLU / PixelShuffle は `candle-core` の基本演算で実装できる（後述）ため `candle-nn` の依存を増やさない |
| 2 | Legacy_Format の読込 | 自前の読込関数を実装する。`candle_core::pickle` の公開型 `Stack` / `Object` / `Object::into_tensor_info` を再利用する | `candle_core::pickle` は ZIP 形式のみ対応で、カタログの ESRGAN 4x（KAIR `ESRGAN.pth`）は旧形式のため読めないことを実測で確認した。自前読込（約 70 行）で 702 テンソルの読込と順伝播を確認済み |
| 3 | アーキテクチャの対応付け | `UpscalerVariant` にフィールドを足さず、`family_for_id(id)` の対応表で決める | `UpscalerVariant` は DTO（UI 契約）かつ既存テストの構造体リテラルが多数ある。追加すると波及が大きい。対応表とカタログの整合は単体テストで固定する |
| 4 | SwinIR 4x | 本 spec の対象外（別 spec） | Swin Transformer（ウィンドウ注意・相対位置バイアス・シフトウィンドウ・パッチ埋め込み）の実装量が大きく、検証用の参照出力もこの環境にない。`family_for_id` が `None` を返し、Registry へ登録されず「変換未対応」のまま表示される |
| 5 | タイル | Tile_Core 128 画素。Tile_Pad は RRDBNet が 16、SRVGGNetCompact が受容野半径（畳み込み数 + 2）。境界は文脈で隠し、ブレンドしない | 実測でタイル 224 画素入力の RRDBNet のピークメモリが約 1.3 GB、128 画素入力が約 0.5 GB だった。メモリ有界を優先して Tile_Core 128 を選ぶ。SRVGGNetCompact は Tile_Pad = 受容野半径で分割結果が非分割と一致する |
| 6 | 最終寸法 | モデルを 1 回だけ適用し、Native_Scale 倍の寸法が Target_Dims と異なれば Lanczos3 でリサイズ | 繰り返し適用は計算量が倍々になる。Real-ESRGAN 参照実装の `outscale` も 1 回適用後にリサイズする |
| 7 | 透過 | RGB のみモデルへ、alpha は元の alpha を Lanczos3 で Target_Dims へ | モデルは RGB 3 チャネルで学習されており、alpha を通すと計算量が増え意味も不定になる。Real-ESRGAN 参照実装にも alpha を補間で拡大する選択肢がある |
| 8 | None の意味 | モデルを適用せず Lanczos3 で Target_Dims にリサイズ | AUTOMATIC1111 の None は画像をそのまま返すが、本リポジトリの `Upscaler` は「出力寸法 = Target_Dims」を契約とし、Main / Secondary の混合と中央切り出しが寸法一致を前提とする。この契約に合わせる |
| 9 | Registry の構築 | `CatalogUpscalerRegistry::new(base_dir, catalog)` を Tauri の `setup` で構築して `manage` する | `base_dir`（`app_data_dir`）は `AppHandle` が必要で、`Builder` の段階では得られない |
| 10 | ロードとキャッシュ | 初回使用時にロードし、Weight_File の署名（サイズ + 更新時刻）で有効性を判定する。失敗も同じ署名の間は保持する | 明示ダウンロードの上書き後に古いモデルを使わず、読込失敗時に画像ごとの再読込（約 0.3 秒 + 同一エラーの連発）を避ける |
| 11 | モデル読込失敗の全体エラー化 | `Upscaler` に既定実装付きの `prepare()` を追加し、DL フェーズ後・`run_upscale` 前に呼ぶ | folder-upscaling 要件 13.1 / upscaler-model-management 要件 4.6 を実際に機能させる。既定実装が `Ok(())` のため既存モックとテストは不変 |
| 12 | 1 画像の進捗 | 変換をスコープ付き別スレッドで実行し、呼び出しスレッドが 500 ms 周期で Heartbeat_Event を通知する | 既存の `run_upscale` は画像境界でしか通知しない（folder-upscaling 要件 11.6 は現状未達）。CPU 推論は 1 画像が数分に及ぶため必須になる。`Upscaler` トレイトの変更を要さない |
| 13 | キャンセル | 画像境界のみ（現行維持） | 要件 12.2〜12.4 の規定どおり。タイル境界の確認は `Upscaler` トレイトにキャンセルを渡す変更と要件変更を要するため対象外 |
| 14 | テスト | 実重みを CI で使わない。テスト専用の `.pth` 書き出し関数でランダム重みの Weight_File を生成する。実重みの E2E は `#[ignore]` | CI に数十 MB の重みを置けない。書き出し関数があれば読込のラウンドトリップを PBT にできる |

### 調査結果

調査は Windows 11（Intel Core Ultra 7 265K、20 スレッド）、`cargo 1.94.0`、`candle-core 0.11.1`（crates.io の最新安定版、2026-10-31 公開）の release ビルドで、リポジトリ外の使い捨てプロジェクトを用いて実施した。リポジトリのコードは変更していない。

**確認できたこと**

- Real-ESRGAN の Weight_File（`RealESRGAN_x4plus.pth` / `RealESRGAN_x2plus.pth` / `RealESRGAN_x4plus_anime_6B.pth` / `realesr-general-x4v3.pth` / `realesr-animevideov3.pth`）は全て Zip_Format（先頭 `PK`、`archive/data.pkl`）。`candle_core::pickle::read_all_with_key` で全件読込できた（702 / 702 / 192 / 101 / 53 テンソル、読込時間 5〜323 ms）。
- 内部形式は次のとおり。`RealESRGAN_x4plus_anime_6B.pth` は取得済みの実ファイルでも確認した。

| ファイル | トップキー | 構造 | 特徴 |
|---------|-----------|------|------|
| `RealESRGAN_x4plus.pth` | `params_ema` | RRDBNet、`body.0`〜`body.22`（23 ブロック） | `conv_first.weight` = [64, 3, 3, 3] |
| `RealESRGAN_x4plus_anime_6B.pth` | `params_ema` | RRDBNet、6 ブロック | 同上 |
| `RealESRGAN_x2plus.pth` | `params_ema` | RRDBNet、23 ブロック | `conv_first.weight` = [64, 12, 3, 3]（PixelUnshuffle 2） |
| `realesr-general-x4v3.pth` | `params` | SRVGGNetCompact、`body.0`〜`body.66`（畳み込み数 32） | 最終畳み込みの出力 48 = 3 × 4² |
| `realesr-animevideov3.pth` | `params` | SRVGGNetCompact、`body.0`〜`body.34`（畳み込み数 16） | 最終畳み込みの出力 48 |

- `ESRGAN.pth`（KAIR）は Legacy_Format（先頭 `80 02 8a 0a`、protocol 1001 のヘッダ）で、`candle_core::pickle` は「invalid Zip archive: Could not find EOCD」で失敗する（candle の issue #1348 と整合）。キーは旧形式（`RRDB_trunk.<N>.RDB<K>.conv<J>` / `trunk_conv` / `upconv1` / `upconv2` / `HRconv`、23 ブロック、702 キー）で、トップキー（`params` 等）はない。自前読込（`Stack` 再利用）で 702 テンソルを 68 ms で読み、キー変換後の順伝播も成功した。
- 順伝播の数値妥当性を、合成画像（48×48）をモデルで拡大して平均プーリングで元の倍率へ戻し、入力との PSNR で確認した。誤った PixelShuffle 順序や残差の取り違えがあれば大きく低下するため、構造の取り違え検出として有効である。

| モデル | PSNR（dB） | 48×48 入力の所要時間 |
|--------|-----------|------------------|
| R-ESRGAN 4x+ | 35.2 | 1.71 s |
| R-ESRGAN 4x+ Anime6B | 32.2 | 0.53 s |
| R-ESRGAN 2x+ | 35.1 | 0.78 s |
| R-ESRGAN General 4xV3 | 37.7 | 0.14 s |
| R-ESRGAN AnimeVideo | 31.6 | 0.07 s |
| ESRGAN 4x（Legacy_Format、キー変換後） | 40.2 | （未計測） |

- RRDBNet（23 ブロック）の単一タイル推論は、入力 64 / 128 / 192 画素で 2.4 / 9.0 / 16.7 秒、約 0.45〜0.58 ms／入力画素。ピークワーキングセットは入力 128 画素で約 485 MB、224 画素で約 1,328 MB（重み約 67 MB を含む）。
- `candle-core 0.11.1` の依存は `byteorder` / `gemm` / `half` / `memmap2` / `rayon` / `safetensors` / `tokenizers` / `zip 9.5.1` などで、使い捨てプロジェクトの冷間 release ビルドは 1 分 32 秒、実行ファイルは 3.2 MB だった。
- `candle_core::pickle` は pickle のコードを実行せず、既知の opcode だけを解釈する（任意コード実行がない）。一方、`rebuild_args` は `Vec::remove` で添字を扱うため、不正な pickle で `panic` し得る。読込関数を `catch_unwind` で包む必要がある。

**確認できなかったこと**

- SwinIR 4x の Weight_File の中身（対象外のため取得していない）。
- Ubuntu（CI）での実行結果。コードは OS 依存の API を使わないが、`cargo test --workspace --release` での通過は実装時に CI で確認する。
- タイル境界の見た目（継ぎ目）。RRDBNet は Tile_Pad 16 では受容野（数百画素）を覆えないため厳密な一致ではなく近似になる。Real-ESRGAN 参照実装の既定 Tile_Pad 10 と同じ方針だが、実画像での目視確認は未実施。
- GPU（CUDA / Metal）の動作。
- 実装後のピークメモリ（Tile_Core 128 + Tile_Pad 16 の入力 160 画素で、実測の 2 点（128 画素 485 MB・224 画素 1,328 MB）の画素数比例の補間により約 0.7 GB と見積もるが、実装時に E2E で測る）。

### 性能の制約（ユーザーへの周知事項）

CPU 推論は重いモデルほど遅い。上記の実測から、1 メガピクセル（1024×1024）の画像の目安は次のとおり（Tile_Core 128 + Tile_Pad 16 の重複計算分を含む概算）。

| モデル | 1024×1024 の目安 |
|--------|----------------|
| RRDBNet 23 ブロック（ESRGAN 4x / R-ESRGAN 4x+ / 2x+） | 約 12〜15 分 |
| RRDBNet 6 ブロック（4x+ Anime6B） | 約 4〜5 分 |
| SRVGGNetCompact（General 4xV3） | 約 1.5 分 |
| SRVGGNetCompact（AnimeVideo） | 約 1 分 |

これらは 48×48 入力の実測と 23 ブロックのタイル実測からの外挿であり、1024×1024 での直接の実測ではない。

このため、(a) 1 画像中の進捗通知（要件 11）を実装し、(b) README に目安を記載する。高速化は将来の選択肢として、`candle` の GPU feature（`cuda` / `metal`）、または ONNX 化した重みを既存の `ort` で実行する方式がある。いずれも本 spec の対象外とする。

### 既存 spec との関係

- **upscaler-model-management 要件 7**（実変換エンジンを実装しない）は、本 spec が Conversion_Engine を実装することで置き換わる。要件 7.3 / 7.4（変換未対応の個別失敗と集計）は、Registry 未登録の `swinir-4x` に対して引き続き有効である。tasks に当該 spec への追記タスクを含める。
- **folder-upscaling 要件 11.6**（1 秒超の画像で 1 秒以内の通知）は既存実装では画像境界の通知しかなく未達だった。本 spec の要件 11 で実装する。
- **folder-upscaling 要件 13.1**（モデル読込失敗は画像処理前の全体エラー）は、実エンジンが存在しなかったため機能していなかった。本 spec の要件 10 で機能させる。
- **folder-upscaling 要件 12.2〜12.4**（キャンセルは画像境界）は変更しない。大きな画像ではキャンセルの反映に最大で 1 画像分の処理時間（数分）かかる。これは既知の制約として維持する。
- 既存の `EmptyUpscalerRegistry` は削除しない。`pbt_upscale_unsupported.rs` と `list_upscalers_core` のテストが、変換未対応の経路の検証に使い続ける。

## Architecture

### レイヤ構成

```mermaid
flowchart TB
    subgraph APP["app.rs"]
        SETUP["setup: CatalogUpscalerRegistry::new(base_dir, catalog)\n→ manage Arc<dyn UpscalerRegistry>"]
    end
    subgraph CMD["commands::adapters"]
        LU["list_upscalers (変更なし)\nconverter_available = registry.get(id).is_some()"]
        JOB["upscale_job_inner\n…DL → 重み再確認 → prepare (新規) → run_upscale"]
    end
    subgraph SVC["services"]
        ENG["upscaler_engine (新規)\nBuiltinUpscaler / ModelUpscaler / CatalogUpscalerRegistry\nタイル推論・画像⇄テンソル変換"]
        SRM["sr_models (新規)\nSrModel: RRDBNet / SRVGGNetCompact\nキー検証・Native_Scale 導出"]
        PTH["pth_loader (新規)\nZip_Format / Legacy_Format → StateDict"]
        US["upscale_service (変更)\nUpscaler::prepare 追加\nHeartbeat 付き run_upscale"]
        CAT["upscaler_catalog (変更なし)\nupscaler_weight_path"]
    end
    subgraph LOGIC["logic (純粋)"]
        TILE["upscale_tiles (新規)\nplan_tiles"]
        GEOM["upscale_geom (関数追加)\nresize_dims_for_mode"]
    end
    SETUP --> ENG
    LU --> ENG
    JOB --> US
    US --> ENG
    ENG --> SRM --> PTH
    ENG --> CAT
    ENG --> TILE
    ENG --> GEOM
```

### 変換と進捗のシーケンス

```mermaid
sequenceDiagram
    participant UI
    participant JOB as upscale_job_inner
    participant REG as CatalogUpscalerRegistry
    participant RU as run_upscale
    participant W as 変換スレッド(scope)
    participant ME as ModelUpscaler
    UI->>JOB: start_upscale
    JOB->>JOB: preflight → DL フェーズ → 重み再確認
    JOB->>REG: get(main) / get(secondary)
    JOB->>ME: prepare()
    alt 読込失敗
        ME-->>JOB: Err(ModelLoad)
        JOB-->>UI: upscale://complete (全体エラー)。画像は処理しない
    else 成功
        JOB->>RU: run_upscale(...)
        loop 各画像
            RU->>RU: キャンセル確認(画像開始直前のみ)
            RU->>W: process_one_image を起動
            loop 完了まで 500ms 周期
                RU-->>UI: upscale://progress (Heartbeat, done 不変)
            end
            W->>ME: upscale(image, settings)
            ME->>ME: キャッシュ済みモデル + タイル推論
            W-->>RU: ItemOutcome
            RU-->>UI: upscale://progress (終端, done+1)
        end
        RU-->>UI: upscale://complete (Report)
    end
```

### 設計の要点

- **寸法契約**: `Upscaler::upscale` は常に Target_Dims の RGBA 画像を返す（モックと同じ契約）。Crop_To_Fit の切り出しは既存の `apply_crop_to_fit` が担う。Target_Dims は `resize_dims_for_mode` が `scale_by_dims` / `scale_to_output_dims().resize` から求める。
- **選択可否・取得状態・変換可否の 3 軸**: カタログ選択は取得状態に関わらず可能（既存）。`present` は重みの有無、`converter_available` はエンジン登録の有無、`Upscaler::ready()` は「登録済みで重みが取得済みか」を表す。実装後は `swinir-4x` 以外で `converter_available` が常に true になる。
- **ロードはスレッド安全**: `ModelUpscaler` は `Mutex` 内でロードし、推論は不変の `Arc<SrModel>` を共有する。Main と Secondary が同一モデルでも二重ロードしない。
- **メモリ**: ロード済みモデルは使用した Upscaler 数だけ保持する（RRDBNet 1 件で約 67 MB）。Registry の存続期間中は保持し、解放しない（最大でも 6 件で約 0.3 GB）。タイル 1 回の作業メモリは約 0.7 GB（見積もり）。

## Components and Interfaces

### 1. `logic::upscale_tiles`（新規・純粋）

```rust
/// 画像上の矩形（左上原点、画素単位）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect { pub x: u32, pub y: u32, pub w: u32, pub h: u32 }

/// 1 タイルの計画。`core` は最終出力に寄与する領域、`padded` は推論に与える領域。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TilePlan { pub core: Rect, pub padded: Rect }

/// 画像を Tile_Core の格子に分割し、各タイルを pad だけ拡張した計画を行優先順で返す。
/// - 幅・高さがともに tile_core 以下なら全体 1 タイル（core == padded == 画像全体）。
/// - core 群は画像を隙間なく重複なく覆う。
/// - padded は core を各方向へ pad 画素ずつ拡張し、画像内に収める。
/// - width / height / tile_core のいずれかが 0 なら空。
pub fn plan_tiles(width: u32, height: u32, tile_core: u32, pad: u32) -> Vec<TilePlan>;
```

`logic::upscale_geom` へ次を追加する。

```rust
/// Upscaler が出力すべき寸法（Target_Dims）。Scale_By は scale_by_dims、
/// Scale_To は scale_to_output_dims(...).resize（Crop_To_Fit の切り出し前）。
pub fn resize_dims_for_mode(input_w: u32, input_h: u32, mode: &UpscaleMode) -> (u32, u32);
```

### 2. `services::pth_loader`（新規）

```rust
pub const MAX_WEIGHT_FILE_BYTES: u64 = 512 * 1024 * 1024;
pub type StateDict = std::collections::HashMap<String, candle_core::Tensor>;

/// Weight_File を読み込み State_Dict（全て F32、Cpu）を返す。
/// 失敗は全て ModelLoad（対象パス付き）。パニックは catch_unwind で ModelLoad へ変換する。
pub fn load_state_dict(path: &Path) -> AppResult<StateDict>;
```

処理は次のとおり。

1. `metadata` でファイルであることとサイズ（0 超、512 MiB 以下）を確認する。
2. 先頭 4 バイトが `PK\x03\x04` なら Zip_Format、それ以外は Legacy_Format として読む。
3. **Zip_Format**: `candle_core::pickle::read_all_with_key` を `Some("params_ema")` → `Some("params")` → `None` の順に試し、浮動小数点テンソルが 1 つ以上得られた最初の結果を採用する。
4. **Legacy_Format**: 次の構造を読む。
   - 先頭の 3 個の pickle（マジック数・プロトコル版・システム情報）を `Stack::read_loop` で読み飛ばす。
   - 4 個目の pickle が本体（`OrderedDict` 相当の `Object::Dict`）。`params_ema` → `params` → 本体そのもの、の順に State_Dict を選ぶ（Zip_Format と同じ選択規則を `Object` 上の純粋関数 `select_state_dict` に切り出して共有する）。
   - 5 個目の pickle が参照されるストレージ鍵の一覧（`Object::List` の文字列）。
   - その後に各鍵の順で、8 バイトのリトルエンディアン要素数に続けて生データが並ぶ。テンソルは `Object::into_tensor_info` で得た `TensorInfo`（名前・dtype・`Layout`・鍵）から、バイト列の `start_offset` 以降を `Tensor::from_raw_buffer` で構築する。要素数 × 要素サイズがファイルの残りサイズを超える場合は `ModelLoad` を返す（巨大確保の防止）。
5. F16 / BF16 / F64 は F32 へ変換し、整数型（`num_batches_tracked` 等）は除外する。
6. 呼び出し全体を `std::panic::catch_unwind(AssertUnwindSafe(..))` で包む。

テスト用の書き出し関数は本番コードに含めず、`src-tauri/tests/support/pth_writer.rs` に置く（後述）。

### 3. `services::sr_models`（新規）

```rust
pub enum ModelFamily { Rrdb, SrvggCompact }

/// カタログ id から Model_Family を決める対応表。swinir-4x と未知の id は None。
pub fn family_for_id(id: &str) -> Option<ModelFamily>;

/// ロード済みの推論モデル。不変で Send + Sync。
pub struct SrModel { /* net, native_scale, tile_pad */ }

impl SrModel {
    /// State_Dict を検証してモデルを構築する。declared_scale はカタログの倍率。
    pub fn from_state_dict(family: ModelFamily, sd: StateDict, declared_scale: u32) -> AppResult<Self>;
    pub fn native_scale(&self) -> u32;
    pub fn tile_pad(&self) -> u32;
    /// 入力 [1, 3, h, w]（F32、0〜1）→ 出力 [1, 3, h*s, w*s]（クランプ前）。
    pub fn forward(&self, x: &Tensor) -> AppResult<Tensor>;
}
```

テンソルを使わない純粋なキー・形状の検証を別関数に切り出し、PBT で直接検証できるようにする。

```rust
pub struct RrdbConfig { pub nf: usize, pub gc: usize, pub blocks: usize, pub in_ch: usize }
pub struct SrvggConfig { pub nf: usize, pub num_conv: usize, pub scale: usize }

/// 旧形式キーを新形式へ変換する（既に新形式なら不変）。
pub fn rename_legacy_rrdb_key(key: &str) -> String;
/// キー → 形状の対応から構成を導出し、必須キー集合・形状の完全一致を検証する。
pub fn infer_rrdb_config(shapes: &BTreeMap<String, Vec<usize>>) -> Result<RrdbConfig, String>;
pub fn infer_srvgg_config(shapes: &BTreeMap<String, Vec<usize>>) -> Result<SrvggConfig, String>;
```

**RRDBNet の検証規則**（`infer_rrdb_config`）:

- 期待キー集合は `conv_first`、`body.<i>.rdb<1..3>.conv<1..5>`（`i` は 0 から連続）、`conv_body`、`conv_up1`、`conv_up2`、`conv_hr`、`conv_last` の `.weight` / `.bias`。期待集合と完全一致（欠落も余剰も不可）。
- `nf` = `conv_first.weight[0]`、`gc` = `body.0.rdb1.conv1.weight[0]`、`in_ch` = `conv_first.weight[1]`、`blocks` = `body.<i>.rdb1.conv1.weight` が連続して存在する数（1 以上）。
- 形状: `conv<j>.weight` = [`gc`（j < 5）または `nf`（j = 5）, `nf + (j-1) × gc`, 3, 3]、`conv_body` / `conv_up1` / `conv_up2` / `conv_hr` = [`nf`, `nf`, 3, 3]、`conv_last` = [3, `nf`, 3, 3]、`.bias` は出力チャネル数の 1 次元。
- `in_ch` が 3 なら Native_Scale 4、12 なら 2、それ以外は未対応で拒否。

**SRVGGNetCompact の検証規則**（`infer_srvgg_config`）:

- 期待キー: `body.0.{weight,bias}`（畳み込み）、`body.1.weight`（PReLU）、`body.<2+2i>.{weight,bias}` と `body.<3+2i>.weight`（i = 0..n-1）、`body.<2+2n>.{weight,bias}`（最終畳み込み）。`n` は `body.<2+2i>.bias` の連続数から導出し、`n` 1 以上。期待集合と完全一致。
- `nf` = `body.0.weight[0]`、畳み込み形状は [`nf`, `nf`, 3, 3]（先頭は [`nf`, 3, 3, 3]）、PReLU は [`nf`] または [1]。最終畳み込みは [`3 × s²`, `nf`, 3, 3] で、`s` は 2 以上 4 以下の整数。

**順伝播**（`candle-core` の基本演算のみ、いずれも調査で動作確認済みの式）:

- `conv2d`: `x.conv2d(w, 1, 1, 1, 1)` に bias を `[1, C, 1, 1]` へ reshape して `broadcast_add`。
- LeakyReLU(0.2): `relu(x) + 0.2 × (x − relu(x))`。PReLU(w): `relu(x) + w × (x − relu(x))`（`w` を `[1, C, 1, 1]` へ reshape）。
- RDB: `x1 = lrelu(conv1(x))`、`x2 = lrelu(conv2(cat[x, x1]))`、…、`x5 = conv5(cat[x, x1..x4])`、出力 `x5 × 0.2 + x`。RRDB: RDB を 3 つ連ね、`out × 0.2 + x`。
- RRDBNet: `feat = conv_first(x)`、`body = conv_body(RRDB × blocks (feat))`、`feat += body`、`feat = lrelu(conv_up1(upsample_nearest2d ×2 (feat)))`、`feat = lrelu(conv_up2(upsample_nearest2d ×2 (feat)))`、出力 `conv_last(lrelu(conv_hr(feat)))`。
- PixelShuffle(r): `reshape(B, C/r², r, r, H, W)` → `permute(0, 1, 4, 2, 5, 3)` → `contiguous` → `reshape(B, C/r², H·r, W·r)`。PixelUnshuffle(r): `reshape(B, C, H/r, r, W/r, r)` → `permute(0, 1, 3, 5, 2, 4)` → `contiguous` → `reshape(B, C·r², H/r, W/r)`。
- Native_Scale 2 の RRDBNet: 入力の高さ・幅が奇数なら `pad_with_same`（端画素複製）で偶数へ拡張し、PixelUnshuffle(2) → 上記ネットワーク（アップサンプル 2 回で入力の 2 倍）→ 出力を `narrow` で H·2 × W·2 に切り詰める。
- SRVGGNetCompact: `o = prelu(conv(x))`、`o = prelu(conv(o))` を `n` 回、最終畳み込み、`pixel_shuffle(s)`、`o + upsample_nearest2d(x, s)`。

### 4. `services::upscaler_engine`（新規）

```rust
pub const TILE_CORE: u32 = 128;
pub const RRDB_TILE_PAD: u32 = 16;
pub const MAX_NATIVE_OUTPUT_PIXELS: u64 = 100_000_000;

/// Builtin_Upscaler の変換種別。
pub enum BuiltinKind { None, Lanczos, Nearest }
pub struct BuiltinUpscaler { /* id, kind */ }
impl Upscaler for BuiltinUpscaler { /* name = id, ready = Ready, upscale = リサイズ */ }

/// Weight_File の署名（サイズ + 更新時刻）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeightSignature { pub len: u64, pub modified: Option<SystemTime> }

/// モデルの供給元。テストでは読込回数を数える偽実装に差し替える。
pub trait ModelSource: Send + Sync {
    fn signature(&self) -> std::io::Result<WeightSignature>;
    fn load(&self) -> AppResult<SrModel>;
}
/// 実ファイルから pth_loader + SrModel::from_state_dict で読み込む。
pub struct FileModelSource { /* path, family, declared_scale */ }

pub struct ModelUpscaler { /* id, source: Box<dyn ModelSource>, cache: Mutex<Option<CacheEntry>> */ }
impl Upscaler for ModelUpscaler { /* name = id, ready, prepare, upscale */ }

/// カタログ全体の Registry。登録名はカタログ id。
pub struct CatalogUpscalerRegistry { /* engines: Vec<Box<dyn Upscaler>> */ }
impl CatalogUpscalerRegistry {
    pub fn new(base_dir: &Path, catalog: &[UpscalerVariant]) -> Self;
}
impl UpscalerRegistry for CatalogUpscalerRegistry { /* list / get */ }

/// 1 枚の変換（画像⇄テンソル変換とタイル推論を含む）。テストから直接呼ぶ。
pub fn upscale_with_model(model: &SrModel, image: &RgbaImage, target: (u32, u32)) -> AppResult<RgbaImage>;
/// RGB 画像をタイル分割して推論し、Native_Scale 倍の RGB 画像を返す。
pub fn infer_tiled(model: &SrModel, rgb: &RgbImage, tile_core: u32, pad: u32) -> AppResult<RgbImage>;
```

**`CatalogUpscalerRegistry::new`**: カタログを順に走査し、Builtin は `BuiltinUpscaler`（id が `none` / `lanczos` / `nearest` に対応）、Downloadable は `family_for_id(id)` が `Some` のとき `ModelUpscaler`（`FileModelSource` に `upscaler_weight_path(base_dir, v)`、family、`v.scale` を渡す）として登録する。`None` の Downloadable は登録しない。`list()` は登録順に `UpscalerInfo { name: id, ready }` を返す。

**`ModelUpscaler` の動作**:

- `ready()`: `signature()` が成功し `len >= 1` なら `Ready`、それ以外は `NotReady { reason: "重みが未取得です: <パス>" }`。ロードはしない。
- `prepare()`: `model()` を呼んで成功すれば `Ok(())`。推論は行わない。
- `upscale(image, settings)`: `target = resize_dims_for_mode(w, h, &settings.mode)`、`model()` を取得して `upscale_with_model` を呼ぶ。
- `model()`: `Mutex` を取得し、`signature()` を取る（失敗は `ModelLoad`、`NotFound` / 空は「未取得」メッセージ）。キャッシュの署名と一致すればキャッシュ（成功は `Arc<SrModel>` の複製、失敗は同じ `AppError` の複製）を返す。不一致または未キャッシュなら `load()` を実行し、結果（成功 / 失敗）を署名付きで保持して返す。ロード中は `Mutex` を保持するため、同時要求は 1 回のロードに合流する。

**`upscale_with_model` の手順**:

1. `(nw, nh)` = 入力寸法 × `native_scale`。`nw × nh` が `MAX_NATIVE_OUTPUT_PIXELS` を超えるなら確保前に `AppError::invalid_input("出力が大きすぎます: …")` を返す。
2. RGBA を RGB と alpha に分離する。
3. `infer_tiled(model, rgb, TILE_CORE, model.tile_pad())` で Native_Scale 倍の RGB を得る。
4. `(nw, nh)` が `target` と異なれば RGB を `FilterType::Lanczos3` で `target` へリサイズする。
5. alpha が全画素 255 なら出力 alpha を全画素 255 にする。そうでなければ元の alpha を Lanczos3 で `target` へリサイズする。
6. RGB と alpha を結合して RGBA で返す。

**`infer_tiled` の手順**: `plan_tiles(w, h, tile_core, pad)` の各タイルについて、`padded` 領域を `[1, 3, ph, pw]` の F32 テンソル（値 / 255）へ変換し、`model.forward` を実行する。出力は `clamp(0, 1)` → ×255 → 四捨五入で U8 にし、`core` に対応する領域（`padded` 内のオフセット × `native_scale`）だけを出力画像へ書く。

**`BuiltinUpscaler::upscale`**: `target = resize_dims_for_mode(...)`。`None` は `target` が入力寸法と等しければ入力の複製、異なれば Lanczos3。`Lanczos` は常に Lanczos3、`Nearest` は常に最近傍で `image::imageops::resize` を RGBA 画像に適用する。

### 5. `services::upscale_service`（変更）

```rust
pub trait Upscaler: Send + Sync {
    fn name(&self) -> &str;
    fn ready(&self) -> UpscalerReady;
    /// 画像処理の前に重みを読み込んで使用可能にする。既定は何もしない。
    fn prepare(&self) -> AppResult<()> { Ok(()) }
    fn upscale(&self, image: &RgbaImage, settings: &UpscaleSettings) -> AppResult<RgbaImage>;
}

/// 1 画像が継続している間、Heartbeat_Event を通知する間隔。
pub const PROGRESS_HEARTBEAT_INTERVAL: Duration = Duration::from_millis(500);
```

`run_upscale` の公開シグネチャは変えず、内部関数 `run_upscale_with_heartbeat(…, interval: Duration)` へ処理を移し、`run_upscale` は `PROGRESS_HEARTBEAT_INTERVAL` で委譲する（テストが短い間隔を注入できるようにするため）。画像の処理（`process_one_image` 呼び出し）を次のヘルパーで包む。

```rust
/// work を別スレッドで実行し、完了まで interval ごとに on_beat を呼ぶ。
/// work がパニックしたら個別失敗の ItemOutcome を返す。
fn process_with_heartbeat(
    interval: Duration,
    work: impl FnOnce() -> ItemOutcome + Send,
    on_beat: impl FnMut(),
    fallback: impl FnOnce() -> ItemOutcome,
) -> ItemOutcome;
```

実装は `std::thread::scope` で `work` を別スレッドへ渡し、結果を `mpsc` チャネルで受ける。呼び出しスレッドは `recv_timeout(interval)` で待ち、タイムアウトのたびに `on_beat` を呼ぶ。`on_beat` は開始イベントと同じ内容（`operation_id` / `done` / `total` / `current = Some(入力パス)`）の `UpscaleProgress` を `on_progress` へ渡す。`on_progress` は呼び出しスレッドでしか使わないため `Sync` を要求しない。チャネルが切断された場合（`work` がパニック）は `handle.join()` の `Err` を握り潰して `fallback()`（理由「内部エラーで変換が中断されました」の `Failed`）を返す。

### 6. `commands::adapters`（変更）

`upscale_job_inner` の「重みの再確認」の後、`run_upscale` の前に次を追加する。

```rust
// 6b. Prepare_Step（Main → Secondary）。登録されていない Upscaler は対象外
//     （従来どおり run_upscale が画像ごとの変換未対応にする）。
for id in std::iter::once(request.main_upscaler.as_str()).chain(secondary_name) {
    if let Some(upscaler) = registry.get(id) {
        upscaler.prepare().map_err(|e| /* id と原因を含む ModelLoad に整形 */)?;
    }
}
```

整形後のメッセージは `「<表示名または id> の読み込みに失敗しました: <原因>」` とし、`kind` は `ModelLoad` を保つ。`resolve_base_dir` は `app.rs` から使うため `pub(crate)` にする。

### 7. `app.rs`（変更）

`default_upscaler_registry()` と `.manage::<Arc<dyn UpscalerRegistry>>(...)` を削除し、`setup` で構築する。

```rust
.setup(|app| {
    let base_dir = crate::commands::adapters::resolve_base_dir(app.handle());
    let registry: Arc<dyn UpscalerRegistry> = Arc::new(CatalogUpscalerRegistry::new(
        &base_dir,
        &builtin_upscaler_catalog(),
    ));
    app.manage(registry);
    Ok(())
})
```

`EmptyUpscalerRegistry` は型として残し、`app.rs` からの `use` のみ外す。

### 8. フロントエンド・ドキュメント

フロントエンドの変更はない。`converter_available` は `true` が返るようになり、既存の「・変換未対応」ラベルは `swinir-4x` だけに付く。README には、アップスケールが実変換されること、CPU 推論でありモデルごとに所要時間が大きく異なること（上記の目安表）、SwinIR 4x が未対応であることを追記する。

## Data Models

本機能は UI へ渡す DTO（`UpscalerVariant` / `UpscalerEntry` / `UpscalerListing` / `UpscaleReport` など）を変更しない。追加する型は Core 内部専用で、`Serialize` / `Deserialize` を持たない。

| 型 | 場所 | 用途 |
|----|------|------|
| `Rect` / `TilePlan` | `logic::upscale_tiles` | タイル計画 |
| `StateDict` | `services::pth_loader` | 名前 → F32 テンソル |
| `ModelFamily` | `services::sr_models` | RRDBNet / SRVGGNetCompact |
| `RrdbConfig` / `SrvggConfig` | `services::sr_models` | State_Dict の形状から導出した構成 |
| `SrModel` | `services::sr_models` | ロード済みモデル（不変） |
| `WeightSignature` / `CacheEntry` | `services::upscaler_engine` | ロードのキャッシュ有効性判定 |

カタログの id と Model_Family の対応表（`family_for_id`）は次のとおり。Builtin は対応表の対象外で、id（`none` / `lanczos` / `nearest`）から `BuiltinKind` を決める。

| 識別子 | Model_Family | Native_Scale | 旧形式キー変換 |
|--------|-------------|-------------|---------------|
| `esrgan-4x` | RRDBNet | 4 | 必要（Legacy_Format、旧形式キー） |
| `r-esrgan-4x-plus` | RRDBNet | 4 | 不要 |
| `r-esrgan-4x-plus-anime6b` | RRDBNet | 4 | 不要 |
| `r-esrgan-2x-plus` | RRDBNet | 2 | 不要 |
| `r-esrgan-general-4xv3` | SRVGGNetCompact | 4 | 不要 |
| `r-esrgan-animevideo` | SRVGGNetCompact | 4 | 不要 |
| `swinir-4x` | なし（対象外） | — | — |

旧形式キー変換は Model_Family が RRDBNet のとき常に `rename_legacy_rrdb_key` を適用する。新形式のキーに対しては恒等であるため、形式による分岐は持たない。キー変換の対応は次のとおり。

| 旧形式 | 新形式 |
|--------|--------|
| `RRDB_trunk.` | `body.` |
| `.RDB1.` / `.RDB2.` / `.RDB3.` | `.rdb1.` / `.rdb2.` / `.rdb3.` |
| `trunk_conv.` | `conv_body.` |
| `upconv1.` / `upconv2.` | `conv_up1.` / `conv_up2.` |
| `HRconv.` | `conv_hr.` |

## Correctness Properties

*A property is a characteristic or behavior that should hold true across all valid executions of a system-essentially, a formal statement about what the system should do. Properties serve as the bridge between human-readable specifications and machine-verifiable correctness guarantees.*

プロパティテストは、小さなランダム重み（`blocks` 1〜2、`nf` 4〜8、`gc` 2〜4、`num_conv` 1〜3、入力 1〜20 画素程度）の `SrModel` と、テスト専用の `.pth` 書き出し関数が作るランダムな Weight_File に対して実行する。実重みは使わない。

### 事前分析の統合（リフレクション）

事前分析のうち、次を統合した。

- 1.1〜1.6 と 1.10 は同一のラウンドトリップ（形式・採用キー・dtype を生成軸にする）として 1 つにまとめた。
- 2.3 / 2.6 / 2.9（RRDBNet）と 2.5 / 2.7 / 2.9（SRVGGNetCompact）は、構成の復元と変異検出を各 1 つにまとめた。
- 3.2 と 4.3 は PixelShuffle / PixelUnshuffle の同一テストにまとめた。3.5 と 4.4 は同一関数の検証にまとめた。
- 5.2 / 5.3 / 5.4 は `plan_tiles` の構造的性質として 2 つ（被覆と拡張）にまとめた。5.5 と 5.6 は出力寸法のテストに含めた。
- 6.1 / 6.2 / 6.6 は出力寸法の 1 つにまとめた。6.4 と 6.5 は alpha の 1 つにまとめた。7.1〜7.4 は Builtin の 1 つにまとめた。
- 8.1 / 8.2 / 8.3 / 8.6 は Registry の 1 つにまとめた。9.1〜9.4 は偽 `ModelSource` に対する操作列の 1 つにまとめた。
- 11.2 と 11.3 は進捗イベントの不変条件 1 つにまとめた。
- 実時間に依存する 11.1、構造的な 2.1 / 10.1 / 11.4 / 12.1〜12.3、固定値の 5.1、固定カタログの 2.2 / 2.10 / 8.4 / 12.5、サイズ境界の 1.9 / 5.8、悪意ある pickle の 1.7、並行要求の 9.5 は、プロパティではなく単体テストで検証する（Testing Strategy 参照）。

### Property 1: Weight_File のラウンドトリップ

*For any* State_Dict（任意のテンソル名・形状・F32 値と、F16 で正確に表現できる値の F16 テンソル）、保存形式（Zip_Format / Legacy_Format）、採用キー（`params_ema` / `params` / なし。他方のキーには別内容のダミー State_Dict を併せて持たせる）に対し、テスト用 writer で書き出した Weight_File を `load_state_dict` で読み込むと、採用キー側の State_Dict と同じテンソル名の集合・形状・値を持つ F32 テンソルが得られる。

**Validates: Requirements 1.1, 1.2, 1.3, 1.4, 1.5, 1.6, 1.10**

### Property 2: 不正な入力でもパニックしない

*For any* バイト列（ランダム列、有効な Weight_File の先頭切り詰め、有効な Weight_File の任意 1 バイト破損）に対し、`load_state_dict` はパニックせず、`Ok(State_Dict)` または対象パスを含む `ModelLoad` エラーのいずれかを返す。

**Validates: Requirements 1.8, 1.11**

### Property 3: RRDBNet 構成の復元と変異検出

*For any* RRDBNet 構成（`nf`、`gc`、`blocks`、`in_ch` ∈ {3, 12}）から生成した期待どおりの「キー → 形状」の対応に対し、`infer_rrdb_config` は元の構成と Native_Scale（`in_ch` 3 → 4、12 → 2）を返す。この対応から 1 キーの削除、1 キーの形状変更、期待外のキーの追加、`in_ch` を 3 / 12 以外へ変更のいずれかを施すと、`Err` を返し、メッセージには変異したキー名（または未対応のチャネル数）が含まれる。

**Validates: Requirements 2.3, 2.6, 2.9**

### Property 4: SRVGGNetCompact 構成の復元と変異検出

*For any* SRVGGNetCompact 構成（`nf`、`num_conv`、`scale` ∈ {2, 3, 4}）から生成した期待どおりの「キー → 形状」の対応に対し、`infer_srvgg_config` は元の構成を返す。この対応から 1 キーの削除、1 キーの形状変更、期待外のキーの追加、最終畳み込みの出力チャネル数を `3 × s²` 以外へ変更のいずれかを施すと、`Err` を返し、メッセージには変異したキー名（または不正なチャネル数）が含まれる。

**Validates: Requirements 2.5, 2.7, 2.9**

### Property 5: 旧形式キー変換のラウンドトリップ

*For any* 新形式の RRDBNet キー（`body.<N>.rdb<K>.conv<J>.{weight,bias}`、`conv_body`、`conv_up1`、`conv_up2`、`conv_hr`、`conv_first`、`conv_last`）に対し、機械的に旧形式（`RRDB_trunk.<N>.RDB<K>.conv<J>` 等）へ写したキーに `rename_legacy_rrdb_key` を適用すると元の新形式キーに戻り、新形式のキーに適用しても変化しない。

**Validates: Requirements 2.4**

### Property 6: Native_Scale とカタログ倍率の一致検証

*For any* 小さなランダム構成の State_Dict と宣言倍率 `declared_scale` に対し、`SrModel::from_state_dict` が成功するのは `declared_scale` が State_Dict から導出した Native_Scale と等しいときに限られ、等しくないときは両方の値を含む `ModelLoad` エラーを返す。

**Validates: Requirements 2.8**

### Property 7: PixelShuffle / PixelUnshuffle の PyTorch 一致

*For any* 形状 `[B, C·r², H, W]`（`r` ∈ {2, 3, 4}）のテンソルに対し、PixelShuffle の出力の `[b, c, h·r+i, w·r+j]` は入力の `[b, c·r²+i·r+j, h, w]` に等しい。また *for any* 形状 `[B, C, H·r, W·r]` のテンソルに対し、PixelUnshuffle の出力の `[b, c·r²+i·r+j, h, w]` は入力の `[b, c, h·r+i, w·r+j]` に等しく、PixelShuffle(PixelUnshuffle(x)) は x に等しい。

**Validates: Requirements 3.2, 4.3**

### Property 8: 順伝播の出力寸法

*For any* 小さなランダム重みのモデル（RRDBNet の Native_Scale 4 / 2、SRVGGNetCompact の Native_Scale 2〜4）と任意の入力寸法 `H × W`（奇数と 1 を含む）に対し、`forward` の出力は `[1, 3, H × Native_Scale, W × Native_Scale]` で、全要素が有限値である。

**Validates: Requirements 3.1, 3.3, 4.1**

### Property 9: SRVGGNetCompact の残差経路

*For any* 全ての重みとバイアスを 0 にした SRVGGNetCompact と任意の入力に対し、出力は入力を最近傍補間で Native_Scale 倍した画像に等しい。

**Validates: Requirements 4.2**

### Property 10: 8 ビット変換規則

*For any* F32 値（0 未満・1 超を含む有限値）に対し、テンソルから 8 ビットへの変換結果は `round(clamp(v, 0, 1) × 255)` に等しい。

**Validates: Requirements 3.5, 4.4**

### Property 11: タイル計画の被覆

*For any* 画像寸法（幅・高さ 1 以上）、`tile_core` 1 以上、`pad` 0 以上に対し、`plan_tiles` が返す `core` の集合は画像の全画素をちょうど 1 回ずつ覆い（面積の総和が画像面積に等しく、重複しない）、幅・高さがともに `tile_core` 以下なら `core` と `padded` がともに画像全体の 1 タイルだけを返す。

**Validates: Requirements 5.2, 5.4**

### Property 12: タイル計画の拡張

*For any* 画像寸法、`tile_core`、`pad` に対し、`plan_tiles` が返す各タイルの `padded` は `core` を包含して画像内に収まり、`core` の各辺からの拡張量は `pad` 以下で、拡張が `pad` に満たないのは画像の端に達している辺に限られる。

**Validates: Requirements 5.3**

### Property 13: タイル合成後の寸法と Tile_Pad

*For any* 小さなランダム重みのモデルと任意の画像寸法・`tile_core`（多数のタイルが生じる小さな値を含む）に対し、`infer_tiled` の出力寸法は入力寸法 × Native_Scale に等しい。また `SrModel::tile_pad()` は RRDBNet で 16、SRVGGNetCompact で `num_conv + 2` である。

**Validates: Requirements 5.5, 5.6**

### Property 14: SRVGGNetCompact のタイル分割の不変性

*For any* 小さなランダム重みの SRVGGNetCompact と任意の RGB 画像、`tile_core` に対し、`pad` を `tile_pad()` として分割した `infer_tiled` の出力は、分割しない（`tile_core` を画像寸法以上にした）出力と全画素・全成分で 8 ビット値の差が 1 以下である。

**Validates: Requirements 5.7**

### Property 15: 出力寸法は Target_Dims に一致する

*For any* 入力寸法とアップスケール方式（Scale_By の任意の倍率・最大辺、Scale_To の任意の目標寸法・Crop_To_Fit）に対し、`resize_dims_for_mode` は Scale_By で `scale_by_dims`、Scale_To で `scale_to_output_dims(...).resize` と等しい。さらに、3 種の Builtin_Engine と小さなランダム重みの Model_Engine（`upscale_with_model`）の出力寸法は、いずれもこの Target_Dims に等しい。

**Validates: Requirements 6.1, 6.2, 6.6**

### Property 16: 透過の扱い

*For any* RGBA 入力に対し、Model_Engine の出力の alpha 成分は、入力の alpha 成分を Lanczos3 で Target_Dims へリサイズした結果に等しい。*For any* 全画素が不透明（alpha 255）の入力に対し、出力の alpha 成分は全画素 255 である。

**Validates: Requirements 6.4, 6.5**

### Property 17: 組み込みアップスケーラーの変換

*For any* RGBA 画像とアップスケール方式に対し、Lanczos の出力は `image::imageops::resize` の Lanczos3 による Target_Dims へのリサイズ結果、Nearest の出力は最近傍による結果、None の出力は Lanczos3 による結果にそれぞれ等しい。また *for any* RGBA 画像に対し、Target_Dims が入力寸法と等しい場合の None の出力は入力と全画素が同一である。

**Validates: Requirements 7.1, 7.2, 7.3, 7.4**

### Property 18: Registry の登録集合と準備状態

*For any* 検証済みカタログ（Builtin と、`family_for_id` が `Some` / `None` の Downloadable が混在）と各 Downloadable の重みの状態（不在 / 空ファイル / 1 バイト以上 / ディレクトリ）に対し、`CatalogUpscalerRegistry` の `list()` が返す名称の集合は「Builtin の id と `family_for_id` が `Some` の Downloadable の id」に等しく、`get(id)` はその集合に対してのみ `Some` を返す。`ready` は Builtin が `Ready`、Model_Engine が `upscaler_catalog_presence` の `present` に応じて `Ready` / `NotReady` となる。

**Validates: Requirements 8.1, 8.2, 8.3, 8.6**

### Property 19: モデルのロード回数

*For any* 偽 `ModelSource`（ロード成功または失敗）に対する `prepare` / `upscale` / 署名の変化の任意の操作列に対し、ロードの回数は「最初の使用 + 署名が変化した後の最初の使用」の回数に等しく、署名が変わらない間は成功も失敗も再ロードされず、失敗時は同じエラーを返す。

**Validates: Requirements 9.1, 9.2, 9.3, 9.4**

### Property 20: Prepare_Step の順序と失敗時の全体エラー

*For any* Main / Secondary の指定（Secondary なし、Main と同一、別）に対し、`upscale_job_inner` は DL フェーズと重み再確認の後・`run_upscale` の前に、Registry が解決できた Upscaler の `prepare` を Main、Secondary の順に 1 回ずつ呼ぶ。*For any* 画像の集合と失敗する位置（Main / Secondary）に対し、`prepare` が失敗した場合は `upscale` が 1 回も呼ばれず、Output_Folder にファイルが作られず、完了は `ModelLoad` の全体エラーで、メッセージに Upscaler の名称と原因を含む。

**Validates: Requirements 10.2, 10.3**

### Property 21: Heartbeat 導入後の進捗イベントの不変条件

*For any* 画像の集合（衝突を含む）と任意の短い注入間隔に対し、`run_upscale` が通知するイベント列で、`done` は単調非減少、全イベントで `done <= total`、`done` が増加するイベントはちょうど画像数だけ、最後のイベントは `done == total`、`operation_id` と `total` は全イベントで一定であり、`done` が増加したイベントの後、次の画像の開始イベントまでの間に同じ画像の Heartbeat は現れない。

**Validates: Requirements 11.2, 11.3**

### Property 22: 変換のパニックは個別失敗になる

*For any* 画像の集合と、任意の位置でパニックする Upscaler に対し、`run_upscale` はパニックしない。パニックした画像は個別失敗として記録され、他の画像は処理され、`succeeded + conflicted + failed + cancelled == total` が成り立つ。

**Validates: Requirements 11.5**

## Error Handling

| 事象 | 検出箇所 | `AppErrorKind` | 扱い |
|------|---------|----------------|------|
| Weight_File 不在・ディレクトリ・サイズ 0 | `ModelUpscaler::model` | `ModelLoad`（パス付き、「未取得」） | Prepare_Step で検出され全体エラー |
| Weight_File が 512 MiB 超 | `pth_loader` | `ModelLoad` | 全体エラー |
| 形式不明・破損・テンソル 0 件 | `pth_loader` | `ModelLoad`（パス付き） | 全体エラー |
| pickle 解析中のパニック | `pth_loader`（`catch_unwind`） | `ModelLoad` | 全体エラー |
| 必須キー欠落・形状不整合・未対応チャネル数 | `sr_models::infer_*` | `ModelLoad`（キー名付き） | 全体エラー |
| Native_Scale とカタログ倍率の不一致 | `SrModel::from_state_dict` | `ModelLoad`（両方の値付き） | 全体エラー |
| Prepare_Step の失敗 | `upscale_job_inner` | `ModelLoad`（名称 + 原因） | `upscale://complete` へ全体エラーを通知。画像処理なし |
| 出力画素数が上限超過 | `upscale_with_model` | `InvalidInput`（「出力が大きすぎます」） | 当該画像のみ個別失敗。確保前に判定する |
| 推論中のテンソル演算エラー | `SrModel::forward` | `Io`（「推論に失敗」+ 原因） | 当該画像のみ個別失敗 |
| 変換スレッドのパニック | `process_with_heartbeat` | （個別失敗の理由文字列「内部エラーで変換が中断されました」） | 当該画像のみ個別失敗。残りは継続 |
| `Mutex` の汚染（ロード中のパニック） | `ModelUpscaler::model` | — | `lock()` の汚染を `into_inner` で回復して再ロードする |
| Registry で解決できない id（`swinir-4x`） | `run_upscale` | 個別失敗「変換未対応」 | 従来どおり |

メモリ不足でアロケータが `abort` する場合は捕捉できない。出力画素数の上限と Tile_Core / Tile_Pad による作業メモリの有界化（約 0.7 GB）で発生確率を下げる。この上限値の妥当性は実装時の E2E で測定する。

## Testing Strategy

### PBT の適用範囲

純粋ロジック（タイル計画、キー・形状の検証、キー変換、PixelShuffle、8 ビット変換、リサイズ寸法）、パーサ / シリアライザ相当（Weight_File の読込）、およびモックで検証できる制御フロー（キャッシュ、Prepare_Step、進捗）に PBT を適用する。次は PBT を使わない。

- candle の数値演算そのもの（畳み込み・活性化）は第三者ライブラリの挙動であり、構造の検証（出力寸法、ゼロ重みの恒等）に限る。
- 実重みでの画質は、`#[ignore]` の E2E で PSNR により確認する。
- 実時間依存の Heartbeat 間隔、並行ロード、Cargo.toml の設定、`ort` / `ureq` 非依存は単体テスト（例示）にする。

### プロパティテスト

- ライブラリ: `proptest`（既存の dev-dependency）。各プロパティは 1 つの `proptest!` で実装し、最低 100 反復（`ProptestConfig::with_cases(100)` 以上）で実行する。ただしモデルを構築するもの（Property 6, 8, 9, 13〜16）は小さな構成と 20 画素以下の入力に限定して実行時間を抑える。
- タグ: `Feature: pth-upscaler-inference, Property {N}: {タイトル}`。

| Property | ファイル | 生成するもの |
|----------|---------|-------------|
| 1, 2 | `pbt_pth_loader.rs` | State_Dict、保存形式、採用キー、dtype、バイト列と破損 |
| 3, 4, 5, 6 | `pbt_sr_model_keys.rs` | 構成、変異の種類と対象キー、宣言倍率 |
| 7, 8, 9, 10 | `pbt_sr_forward.rs` | テンソル、小モデル構成、入力寸法、F32 値 |
| 11, 12 | `pbt_upscale_tiles.rs` | 画像寸法、`tile_core`、`pad` |
| 13, 14 | `pbt_tiled_inference.rs` | 小モデル、画像、`tile_core` |
| 15, 16, 17 | `pbt_engine_output.rs` | RGBA 画像、アップスケール方式、小モデル |
| 18, 19 | `pbt_engine_registry.rs` | カタログ、取得状態、操作列、偽 `ModelSource` |
| 20 | `pbt_prepare_flow.rs` | 画像集合、Main / Secondary、失敗位置（`run_upscale_job` + モック） |
| 21, 22 | `pbt_run_upscale_heartbeat.rs` | 画像集合、注入間隔、パニック位置 |

### テストの支援コード

- `src-tauri/tests/support/pth_writer.rs`: 最小の pickle（protocol 2）を手書きして Zip_Format と Legacy_Format の Weight_File を書き出す。各テストファイルは `#[path = "support/pth_writer.rs"] mod pth_writer;` で取り込む。Zip_Format の書き出しには dev-dependency の `zip = { version = "=9.5.1", default-features = false }`（無圧縮の格納のみ。`candle-core` が既に使う版で `Cargo.lock` の版は変わらない）を使う。
- 同ファイルに、構成（RRDBNet / SRVGGNetCompact）から決定的なランダム重みの State_Dict を作る関数を置く。
- 偽 `ModelSource`: ロード回数・署名・成否を制御できるテスト用実装。
- パニックする Upscaler と `prepare` が失敗する Upscaler: 既存の `MockUpscaler` を変えず、テスト内で別の構造体として定義する。

### 単体テスト（例示・境界）

- `family_for_id`: カタログの全 Downloadable id について対応表どおりであること（`swinir-4x` のみ `None`）。
- `CatalogUpscalerRegistry`: 組み込みカタログから構築すると `swinir-4x` だけが未登録で他 9 件が登録されること。重みなしの一時ディレクトリで `list_upscalers_core` を呼ぶと `swinir-4x` のみ `converter_available == false` であること。
- 悪意ある pickle（`os.system` 相当の `GLOBAL` / `REDUCE` を含む）を `load_state_dict` に与えても副作用がなくエラーまたは空で返ること。
- Weight_File のサイズ上限判定（上限ちょうど・+1・0）、出力画素数の上限判定（`1e8`・`1e8 + 1`・`u32` 最大の積）。
- 全重みゼロの RRDBNet の出力が `conv_last` のバイアスのみで決まること。
- 同時要求（バリアで N スレッド）のロードが 1 回であること。
- `prepare` が `load` を 1 回だけ呼び推論しないこと。
- Heartbeat: 注入間隔 50 ms・遅延 400 ms のモックで Heartbeat が 3 回以上通知され、内容が開始イベントと同一であること（1 秒の実時間は使わない）。
- 既存テストの回帰: `pbt_upscale_unsupported.rs`、`pbt_run_upscale_*`、キャンセル関連のテストが Heartbeat 導入後も通ること。
- 新規ソースファイルが `ort` / `ureq` / `std::process` を参照しないこと、`src-tauri/Cargo.toml` が `candle-core = "=0.11.1"` を持ち GPU feature を有効にしないこと（`include_str!` による文字列検査）。

### 実重みの E2E（`#[ignore]`）

`src-tauri/tests/e2e_real_weights.rs`。環境変数 `TAGEDITOR_UPSCALER_WEIGHTS_DIR`（既定は `%APPDATA%/com.tageditor.app/models/upscaler`）の配下に存在するカタログ各件について、合成画像（48×48）を `CatalogUpscalerRegistry` 経由で変換し、出力寸法と、出力を入力の倍率へ平均プーリングで戻した画像との PSNR が 28 dB 以上であること、所要時間とピークメモリ（取得できる環境のみ）を標準出力に記録する。CI では実行しない（`cargo test --release -- --ignored e2e_real_weights` でローカル実行）。

### 既存テストへの影響（同期ルール）

- `Upscaler` トレイトへの `prepare` 追加は既定実装があるため、`MockUpscaler` と各テスト内の `TestUpscaler` は変更不要。
- `app.rs` の `default_upscaler_registry` 削除に伴い、同関数を参照するテストがないことを確認する（調査時点では `app.rs` 内のみ）。
- `smoke_app.rs` は `setup` 配線後も通ること。
- `resolve_base_dir` を `pub(crate)` にするだけで、既存のコマンドの挙動は変わらない。
- CI の `cargo test --workspace --release` は ONNX Runtime を配置しない前提のまま。本機能のテストは `ort` を使わないため `#[ignore]` を要さない。`candle-core` の追加によりビルド時間が約 1.5 分延びる（冷間、調査時の実測）。

### 実装順の指針（tasks への入力）

1. 依存追加（`candle-core`、dev の `zip`）、`logic::upscale_tiles` と `resize_dims_for_mode`（純粋関数）と Property 11, 12, 15 の寸法部。
2. `pth_loader`（Zip_Format → Legacy_Format）、テスト用 writer、Property 1, 2。
3. `sr_models`（キー検証 → 順伝播）と Property 3〜10。
4. `upscaler_engine`（Builtin → タイル推論 → `ModelUpscaler` → Registry）と Property 13〜19。
5. `Upscaler::prepare`、ジョブへの配線、Property 20。
6. Heartbeat と Property 21, 22。
7. `app.rs` の配線、E2E、README、既存 spec への追記、マージ前整理。
