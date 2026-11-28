# Design Document

> 注記（onnx-gpu-inference spec による更新）: 実変換エンジンは onnx-gpu-inference spec で実装された。カタログの取得元は `.pth` から ONNX 版（fp32、Hugging Face の固定リビジョン、SHA-256 検証）に変わり、`esrgan-4x` は除外された。保存名が `.onnx` に変わったため、旧 `.pth` だけが残る環境では未取得扱いになる。本文書の `.pth` 前提の記述と「実変換を含めない」スコープ境界は経緯として残す。詳細は `.kiro/specs/onnx-gpu-inference/` を参照。

## Overview

本機能は、既存のアップスケール機能（folder-upscaling 実装済み）に対し、アップスケールモデルの「固定カタログ化・選択肢表示・取得状態表示・遅延ダウンロード・明示ダウンロード・モデル管理タブのサブタブ分離」を追加する。推論モデル管理（local-model-management 実装済み）と対称的な構造にそろえ、Tagger 側の実装（`model_service` / `list_catalog` / `spawn_variant_download` / `start_inference` の遅延 DL）を踏襲する。

### 設計判断サマリ

| # | 論点 | 決定 | 根拠 |
|---|------|------|------|
| 1 | カタログの型と配置 | `model_service` と並ぶ新規 `services::upscaler_catalog` を設ける。型 `UpscalerVariant` は `models.rs` に追加する。既存 `ModelVariant` は拡張しない | `ModelVariant` は `family`（WD14/ML-Danbooru）・`onnx_file`・`tag_files` を前提とし、`.pth` 単一ファイルの Upscaler とは取得形態が異なる。共通化するより並置するほうが既存テスト（`pbt_catalog_*`）への影響が小さい |
| 2 | 取得状態判定 | 「ファイルが存在し通常ファイルでサイズ 1 バイト以上」のみ Present。メタデータ取得の IO エラーは NotPresent + `check_error` | 要件 3.3, 3.4, 3.7。判定本体は `io::Result` を受ける純粋関数に分離してエラー注入を可能にする |
| 3 | ダウンロード方式 | 新規 `WeightFetcher` トレイト（任意 HTTPS URL をストリーム取得）+ `UreqWeightFetcher`。HuggingFace 前提の `ModelDownloader` は変更しない。依存は既存の推移的依存 `ureq 2.12.1` を直接依存へ昇格するだけ（Cargo.lock の版は変えない） | `hf-hub` は repo/ファイル名指定で URL を受けられない。`reqwest` は tauri 経由で lock に存在するが async/複数版（0.12 / 0.13）で、同期スレッド構成の既存コードに合わない |
| 4 | `list_upscalers` | 戻り値を `UpscalerListing`（カタログ全件 + Present/NotPresent + 変換エンジン有無 + 選択用の自然順）へ置き換える。`UpscalerRegistry::list` / `UpscalerInfo` は変換エンジン用として残す | 選択可否（カタログ + 取得状態）と変換可否（エンジン登録）を別軸にする。未取得でも選択可 |
| 5 | `start_upscale` の遅延 DL | Preflight（副作用なし）→ DL フェーズ（Main → Secondary）→ 変換、の順。DL 進捗は新イベント `upscaler://download-progress`。`upscale://progress` の DTO は不変 | `UpscaleProgress` は画像数単位で意味が異なる。既存 DTO を不変に保つ方針（folder-upscaling 設計判断）を踏襲 |
| 6 | 実変換のスコープ | 実変換エンジンは実装しない。Builtin（None / Lanczos / Nearest）も実変換対象外 | 要件 7.1 は「Conversion_Engine による Upscale_Run の実行」を実装対象外と規定しており、Builtin を例外にする記述がない。`image` クレートで実装可能だが、別 spec で `UpscalerRegistry` に登録するだけで済む継ぎ目（seam）を残す |
| 7 | UI | モデル管理パネル内に WAI-ARIA tabs パターンのサブタブを追加。DOM を破棄せず `hidden` 切替のみ。DL 状態は JS state に保持 | 要件 6.4〜6.6（常に 1 つ選択・DL 継続・再選択で状態表示） |
| 8 | 用語 | `Natural_Name_Order` と `Output_Folder` は folder-upscaling の用語集の定義をそのまま流用する | requirements の用語集に未定義のため |

### 既存 spec との関係（要更新点）

folder-upscaling の要件 6.11 と用語集（`Model_Catalog` / `Model_Dir` の注記）は「Upscaler の取得に local-model-management の Model_Catalog・Model_Dir・Download_Operation を流用しない」と規定している。本 spec の要件は Model_Dir を共有し Download_Operation を流用するため、この規定と衝突する。本 spec が後発として優先し、以下の整理で矛盾を避ける。

- **流用するもの**: Model_Dir（`resolve_model_dir`）、`ensure_model_dir`、`CancelRegistry`、`cancel_operation`、`resolve_base_dir`、原子的保存の流儀（一時ファイル → rename）。
- **流用しないもの**: `Model_Catalog`（`ModelVariant`）、`ModelDownloader`、`download_variant`。これらは Tagger 専用のまま。
- folder-upscaling 側の要件 6.11・用語集の注記は、実装タスク完了時に「本 spec により置換」と追記する（本 spec のスコープ外。tasks に含める）。

### 参照実装の調査結果（要約）

- `m:\repos\sd-webui-forge-classic\modules\esrgan_model.py`: ESRGAN の取得元 URL は `https://github.com/cszn/KAIR/releases/download/v1.0/ESRGAN.pth`、表示名 `ESRGAN`、既定倍率 4。ファイル名に `NNx` / `xNN` があれば倍率を読む。読み込みは `.pt` / `.pth` / `.safetensors` を探索する。
- `modules\modelloader.py`: `load_file_from_url` が URL 末尾をファイル名としてモデルフォルダへ保存し、`load_upscalers` がフォルダ走査でアップスケーラーを発見する。本 spec は走査発見を採らず固定カタログにする（要件 1.3）。
- Forge classic の `modules` / `extensions-builtin` を検索した範囲では R-ESRGAN / SwinIR の定義は見つからなかった。これらの URL は AUTOMATIC1111 の既知定義に基づく（後述の注記を参照）。

