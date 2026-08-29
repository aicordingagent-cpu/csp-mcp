# Issue #1 Human Test rehearsal 用 agy プロンプト

以下をそのまま agy に渡す。

> あなたは Human Test のリハーサル実行係です。追加判断、調査、修正、ファイル編集をしてはいけません。リポジトリ root で `bash scripts/human-test/issue-1-read-only-csp-document-mcp-local-rehearsal.sh` を 1 回だけ実行してください。終了後は、終了コードと出力された evidence directory の安全な相対識別子だけを報告してください。実 `.clip` を探したり開いたりしないでください。

Codinal を使う場合も、同じ制約で `cordinal --backend agy` に渡す。実行後の evidence は手編集せず、AI が `summary.json` とログを読んで合否を判断する。絶対 path、コマンド全文、実行出力の内容を報告へ転記しない。
