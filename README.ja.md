# cc-port

`ccport` は Claude Code の起動・プロファイル・ローカルプロキシを管理する非公式ツールです。OpenAI (Sign in with ChatGPT)、GLM、Claude の接続経路をプロファイルで分離し、利用者が選んだ経路だけを使います。OpenAI・Anthropic を含む各社の協賛・推奨・公式サポートを受けたものではありません。技術的な互換性と各社規約上の利用許可は別であり、本書は連携の承認を表明しません。

## クイックインストール

GitHub Releases から OS・CPU に合う `ccport` を取得し、SHA-256 を照合して `~/.local/bin` に配置します。

```sh
curl -fsSL https://raw.githubusercontent.com/t3ta/cc-port/main/install.sh | bash
```

シェル設定や認証情報は変更しません。配置先が本人所有で他者が書き込めないディレクトリの場合に限り、既存の通常ファイル `ccport` を置き換えます。親ディレクトリの所有者・権限も確認します。PATH にまだ含まれていない場合は、インストーラーが追加方法を表示します。リリースタグや配置先を固定する場合は `| bash -s -- --version vX.Y.Z --install-dir "$HOME/.local/bin"` のように指定できます。`--dry-run` はダウンロード・ビルド・配置を行いません。

リリースが未公開の場合や、Linux の glibc が配布バイナリと互換でない場合は、ソースから導入してください。

```sh
git clone https://github.com/t3ta/cc-port.git && cd cc-port && ./install.sh
```

Cargo から直接導入することもできます。

```sh
cargo install --git https://github.com/t3ta/cc-port ccport-cli --locked
```

## 使い方

| 経路 | 用途とデータの流れ |
| --- | --- |
| 単独プロファイル（OpenAI または GLM） | Claude Code を選択した単一プロバイダーへ接続します。`launch --profile glm --direct` は GLM の公式 Anthropic 互換 endpoint に直接接続し、GLM 資格情報を Claude 子プロセスへ渡します。OpenAI SIWC は ccport 管理下の `launch`（`ManagedLaunch`）のみで利用でき、単独 `serve` は拒否します。MCP は管理下の `ManagedLaunch` 経由に限り利用できます。GLM の既存動作は維持します。 |
| バニラ Claude + `ccport mcp` | Claude Code は Anthropic に直接接続したまま、stdio MCP サーバー経由で OpenAI SIWC、許可済み `mixed`、または GLM に個別の作業を委譲できます。MCP の待ち受けは stdio のみで、委譲を実行すると選択先の provider と通信します。 |
| 統合 proxy の `mixed` | OpenAI、GLM、Claude を含む同一セッションで `/model` による切替を可能にします。明示的な混在選択で、会話履歴やツール結果が別プロバイダーに送られる場合があります。初回確認と `allow_cross_provider = true` が必要です。 |

これらの経路は異なるデータ境界です。接続できることは各サービスの利用許可や契約適合を意味しません。下記の利用条件を確認してください。

## 必要環境

- 配布バイナリは macOS（Apple Silicon / Intel）と Linux（x86_64 / ARM64、WSL を含む）向けです。Windows ネイティブは対象外です。
- インストーラーには `bash` が必要です。リリースからの導入には `curl`、`tar`、`sha256sum` または `shasum`、ソースからの導入には Rust toolchain が必要です。
- 日常利用には Claude Code CLI と、利用するプロバイダーのアカウント／認証が必要です。

## 初回セットアップ

`ccport` が `PATH` に入ったら、設定を初期化します。インストールや初期化では認証情報を作成しません。

```sh
ccport --version
ccport profiles init
ccport profiles list
ccport doctor
```

設定は通常 `${XDG_CONFIG_HOME:-$HOME/.config}/cc-port/config.toml`、状態は `${XDG_STATE_HOME:-$HOME/.local/state}/cc-port`、Claude のプロファイル別設定は ccport 専用ディレクトリに分離されます。`CCPORT_CONFIG_FILE` などの対応環境変数は設定ファイルと CLI のヘルプを確認してください。

プロファイルと credential を設定した後、たとえば次のように利用します。

```sh
ccport auth login --provider openai --profile openai
ccport models --profile openai --refresh
ccport auth login --provider glm --profile glm
ccport auth status
ccport models
ccport launch --profile openai
ccport launch --profile glm --direct
ccport serve --profile glm
ccport doctor --profile openai
```