*参照実装の内容はライセンス遵守のため要約・言い換えを行った。*

## Architecture

### レイヤ構成

```mermaid
flowchart TB
    subgraph UI["frontend (静的 JS)"]
        MT["モデル管理タブ\nTagger / Upscaler サブタブ"]
        UP["アップスケールパネル\nMain/Secondary select"]
    end
    subgraph CMD["commands::adapters (薄いアダプタ)"]
        LU["list_upscalers"]
        SUD["spawn_upscaler_download (新規)"]
        SU["start_upscale (DL フェーズ追加)"]
        CO["cancel_operation (流用)"]
    end
    subgraph SVC["services"]
        UC["upscaler_catalog (新規)\nカタログ・パス・取得状態・順序"]
        UD["upscaler_download (新規)\nWeightFetcher・download_upscaler_weight\nActiveDownloads"]
        US["upscale_service (変更)\npreflight / run_upscale"]
        MS["model_service (不変)\nresolve_model_dir / ensure_model_dir"]
    end
    MT --> LU & SUD & CO
    UP --> LU & SU & CO
    LU --> UC
    SUD --> UD
    SU --> US & UD & UC
    UC --> MS
    UD --> UC
```

### 遅延ダウンロードを含む実行シーケンス

```mermaid
sequenceDiagram
    participant UI
    participant CMD as start_upscale
    participant PF as preflight
    participant DL as download phase
    participant RU as run_upscale
    UI->>CMD: UpscaleRequest + operation_id
    CMD->>CMD: CancelRegistry.register(operation_id)
    CMD->>PF: preflight(catalog, request)
    alt 拒否 (InvalidInput / NotFound / ModelLoad 等)
        PF-->>UI: upscale://complete (error)
    else 対象 0 件
        PF-->>UI: upscale://complete (総数 0 の Report)。DL しない
    else 計画確定
        CMD->>DL: 必要 DL 列 = [Main, Secondary] から Builtin・Present・重複を除外
        loop 各 Downloadable_Upscaler (Main → Secondary)
            DL-->>UI: upscaler://download-progress (downloading, percent)
        end
        alt いずれか失敗 / キャンセル
            DL-->>UI: upscaler://download-progress (failed / cancelled)
            DL-->>UI: upscale://complete (error)。変換しない
        else 全て取得済み
            CMD->>RU: run_upscale(...)
            RU-->>UI: upscale://progress (画像単位)
            RU-->>UI: upscale://complete (Report, unsupported 件数を含む)
        end
    end
```

### 設計の要点

- **選択可否と変換可否の分離**: カタログ上のアップスケーラーは取得状態に関わらず選択できる（要件 2.4）。変換エンジンが登録されているかは `UpscalerRegistry` 側の別軸で、未登録は「変換未対応」として個別失敗に倒す（要件 7.3, 7.4）。
- **Preflight は副作用ゼロを維持**: 既存の `pbt_preflight_no_side_effect` の前提を守るため、DL は Preflight に含めず、Preflight 通過後の独立フェーズにする。これにより Preflight 拒否時に Model_Dir は変化しない。
- **DL は変換の前に完結**: DL フェーズは Output_File も Output_Folder 内の一時ファイルも作らない。DL 失敗時は `run_upscale` を呼ばないため、Output_Folder に部分出力が残らない（要件 4.8）。
- **キャンセルの一本化**: 遅延 DL と変換は同一の `operation_id` で `CancelRegistry` に 1 回だけ登録し、同じフラグを DL ループと `run_upscale` が共有する。現状の `run_upscale_job` は Preflight 後に登録しているため、登録位置を先頭へ移す。
- **同一アップスケーラーの二重 DL 防止**: プロセス内 `ActiveDownloads`（`Mutex<HashSet<String>>`）で id 単位に排他する。明示 DL と遅延 DL が同じ id で競合した場合、後発は `InvalidInput`（「取得中」）で拒否する。

## Components and Interfaces

### 1. `services::upscaler_catalog`（新規）

純粋関数とファイルシステムの読み取りのみ。ネットワークは扱わない。

```rust
/// 組み込みカタログ（定義順固定）。validate 済み。
pub fn builtin_upscaler_catalog() -> Vec<UpscalerVariant>;

/// 候補列を検証し (登録, 除外) に分割する純粋関数。
/// 除外: id / display_name が空（trim 後）、scale 規則違反、
///       Downloadable で source 不備（URL 非 https・file_name 空/パス区切り含有）。
/// 登録側の重複 id は "-2", "-3" ... の接尾辞で一意化する（model_service::validate_catalog と同方式）。
pub fn validate_upscaler_catalog(
    candidates: Vec<UpscalerVariant>,
) -> (Vec<UpscalerVariant>, Vec<UpscalerVariant>);

/// 重みファイルの保存先: `<Model_Dir>/upscaler/<id>/<source.file_name>`。
/// Builtin は None。
pub fn upscaler_weight_path(base_dir: &Path, v: &UpscalerVariant) -> Option<PathBuf>;

/// io::Result のメタデータ結果から取得状態を分類する純粋関数。
pub fn classify_weight(meta: std::io::Result<WeightMeta>) -> WeightState;

/// カタログ全件の取得状態（定義順）。
pub fn upscaler_catalog_presence(base_dir: &Path, catalog: &[UpscalerVariant]) -> Vec<UpscalerPresence>;

/// 選択肢用の自然順（display_name の natural_cmp、同順位は id で決定）。id 列を返す。
pub fn selection_order(catalog: &[UpscalerVariant]) -> Vec<String>;
```

- `WeightMeta { is_file: bool, len: u64 }`。`WeightState` は `Present` / `NotPresent { check_error: Option<String> }`。
- `classify_weight`: `Ok(is_file && len >= 1)` → `Present`、`Ok(その他)` → `NotPresent{None}`、`Err(NotFound)` → `NotPresent{None}`、`Err(その他)` → `NotPresent{Some(メッセージ)}`（要件 3.4, 3.7）。Model_Dir 未作成時も `NotFound` になるため全件 NotPresent（要件 3.5）。
- `upscaler_catalog_presence` は Builtin を常に `present = true`・`check_error = None` とする（要件 2.3, 3.2）。
- 保存先を `models/upscaler/<id>/` とするのは、Tagger の `models/<variant.id>/` と名前空間を分けるため。Tagger の `is_present` はそのディレクトリだけを見るので相互に干渉しない。
- 固定カタログ（定義順。Builtin 先頭、続けて Downloadable）:

