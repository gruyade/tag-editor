# TLS ネイティブルート証明書 Bugfix Design

## Overview

`ureq`（`default-features = false, features = ["tls"]`）と `hf-hub`（`ureq`, `rustls-tls`）は rustls + webpki-roots のみを使い、OS 証明書ストアを読まない。TLS 検査環境では検査用ルートが信頼されず `UnknownIssuer` となる。方針は `ureq` に `native-certs` フィーチャを追加し OS ストアのルートを信頼すること。Cargo のフィーチャ統合で hf-hub 内の ureq にも効く想定だが、ソースで検証し、効かなければ rustls `ClientConfig`（rustls-native-certs でロード）を `AgentBuilder` に明示的に渡す。

## Glossary

- **Bug_Condition (C)**: サーバ証明書のチェーンが OS ストアのルートでのみ検証可能な HTTPS 接続
- **Property (P)**: OS ストアのルートを信頼して TLS 接続が確立する
- **Preservation**: 公開 CA 接続、https 限定、リダイレクト・タイムアウト・キャンセル・再試行・原子的配置、不正証明書の拒否
- **UreqWeightFetcher**: `src-tauri/src/services/upscaler_download.rs` の実トランスポート（`ureq::AgentBuilder`）
- **HfHubDownloader**: model_service の Tagger 取得実装（hf-hub 経由）
- **native-certs**: ureq 2.12.1 のフィーチャ。OS 証明書ストアのルートを rustls に読み込む

## Bug Details

### Bug Condition

ルート証明書ソースが webpki-roots のみのため、OS ストア固有のルートで署名された証明書が `UnknownIssuer` となる。

**Formal Specification:**
```
FUNCTION isBugCondition(input)
  INPUT: input of type TlsConnection
  OUTPUT: boolean

  RETURN input.scheme = "https"
         AND chainValidates(input.cert, OS_STORE_ROOTS)
         AND NOT chainValidates(input.cert, WEBPKI_ROOTS)
END FUNCTION
```

### Examples

- `https://github.com/xinntao/Real-ESRGAN/releases/download/v0.2.2.4/RealESRGAN_x4plus_anime_6B.pth`（発行者 `Norton Web/Mail Shield Root`）: 期待は取得成功、実際は `UnknownIssuer`
- `huggingface.co` からの Tagger モデル取得: 同様に失敗し得る
- 公開 CA 署名の接続: 変更前後とも成功（保全）
- OS ストアにも無いルートの証明書: 変更前後とも拒否（保全）

## Expected Behavior

### Preservation Requirements

**Unchanged Behaviors:**
- 公開 CA 署名サイトへの接続成功
- https 以外の URL 拒否
- リダイレクト追従、タイムアウト、キャンセル、再試行、原子的配置
- 不正証明書の拒否

**Scope:**
`isBugCondition` が偽の接続（公開 CA 署名、または未信頼ルート）の結果は不変。

## Hypothesized Root Cause

1. **webpki-roots のみ**: ureq の `tls` フィーチャは webpki-roots を使用。`native-certs` 未指定で OS ストアを読まない（確認済み）
2. **hf-hub 経路**: hf-hub 内の ureq もフィーチャ統合で `native-certs` が有効になる想定。ただし hf-hub が独自の TLS 設定（`ClientConfig`）を渡していれば効かない（要ソース確認）
3. **ureq 2.12.1 の挙動**: `native-certs` 有効時に webpki-roots ではなくネイティブ証明書へ切り替わるか、併用かをソース（`rtls.rs`）で確認する

## Correctness Properties

Property 1: Bug Condition - OS ストアのルートを信頼する

_For any_ HTTPS 接続で bug condition が成立する（isBugCondition が真）とき、修正後の `UreqWeightFetcher` および hf-hub 経路 SHALL OS 証明書ストアのルートを信頼して TLS 接続を確立する。

**Validates: Requirements 2.1, 2.2**

Property 2: Preservation - 既存の取得挙動

_For any_ bug condition が成立しない入力（公開 CA 署名、https 以外の URL、未信頼ルート、リダイレクト・タイムアウト・キャンセル・再試行・原子的配置）について、修正後の関数 SHALL 元の関数と同じ結果を返し、既存挙動を保つ。

**Validates: Requirements 3.1, 3.2, 3.3, 3.4**

## Fix Implementation

### Changes Required

**File**: `src-tauri/Cargo.toml`

**Specific Changes**:
1. **フィーチャ追加**: `ureq = { version = "2.12", default-features = false, features = ["tls", "native-certs"] }`
2. **理由コメント**: 社内プロキシ・ウイルス対策の TLS 検査で OS ストアのルートが必要な旨を記載
3. **統合の検証**: `cargo metadata` の manifest_path から ureq 2.12.1 / hf-hub 0.4 のソースを読み、`native-certs` の挙動と hf-hub の独自 TLS 設定の有無を確認
4. **フォールバック**: 効かない場合は `rustls-native-certs`（ピン留め版）で `ClientConfig` を構築し `AgentBuilder::tls_config` へ渡す。hf-hub 側は設定可能な API に応じて対応
5. **Cargo.lock**: 追加依存（rustls-native-certs 等）の更新を確認

## Testing Strategy

### Validation Approach

まず未修正コードで原因を確認し、修正後に実接続と既存テストで検証する。ネットワーク依存テストは `#[ignore]` とし CI では実行しない。

### Exploratory Bug Condition Checking

**Goal**: 修正前のルート証明書ソースが webpki-roots のみであることを示す。

**Test Plan**: `cargo tree -e features -i ureq` / `cargo metadata` でフィーチャを確認する手順、および `#[ignore]` 付き実接続テストを未修正コードで実行する。

**Test Cases**:
1. **ルートソース確認**: `native-certs` 未有効であることを確認（未修正で該当）
2. **実接続（アップスケーラー）**: `https://github.com` への接続（TLS 検査環境で失敗）
3. **hf-hub 経路確認**: ureq のフィーチャ統合結果の確認

**Expected Counterexamples**:
- `UnknownIssuer`。原因は webpki-roots のみ、または hf-hub 独自設定

### Fix Checking

**Pseudocode:**
```
FOR ALL input WHERE isBugCondition(input) DO
  result := connect_fixed(input)
  ASSERT result.tlsEstablished
END FOR
```

### Preservation Checking

**Pseudocode:**
```
FOR ALL input WHERE NOT isBugCondition(input) DO
  ASSERT connect_original(input) = connect_fixed(input)
END FOR
```

**Testing Approach**: 既存のローカル HTTP サーバ統合テスト群（https 拒否、リダイレクト、タイムアウト等）の通過で保全を確認する。

**Test Cases**:
1. **既存 UreqWeightFetcher テスト**: 修正前後で全通過
2. **https 限定**: `ureq_rejects_http_url` が通過
3. **公開 CA 接続**: 実接続テストが成功

### Unit Tests

- 既存の `upscaler_download` テスト群の通過確認
- `#[ignore]` 付き: `UreqWeightFetcher` による `https://github.com` への接続確立

### Property-Based Tests

- 本修正はビルド設定中心のため新規 PBT は追加しない。既存テストを保全の根拠とする

### Integration Tests

- `#[ignore]` 付き: hf-hub 経路が同じルート設定を使うことの確認
- `cargo test -- --ignored <name>` をローカルで実行
- Playwright（tests/gui）全通過
