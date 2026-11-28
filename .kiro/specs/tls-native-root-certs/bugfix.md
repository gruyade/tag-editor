# Bugfix Requirements Document

## Introduction

TLS 検査（ウイルス対策・社内プロキシによる再署名）下の環境で、アップスケーラー重みの明示ダウンロードが `invalid peer certificate: UnknownIssuer` で失敗する。ureq / hf-hub が webpki-roots のみを信頼し、OS 証明書ストアに登録された検査用ルート（例: `CN=Norton Web/Mail Shield Root`）を読まないことが原因。Tagger モデルのダウンロード（hf-hub 経由）も同じ経路で失敗し得る。

## Bug Analysis

### Current Behavior (Defect)

1.1 WHEN OS 証明書ストアにのみ登録されたルートで再署名された HTTPS サイト（github.com / release-assets.githubusercontent.com / objects.githubusercontent.com）へアップスケーラー重みを取得する THEN the system は `tls connection init failed: invalid peer certificate: UnknownIssuer` で失敗する

1.2 WHEN OS 証明書ストアにのみ登録されたルートで再署名された huggingface.co から hf-hub 経由で Tagger モデルを取得する THEN the system は同様に証明書検証エラーで失敗し得る

### Expected Behavior (Correct)

2.1 WHEN OS 証明書ストアにのみ登録されたルートで再署名された HTTPS サイトへアップスケーラー重みを取得する THEN the system SHALL OS 証明書ストアのルートを信頼して TLS 接続を確立し取得を継続する

2.2 WHEN OS 証明書ストアにのみ登録されたルートで再署名された huggingface.co から hf-hub 経由で Tagger モデルを取得する THEN the system SHALL OS 証明書ストアのルートを信頼して TLS 接続を確立する

### Unchanged Behavior (Regression Prevention)

3.1 WHEN 公開 CA で署名された HTTPS サイトへ接続する THEN the system SHALL CONTINUE TO 接続に成功する

3.2 WHEN URL が https 以外である THEN the system SHALL CONTINUE TO 取得を拒否する

3.3 WHEN リダイレクト・タイムアウト・キャンセル・再試行・原子的配置が関与する取得を行う THEN the system SHALL CONTINUE TO 従来どおり動作する

3.4 WHEN 信頼されないルートで署名された証明書（OS ストアにも無い）を提示される THEN the system SHALL CONTINUE TO 接続を拒否する
