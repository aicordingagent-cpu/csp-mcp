# Issue #1 実装計画

## 目的

CLIP STUDIO PAINT の `.clip` 文書を、ネットワーク・GUI・原本への書込みを行わずに調査する stdio MCP サーバーを構築する。Phase 1 は文書検査、レイヤー一覧、保存済みキャンバスプレビューの取得だけを提供する。

## 実装範囲

1. `packages/mcp-server` に公式 TypeScript MCP SDK を使う stdio サーバーを置く。
2. `crates/csp-document-cli` に JSON stdin / JSON stdout 1件の Rust CLI を置く。
3. 管理 fork `aicordingagent-cpu/clipfile-rs` を immutable revision `bd88467fa80e63ad48c6c713fbfb5a8a116d798a` に固定し、`default-features = false` と `sqlite` のみを有効化する。`write` feature は有効化しない。
4. `contracts/` に CLI の schema v1.0 と相互運用 fixture を置き、Rust と TypeScript の両方で検証する。
5. canonical path、許可ルート、symlink escape、拡張子、magic、サイズ、path/cursor 長、タイムアウト、出力上限を二重に検証する。レイヤー一覧は反復走査・深さ/走査数上限・早期ページ収集にする。
6. サムネイルは保存済み `CanvasPreview` のみを content-addressed cache に抽出し、原本の隣接先には書き出さない。

## 変更予定

- ルートの npm workspace、Cargo workspace、lockfile、ignore 規則を追加する。
- MCP tool `csp_inspect_document`、`csp_list_layers`、`csp_get_thumbnail` を追加する。
- layer item に ID、親 ID、depth、検証済みツリー順の drawing order、種別、visible、opacity、blend mode、folder、children count を含める。
- 失敗時は Rust stdout に schema v1.0 の構造化エラーを 1 件だけ出力し、非 0 で終了する。
- README、セキュリティ方針、fork/upstream 方針、テストデータ証跡、Human Test 手順を追加する。

## 検証

- `npm test` で TypeScript の契約・プロトコル・設定テストを実行する。
- `cargo test --workspace` で Rust の JSON 契約、境界、read-only、parser error のテストを実行する。
- Human Test rehearsal script で成果物、テスト、worktree 差分監視を確認する。

## 非目標

- 新規画像合成、レンダリング、CSP GUI 操作、ネットワーク API、原本・レイヤーへの書込み、実 `.clip` の Git 管理は対象外とする。