認証フローは provider により異なります。GLM API key は対話入力などの対応した安全な手段で設定し、コマンド引数やシェル履歴に置かないでください。`models` と `doctor` は既定ではローカル情報だけを確認します。`models --refresh` は明示的なリモートモデル取得、`doctor --live` は選択済み provider への probe を行うため、通常と異なる通信が発生します。`serve` は前景起動の loopback 専用 proxy です。

`claude-cli` を使う `isolated` プロファイルでは、`ccport auth login` はログインを代行せず、`ccport auth status` もログイン状態を確認しません。未ログインの場合は `ccport launch --profile <name> --config-mode isolated` で対象プロファイルを起動し、その Claude Code セッション内でログインしてください。混合プロファイルは初回の対話起動時に引き続き同意を求めます。OpenAI スロットのモデルキャッシュがなく起動できない場合は、起動時の診断に従ってから再試行してください。

`ccport models` では、選択中のプロファイルのモデル一覧に加え、各スロットが解決したモデルと、`@glm/main`・`@glm/subagent`・`@glm/small`・OpenAI の `auto` などのエイリアスを確認できます。`ccport models --all` は既定のプロファイルを変更せず、設定済みの全プロファイルを表示します。`--json` で構造化出力を取得でき、`--refresh` を追加すると OpenAI のモデルキャッシュを認証設定ごとに一度だけ更新します。

`ccport launch` は、起動時に `main` と `small` の接続先を標準エラーに表示します。

```text
ccport: Initial model routes: main -> claude:claude-opus-5-5 via proxy; small -> glm:glm-5.3 via proxy
```

表示にはプロバイダーと上流モデル ID が含まれ、OpenAI の `-fast` などでは Claude Code に渡すモデル ID も併記されます。`small` は `ANTHROPIC_SMALL_FAST_MODEL` として渡す ccport のスロットで、`haiku` スロットとは別です。この表示は起動時の指定であり、実際のリクエスト、fallback、起動後の `/model` による変更を記録するものではありません。`main` の初期モデルは `--model`（例: `ccport launch --profile mixed -- --model openai:gpt-6.2-sol`）、`CCPORT_MODEL`、プロファイルの `slots.main` の順で決まります。プロファイルの Claude Code 用 `settings.json` にある `model` は、ccport の初期接続先の選択には使われません。

## プロファイルの複製とモデル設定の変更

TOML を手で編集せずに、既存のプロファイルからプロジェクト用の設定を作れます。

```sh
ccport profiles init project --from mixed
ccport profiles set project slots.main claude-opus-5-5
ccport profiles set project claude_models claude-opus-5-5
ccport profiles show project
```

設定ファイルがない場合、`init <name> --from <source>` は組み込みプロファイルを使います。複製先は元と同じ認証設定を参照しますが、認証データ・隔離設定・混在プロファイルの同意記録はコピーしません。プロファイルが既に存在する名前や、同名の隔離設定・同意記録が残っている名前には複製できません。既定のプロファイルは変わりません。

`profiles set` は保存済みのプロファイルを編集します。`slots.main`、`slots.subagent`、`slots.small`、`slots.fable`、`slots.opus`、`slots.sonnet`、`slots.haiku` にはモデルを一つ指定します。`claude_models` は正規形式の Claude ID を空白区切りで1〜1,000件指定し、許可リスト全体を置き換えます。保存前に設定を検証しますが、プロバイダーには接続しません。保存時に TOML の書式が変わることがあります。ローカルでのモデル解決は `ccport models --profile project`、セットアップや認証状態は `ccport doctor --profile project` で確認できます。

## OpenAI SIWC のプライバシーとアカウント管理