| id | 表示名 | 倍率 | 種別 | 取得元（ファイル名） |
|----|--------|------|------|----------------------|
| `none` | None | 1 | Builtin | なし |
| `lanczos` | Lanczos | 4 | Builtin | なし |
| `nearest` | Nearest | 4 | Builtin | なし |
| `esrgan-4x` | ESRGAN 4x | 4 | Downloadable | `https://github.com/cszn/KAIR/releases/download/v1.0/ESRGAN.pth` |
| `r-esrgan-general-4xv3` | R-ESRGAN General 4xV3 | 4 | Downloadable | `https://github.com/xinntao/Real-ESRGAN/releases/download/v0.2.5.0/realesr-general-x4v3.pth` |
| `r-esrgan-animevideo` | R-ESRGAN AnimeVideo | 4 | Downloadable | `https://github.com/xinntao/Real-ESRGAN/releases/download/v0.2.5.0/realesr-animevideov3.pth` |
| `r-esrgan-4x-plus` | R-ESRGAN 4x+ | 4 | Downloadable | `https://github.com/xinntao/Real-ESRGAN/releases/download/v0.1.0/RealESRGAN_x4plus.pth` |
| `r-esrgan-4x-plus-anime6b` | R-ESRGAN 4x+ Anime6B | 4 | Downloadable | `https://github.com/xinntao/Real-ESRGAN/releases/download/v0.2.2.4/RealESRGAN_x4plus_anime_6B.pth` |
| `r-esrgan-2x-plus` | R-ESRGAN 2x+ | 2 | Downloadable | `https://github.com/xinntao/Real-ESRGAN/releases/download/v0.2.1/RealESRGAN_x2plus.pth` |
| `swinir-4x` | SwinIR 4x | 4 | Downloadable | `https://github.com/JingyunLiang/SwinIR/releases/download/v0.0/003_realSR_BSRGAN_DFOWMFC_s64w8_SwinIR-L_x4_GAN.pth` |

  - Lanczos / Nearest の倍率 4 は AUTOMATIC1111 の一覧上の公称値（任意倍率のリサイズ手法で実際の拡大率は Scale_By / Scale_To が決める）。要件 1.6 の「2〜4 の整数倍」を満たすために公称値を保持する。
  - **URL の検証状況**: ESRGAN の URL は Forge の `esrgan_model.py` で確認済み。R-ESRGAN 5 件と SwinIR は AUTOMATIC1111 の既知定義に基づく。タスク 1.1 で全 URL へ HEAD リクエスト（リダイレクト追従あり）を送り到達性とサイズを確認した（要件 1.8, 1.11）。結果は次のとおり。

    | id | ステータス | Content-Length（バイト） | 備考 |
    |----|-----------|--------------------------|------|
    | `esrgan-4x` | 200 | 66,929,193 | 設計どおり |
    | `r-esrgan-general-4xv3` | 200 | 4,885,111 | 設計どおり |
    | `r-esrgan-animevideo` | 200 | 2,504,012 | 設計どおり |
    | `r-esrgan-4x-plus` | 200 | 67,040,989 | 設計どおり |
    | `r-esrgan-4x-plus-anime6b` | 200 | 17,938,799 | 設計どおり |
    | `r-esrgan-2x-plus` | 200 | 67,061,725 | 設計どおり |
    | `swinir-4x`（旧記載 `mv-lab/swinir/.../003_realSR_BSRGAN_DFO_s64w8_SwinIR-M_x4_GAN.pth`） | 404 | - | 到達不能。org 名が誤り |
    | `swinir-4x`（確定: `JingyunLiang/SwinIR/.../003_realSR_BSRGAN_DFOWMFC_s64w8_SwinIR-L_x4_GAN.pth`） | 200 | 142,473,939 | AUTOMATIC1111 の定義（L 版）と一致。カタログ定数へ採用 |
    | 参考: `JingyunLiang/SwinIR/.../003_realSR_BSRGAN_DFO_s64w8_SwinIR-M_x4_GAN.pth`（M 版） | 200 | 67,129,861 | 実在するが A1111 定義ではないため不採用 |

    SwinIR 4x は L 版（約 136 MiB）を採用し、保存名は `003_realSR_BSRGAN_DFOWMFC_s64w8_SwinIR-L_x4_GAN.pth` とする。サイズはすべて 1 KB 以上で不正値はない。
  - 重みの形式はすべて `.pth`。Conversion_Engine の技術選定（spandrel / ONNX 変換）は本 spec で決めない（要件 7）。

### 2. `services::upscaler_download`（新規）

```rust
pub enum FetchError { Timeout, Cancelled, Other(String) }

/// 任意の HTTPS URL をストリームで取得するトランスポート抽象（テストではモック）。
pub trait WeightFetcher: Send + Sync {
    /// url の本文を out へ書き出す。チャンクごとに cancel を確認し、
    /// on_progress(bytes_done, bytes_total) を通知する。戻り値は書き込んだ総バイト数。
    fn fetch(
        &self,
        url: &str,
        timeout: Duration,
        out: &mut dyn Write,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(u64, Option<u64>),
    ) -> Result<u64, FetchError>;
}

/// 実トランスポート。ureq 2.x 同期 API。
pub struct UreqWeightFetcher;

/// 1 アップスケーラーの重みを取得して Model_Dir へ原子的に配置する。
pub fn download_upscaler_weight(
    fetcher: &dyn WeightFetcher,
    variant: &UpscalerVariant,
    base_dir: &Path,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(DownloadStats),
) -> AppResult<PathBuf>;

/// id 単位の排他。取得開始時に try_acquire し、Drop で解放する。
pub struct ActiveDownloads { /* Mutex<HashSet<String>> */ }
impl ActiveDownloads { pub fn try_acquire(&self, id: &str) -> Option<DownloadGuard<'_>>; }
```

**`UreqWeightFetcher` の仕様**

