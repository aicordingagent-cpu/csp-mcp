# csp-mcp

CLIP STUDIO PAINT の `.clip` 文書を調査する、汎用・read-only の stdio MCP サーバーです。ネットワーク、GUI 操作、原本への書込みツールは提供しません。

Phase 1 の tool は次の 3 つです。

- `csp_inspect_document(path)` — コンテナの厳密検証結果を返します。
- `csp_list_layers(path, cursor?, limit?)` — 検証済みレイヤーツリーをページ単位で返します。
- `csp_get_thumbnail(path)` — 新規レンダリングではなく、文書に保存済みの `CanvasPreview` だけを返します。

## 導入

検証済み runtime は Node.js `25.9.0` / npm `11.12.1`、Rust `1.89.0` です。Node.js は `>=22.15.0 <26`、Rust は `>=1.85` を要求します。npm の固定バージョンは root の `packageManager` と `package-lock.json` に記録されています。

```bash
npm ci --ignore-scripts
npm run build
cargo build --release -p csp-document-cli
```

MCP サーバーはビルド後の Node entrypoint を `node` で起動し、Rust CLI は `CSP_DOCUMENT_CLI` に絶対パスで指定します。下記の `<INSTALL_ROOT>` は、このリポジトリを置いた実在の絶対パスへ必ず置き換えてください。placeholder のままでは起動しません。

必須環境変数は次のとおりです。値は利用者環境の値へ置き換え、実在するローカルパスを設定例や Git に記録しないでください。

| 変数 | 意味 |
| --- | --- |
| `CSP_DOCUMENT_ALLOWED_ROOTS` | 読取りを許可する絶対パスの root。複数ある場合は OS の path delimiter で区切る。 |
| `CSP_DOCUMENT_CACHE_DIR` | 文書ディレクトリの外に置く、保存済みサムネイル用 content-addressed cache。macOS の先頭 `/tmp`・`/var` は固定 system alias としてのみ受理する。 |
| `CSP_DOCUMENT_CLI` | 任意。Rust CLI の実行可能名。既定は `csp-document-cli`。 |
| `CSP_DOCUMENT_TIMEOUT_MS` | 任意。10〜60000 ミリ秒。既定は 10000。 |
| `CSP_DOCUMENT_MAX_FILE_BYTES` | 任意。許容する原本サイズ。既定は 512 MiB。 |
| `CSP_DOCUMENT_MAX_OUTPUT_BYTES` | 任意。CLI/MCP 出力上限。既定は 8 MiB。 |

## stdio 設定例

以下は実在のローカル絶対パスを含まない雛形です。`<INSTALL_ROOT>`、`<ALLOWED_ROOT>`、`<CACHE_DIRECTORY>` は利用者の値へ置き換えます。`<INSTALL_ROOT>` 配下の Node entrypoint と Rust CLI は絶対パスで指定するため、PATH に package bin を追加する必要はありません。cache は原本ディレクトリ内に設定できません。

Codex の設定例:

```toml
[mcp_servers.csp-document]
command = "node"
args = ["<INSTALL_ROOT>/packages/mcp-server/dist/index.js"]

[mcp_servers.csp-document.env]
CSP_DOCUMENT_ALLOWED_ROOTS = "<ALLOWED_ROOT>"
CSP_DOCUMENT_CACHE_DIR = "<CACHE_DIRECTORY>"
CSP_DOCUMENT_CLI = "<INSTALL_ROOT>/target/release/csp-document-cli"
```

Claude Code の設定例:

```json
{
  "mcpServers": {
    "csp-document": {
      "command": "node",
      "args": ["<INSTALL_ROOT>/packages/mcp-server/dist/index.js"],
      "env": {
        "CSP_DOCUMENT_ALLOWED_ROOTS": "<ALLOWED_ROOT>",
        "CSP_DOCUMENT_CACHE_DIR": "<CACHE_DIRECTORY>",
        "CSP_DOCUMENT_CLI": "<INSTALL_ROOT>/target/release/csp-document-cli"
      }
    }
  }
}
```

## 安全性と制約

- Rust CLI は stdin から JSON request を 1 件だけ受け、stdout へ schema version `1.0` の JSON response を 1 件だけ返します。失敗時も構造化 error を stdout に出して非 0 で終了します。
- 入力は許可 root の canonical path 内に限定します。POSIX では検査済みの file descriptor を parser に渡し、symlink/rename 差替え、`.clip` 以外、magic 不一致、サイズ超過、タイムアウト、出力超過を拒否します。
- Rust dependency は managed fork `aicordingagent-cpu/clipfile-rs` の revision `bd88467fa80e63ad48c6c713fbfb5a8a116d798a` に固定しています。`default-features = false` と `sqlite` だけを有効化し、`write` feature は有効化しません。
- レイヤーの `visible` と `folder` は、それぞれの raw flags の bit 0 で判定します。`drawing_order` は検証済みツリーの走査順であり、レンダリングを実行して得た z-index ではありません。
- サムネイルは保存済み PNG preview を hash 名の cache にだけ抽出します。新規合成や再レンダリングは行わず、原本隣接には出力しません。Node.js は cache pathname を再 open せず、Rust CLI が検証済み preview bytes から返す上限付き base64 payload を PNG magic と content hash で照合して MCP image に変換します。cache や原本のローカル path は MCP response に含めません。
- cache は `/` の directory capability から各 component を `O_NOFOLLOW` でたどり、最初の未存在 component の親 FD を保存まで保持します。macOS では先頭の `/tmp` と `/var` だけを root-owned かつ固定 target（`private/tmp`・`private/var`）の system alias と確認し、その target directory FD を保持して残りの component だけをたどります。これ以外の symlink component は拒否し、検証後に cache pathname を再走査しません。
- 解析時に利用者文書の内容・パス・レイヤー名をログへ出力しません。クライアント利用側のデータ分類や保存先は、このリポジトリでは規定しません。

詳細は [実装計画](docs/implementation-plan/issue-1-read-only-csp-document-mcp.md)、[セキュリティ方針](docs/implementation-plan/issue-1-security-policy.md)、[fork/upstream 方針](docs/implementation-plan/issue-1-oss-fork-upstream-policy.md) を参照してください。

## 開発時の検証

```bash
npm test
npm run typecheck
cargo test --workspace
```

実 `.clip` を使う手動確認は [Human Test 手順](docs/test-manual/issue-1-read-only-csp-document-mcp.md) に従ってください。テスト証跡の対象範囲は [実データなしのテスト証跡](docs/implementation-plan/issue-1-test-data-evidence.md) に記載しています。
