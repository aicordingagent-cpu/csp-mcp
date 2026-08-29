# Issue #1 実装ウォークスルー

## 完了内容

- 公式 TypeScript MCP SDK の stdio サーバーに 3 つの read-only tool を実装した。
- Rust JSON CLI に parser adapter、入力境界、構造化 error、cursor pagination、保存済み preview cache を実装した。
- managed fork を immutable SHA に固定し、`write` feature を無効化した。
- TypeScript/Rust の JSON 契約テスト、入力・出力安全性テスト、Human Test rehearsal を追加した。

## 確認方法

1. `npm test` と `npm run typecheck` を実行する。
2. `cargo test --workspace` を実行する。
3. 非技術者向けの実文書確認は [Human Test 手順](../test-manual/issue-1-read-only-csp-document-mcp.md) に従う。

## 未解決事項

実 `.clip` を Git に置かない方針のため、実データに対する parser の成功確認は Human Test でのみ行う。保存済み preview がない文書は正常に `available: false` を返す。