- `ureq::AgentBuilder::new().timeout_connect(10s).timeout_read(30s).redirects(5)` を使う。GitHub Releases は `objects.githubusercontent.com` へ 302 リダイレクトするため、リダイレクト追従は必須（要件のリダイレクト扱いを設計で確定）。`timeout` 引数は読み取り無通信タイムアウトとして使い、全体時間の上限は設けない（約 60MB のファイルがあるため）。
- `http://` は拒否する。カタログ検証が https のみを許可し、リダイレクト先も ureq の既定どおり追従する（TLS 検証は `tls` feature = rustls）。
- `Content-Length` があれば `bytes_total = Some(n)`、なければ `None`。
- 64 KiB 単位で読み、読み込みごとに `cancel` を確認する。`Cancelled` は再試行しない。
- HTTP ステータス異常・接続失敗・読み取りエラーは `Other`、読み取り無通信超過は `Timeout`。

**`download_upscaler_weight` の手順（原子性・上書き保護）**

1. `variant` が Downloadable でなければ `InvalidInput`。`cancel` が既に立っていれば `Cancelled`。
2. 保存先ディレクトリ `<Model_Dir>/upscaler/<id>/` を `create_dir_all`（作成失敗は `Io` / `AccessDenied` をそのまま返す。要件 5.7 のディスク容量不足・権限不足系）。この呼び出しで新規作成したかを記録する。
3. 一時ファイル `<file_name>.download.tmp` を `create(truncate)` で開く（前回異常終了で残った一時ファイルは上書きで消える）。
4. 最大 3 試行（`model_service` の `MAX_DOWNLOAD_ATTEMPTS` と同じ値、`FetchError::Cancelled` は即中断）。各試行の先頭で一時ファイルを `set_len(0)` + 先頭へ seek し、最初からやり直す（Range 再開は行わない）。
5. 成功時は書き込みバイト数が 1 以上、かつ `Content-Length` が分かる場合は一致することを確認し、`sync_all` してハンドルを閉じる。
6. `std::fs::rename(tmp, dest)` で確定する。Rust の `rename` は Windows でも既存ファイルを置換する。**既存の重みは rename の直前まで一切変更しない**ので、取得失敗・キャンセル・rename 失敗のいずれでも既存の重みが保持される（要件 5.9）。Tagger のような 2 ファイル対の `.bak` 退避は不要。
7. 失敗・キャンセル時は一時ファイルを削除する。手順 2 で新規作成したディレクトリが空なら削除する（要件 5.5, 5.7）。
8. エラー写像: `FetchError::Other` / `Timeout` → `AppError::download`、`Cancelled` → `AppError::cancelled`、ファイル I/O → `From<io::Error>`（`AccessDenied` / `Io`）。

**進捗**: `DownloadStats { bytes_done, bytes_total: Option<u64> }` を、前回通知から 200ms 経過、または完了時に通知する（要件 4.1, 5.4 の 1 秒以内更新）。`percent = min(100, bytes_done * 100 / bytes_total)`。総量不明のときは `percent = None` とし、UI は不確定表示にして取得済みバイト数を出す。再試行で 0 に戻る場合があるため、percent の単調性は「1 試行内」で保証する。

### 3. `services::upscale_service`（変更）

```rust
// 変更前: pub fn preflight(registry: &dyn UpscalerRegistry, request, ...) -> AppResult<Preflight>
// 変更後: Upscaler の選択可否はカタログだけで判定する。registry は引数から外す。
pub fn preflight(catalog: &[UpscalerVariant], request: &UpscaleRequest, ...) -> AppResult<Preflight>;
```

- `verify_upscalers_ready` / `ensure_ready` を `verify_upscalers_selectable` に置き換える。
  - `catalog` が空 → `ModelLoad`（「利用可能なアップスケーラーがありません」。従来と同じ種別で UI 互換を保つ）。
  - `main_upscaler` / 有効な `secondary_upscaler`（`rate > 0`）が **カタログの id** に無い → `ModelLoad`（従来と同じ種別）。
  - **NotPresent / 変換未対応は拒否しない**。従来の「NotReady → ModelLoad 拒否」は廃止し、未取得は DL フェーズへ、変換未対応は個別失敗へ送る（論点 4）。
- `UpscaleRequest.main_upscaler` / `secondary_upscaler` の意味は「registry の name」から「カタログの id」に変わる（フィールド名・型は不変）。現状 `EmptyUpscalerRegistry` のため既存の保存値は存在せず、localStorage の移行は不要。
- `run_upscale` の変更:
  - 引数の `registry: &dyn UpscalerRegistry` は維持する（Conversion_Engine の継ぎ目）。
  - 早期 `fail_all` を廃止し、ループ内で画像ごとに判定する。`item.preexisting` なら従来どおり `Conflicted`。それ以外で Main（および必要な Secondary）が `registry.get` で解決できなければ `Failed`（理由に定数 `UNSUPPORTED_REASON` = 「変換未対応」を含める）とし、`report.unsupported` を加算する。出力ファイルは作らず、入力は変更しない（要件 7.3）。
  - 他の画像の処理・キャンセル確認・進捗通知は従来どおり継続し、完了時に `unsupported` を含む Report を返す（要件 7.4）。
  - 不要になる `fail_all` と、その単体テストは削除する（Phase 0 の整理対象）。

### 4. `commands`（変更・追加）

| コマンド | 変更 | 概要 |
|----------|------|------|
| `list_upscalers(app) -> UpscalerListing` | 戻り値変更 | `builtin_upscaler_catalog()` + `upscaler_catalog_presence` + `registry.get(id).is_some()` から `entries` を組む。`selection_order` と `model_dir_present` も返す |
| `spawn_upscaler_download(app, upscaler_id, operation_id) -> AppResult<()>` | 新規 | カタログから id を解決（未知 → `NotFound`、Builtin → `InvalidInput`）。`ensure_model_dir` 後に別スレッドで `download_upscaler_weight` を実行して即戻る。`ActiveDownloads` 取得失敗は同期的に `InvalidInput` |
| `start_upscale(...)` | 変更 | `run_upscale_job` に DL フェーズを追加。`Arc<dyn WeightFetcher>`・`base_dir`・`Arc<ActiveDownloads>`・DL 進捗エミッタを渡す |
| `cancel_operation` | 不変 | 明示 DL・遅延 DL・変換のいずれも `operation_id` で停止 |

