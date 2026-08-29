# TODO

- [ ] 20260829-001 Issue #1: 読み取り専用 CSP 文書 MCP の実装
  - 公開用の作業記録。ローカルのセッションID・セッションパス・利用者環境の絶対パスは記録しない。

  - [x] AI : TypeScript MCP、Rust CLI、契約・安全性テスト、導入文書、セキュリティ方針を実装・検証する。
    - [実装計画](implementation-plan/issue-1-read-only-csp-document-mcp.md)
    - [Human Test 手順](test-manual/issue-1-read-only-csp-document-mcp.md)
  - [x] AI : 二次レビューの 8 件（CLI境界、ページング、契約、証跡、導入手順）を最小修正・再検証する。
  - [x] AI : 最終二次レビューの 3 件（cache capability、canvas列挙、request契約）を最小修正・再検証する。
  - [ ] Human : Review & Humen Test
    - Git 管理外のローカル `.clip` を指定し、原本が不変であることを確認する。
    - ./docs/test-manual/issue-1-read-only-csp-document-mcp.md
