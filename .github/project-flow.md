# task-flow 運用ノート — t3ta/cc-port

対象: user `t3ta` / Project #8「cc-port」。共有スキル `~/.agents/skills/task-flow` を使用する。issue #21 は排他制御用であり、進行管理や close の対象外。

## Project への登録

新規タスクは `task-flow` の `intake` で登録する。既存の open issue を登録するときは、Project に追加して初期 Status が `Backlog` であることを確認してから `ready` を実行する。管理用の issue #21 は追加しない。

## 専有リソース

設定なし。同じファイルを触るタスクに順序が必要な場合は、共通の親 issue の sub-issue として順に並べる。

## 設計制約（spec / レビューで照合する）

- プロファイルが選択した接続経路と認証情報の境界を維持する。`mixed` のプロバイダー間共有には設定および初回同意が必要。
- HTTP proxy は loopback に限定する。認証情報と会話の実データをテスト・ログ・issue に残さない。
- 配布対象は macOS と Linux。OS 別の分岐を変更するときは両方の CI を確認する。

## コスト影響（spec の「コスト影響」で見る対象）

起動・診断・モデル一覧の変更では、外部サービスへのリクエストが新たに発生するかを確認する。

## ドキュメントの所在（調査時に読む正、実装後に更新が要るもの）

- 利用者向け仕様・データ境界: `README.md` / `README.ja.md`。挙動や設定例を変えたら両方を更新する。
- 組み込みプロファイル・設定値: `crates/ccport-cli/src/defaults.toml` / `crates/ccport-cli/src/config.rs`。
- CI・リリース: `.github/workflows/test.yml` / `.github/workflows/release.yml`。

## 実データ検証（レビュー 2 ラウンド目の代わりに当てるもの）

| 領域 | 検証対象 |
|---|---|
| CLI・プロファイル・起動 | 組み込み設定と `crates/ccport-cli/tests/cli.rs` の実 CLI 起動用 fixture。隔離 HOME・スタブ実行ファイルで検証する |
| proxy・provider | `crates/ccport-proxy/tests/public_contract.rs` と各 provider の既存 fixture。認証・ネットワークは合成データとローカルのモックで検証する |
| インストーラー | `tests/install_test.sh` の配布物・配置先 fixture |

## 検証コマンド（spec の検証計画に書く形）

- 書式: `cargo fmt --all --check`
- lint: `cargo clippy --workspace --all-targets --locked -- -D warnings`
- テスト: `cargo test --workspace --locked`
- インストーラー変更時: `bash -n install.sh && bash tests/install_test.sh`

## 対象リポジトリの線引き

| 対象 | 起票先 |
|---|---|
| `ccport` CLI・proxy・インストーラー・同梱ドキュメント | `t3ta/cc-port` |
| task-flow / create-pr / pr-watch などの共有スキル | `t3ta/skills` |
| Claude Code や外部 provider 自体の挙動 | 該当 upstream（ccport の連携コードの問題はこの repo） |