`run_upscale_job` の新しい手順:

1. `cancel_registry.register(operation_id)` を最初に 1 回呼び、得たフラグを以降すべてに渡す。
2. `preflight(catalog, request)`。拒否なら従来どおりエラーを完了通知して終了。
3. `preflight.empty` なら DL せず総数 0 の Report を通知して終了（無駄な DL を避ける）。
4. `plan_downloads(catalog, base_dir, main, secondary_if_rate_gt_0)` で必要 DL 列を決定する（純粋関数）。順序は Main → Secondary。Builtin・Present・同一 id の重複を除く（要件 4.3, 4.4, 4.7）。
5. 列の各要素を `download_upscaler_weight` で順に取得する。最初の失敗（`Cancelled` を含む）で打ち切り、**残りは取得せず**、`run_upscale` を呼ばず、そのエラーを `upscale://complete` で通知する（要件 4.5, 4.8）。先行して成功した Main の重みは正当な Present として残る（失敗した DL についてのみ Model_Dir を変更しない、と解釈する）。
6. 取得後に各重みを `classify_weight` で再確認する（Conversion_Engine 実装後は読み込み失敗もここへ集約する）。Present でなければ `ModelLoad` で終了（要件 4.6）。
7. `run_upscale` を実行。
8. 完了時に必ず `cancel_registry.clear(operation_id)` する。

### 5. イベントとエミッタ

- 新イベント `UPSCALER_DOWNLOAD_EVENT = "upscaler://download-progress"`（`app.rs`）。`commands::progress` に `UpscalerDownloadEmitter` トレイトと `RecordingUpscalerDownloadEmitter`、`app.rs` に `TauriUpscalerDownloadEmitter` を追加する（既存 `UpscaleProgressEmitter` と同形）。
- 明示 DL と遅延 DL は同じイベント・同じ DTO を使う。UI は `operation_id` で振り分ける。遅延 DL の `operation_id` は親の Upscale_Operation の id と同一で、アップスケールパネルがそのまま購読できる。
- 状態 `status` は `downloading` / `completed` / `failed` / `cancelled`。終端イベントは各 DL につき 1 回だけ送る。`failed` は `error: AppError` を含む（要件 5.7, 5.9 の表示用）。

### 6. フロントエンド

**モデル管理タブ（`data-panel="model"`）のサブタブ**

- パネル直下に `role="tablist"` を置き、`role="tab"` ボタンを 2 つ（`#model-subtab-tagger` / `#model-subtab-upscaler`）、対応する `role="tabpanel"` を 2 つ（`#model-subpanel-tagger` / `#model-subpanel-upscaler`）にする。
- 既存の Tagger 用要素（`#model-refresh`、`#model-catalog`、`#model-excluded`、`#model-result`）は ID を変えずに `#model-subpanel-tagger` の中へ移す。保存先パス表示（`#model-dir-path`）は両サブタブで共通なので tablist の上に残す。
- Upscaler 用に `#upscaler-refresh`、`#upscaler-catalog`、`#upscaler-result` を `#model-subpanel-upscaler` に追加する。
- 選択状態は JS の単一変数 `modelSubTab ∈ {"tagger","upscaler"}`（初期 `"tagger"`）で持ち、`selectModelSubTab(name)` が `aria-selected`・`tabindex`・パネルの `hidden` を一括更新する。2 つが同時に選択状態になる・どちらも選択でない状態を作る経路を持たない（要件 6.4）。左右矢印キーで切替できる。
- 切替で DOM を破棄しない。進行中 DL は JS の `upscalerDownloads[id] = { operationId, status, percent, bytes, unlisten }` に保持し、行の描画関数はこの state から進捗表示を復元する（`refreshUpscalerCatalog` で行を作り直しても進捗が消えない。要件 6.5, 6.6）。
- Upscaler 行: 表示名、倍率、取得状態バッジ（Builtin は「組み込み（取得不要）」、Downloadable は「取得済み」/「未取得」）、DL / 再ダウンロードボタン（Downloadable のみ）、キャンセル、進捗バー。`check_error` があれば「判定不能: …」を併記する（要件 3.7）。一覧は `entries` の定義順（要件 1.2）。
- `entries` が空のとき「利用可能なアップスケーラーがありません」を表示する（要件 1.12）。

**アップスケールパネル**

- `populateUpscalerSelects` を作り替える: `selection_order` の順に全 `entries` を option にする（`disabled` にしない。要件 2.1, 2.4）。ラベルは Builtin が `表示名`、Downloadable が `表示名（取得済み）` / `表示名（未取得）`。変換エンジン未登録の場合は末尾に「・変換未対応」を付ける（要件 7.2 の状態提示）。
- `entries` が空なら「選択可能なアップスケーラーがありません」のプレースホルダだけを置く（要件 2.5）。
- 既定の Main: 直前の選択 → 復元値 → 選択順で最初の Present → 先頭、の優先順。Secondary は従来どおり先頭に「（なし）」を置く。
- 実行中、`upscaler://download-progress` を自分の `operation_id` で購読し、`#upscale-progress-text` に「モデル取得中: 名前 N% (i/n)」を表示する。最初の `upscale://progress` が届いたら変換進捗の表示に切り替える。終端で購読を解除する。
- 完了イベント後、一覧を再取得して取得状態を更新する。
- 完了 Report の表示に `unsupported` 件数（「変換未対応 N 件」）を追加する（要件 7.4）。

## Data Models

`models.rs` への追加（すべて `Serialize` / `Deserialize`、`serde(rename_all = "snake_case")`）。

