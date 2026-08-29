# CSP document CLI 契約

Rust CLI は stdin から schema version `1.0` の request JSON を 1 件だけ受け取り、stdout へ response JSON を 1 件だけ返す。通常ログとエラー識別子は stderr にのみ出し、失敗時も stdout には構造化 error response を出した後、非 0 で終了する。

request は operation ごとの closed schema である。`inspect` は共通 field のみ、`list_layers` はそれに `cursor` / `limit` だけ、`get_thumbnail` は必須の `cache_dir` だけを許可する。別 operation の field、未知 field、または operation と field の組み合わせ違いは Rust CLI と TypeScript の双方で拒否する。

`path`、`allowed_roots` の各要素、`cache_dir` は共有 Schema 定義で最大 1024 Unicode code point、`cursor` は最大 64 Unicode code point とする。Rust と TypeScript は同じ code-point 上限に加え、UTF-8 byte 数をそれぞれ最大 4096 / 256 bytes に検査する。lone surrogate は Unicode scalar value ではないため、Schema・Ajv・TypeScript・Rust の全てで拒否する。有効な Unicode scalar value は UTF-8 で最大 4 bytes なので、1024 × 4 = 4096、64 × 4 = 256 となる。このため valid Unicode における length の Schema・Rust・TypeScript の受理集合は一致する。

空文字と blank は JSON whitespace の space、tab、CR、LF だけで定義する。共有 Schema は `[^ \t\r\n]` を要求し、Rust・TypeScript・MCP は同じ明示 helper で判定する。したがって U+0085 と U+FEFF は protocol 上 blank ではなく受理され、document path として渡された場合は後段の absolute-path 検査で同じ `PATH_MUST_BE_ABSOLUTE` として拒否される。

error response の `code` と `message` はそれぞれ 1 Unicode code point 以上の well-formed string とする。共有 Schema はこの最小長と lone surrogate 拒否を表現し、上限は設けない。Rust は UTF-8 の `&'static str` と空文字を拒否する error constructor で出力を制限し、TypeScript は untrusted CLI stdout を同じ条件で fail-closed にする。

`fixtures/` は実 `.clip`、画像、利用者パス、実データ由来ハッシュを含まない相互運用サンプルである。`get_thumbnail` の available / unavailable 両方を含み、available の `data_base64` は完全な画像ではない PNG signature mock とその生成hashだけを使う。`request-invalid-*.json` は closed request contract を破る negative fixture である。`__TEST_*__` は各テストが一時領域へ差し替えるための予約文字列であり、実行可能なローカルパスではない。

`list_layers` の `cursor` は `offset:<decimal>` の不透明ページ位置である。文書が呼出し間で変更された場合の一貫性は保証しないため、クライアントは必要に応じて先頭から再取得する。
