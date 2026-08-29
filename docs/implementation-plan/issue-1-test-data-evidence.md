# Issue #1 実データなしのテスト証跡

## Git 管理するテストデータ

この Issue で Git 管理する fixture は JSON contract のみである。fixture の layer ID、canvas ID、名前、cache key は synthetic 値であり、実 `.clip`、画像、CSP 内部パス、作品名、利用者パス、資格情報、実データ由来ハッシュを含まない。available thumbnail の `data_base64` は完全な画像ではない PNG signature mock と、その生成hashだけである。

Rust テストは一時ディレクトリ内に最小の synthetic byte 列を生成し、次を確認する。

- schema version `1.0` の request/response 互換性
- stdout JSON 1件・stderr error code・非 0 failure
- canonical path、symlink escape、拡張子、magic、サイズ、timeout、出力上限
- visible/folder の bit 0 判定、cursor pagination
- cache が原本隣接へ出力されず、原本 byte が変わらないこと
- incomplete container で parser 成功を偽装しないこと

TypeScript テストは共有 JSON fixture、設定値、stdout JSON 1件の検証を行う。

## Git 管理しない証跡

Human Test rehearsal の stdout/stderr/commands/summary は `docs/evidence/` に出力し、`.gitignore` で除外する。実在の利用者文書を使う Human Test では、Git 管理外のローカル `.clip` を利用者が指定する。生成された証跡を AI が手編集することはしない。

実行結果の詳細と人間の確認手順は [Human Test 手順](../test-manual/issue-1-read-only-csp-document-mcp.md) に分離する。