```rust
pub enum UpscalerKind {
    Builtin,
    Downloadable { source: UpscalerSource },
}

pub struct UpscalerSource {
    pub url: String,        // https のみ
    pub file_name: String,  // 保存名。パス区切りを含まない
}

pub struct UpscalerVariant {
    pub id: String,            // 非空・全体で一意・ファイルシステム安全
    pub display_name: String,  // 非空
    pub scale: u32,            // 1（None のみ）または 2..=4
    pub kind: UpscalerKind,
}

/// Core 内部用。取得状態付き。
pub struct UpscalerPresence {
    pub variant: UpscalerVariant,
    pub present: bool,
    pub check_error: Option<String>,
}

/// UI へ返す 1 行分。取得元 URL は含めない。
pub struct UpscalerEntry {
    pub id: String,
    pub display_name: String,
    pub scale: u32,
    pub downloadable: bool,
    pub present: bool,
    pub check_error: Option<String>,
    pub converter_available: bool,  // registry.get(id).is_some()
}

pub struct UpscalerListing {
    pub entries: Vec<UpscalerEntry>,      // 定義順
    pub selection_order: Vec<String>,     // 自然順の id 列
    pub model_dir_present: bool,
}

pub enum UpscalerDownloadStatus { Downloading, Completed, Failed, Cancelled }

pub struct UpscalerDownloadProgress {
    pub operation_id: String,
    pub upscaler_id: String,
    pub upscaler_name: String,
    pub index: usize,                // 1 始まり（遅延 DL の何件目か。明示 DL は 1）
    pub count: usize,                // 遅延 DL の総件数。明示 DL は 1
    pub bytes_done: u64,
    pub bytes_total: Option<u64>,
    pub percent: Option<u8>,         // 0..=100。総量不明は None
    pub status: UpscalerDownloadStatus,
    pub error: Option<AppError>,     // Failed のみ
}
```

既存 DTO の変更は 1 点のみ。`UpscaleReport` に `#[serde(default)] pub unsupported: usize` を追加する。`unsupported` は `failed` の**部分集合**（変換未対応で失敗した件数）で、既存の不変条件 `succeeded + conflicted + failed + cancelled = total` は変わらない。`UpscaleReport` を構造体リテラルで生成する既存コードとテストは `..Default::default()` か `unsupported: 0` を補う。

### 依存関係の変更

`src-tauri/Cargo.toml` に次を追加する。

```toml
# アップスケール重みの取得（GitHub Releases の任意 HTTPS URL）。hf-hub が既に
# 推移的に使っている ureq と同一版を直接依存へ昇格する（Cargo.lock の版は不変）。
ureq = { version = "2.12", default-features = false, features = ["tls"] }
```

- `hf-hub` の `ureq` / `rustls-tls` feature が既に `ureq 2.12.1` を解決しているため、新規クレートは増えない。実装時に `cargo tree -i ureq` と `Cargo.lock` の差分が空であることを確認する。
- `reqwest` は async かつ lock 内に 0.12 / 0.13 が混在するため採用しない。

## Correctness Properties

*A property is a characteristic or behavior that should hold true across all valid executions of a system-essentially, a formal statement about what the system should do. Properties serve as the bridge between human-readable specifications and machine-verifiable correctness guarantees.*

**性質の統合（Reflection）**

prework の PROPERTY 判定項目を次のとおり統合した。

- 1.4 / 1.5 / 1.6 / 1.11 は同じ検証関数 `validate_upscaler_catalog` の不変条件なので 1 つにまとめる（Property 1）。
- 1.9 / 1.10 は一意化の 1 性質（Property 2）。Property 1 の分割性（登録 ∪ 除外 = 入力）は Property 2 に含める。
- 2.3 / 3.1 / 3.2 / 3.3 / 3.4 / 3.5 は `upscaler_catalog_presence` の同一性質（Builtin は常に Present、Downloadable は存在かつ 1 バイト以上、Model_Dir 不在も包含）なので Property 3 にまとめる。
- 4.1 / 4.3 / 4.4 / 4.7 は `plan_downloads` の同一性質（Property 8）。
- 5.6 / 5.8 は「成功した DL の結果」で、新規と上書きを事前条件の違いとして 1 つにまとめる（Property 9）。
- 4.5 / 5.5 / 5.7 / 5.9 は「失敗・キャンセル時の原子性」で 1 つにまとめる（Property 10）。
- 4.2 / 4.5 / 4.8 の「DL 失敗時に変換しない・成功時は変換する」はジョブ全体の制御フローの性質で、Property 10（ファイル単位）とは対象が異なるため別にする（Property 12）。
- 7.2 は 2.1 の一覧完全性と同じ性質（Property 6）に含める。7.3 / 7.4 は Property 13 にまとめる。

### Property 1: カタログ検証の健全性

*For any* 候補列（空・空白のみの id / 表示名、範囲外の倍率、非 https の URL、パス区切りを含む保存名を含む）に対し、`validate_upscaler_catalog` が返す登録集合の全要素は、id と表示名が trim 後に非空、倍率が 1（`none` のみ）または 2 以上 4 以下の整数、Downloadable は https の URL と区切り文字を含まない非空の保存名を持ち、Builtin の倍率は 1 または公称値である。

**Validates: Requirements 1.4, 1.5, 1.6, 1.11**

### Property 2: 識別子の一意化と分割

*For any* 候補列に対し、`validate_upscaler_catalog` の登録集合内の id は互いに異なり、登録集合の件数と除外集合の件数の和は入力の件数に等しく、最初に現れた id は元のまま保たれる。

**Validates: Requirements 1.9, 1.10**

### Property 3: 取得状態の判定

*For any* 検証済みカタログと、各 Downloadable の重みファイルの状態（不在 / サイズ 0 / サイズ 1 以上 / ディレクトリ）および Model_Dir の有無の任意の組み合わせに対し、`upscaler_catalog_presence` はカタログと同じ順序・同じ件数で状態を返し、Builtin は常に Present、Downloadable は「通常ファイルかつサイズ 1 バイト以上」のときに限り Present となる。Model_Dir が存在しないとき、全 Downloadable は NotPresent となる。

**Validates: Requirements 2.3, 3.1, 3.2, 3.3, 3.4, 3.5**

### Property 4: IO エラーの分類

*For any* `std::io::ErrorKind` に対し、`classify_weight(Err(kind))` は `NotFound` のとき `NotPresent` かつ `check_error` なし、それ以外のとき `NotPresent` かつ `check_error` ありを返し、`Present` を返すことはない。

**Validates: Requirements 3.7**

### Property 5: 重み保存先の一意性

