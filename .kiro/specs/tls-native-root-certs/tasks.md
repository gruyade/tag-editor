# Implementation Plan

## Overview

OS 証明書ストアのルートを信頼するため ureq に `native-certs` を追加する。探索 → 保全確認 → 修正 → 検証の順で進める。

## Tasks

- [x] 1. Write bug condition exploration test
  - **Property 1: Bug Condition** - OS ストアのルート未信頼
  - **CRITICAL**: 未修正コードで失敗することでバグの存在を確認する
  - **DO NOT attempt to fix the test or the code when it fails**
  - `cargo tree -e features -i ureq`（または `cargo metadata`）で、現行構成のルート証明書ソースが webpki-roots のみ（`native-certs` 未有効）であることを確認
  - `#[ignore]` 付きの実接続テストで `UreqWeightFetcher` から `https://github.com` へ接続し、`UnknownIssuer` を再現（CI では実行しない）
  - 実行: `cargo test -- --ignored <name>`（src-tauri 配下）
  - **EXPECTED OUTCOME**: 失敗（TLS 検査環境）
  - 反例を記録（例: `UnknownIssuer`, 発行者 `Norton Web/Mail Shield Root`）
  - _Requirements: 1.1, 1.2_

- [x] 2. Write preservation property tests (BEFORE implementing fix)
  - **Property 2: Preservation** - 既存の取得挙動
  - **IMPORTANT**: Follow observation-first methodology
  - 未修正コードで `upscaler_download` の既存テスト（https 拒否、リダイレクト、タイムアウト、キャンセル、再試行、原子的配置）が通ることを観察
  - 新規 PBT は追加せず、既存テスト群を保全の根拠とする
  - **EXPECTED OUTCOME**: 既存テストが通過
  - _Requirements: 3.1, 3.2, 3.3, 3.4_

- [x] 3. Fix for 検査用ルート証明書の UnknownIssuer

  - [x] 3.1 Implement the fix
    - ureq 2.12.1 / hf-hub 0.4 のソースを `cargo metadata` の manifest_path から確認（`native-certs` 有効時にネイティブ証明書が使われること、hf-hub が独自 TLS 設定を渡していないこと）
    - `src-tauri/Cargo.toml` の ureq に `native-certs` を追加し、理由（社内プロキシ・ウイルス対策の TLS 検査で OS ストアのルートが必要）をコメントで記載
    - 効かない場合は rustls-native-certs（ピン留め版）で `ClientConfig` を構築し `AgentBuilder` へ明示的に渡す
    - _Bug_Condition: isBugCondition(input) where chainValidates(cert, OS_STORE_ROOTS) AND NOT chainValidates(cert, WEBPKI_ROOTS)_
    - _Expected_Behavior: OS ストアのルートを信頼して TLS 接続を確立_
    - _Preservation: https 限定・リダイレクト・タイムアウト・キャンセル・再試行・原子的配置・不正証明書の拒否は不変_
    - _Requirements: 2.1, 2.2, 3.1, 3.2, 3.3, 3.4_

  - [x] 3.2 Verify bug condition exploration test now passes
    - **Property 1: Expected Behavior** - OS ストアのルートを信頼
    - **IMPORTANT**: タスク 1 と同じテストを再実行する（新規テストは書かない）
    - 追加: `#[ignore]` 付き実接続テスト（`UreqWeightFetcher` で `https://github.com` への接続確立/HEAD 相当、hf-hub 経路が同じ設定を使うことの確認）
    - `cargo test -- --ignored <name>` がローカルで通ること
    - **EXPECTED OUTCOME**: 成功
    - _Requirements: 2.1, 2.2_

  - [x] 3.3 Verify preservation tests still pass
    - **Property 2: Preservation** - 既存の取得挙動
    - **IMPORTANT**: タスク 2 と同じテストを再実行する
    - **EXPECTED OUTCOME**: 通過（リグレッションなし）
    - _Requirements: 3.1, 3.2, 3.3, 3.4_

- [x] 4. Checkpoint - Ensure all tests pass
  - `cargo fmt --check`
  - `cargo clippy --lib -- -D warnings`
  - `cargo test --workspace --release`
  - Playwright（tests/gui）全通過
  - 疑問があればユーザーに確認

## Notes

- 探索テスト（タスク 1）と保全確認（タスク 2）は修正前に実施する。
- ネットワーク依存テストは `#[ignore]` とし CI では実行しない。
- 探索テストは TLS 検査環境のローカルでのみ失敗を再現できる。

## Task Dependency Graph

```json
{
  "waves": [
    { "id": 0, "tasks": ["1", "2"] },
    { "id": 1, "tasks": ["3.1"] },
    { "id": 2, "tasks": ["3.2", "3.3"] },
    { "id": 3, "tasks": ["4"] }
  ]
}
```
