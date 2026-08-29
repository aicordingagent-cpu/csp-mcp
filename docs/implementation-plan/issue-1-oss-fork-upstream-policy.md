# Issue #1 OSS fork / upstream 同期方針

## 現在の固定点

Rust parser は managed fork `https://github.com/aicordingagent-cpu/clipfile-rs` の immutable revision `bd88467fa80e63ad48c6c713fbfb5a8a116d798a` を Cargo dependency の `rev` に記録する。branch 名や可変 tag には追従しない。

この revision の package は `clipfile` `1.1.0` であり、read-only 文書モデルに必要な `sqlite` feature だけを有効化する。`default-features = false` とし、`write` feature を有効化する dependency、feature flag、CLI option は置かない。

## 同期手順

1. upstream と managed fork の release/security 情報を確認し、取り込む必要性を記録する。
2. 新しい immutable commit SHA を指定し、変更された公開 API と license をレビューする。
3. `Cargo.lock` を更新し、`cargo tree -e features -p csp-document-cli` で `write` が出現しないことを確認する。
4. Rust/TypeScript 契約テスト、path・symlink・magic・サイズ・timeout・cache の安全性テスト、Human Test rehearsal を実行する。
5. 実 `.clip`、作品名、資格情報、社内ホスト、実データ由来ハッシュを commit、issue、ログへ含めないことを確認する。

自動追従や floating revision は行わない。parser API が将来不足または不安定になった場合は、adapter 境界で構造化 error を返し、実データがない成功を偽装しない。

## ライセンスと責務

fork/upstream のライセンスと第三者権利表示は dependency の license に従う。CSP の proprietary format に対する parser の対応範囲は限定的であり、文書を変更しないことと完全な描画再現を保証することは別の責務である。