*For any* 検証済みカタログに対し、各 Downloadable の `upscaler_weight_path` は互いに異なり、すべて `resolve_model_dir(base_dir)` の配下にあり、Tagger の `variant_dir` の保存先とは一致しない。Builtin は保存先を持たない。

**Validates: Requirements 3.6**

### Property 6: 一覧の完全性と選択順

*For any* 取得状態の組み合わせとエンジン登録状況に対し、`list_upscalers` の `entries` はカタログの全件をカタログ順で含み、`selection_order` は全 id の順列で、表示名の自然順に従い、取得状態やエンジン登録状況が変わっても同じ並びになる。

**Validates: Requirements 2.1, 7.2**

### Property 7: 未取得でも選択は拒否されない

*For any* 取得状態の組み合わせと、カタログに存在する id を Main（および `rate > 0` の場合は Secondary）に指定した任意の有効なリクエストに対し、`preflight` は未取得や変換エンジン未登録を理由に拒否しない。カタログに存在しない id は拒否される。

**Validates: Requirements 2.4**

### Property 8: ダウンロード計画

*For any* カタログ、取得状態、Main / Secondary の指定と `secondary_rate` に対し、`plan_downloads` は Main、Secondary の順に並べ、Builtin、Present、重複した id、`rate == 0` の Secondary を含まず、NotPresent の Downloadable は漏れなく含む。

**Validates: Requirements 4.1, 4.3, 4.4, 4.7**

### Property 9: ダウンロード成功の結果（新規・上書き）

*For any* 1 バイト以上のバイト列、任意のチャンク分割、および重みが事前に不在または別内容で存在する任意の事前状態に対し、`download_upscaler_weight` が成功すると、保存先ファイルの内容は取得したバイト列と一致し、取得状態は Present となり、一時ファイルは残らない。

**Validates: Requirements 5.6, 5.8**

### Property 10: ダウンロード失敗・キャンセルの原子性

*For any* 取得データ、任意の失敗地点（チャンク k 個目で `Other` / `Timeout` / キャンセル）、および重みが事前に不在または既存の任意の事前状態に対し、`download_upscaler_weight` が失敗または中止されたとき、一時ファイルは残らず、事前に不在なら保存先は存在せず、事前に存在したなら内容は事前と完全に同一で Present のままである。

**Validates: Requirements 4.5, 5.5, 5.7, 5.9**

### Property 11: 進捗の範囲

*For any* チャンク列と総量（既知 / 不明）に対し、`download_upscaler_weight` が通知する進捗の `percent` は常に 0 以上 100 以下で、1 回の試行内では単調非減少、成功時の最終通知は 100 となる。総量が不明なときは `percent` は `None` となる。

**Validates: Requirements 5.4**

### Property 12: ダウンロード失敗は変換を阻止する

*For any* Main / Secondary の組み合わせと、DL 列のうち任意の位置での失敗またはキャンセルに対し、`run_upscale_job` は `run_upscale` を呼ばず、Output_Folder にファイルを作らず、失敗した DL の後続を取得せず、そのエラーを完了通知する。全 DL が成功したときは `run_upscale` をちょうど 1 回呼ぶ。

**Validates: Requirements 4.2, 4.5, 4.8**

### Property 13: 変換未対応の個別失敗と継続

*For any* 画像の集合（既存 Output_File による衝突を含む）に対し、Main（または必要な Secondary）が `UpscalerRegistry` で解決できないとき、`run_upscale` は衝突以外の全画像を変換せず `Failed`（変換未対応）として記録し、Output_File を作らず、入力画像を変更せず、全画像を処理し終え、`succeeded + conflicted + failed + cancelled == total` かつ `unsupported == failed` を満たす。

**Validates: Requirements 7.3, 7.4**

## Error Handling

| 事象 | 検出箇所 | `AppErrorKind` | 状態の扱い |
|------|----------|----------------|------------|
| カタログに無い id（`spawn_upscaler_download` / `preflight`） | コマンド / `preflight` | `NotFound`（DL）/ `ModelLoad`（preflight、従来互換） | 副作用なし |
| Builtin に対する DL 要求 | `spawn_upscaler_download` | `InvalidInput` | 副作用なし |
| カタログが空 | `preflight` | `ModelLoad` | 副作用なし。UI は選択肢を出さない |
| Model_Dir 作成失敗（権限不足・容量不足） | `ensure_model_dir` | `AccessDenied` / `Io` | DL を開始しない（同期エラー） |
| 同一 id の DL が進行中 | `ActiveDownloads::try_acquire` | `InvalidInput` | 既存 DL に影響しない。明示 DL は同期エラー、遅延 DL は Upscale_Operation をエラー完了 |
| 接続不可・HTTP 異常・中断 | `UreqWeightFetcher` | `Download` | 3 回まで最初からやり直し。最終失敗で一時ファイル削除、既存重みは保持 |
| 読み取り無通信タイムアウト（30 秒） | `UreqWeightFetcher` | `Download` | 同上 |
| 保存先ディスク容量不足 | 一時ファイル書き込み | `Io` | 一時ファイル削除、新規作成ディレクトリが空なら削除 |
| `Content-Length` と書き込みバイト数の不一致、0 バイト | `download_upscaler_weight` | `Download` | 一時ファイル削除（確定名へは rename しない） |
| rename 失敗（保存先が他プロセスに開かれている等） | `download_upscaler_weight` | `Io` / `AccessDenied` | 一時ファイル削除、既存重みは保持 |
| キャンセル | チャンクループ / 試行間 | `Cancelled` | 再試行しない。一時ファイル削除、既存重みは保持 |
| 取得状態の判定時の IO エラー | `classify_weight` | （エラーにしない） | NotPresent + `check_error`。UI が「判定不能」を併記 |
| DL 成功後に重みが Present と判定できない | DL フェーズ末尾 | `ModelLoad` | `run_upscale` を呼ばない |
| 変換エンジン未登録 | `run_upscale` | （画像単位の `Failed`、理由は「変換未対応」） | 他画像は継続、`unsupported` に加算 |
| 遅延 DL 中のキャンセル | DL フェーズ | `Cancelled` を `upscale://complete` で通知 | 変換せず、Output_File なし |

