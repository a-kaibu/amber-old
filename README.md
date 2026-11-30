# Amber

[日本語ドキュメント](https://a-kaibu.github.io/amber/) · [Amberソースを読む](https://a-kaibu.github.io/amber/source/)

Amberは、関数の型、契約、プロパティをソースに記述できるプログラミング言語です。構文解析器と検証器は [Amber 自身](compiler/compiler.amber) で実装しています。

## インストール

CI の Artifacts から、OS と CPU に合う `amber-portable-<arch>-<os>` をダウンロードします。Linux と Windows は x86-64 と ARM64、macOS は ARM64 に対応しています。展開した単一ファイルに、7 ターゲットのアプリケーション実行器が含まれます。Linux と macOS では `chmod +x amber-standalone` を実行します。Windows のファイル名は `amber-standalone.exe` です。 [GitHub Actions の CI](https://github.com/a-kaibu/amber/actions/workflows/ci.yml)

Linux・Windows（各 x86-64・ARM64）、macOS（ARM64）、WASI Preview 3 の配布版は、Amber コンパイラ自身を直接生成したコードで実行します。同じ実行ファイルをテンプレートにして、外部ツールチェーンなしで次世代を生成できます。 [自己コンパイルの手順](standalone/README.md)

以下の例はリポジトリのルートで実行します。`amber` には展開したバイナリのパスを指定します。

```sh
amber=/path/to/amber-standalone
"$amber" check examples/certified
"$amber" run examples/certified ledger.debit --args '[100,25]'
"$amber" build examples/certified -o build/ledger
```

請求サンプルは通常の `build` で実行可能な公開関数を一つの AOT 成果物にまとめます。実行時に JSON の `function` で関数を選びます。

```sh
"$amber" build examples/billing -o build/billing
printf '%s\n' '{"function":"ledger.debit","args":[100,25]}' | build/billing
```

Windows PowerShell では次のように実行します。

```powershell
$amber = 'C:\path\to\amber-standalone.exe'
& $amber check examples/certified
& $amber run examples/certified ledger.debit --args '[100,25]'
& $amber build examples/certified -o build/ledger.exe
```

### WebAssembly

CLI 向けの `wasm32-wasi` は WASI Preview 3 の Component を生成します。ブラウザ向けには `wasm32-browser` を指定します。`amber-portable-wasip3` には WASI Preview 3 上で動くコンパイラが入っています。

```sh
"$amber" build standalone/tests/truth.amber --target wasm32-wasip3 -o build/truth.component.wasm
wasmtime run build/truth.component.wasm
"$amber" build standalone/tests/truth.amber --target wasm32-browser -o build/truth.wasm
```

[スタンドアロン版の手順](standalone/README.md)に、初期実行器のソースビルド、ネイティブ・WASI・ブラウザ版の自己コンパイル、証明書、変更承認を記載しています。

[検証器の実装](compiler/verify)は型検査、証明義務の生成、検証済みプログラムの中間表現の生成を担当します。

## 契約付きプログラムを実行する

```sh
"$amber" check examples/verified/ledger.amber
"$amber" build examples/verified/ledger.amber -o build/debit
printf '%s' '{"function":"debit","args":[100,25]}' | build/debit
```

結果は `75` です。残高4から5を引く呼び出しは事前条件違反で終了します。[課金サンプル](examples/verified/ledger.amber)では、篩型、引き落としの事前・事後条件、分岐によって守られた関数呼び出しを検証します。[ストレージサンプル](examples/verified/storage.amber)では、書き込んだキーと書き換えなかったキーの両方を契約に記述しています。

[列挙型サンプル](examples/verified/outcome.amber)では、ペイロード付きの列挙値を返し、入れ子の `match` で篩型の情報を使います。

`run` で検証から実行まで行い、戻り値、シード、エフェクトのトレースをJSONで受け取れます。

```sh
"$amber" run examples/verified/ledger.amber debit --args '[100,25]' --seed 7
```

`sim.now()` と `sim.roll()` は、実行ごとに初期化される仮想時計と乱数を使います。保存した実行結果を `--replay FILE` で照合できます。

[シード範囲のテスト例](examples/verified/sampling_sim_test.amber)では、`simulate` が宣言済みのシナリオを実行し、`sweep` が指定した関数と引数で失敗する最初のシードを探します。

```sh
"$amber" simulate examples/verified/sampling.amber
"$amber" sweep examples/verified/sampling.amber below_limit --args '[98]' --start-seed 6 --seeds 10 --record build/failure.json
"$amber" run examples/verified/sampling.amber below_limit --args '[98]' --replay build/failure.json
```

[書き込み再試行の例](examples/verified/storage_retry.amber)では、1回目の書き込みに失敗しても、2回目に保存できることを試します。

```sh
"$amber" run examples/verified/storage_retry.amber retry --faults '[1]'
```

[協調スケジューリングの例](examples/billing/concurrency.amber)では、`sweep` がシード2で書き込みの競合を見つけ、`simulate` が再試行付きの処理を100シードで検査します。

```sh
"$amber" sweep examples/billing concurrency.racy_receipts --record build/race.json
"$amber" simulate examples/billing concurrency.receipt_write_retry
```

[レプリケーションの例](examples/billing/replication_sim_test.amber)は、送信遅延、分断、ノードの停止と復旧を組み合わせて検査します。

```sh
"$amber" simulate examples/billing replication.recover_replica
```

## 変更を検査する

標準のフォーマッターとリンターも同じ実行ファイルに含まれます。

```sh
"$amber" fmt .
"$amber" fmt . --check
"$amber" lint examples/billing --json
```

実装の隣に `*_test.amber` または `*_sim_test.amber` を置くと、所有する実装モジュールのテストとして読み込まれます。テストファイルにはモジュールヘッダーを書かず、`test`、`property`、`fuzz`、`simulation`、`benchmark` の中で `assert` を使います。名前に特別な接頭辞は不要です。 [在庫テストの例](examples/verified/inventory/inventory_test.amber)

```sh
"$amber" build examples/verified/inventory
"$amber" test examples/verified/inventory --filter reserve
"$amber" test examples/verified/inventory --kind simulation
"$amber" bench examples/verified/inventory --iterations 100
```

本番成果物にはテストファイルを含めません。`snapshot` と `gate` はテストファイルも読み込み、承認済みの宣言と比較します。

```sh
"$amber" snapshot examples/verified/ledger.amber build/ledger.approved
"$amber" gate examples/verified/ledger.amber build/ledger.approved build/ledger.ir
```

`snapshot` は検証済みの公開シグネチャと契約、篩型、プロパティ、テスト宣言を記録します。`gate` はベースラインとの一致、契約・プロパティの成立、承認済みテストの成功を確認します。出力を指定すると検証済み IR を書き出し、`run-ir` で実行できます。プロパティの失敗時は反例を、実行テストの失敗時はテスト結果を表示します。対象の変更から独立した場所に承認済みベースラインを保管してください。

`test --record FILE` は最初に失敗した単体テスト、プロパティ、fuzz、シミュレーションの入力・シード・障害計画を保存します。プロパティでは安全に実行できる反例をソルバーから取得します。`test --replay FILE` は現在の実装に対して記録した1ケースを実行します。

```sh
"$amber" test examples/verified/inventory --record build/failure.json
"$amber" test examples/verified/inventory --replay build/failure.json
```

`patch` は指定した関数の本体だけを置換し、候補に対して `gate` と同じ検査を実行します。`--body-hash` で現在の本体のハッシュを取得し、候補 JSON の `expected_body_hash` に指定します。ほかのキーは `function` と `body` です。`--write` を指定すると、すべての検査に成功した候補を保存します。

```sh
"$amber" snapshot examples/verified/inventory build/inventory.approved
"$amber" patch examples/verified/inventory --body-hash inventory.reserve
"$amber" patch examples/verified/inventory candidate.json --baseline build/inventory.approved
```

[現行の言語仕様](SPEC.md)に、受理する文法、状態の意味、検証の信頼範囲を記載しています。[添字型の例](examples/indexed/series.amber)では `Index` と `Vector` を、[取引の例](examples/linear/transaction.amber)では線形型と状態プロトコルを検証します。

```sh
"$amber" run examples/indexed series.final_sample
"$amber" protocols examples/linear
"$amber" run examples/linear checkout.pay --args '[42]'
"$amber" check examples/billing
"$amber" run examples/billing adapter.count_flags --args '[255]'
```

## ドキュメントサイト

Node.js 26 と pnpm を使います。サイトの仕様ページはリポジトリの仕様書から、ソース閲覧ページは `.amber` ファイルから生成します。

```sh
rustup target add wasm32-unknown-unknown
cd web
pnpm install --frozen-lockfile
pnpm --dir playground install --frozen-lockfile
pnpm dev
```

`pnpm build` で静的サイトとPlayground用のWasmを生成し、`pnpm test` でリンクと構文ハイライトを検査します。`node playground/test-wasm.mjs` でビルド済みのブラウザ用ワーカーを検査できます。

Playgroundは `/amber/playground/` にあります。検証コアの純粋な式を評価し、契約違反や生成したGoコードを表示できます。コンパイラとSMTソルバーはWeb Worker内で動きます。

## Go 互換

Go ソースへの変換と、候補の等価性検査はスタンドアロン版から実行できます。

```sh
"$amber" emit-go examples/certified build/ledger.go
"$amber" validate-go examples/certified build/ledger.go --strict
```

Go アプリケーションから呼ぶパッケージも生成できます。

```sh
mkdir -p build/ledgerpkg
"$amber" package examples/verified/ledger.amber ledgerpkg build/ledgerpkg/ledger.go
go test ./build/ledgerpkg
```

生成するパッケージは公開関数を `Amber_debit` のような名前で公開します。事前条件と篩型をGoとの境界で検査し、違反をGoの `error` として返します。外部のGoモジュールでは、ランタイムを依存関係に追加します。

### Go 互換ブートストラップ

旧バックエンドの再現には Go 1.27 を使います。篩型や契約を含むプログラムの検証には `z3` を PATH に置きます。

旧バックエンドの検査は Amber Legacy Go で実行します。旧実装、Go モジュール設定、互換ワークフローの変更時に自動で実行します。共通コンパイラやサンプルの変更を旧バックエンドでも確認する場合は、手動で実行できます。通常のビルド・検証・配布はスタンドアロン版 CI で実行します。 [Amber Legacy Go](https://github.com/a-kaibu/amber/actions/workflows/legacy-go.yml) · [スタンドアロン版 CI](https://github.com/a-kaibu/amber/actions/workflows/ci.yml)

```sh
go run ./bootstrap
go test ./bootstrap/...
```

同梱の Go シードから生成した第2世代と第3世代の Go 出力が一致したときに、`build/amber` または `build/amber.exe` を保存します。

### Go 互換の Wasm を生成する

リポジトリのルートで実行します。契約付きのプログラムをビルドするにはZ3が必要です。

```sh
go run ./bootstrap -wasm build/amber.wasm -verify-wasm
go run ./bootstrap -wasm build/ledger.wasm -program examples/verified/ledger.amber
```

生成物はGoの `js/wasm` ターゲットを使います。コンパイラは `amberCompile(source)` を公開します。`-verify-wasm` を付けると Node.js でコンパイラ自身のソースを再コンパイルし、ネイティブ版の出力とバイト単位で比較してから成果物を保存します。

生成したプログラムは同じGoツールチェーンの `lib/wasm/wasm_exec.js` で初期化すると `amberRun(input)` を公開します。上の台帳なら `await amberRun('{"function":"debit","args":[100,25]}')` が `75` を返します。