`openai` profile は `source = "siwc"` を使い、独立した `<state_dir>/siwc/` に保存します（directory `0700`、file `0600`）。初回ログインでは OAuth 開始前に `/dev/tty` でプライバシー通知とプラン利用説明を表示し、明示的な同意を得ます。SIWC access / refresh token は ccport 内部に留まり、子プロセスの環境変数やファイルには渡しません。管理起動時は `Using ChatGPT plan` と [Usage ページ](https://chatgpt.com/settings/usage) を表示します。固定の週次リセット周期は約束しません。`auth logout` はローカル session を削除してリモート失効を試みます。`auth logout --forget-registration` はローカル登録も削除します。ローカル logout だけではリモート登録は切断されないため、ChatGPT Settings から対象アプリを切断してください。

公式 SIWC は IPv4 loopback への Authorization Code + PKCE のみに対応し、Device Auth フローは提供されていません。ローカルにブラウザーがない SSH / ヘッドレス環境では、固定ポートと SSH ポートフォワードを併用する（`ssh -L 1455:127.0.0.1:1455 <host>` と `ccport auth login --provider openai --callback-port 1455`）か、ポートフォワード不要でブラウザーの最終リダイレクト URL を端末へ貼り付ける（`ccport auth login --provider openai --manual-callback`）方式を利用できます。OpenAI SIWC のログインが利用可能な状態で完了すると、`auth login` がローカルの OpenAI モデルカタログも自動で更新します（失敗時はログインを維持したまま案内を表示）。必要時は `ccport models --profile openai --refresh` でいつでも手動更新できます。

## 接続・認証サポート

| Provider | 単独 proxy | 直接接続 | 混在 profile |
| --- | --- | --- | --- |
| OpenAI (Sign in with ChatGPT) | SIWC は管理下の `launch` と管理下 MCP 実行で利用可能。単独 `serve` は拒否 | 対象外 | 管理下 launch/MCP に限定。明示 refresh 後、利用可能なモデルから動的に選択 |
| GLM | 対応。選択した GLM credential をローカル proxy が使用 | `launch --profile glm --direct` 対応。キーは子プロセスへ渡る | 対応。ただし Z.AI Coding Plan の利用条件を別途確認 |
| Claude | Claude Code 公式ログインを使う passthrough | バニラ Claude 接続と `ccport mcp` 委譲 | 対応。Claude への passthrough を含む |

GLM では `ccport auth` が ccport 所有の認証情報を管理します。`source = "auto"`（既定）は macOS・Linux ともに `source = "file"` と同じです。`${XDG_STATE_HOME:-$HOME/.local/state}/cc-port/credentials/` に、ディレクトリ `0700`、認証ファイル `0600` の権限で保存します。macOS の Keychain を使う場合は、該当する `[credentials.*]` に `source = "keychain"` を明示してください。以前 `auto` で Keychain に保存した認証情報は自動移行しません。既存の認証情報を使い続けるには `keychain` を明示し、ファイルストアに切り替える場合は `ccport auth login` で認証し直してください。

`ccport auth` は Claude のサブスクリプションログインを複製・取得しません。v2 の OpenAI は `source = "siwc"` と独立した `${XDG_STATE_HOME:-$HOME/.local/state}/cc-port/siwc/` 保存領域を使い、Codex CLI 認証情報は読み込みません。GLM/OpenCode の認証動作は選択した source に従います。

## MCP による委譲

Claude Code から `ccport mcp` を stdio MCP サーバーとして登録します。

```sh
claude mcp add --scope user ccport -- ccport mcp
```

サーバーは `ccport_delegate` ツールを提供します。SIWC profile（`openai` と許可済み `mixed`）は、管理された短命のローカル実行（`ManagedLaunch`）経由に限り利用できます。単独 `serve` は SIWC を常に拒否します。MCP は stdio 専用で通常の権限制約を維持し、セッション専用 ingress key を使い、SIWC token を子プロセスへ渡しません。アカウントまたは登録が変わると以前の MCP session ID は無効になります。非 SIWC の委譲では `glm` などの単独 profile を指定します。`prompt` は必須です。任意の `direct` は GLM 専用、`model` は任意、`cwd` は絶対パスで MCP プロセス起動ディレクトリ配下の実ディレクトリに限ります。返された `session_id` を使って再開する場合は、同じ MCP プロセス内で、同じ profile と cwd の組合せに限られます。

この経路は対話プロンプトなしで委譲を実行しますが、Claude Code の通常のツール権限制約を維持します。Claude の実行ファイルは委譲先の `cwd` ではなく、MCP サーバーの起動環境を基準に決定し、子の `PATH` からは相対パスを除きます。親プロセスの任意の環境変数、設定済みの MCP サーバー、ユーザー定義のフックは子へ引き継ぎません。Unix では呼び出し終了時に委譲用のプロセスグループを停止しますが、これは OS サンドボックスではありません。MCP 応答に生のストリームやエラーは含めません。ツールで扱うプロンプトとファイルを選択したプロバイダーへ送信してよいことを確認してください。

## カスタムエージェント定義スキル（`ccport-agents`）

`ccport-agents` は、ccport のプロファイルとモデル割り当てを確認し、Claude Code のカスタムエージェント定義を作成するスキルです。バンドル内容の確認と配置は次のコマンドで行います。

```sh
ccport skills list
ccport skills show ccport-agents
ccport skills install ccport-agents --scope project
```

インストール先は用途に応じて選びます。既定の `project` は現在のプロジェクトの `.claude/skills/`、`user` は `${CCPORT_SHARE_BASE:-$HOME/.claude}/skills/`、`profile` は選択したプロファイルの隔離設定ディレクトリ内の `skills/` です。`profile` で `--profile` を省略すると、CLI の通常のプロファイル選択が適用されます。

```sh
ccport skills install ccport-agents --scope user
ccport skills install ccport-agents --scope profile --profile openai
```

既存の同名 `SKILL.md` は通常拒否されます。内容を確認し、置き換える意図がある場合に限り、明示的に `--force` を付けてください。

```sh
ccport skills install ccport-agents --scope project --force
```

インストール後、Claude Code で `/ccport-agents` を呼び出します。スキルの配置スコープは**スキル**の配置先であり、作成するエージェント定義の配置先とは別です。スキル導入後に認識されない場合は、新しい Claude Code セッションを開始して確認してください。

スキルはまず `ccport profiles show <profile> --json`、`ccport models --profile <profile> --json`、`ccport doctor --profile <profile> --json` でローカル状態を確認します。これらはオフライン確認です。`mixed` では `fable` / `opus` / `sonnet` / `haiku` の4スロット割り当てをもとにエージェントを設計します。各スロットは任意のモデル名ではなく、Claude Code の組み込みモデルスロットです。

通常の Claude Code のプロジェクト定義は `<project>/.claude/agents/<name>.md`、ユーザー共通定義は `~/.claude/agents/<name>.md` に置けます。ccport の managed launch は設定の読み込み元として `user`（プロファイルの隔離設定ディレクトリ）だけを使うため、プロジェクトの agents は読み込まれません。定義は `ccport profiles show` で確認したプロファイル隔離設定ディレクトリ内の `agents/<name>.md`、または既定で共有される `~/.claude/agents/` に置いてください。詳しくは [skills・agents・commands・MCP サーバーの共有](#skillsagentscommandsmcp-サーバーの共有)を参照してください。定義の配置・変更後は新しい Claude Code セッションまたは managed launch で再読込を確認します。

バニラ Claude を直接接続したまま `ccport mcp` の `ccport_delegate` を使う場合、`glm`、`openai`、または設定済み `mixed` profile を選択できます。SIWC では profile を明示選択し、OpenAI model を選ぶ前に `ccport models --profile <profile> --refresh` を実行してください。これは提供者の承認を意味しません。`cwd` は MCP 起動ディレクトリ配下の絶対パスの実ディレクトリに限られます。通常のツール権限制約を維持し、MCP 接続は1接続につき直列です。`session_id` の履歴再開は同じ MCP プロセス内に限られ、プロセスを越えて引き継がれません。プロンプトや対象ファイルが選択先 provider に送信されることを確認してください。

秘密値や実会話ログをスキル・エージェント定義に書かず、既存ファイルは確認と承認なしに上書きしないでください。実認証や実サービス接続はこのセットアップ手順に含みません。

## 混在 profile とデータ境界

`mixed` を利用するには、対象プロファイルに `allow_cross_provider = true` が必要です。選択の優先順は `--profile mixed`、`CCPORT_PROFILE=mixed`、`config.toml` の `default_profile` です。v2 の組み込み既定は `openai` です。`ccport profiles set-default mixed`（または `default_profile = 'mixed'`）で変更すると、`ccport` と `ccport -p '…'` で選択できます。単独 `serve` は SIWC を含む profile を拒否します。

初回の対話起動では、会話データを別のプロバイダーへ送る前に確認を表示します。MCP で混在プロファイルを使う場合は、先に対話起動で同意し、委譲時にプロファイル名を明示してください。この同意は提供者による承認ではありません。混在プロファイルは `ephemeral` と `--direct` では利用できません。

混在ではプロンプト、会話履歴、許可されたツール結果などが選択先の事業者へ送信され得ます。異なる provider 間での reasoning 署名や不透明データの持ち越しは制限されますが、これは履歴をローカルに保つ保証ではありません。Claude passthrough は Claude のリクエストを proxy 経由で中継するため、ccport がデータ経路に入ります。proxy は loopback のみに bind し、インターネットや LAN に公開しないでください。単独 `serve` は SIWC を含む profile を拒否します。

### Claude を選択中だけ自動コンパクトを許可する

既存の `config.toml` の `[profiles.mixed]` に次の 1 行を追加します。Claude Code 2.1.295 以降が必要です。

```toml
auto_compact = "claude-only"
```

`/model` で OpenAI・GLM に切り替えると、ccport はメインセッションの自動コンパクトを止めます。Claude の自動コンパクトと、全モデルでの手動 `/compact` は変更しません。切り替え中やモデル不明時は Claude Code に任せます。コンテキスト上限エラーが出た場合は、手動で `/compact` してから再試行してください。

無指定なら従来どおりです。この設定は MCP 委譲、フックを無効にした起動、フォールバックモデルを明示した起動には適用されません。しきい値は変更しません。

### Claude Gateway の転送動作

ccport は公式配布の未改変 Claude Code を起動します。ログインは Claude Code 自身が行い、ccport は OAuth 資格情報を複製・保存しません。loopback ゲートウェイを利用するときは、OAuth 関連の値も含めて `Authorization`、`anthropic-version`、`anthropic-beta` の値を Anthropic へ転送します。[Gateway プロトコル](https://code.claude.com/docs/en/llm-gateway-protocol)と[利用条件の解説](https://code.claude.com/docs/en/legal-and-compliance)を参照してください。

異種履歴の適合化が不要な Claude 宛てのターンは、リクエスト本文を生バイトのまま転送します。混在ターンで適合化が必要な場合は、越境制限を適用してから本文を JSON に再シリアライズし、ゲートウェイの応答に `x-ccport-history-adapted: 1` を付けます。混在モードでは常に本文が透過されるわけではありません。

Claude Code の設定分離は OS sandbox ではありません。共有元から取り込んだ hooks、MCP、agents、skills 等は任意コード実行や外部送信を行う可能性があるため、信頼できるものだけを利用してください。

### skills・agents・commands・MCP サーバーの共有

隔離プロファイルは Claude Code を `--setting-sources user` で起動します。Claude Code はプロファイルのディレクトリをユーザー設定として読み、その `settings.json`、`skills/`、`agents/`、`commands/` を読み込みます。このとき ccport が生成する `--settings` には、共有元の設定のうちプロファイルの `settings.json` が定義していないものだけを入れます。そのため、プロファイルがすでに定義しているキーの値をセッション中に変えると、通常の Claude Code と同じように反映されます。この振り分けは起動時に決まります。共有元の設定にもあるキーを新しく加えたり、プロファイルが定義していたキーを削除したりした場合は、起動し直すと反映されます。`${CCPORT_SHARE_BASE:-$HOME/.claude}` から何を取り込むかは `[sharing]` で指定します。

| キー | 既定値 | 動作 |
| --- | --- | --- |
| `skills`・`agents`・`commands` | `true` | 共有元の `skills/`・`agents/`・`commands/` の各項目をプロファイルにリンクします。 |
| `mcp` | `false` | Claude Code のグローバル設定にあるユーザースコープの `mcpServers` を `--mcp-config` で渡します。対象は `~/.claude.json`、`CCPORT_SHARE_BASE` を指定した場合は `<共有元>/.claude.json` です。サーバー定義にトークンが含まれることがあるため、ファイルはコピーせずパスを渡します。ローカルスコープ（`--scope user` を付けずに `claude mcp add` したもの）は共有しません。現在のプロジェクトにローカルスコープのサーバーがあれば警告を表示します。OAuth を使うサーバーはプロファイル内で認証し直す必要があります。 |

プロファイル自身の `settings.json` に予約キー（`apiKeyHelper` や `env` 内の `ANTHROPIC_*` など）がある場合、Claude Code がそれをそのまま読むことになるため、ccport は設定の読み込み元をすべて無効にして警告を表示します。このときプロファイルの skills・agents・commands は読み込まれません。hooks を無効にする設定（`disableAllHooks`・`allowManagedHooksOnly`。`--settings` で渡したものを含む）、`permissions.defaultMode = "bypassPermissions"`、プロファイルの `settings.json` にある文字列以外の `env` の値（Claude Code は文字列しか受け付けず、ccport は文字列に変換して渡すため）、`--bare`・`--safe-mode` オプション、プロファイルの `settings.json` と同じ変数を設定する `--settings` の `env`（明示した値を優先させるため）も同じ扱いです。Claude Code はセッション中にユーザー設定を読み込み直すため、ccport はそのファイルに予約キーを加える変更を止める `ConfigChange` フックも登録します。プロジェクトの設定・skills・`.mcp.json` は読み込みません。`ccport mcp` による委譲は、常に設定の読み込み元と MCP サーバーなしで実行します。Anthropic アカウントでのログインに依存する組み込み機能や claude.ai のコネクタは、通常の Claude Code と異なる場合があります。

### モデルスロットの個別割り当て

managed launch は OpenAI model catalog を暗黙に取得しません。単独 OpenAI の初回利用前に `ccport auth login --provider openai --profile openai`、続けて `ccport models --profile openai --refresh` を実行してください。Mixed で OpenAI model を選ぶ前にも対象 profile の明示 refresh が必要です。`config.toml` では、`main`・`subagent`・`small` を維持したまま `fable`・`opus`・`sonnet`・`haiku` を個別に指定できます。次は `mixed` の例で、GLM の静的ロール割り当ては初期 fallback に限ります。利用可能なモデルがある場合、OpenAI は動的に選択します。初期設定の `[profiles.mixed]` 内にある `slots = { ... }` 行を削除してから、下の表をファイル末尾に追加してください。

```toml
[profiles.mixed.slots]
main = 'glm:glm-5.4'
subagent = 'inherit'
small = 'glm:glm-5.4'
fable = 'glm:glm-5.4'
opus = 'claude-opus-5-5'
sonnet = 'glm:glm-5.4'
haiku = 'glm:glm-5.4'
```

`CCPORT_DEFAULT_FABLE_MODEL`・`CCPORT_DEFAULT_OPUS_MODEL`・`CCPORT_DEFAULT_SONNET_MODEL`・`CCPORT_DEFAULT_HAIKU_MODEL` は対応する TOML 設定より優先します。どちらも指定しなければ、`fable` / `opus` は `main`、`sonnet` は `subagent`（`inherit` なら `main`）、`haiku` は `small` を使います。ローカルカタログとスロットの解決結果は `ccport models --profile mixed` で確認できます。

Claude を含むプロファイルでは、`claude_models` で許可リストを指定していなければ、カタログの更新を待たずに正規形式の `claude-*` ID をスロットや `--model` に指定できます。GLM を含むプロファイルも正規形式の `glm:glm-*` ID を受け付けます。ただし、`glm:glm-5.2-highspeed` は、この ID を指すエイリアスを設定して明示的に有効化する必要があります。カタログにない ID は、利用可否を確認せずにプロバイダーへ渡します。カタログにない GLM モデルをダイレクトモードで使う場合は、対応する effort レベルが不明なため `--effort none` を指定してください。OpenAI モデルは引き続き、更新した SIWC カタログに基づいて解決します。

キャッシュ済みの OpenAI モデルのうち、優先処理に対応するものは `openai:<slug>-fast` としても表示されます。対応情報がない場合も従来どおり `-fast` を表示します。同じ上流モデルを呼び、Responses リクエストに `service_tier = "priority"` を付けます（例：`sonnet = 'openai:gpt-6-luna-fast'`）。サーバーが掲載した slug は上書きせず、すでに `-fast` で終わる slug からは派生させません。Sign in with ChatGPT では `"priority"` を要求しても、上流の応答が `service_tier = "default"` を返すことがあります。プランの利用量への計上は [Usage ページ](https://chatgpt.com/settings/usage)で確認してください。

### GLM 単独プロファイルの自動コンパクト

Claude Code 2.1.323 以降では、ccport は GLM 単独プロファイルの自動コンパクト用ウィンドウをモデル別に設定します。たとえば `glm-5.4` は 800,000、`glm-5-turbo` は 160,000 トークンです。`/model` で切り替えた後は新しいモデルの値が使われます。`/autocompact` で現在の値を確認できます。これは実際の発動トークン数ではありません。

旧バージョンの Claude Code、`--bare`・`--safe-mode` での起動、MCP 委譲、または `CCPORT_MAX_CONTEXT_TOKENS`・`CCPORT_COMPACT_WINDOW` で全体の上限を明示した場合は、従来のプロセス単位の設定を使います。混在プロファイルの `auto_compact = "claude-only"` とは別の機能です。

### 委譲ポリシー（任意）

`[sharing]` の `agent_delegation_policy = true` で `PreToolUse` と `ConfigChange` のフックを登録します。起動時に `CCPORT_DELEGATION_AGENTS` をカンマ区切りで設定すると、列挙した agent への最上位からの委譲だけを許可します。一覧が空の場合は委譲を拒否し、ネスト深度を確認できない呼び出しやセッション中の設定変更も拒否します。Claude Code 自体の権限を付与する機能ではありません。

## 利用条件と未検証事項

- **Z.AI Coding Plan:** Coding Plan の利用条件は公式に対応するツール・用途に制限される場合があります。統合 proxy、GLM 直結、第三者ツールでの委譲が契約上許可されるとは ccport は表明しません。最新の[公式ツール対応情報](https://docs.z.ai/devpack/tool/others)と契約を確認してください。技術的互換性は利用許可を意味せず、`doctor` の注意表示も許可の証明ではありません。
- **Claude:** Claude サブスクリプション、Claude Code、passthrough、委譲の利用は適用される各社の規約に従ってください。ccport は認証を複製しませんが、passthrough 中の通信は proxy を通過します。
- **OpenAI SIWC:** 技術的な互換性は提供者の利用許可・承認を意味しません。SIWC は管理下の `launch` と MCP（`ManagedLaunch`）で利用でき、単独 `serve` は拒否します。[Sign in with ChatGPT の利用規約](https://openai.com/policies/sign-in-with-chatgpt-terms/)を確認し、必要な許可は別途取得してください。承認済みとは表明しません。`openai` profile は `source = "siwc"` を使い、v2 の既定 profile は `openai` です。
- **実上流未検証:** 自動テストはスタブやローカル fixture を使い、有料 API や実アカウントには接続しません。実サービスに対する全 provider・全モデルの動作、各サービスからの承認、契約適合性は未検証です。テスト通過を実上流の動作確認やサービス提供者による承認と読み替えないでください。

実機で確認する際は、許可されたアカウントと非機密データを使い、(1) 各単独プロファイルでのログイン・起動、(2) GLM 直結のモデル・effort・実効コンテキスト窓、(3) Claude 直結のまま行う MCP 委譲と再開、(4) 混在の `/model` を使った各方向の切替を個別に検証してください。動作した Claude Code のバージョンと契約プランも記録し、互換性を確認できた範囲を明示してください。

## v0.1 から v0.2 への移行

v0.2 の設定は `schema_version = 2` です。旧 Codex の認証情報の移行、外部の Codex 認証ファイルの読み込み、旧 Bash 版の設定インポートは行いません。v0.1 の `config.toml` をバックアップして設定パスから退避してから、`ccport profiles init` を実行してください。新しい設定を確認して必要な GLM・Claude の設定を移し、`ccport auth login --provider openai`、`ccport models --profile openai --refresh` の順に実行します。初期化は既存の設定ファイルを上書きしません。旧認証情報を新しい設定ファイルに転記しないでください。

## セキュリティと報告

- credential、セッション、会話履歴、設定を共有・公開しないでください。鍵を issue、ログ、コマンド履歴に含めないでください。
- `auth login` / `logout` は ccport 所有の資格情報だけを更新します。外部認証ファイルは明示選択時の読み取り専用です。プロキシの秘密は診断出力に含めませんが、ローカル設定や共有 hooks/MCP のリスクは残ります。
- 脆弱性の疑いがある場合は、再現に実 credential や実データを含めず、公開 issue に秘密を書かないでください。

## テスト

Rust とインストーラーの検証は次の通りです。

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
bash -n install.sh
bash tests/install_test.sh
```

テストはモック上流、一時ディレクトリ、スタブ CLI、明確なダミー資格情報を使い、実アカウントや有料 API を利用しません。秘密スキャンは Gitleaks で行います。

## ライセンスと帰属

ccport のライセンスは [MIT](LICENSE) です。取り込んだ upstream コードの由来、固定リビジョンと MIT 許諾文は [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) を参照してください。別途導入する Claude Code、各 provider の CLI・サービスおよび依存クレートにはそれぞれのライセンスと利用条件が適用されます。
