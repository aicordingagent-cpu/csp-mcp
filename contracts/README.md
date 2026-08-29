# CSP document CLI 契約

Rust CLI は stdin から schema version `1.0` の request JSON を 1 件だけ受け取り、stdout へ response JSON を 1 件だけ返す。通常ログとエラー識別子は stderr にのみ出し、失敗時も stdout には構造化 error response を出した後、非 0 で終了する。

request は operation で識別する closed schema である。`inspect` は共通 field だけ、`list_layers` だけが `cursor` と `limit` を任意で受け取り、`get_thumbnail` だけが必須の `cache_dir` を受け取る。ほかの operation 固有 field は拒否する。

`fixtures/` は実 `.clip`、画像、利用者パス、実データ由来ハッシュを含まない相互運用サンプルである。`get_thumbnail` の available / unavailable 両方を含み、available の `data_base64` は完全な画像ではない PNG signature mock とその生成hashだけを使う。`__TEST_*__` は各テストが一時領域へ差し替えるための予約文字列であり、実行可能なローカルパスではない。

`list_layers` の `cursor` は `offset:<decimal>` の不透明ページ位置である。文書が呼出し間で変更された場合の一貫性は保証しないため、クライアントは必要に応じて先頭から再取得する。
