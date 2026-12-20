# Shiori の開発

Windows 向けの録画・コマ送りアプリ。作業前に、手元に `docs/CODEX.md` があれば読む。

## 変更する場所

- Tauri の本体は `tauri/src-tauri/src/`、フロントエンドとの橋渡しは `tauri/src/`。画面と共有型は `app/src/renderer/` と `app/src/shared/` にある。旧 Electron 版の `app/src/main/` だけを直しても Tauri には反映されない。
- ブラウザ拡張は `extension/`。通信項目を変更したら送信、各中継点、受信まで値が届くことをテストする。
- UI 文言は `app/src/shared/i18n/` の日本語と英語を一緒に更新する。PowerShell では日本語のファイルを `Get-Content -Encoding UTF8` で読む。

## 作業の仕上げ

- コマ送りの精度を優先する。撮り逃しや推定箇所は画面で分かるようにし、確認できたコマは使える状態で残す。
- 不具合には再現テストを追加する。変更箇所に応じてリポジトリ直下から以下を実行し、実機でしか確認できない点は区別して報告する。
  - 画面・共有処理・拡張・Electron は `npm --prefix app run verify`。
  - Tauri は `npm --prefix tauri run verify`。ビルド、Rust テスト、比較用バイナリの作成、互換性テストを含む。
- コミットメッセージは日本語で、利用者や開発者が何に困っていたかを先に書く。
- バージョン変更、リリースノート更新、タグ作成、配信は明示的なリリース指示があるときだけ行う。
