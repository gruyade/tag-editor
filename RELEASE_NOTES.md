# TagEditor v0.3.0

## 変更点

### 新機能

- ONNX Runtime（DirectML）による GPU 推論。使用デバイスを結果に表示し、利用できない場合は CPU へフォールバック
- フォルダ一括アップスケール。ONNX アップスケーラーのカタログ管理・ダウンロード（SHA-256 検証）・タイル推論に対応
- フォルダ単位の推論設定（`.tag_editor_inference.json`）の保存・読込
- タグ整形。推論時に適用するチェックボックスと、推論後に整形だけを実行するボタンを追加。`_` を半角スペースへ、未エスケープの `(` `)` を `\(` `\)` へ変換（冪等。`^_^` などの顔文字タグは `_` を維持、信頼度付きトークンは変更しない）

### ビルド・配布

- Windows 向けに DirectML 同梱 zip（`tag-editor-windows-x86_64-directml.zip`）を生成して添付。取得物は SHA-256 で検証
- `ort` を `=2.0.0-rc.13` に固定、`sha2`・`ureq`（OS 証明書ストア対応）を依存に追加

### ドキュメント

- ONNX GPU 推論・アップスケーラー関連のスペックを追加
- リリースタグ作成と push の順序、DirectML 同梱 zip の生成手順をステアリングに追記

### その他

- `cargo fmt` を適用

## ダウンロード

GitHub Release から実行ファイルをダウンロードしてください。

- Windows（GPU 推論の推奨）: `tag-editor-windows-x86_64-directml.zip`（展開して `tag-editor.exe` を実行。DirectML 対応の ONNX Runtime を同梱）
- Windows（素の exe）: `tag-editor-windows-x86_64.exe`（ONNX Runtime は別途用意）
- Linux: `tag-editor-linux-x86_64`