- DL 失敗の通知は 2 系統になる: `upscaler://download-progress`（`status = failed` + `error`）と、遅延 DL の場合は `upscale://complete`（エラー）。UI は前者を行内の状態表示、後者を実行結果表示に使う。
- 遅延 DL で先行した Main が成功し Secondary が失敗した場合、Main の重みは Present として残る。これは正当な取得結果であり、「失敗した DL について Model_Dir を変更しない」（要件 4.5）に反しない。

## Testing Strategy

### PBT の適用範囲

対象機能は、カタログ検証・取得状態判定・ダウンロード計画・取得処理の原子性・変換未対応の集計という、入力空間が広い純粋ロジックと、モック可能なトランスポートの背後にあるファイル操作を含むため、PBT を適用する。一方、次は PBT を使わず別手法で検証する。

- UI（サブタブ・option ラベル・進捗表示）: Playwright による例示テスト（`tests/gui`）。
- 実ネットワーク取得（`UreqWeightFetcher`）: 単体テストしない。ローカルの `std::net::TcpListener` 上の簡易 HTTP サーバに対する統合テストを 1〜2 例（200 + `Content-Length`、302 リダイレクト）。GitHub への実接続はテストに含めない。
- 固定カタログの内容（Builtin 3 件・Downloadable 7 件・順序・https）: 例示の単体テスト。

### プロパティテスト

- ライブラリ: `proptest`（既存の dev-dependency）。自前実装はしない。
- 各プロパティは 1 つの `proptest!` で実装し、反復回数は最低 100（`ProptestConfig::with_cases(100)` 以上）。
- 各テストにタグコメントを付ける: `Feature: upscaler-model-management, Property N: <タイトル>`。
- 配置は既存の慣習に合わせ `src-tauri/tests/pbt_upscaler_*.rs` とする。ファイルシステムを使うものは `tempfile`。
- モック: `MockWeightFetcher`（チャンク列・総量・失敗地点・キャンセル地点を設定できる）を `upscaler_download` の `#[cfg(test)] pub(crate)` で提供し、アダプタのテストからも使えるようにする。

| Property | テストファイル | 主なジェネレータ |
|----------|----------------|------------------|
| 1, 2 | `pbt_upscaler_catalog.rs` | 空文字・空白・重複 id・範囲外倍率・不正 URL を含む候補列 |
| 3, 4, 5 | `pbt_upscaler_presence.rs` | tempdir 上の重みファイル状態（不在 / 0 / N バイト / ディレクトリ）、`ErrorKind` 全種 |
| 6, 7 | `pbt_upscaler_listing.rs` | 取得状態・エンジン登録の組み合わせ、表示名（数字混在） |
| 8 | `pbt_upscaler_plan.rs` | カタログ、取得状態、Main / Secondary / rate |
| 9, 10, 11 | `pbt_upscaler_download.rs` | バイト列、チャンク分割、失敗 / キャンセル地点、事前状態 |
| 12 | `pbt_upscaler_job_flow.rs` | Main / Secondary の組み合わせ、失敗位置（`run_upscale` はモックで呼び出し回数を記録） |
| 13 | `pbt_upscale_unsupported.rs` | 画像の集合（衝突あり）、`EmptyUpscalerRegistry` |

### 単体テスト（例示・境界）

- 固定カタログ: id の完全な並び、Builtin が先頭、Downloadable 7 件の表示名と倍率、全 URL が https。
- `classify_weight` の具体例（1 バイト、0 バイト、ディレクトリ）。
- `download_upscaler_weight` の 3 回再試行、`Content-Length` 不一致、Cancelled は再試行しない。
- `ActiveDownloads` の排他と Drop による解放。
- `preflight`: 空カタログ、未知 id、NotPresent の受理。
- `UpscalerListing` / `UpscalerEntry` のシリアライズに取得元 URL が含まれない（要件 7.5）。
- `UpscaleReport` の `unsupported` が旧 JSON（フィールドなし）でも 0 として読める。

### 既存テストへの影響（同期ルール）

- `preflight` のシグネチャ変更により、`pbt_preflight_collision.rs` / `pbt_preflight_no_side_effect.rs` / `pbt_preflight_targets.rs` と `adapters.rs` 内の `run_upscale_job` テストを新シグネチャへ更新する（カタログを渡す形）。
- `run_upscale` の `fail_all` 廃止により、`pbt_run_upscale_outcomes.rs` の「Upscaler 解決不能」系ケースを Property 13 の挙動（衝突は `Conflicted`、他は `Failed` + `unsupported`）へ更新する。
- `list_upscalers_core` のテストを `UpscalerListing` 前提へ更新する。
- `UpscaleReport` を構造体リテラルで生成する箇所を更新する。
- `smoke_app.rs` に `spawn_upscaler_download` のハンドラ登録確認を追加する。

### GUI テスト（Playwright）

- モデル管理タブを開くと Tagger サブタブが選択済みで、Upscaler サブタブは非選択。
- サブタブを任意の順序で切り替えても `aria-selected="true"` はちょうど 1 つ。
- Upscaler サブタブにカタログ全件が定義順で並び、Builtin に DL ボタンがなく、Downloadable に DL ボタンがある。
- DL 中にサブタブを切り替えて戻ると進捗表示が残っている（Tauri の `invoke` / `listen` をスタブ化）。
- アップスケールパネルの Main select に未取得の Downloadable が `disabled` でなく並び、「（未取得）」が付く。

### 実装順の指針（tasks への入力）

1. 型とカタログ（`models.rs`、`upscaler_catalog.rs`）と Property 1〜6。
2. `upscaler_download.rs`（トレイト・モック・`download_upscaler_weight`・`ActiveDownloads`）と Property 9〜11、`UreqWeightFetcher`。
3. `preflight` / `run_upscale` の変更、`plan_downloads`、`run_upscale_job` の DL フェーズ、`list_upscalers` / `spawn_upscaler_download`、`app.rs` の配線と Property 7, 8, 12, 13。
4. フロントエンド（サブタブ、Upscaler 一覧、select、進捗表示、Report の `unsupported`）と Playwright。
5. URL の到達性確認、folder-upscaling 6.11 への「本 spec で置換」追記、マージ前整理。
