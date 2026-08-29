# Issue #1: 読み取り専用 CSP 文書 MCP の Human Test

## このテストで確認すること

- [ ] Git 管理外のローカル `.clip` を、許可したフォルダ内から read-only に検査できる。
- [ ] 文書検査、レイヤー一覧、保存済みサムネイル取得の 3 tool が期待どおり動く。
- [ ] 原本のサイズとハッシュがテスト前後で変わらない。
- [ ] サムネイルは原本の隣ではなく、指定した cache にだけ作られる。
- [ ] 新しい合成画像や再レンダリングが行われていない。

## 作業者が判断すること

- [ ] 対象文書が Git 管理外であり、テストしてよいコピーまたは原本である。
- [ ] allowed root が対象文書を含む最小のフォルダである。
- [ ] cache directory が対象文書のフォルダの外にある。
- [ ] MCP の応答に、期待する文書構造・レイヤー・保存済みサムネイルが表示される。
- [ ] テスト後の原本情報がテスト前と一致する。

## スクリプトが確認すること

`scripts/human-test/issue-1-read-only-csp-document-mcp-local-rehearsal.sh` は実 `.clip` を開かない。依存済み環境で自動テストを実行し、実行前後の worktree を比較する。証跡は内容、絶対 path、コマンド全文を保存せず、固定の step 識別子と合否だけを保存する。

- [ ] `npm test` と `npm run typecheck` が成功する。
- [ ] `cargo test --workspace --locked` が成功する。
- [ ] evidence 以外に worktree 差分が増えていない。
- [ ] `stdout.log`、`stderr.log`、`commands.log`、`summary.json` が evidence に保存され、`summary.json` の `evidence_dir` は安全な相対識別子である。

## 準備

1. [ ] リポジトリを取得し、README の導入手順を完了する。
2. [ ] Git 管理外の `.clip` を 1 つ用意する。ファイルをこのリポジトリへコピーしない。
3. [ ] 対象文書を含む最小 allowed root と、文書フォルダ外の cache directory を決める。
4. [ ] MCP 設定に `CSP_DOCUMENT_ALLOWED_ROOTS`、`CSP_DOCUMENT_CACHE_DIR`、必要なら `CSP_DOCUMENT_CLI` を設定する。
5. [ ] ターミナルで次を実行し、テスト前の原本情報を控える。出力は Git に追加しない。

```bash
shasum -a 256 "<ABSOLUTE_DOCUMENT_PATH>"
stat -f "%z %m" "<ABSOLUTE_DOCUMENT_PATH>"
```

## 標準手順

1. [ ] リポジトリ root で次を実行する。

```bash
bash scripts/human-test/issue-1-read-only-csp-document-mcp-local-rehearsal.sh
```

2. [ ] `summary.json` の `status` が `passed` であることを確認する。スクリプト末尾に表示される evidence はリポジトリ内の相対識別子であり、絶対 path を共有しない。
3. [ ] Codex または Claude Code を再起動し、`csp-document` MCP が利用可能であることを確認する。
4. [ ] `csp_inspect_document` に次を渡す。

```json
{ "path": "<ABSOLUTE_DOCUMENT_PATH>" }
```

5. [ ] `csp_list_layers` に同じ path を渡す。複数ページなら返却された `next_cursor` を次回の `cursor` に渡す。
6. [ ] `csp_get_thumbnail` に同じ path を渡す。保存済み preview がない文書では `available: false` が正常な結果である。preview がある文書では、保存済み `CanvasPreview` の画像が返ることを確認する。
7. [ ] 画像が新規レンダリングではなく保存済み `CanvasPreview` と説明されていることを確認する。MCP response に cache や原本のローカル path が含まれず、いずれの場合も原本隣接への出力や原本の変更がないことを確認する。
8. [ ] 手順 5 で控えた 2 コマンドをもう一度実行し、原本のハッシュとサイズ・更新時刻が一致することを確認する。

## OK の見え方

- [ ] 3 tool が原本を変更せず、構造化された応答または構造化 error を返す。
- [ ] レイヤー応答には親 ID、depth、drawing order、種別、visible、opacity、blend mode、folder、children count がある。
- [ ] サムネイルは「保存済み preview」である。新規画像が生成されたような表示や原本隣接の出力はない。
- [ ] error を試す場合、allowed root 外、symlink で外へ出る path、`.clip` 以外は安全に拒否される。

## NG のときに AI へ渡すもの

- [ ] 実行した手順番号、MCP tool 名、終了コードを伝える。
- [ ] `docs/evidence/issue-1-read-only-csp-document-mcp/<timestamp>/summary.json` と対応する stdout/stderr/commands log の相対識別子を伝える。内容やローカル絶対 path は共有しない。
- [ ] 原本については実 path、作品名、画像、内容を共有せず、ハッシュが前後で一致しなかったかだけを伝える。
- [ ] 以下の手順書のパスを添える: `docs/test-manual/issue-1-read-only-csp-document-mcp.md`。

## 補足: 詳細確認

スクリプトの agy リハーサルは [agy 用プロンプト](issue-1-read-only-csp-document-mcp-agy-rehearsal-prompt.md) を使う。agy はスクリプトの実行と evidence path・終了コードの報告だけを行い、設定値、文書、ソースを変更しない。
