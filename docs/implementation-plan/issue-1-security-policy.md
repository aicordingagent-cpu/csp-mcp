# Issue #1 セキュリティ方針

## 読取り境界

`csp-document-mcp` が提供するのは stdio MCP の 3 tool だけであり、ネットワーク接続、CSP GUI 操作、書込み tool、原本の変換・再保存は実装しない。TypeScript は shell を介さず Rust CLI を起動し、利用者の文書パスをログへ出さない。

Rust CLI は request ごとに次を順に確認する。

1. 入力 path と allowed root が絶対パスであること。
2. allowed root と文書 path を canonicalize し、解決後の文書が allowed root 内にあること。これにより symlink escape を拒否する。
3. POSIX では `O_NOFOLLOW` を伴う directory capability から原本を開き、検査済み file descriptor を parser まで引き渡す。検査後に pathname を再 open しないため、symlink/rename 差替えは fail-closed になる。
4. 通常ファイル、`.clip` 拡張子、`CSFCHUNK` magic、ファイルサイズ上限を満たすこと。
5. path/cursor 長、parser の database/preview 上限、レイヤー走査数・深さ、処理 timeout、CLI stdout と MCP image payload（base64/JSON overhead を含む）の出力上限を満たすこと。

エラーは schema version `1.0` の code/message/retryable だけを返す。OS エラー、絶対 path、文書内容、parser の生エラーを response や stderr に転記しない。

## 書込み境界

原本を開く経路は検査済み read-only file descriptor の複製だけであり、Rust parser の `write` feature は Cargo の dependency 設定で有効化しない。サムネイル tool が成功したときだけ、既に保存されている `CanvasPreview` PNG を SHA-256 名の cache へ抽出する。

cache root は設定値で明示する。検証時は `/` の directory capability から全 component を `O_NOFOLLOW` でたどり、最初の未存在 component に到達した時点の親 FD と残りの相対 component を保持する。保存時もこの固定 capability からだけ作成・open し、pathname を canonicalize または再 open しない。各 directory identity を原本文書の親 identity と照合するため、原本親配下と原本隣接の未存在 cache directory は作成しない。macOS では絶対 cache path の先頭 `/tmp`・`/var` だけを、root FD から symlink・root 所有・固定 relative target（`private/tmp`・`private/var`）と確認し、group/other writable ではない `/private` FD と root-owned target directory FD を保持して残りの component だけをたどる。他の symlink component はすべて fail-closed にする。cache 内では content address 名を `create_new` し、既存ファイルは symlink 非追従と hash 一致を確認する。Node.js 標準 API には固定した parent directory FD に対する `openat` 相当がないため、TypeScript は cache を pathname で再 open しない。代わりに Rust CLI が検証済み文書 FD から得た preview bytes を上限付き canonical base64 で直接返し、TypeScript は PNG magic と content address を照合して MCP image に変換する。cache の絶対 path や resource path は response に含めない。原本の隣接先、利用者指定の任意相対パス、文書内パスへは出力しない。

## 依存境界

Rust は managed fork の immutable revision `bd88467fa80e63ad48c6c713fbfb5a8a116d798a` だけを参照する。`Cargo.lock` と `package-lock.json` を Git 管理し、依存更新はレビュー可能な差分として行う。fork の write API は dependency graph にあっても feature が未有効ならコンパイル対象にならないことを `cargo tree -e features -p csp-document-cli` で確認する。

## 運用上の非目標

このリポジトリは consumer 側のデータ分類、保存先、アクセス権管理を規定しない。利用者は MCP 設定で最小の allowed root と、文書ツリー外の cache root を指定する。
