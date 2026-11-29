# Amber

[日本語ドキュメント](https://a-kaibu.github.io/amber/) · [Amberソースを読む](https://a-kaibu.github.io/amber/source/)

Amberは、関数の型、契約、プロパティをソースに記述できるプログラミング言語です。構文解析器と検証器は [Amber 自身](compiler/compiler.amber) で実装しています。

## スタンドアロン版

Rust で初期の実行器を作ります。実行器は配布されたバイナリだけで、対応する Amber プログラムの検証・実行、ネイティブと Wasm のビルド、コンパイラの再コンパイルができます。

```sh
cargo build --manifest-path standalone/Cargo.toml --release --locked
amber=standalone/target/release/amber-standalone
"$amber" check examples/certified
"$amber" run examples/certified ledger.debit --args '[100,25]'
"$amber" build standalone/tests/truth.amber --target wasm32-browser -o build/truth.wasm
```

[スタンドアロン版の手順](standalone/README.md)に、対応する入出力とターゲット、証明書、変更承認、ネイティブ・WASI・ブラウザ版の自己コンパイルを記載しています。

## Go 互換ブートストラップ

Go バックエンドを検査する場合は Go 1.27 を用意し、リポジトリのルートで実行します。篩型や契約を含むプログラムの検証には、別途 `z3` を PATH に置きます。

```powershell
go run ./bootstrap
go test ./bootstrap/...
```

ブートストラップは同梱のGoシードからコンパイラを作り、自身のAmberソースを再コンパイルします。第2世代と第3世代のGo出力が一致したときに、`build/amber.exe` を保存します。LinuxとmacOSの実行ファイルには拡張子が付きません。

[検証器の実装](compiler/verify)は型検査、SMT の証明義務生成、検証済みプログラムのコード生成を担当します。以下の `build/amber.exe` の例は Go 互換ブートストラップで作った実行ファイルを使います。

## 契約付きプログラムを実行する

```powershell
.\build\amber.exe check examples/verified/ledger.amber
.\build\amber.exe examples/verified/ledger.amber build/ledger.go
go build -o build/ledger.exe build/ledger.go
'{"function":"debit","args":[100,25]}' | .\build\ledger.exe
```

結果は `75` です。残高4から5を引く呼び出しは事前条件違反で終了します。[課金サンプル](examples/verified/ledger.amber)では、篩型、引き落としの事前・事後条件、分岐によって守られた関数呼び出しを検証します。[ストレージサンプル](examples/verified/storage.amber)では、書き込んだキーと書き換えなかったキーの両方を契約に記述しています。

[列挙型サンプル](examples/verified/outcome.amber)では、ペイロード付きの列挙値を返し、入れ子の `match` で篩型の情報を使います。

`run` で検証から実行まで行い、戻り値、シード、エフェクトのトレースをJSONで受け取れます。

```powershell
.\build\amber.exe run examples/verified/ledger.amber debit --args '[100,25]' --seed 7
```

`sim.now()` と `sim.roll()` は、実行ごとに初期化される仮想時計と乱数を使います。保存した実行結果を `--replay FILE` で照合できます。

[シード範囲のテスト例](examples/verified/sampling_sim_test.amber)では、`simulate` が宣言済みのシナリオを実行し、`sweep` が指定した関数と引数で失敗する最初のシードを探します。

```powershell
.\build\amber.exe simulate examples/verified/sampling.amber
.\build\amber.exe sweep examples/verified/sampling.amber below_limit --args '[98]' --start-seed 6 --seeds 10 --record build/failure.json
.\build\amber.exe run examples/verified/sampling.amber below_limit --args '[98]' --replay build/failure.json
```

[書き込み再試行の例](examples/verified/storage_retry.amber)では、1回目の書き込みに失敗しても、2回目に保存できることを試します。

```powershell
.\build\amber.exe run examples/verified/storage_retry.amber retry --faults '[1]'
```

[協調スケジューリングの例](examples/billing/concurrency.amber)では、`sweep` がシード2で書き込みの競合を見つけ、`simulate` が再試行付きの処理を100シードで検査します。

```powershell
.\build\amber.exe sweep examples/billing/concurrency.amber racy_receipts --record build/race.json
.\build\amber.exe simulate examples/billing/concurrency.amber receipt_write_retry
```

[レプリケーションの例](examples/billing/replication_sim_test.amber)は、送信遅延、分断、ノードの停止と復旧を組み合わせて検査します。

```powershell
.\build\amber.exe simulate examples/billing/replication.amber recover_replica
```

## 変更を検査する

実装の隣に `*_test.amber` または `*_sim_test.amber` を置くと、所有する実装モジュールのテストとして読み込まれます。テストファイルにはモジュールヘッダーを書かず、`test`、`property`、`fuzz`、`simulation`、`benchmark` の中で `assert` を使います。名前に特別な接頭辞は不要です。 [在庫テストの例](examples/verified/inventory/inventory_test.amber)

```powershell
.\build\amber.exe build examples/verified/inventory
.\build\amber.exe test examples/verified/inventory --filter reserve
.\build\amber.exe test examples/verified/inventory --kind simulation
.\build\amber.exe bench examples/verified/inventory --iterations 100
```

本番成果物にはテストファイルを含めません。`snapshot` と `gate` はテストファイルも読み込み、承認済みの宣言と比較します。

```powershell
.\build\amber.exe snapshot examples/verified/ledger.amber build/ledger.approved
.\build\amber.exe gate examples/verified/ledger.amber build/ledger.approved build/ledger.go
```

`snapshot` は検証済みの公開シグネチャと契約、篩型、プロパティ、テスト宣言を記録します。`gate` はベースラインとの一致、契約・プロパティの成立、承認済みテストの成功、成果物のビルドをすべて確認してから出力を書きます。プロパティの失敗時は反例を、実行テストの失敗時はテスト結果を表示します。対象の変更から独立した場所に承認済みベースラインを保管してください。

`test --record FILE` は最初に失敗した単体テスト、プロパティ、fuzz、シミュレーションの入力・シード・障害計画を保存します。プロパティでは安全に実行できる反例をソルバーから取得します。`test --replay FILE` は現在の実装に対して記録した1ケースを実行します。

```powershell
.\build\amber.exe test examples/verified/inventory --record build/failure.json
.\build\amber.exe test examples/verified/inventory --replay build/failure.json
```

`patch` は指定した関数の本体だけを置換し、候補に対して `gate` と同じ検査を実行します。`--body-hash` で現在の本体のハッシュを取得し、候補 JSON の `expected_body_hash` に指定します。ほかのキーは `function` と `body` です。`--write` を指定すると、すべての検査に成功した候補を保存します。

```powershell
.\build\amber.exe patch examples/verified/inventory --body-hash inventory.reserve
.\build\amber.exe patch examples/verified/inventory candidate.json --baseline build/inventory.approved
```

## Goから呼ぶ

```powershell
New-Item -ItemType Directory -Force build/ledgerpkg | Out-Null
.\build\amber.exe package examples/verified/ledger.amber ledgerpkg build/ledgerpkg/ledger.go
go test ./build/ledgerpkg
```

生成するパッケージは公開関数を `Amber_debit` のような名前で公開します。事前条件と篩型をGoとの境界で検査し、違反をGoの `error` として返します。外部のGoモジュールでは、ランタイムを依存関係に追加します。

[現行の言語仕様](SPEC.md)に、受理する文法、状態の意味、検証の信頼範囲を記載しています。[添字型の例](examples/indexed/series.amber)では `Index` と `Vector` を、[取引の例](examples/linear/transaction.amber)では線形型と状態プロトコルを検証します。

```powershell
.\build\amber.exe run examples/indexed series.final_sample
.\build\amber.exe protocols examples/linear
.\build\amber.exe run examples/linear checkout.pay --args '[42]'
.\build\amber.exe check examples/billing
.\build\amber.exe run examples/billing adapter.count_flags --args '[255]'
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

### Go 互換の Wasm を生成する

リポジトリのルートで実行します。契約付きのプログラムをビルドするにはZ3が必要です。

```sh
go run ./bootstrap -wasm build/amber.wasm -verify-wasm
go run ./bootstrap -wasm build/ledger.wasm -program examples/verified/ledger.amber
```

生成物はGoの `js/wasm` ターゲットを使います。コンパイラは `amberCompile(source)` を公開します。`-verify-wasm` を付けると Node.js でコンパイラ自身のソースを再コンパイルし、ネイティブ版の出力とバイト単位で比較してから成果物を保存します。

生成したプログラムは同じGoツールチェーンの `lib/wasm/wasm_exec.js` で初期化すると `amberRun(input)` を公開します。上の台帳なら `await amberRun('{"function":"debit","args":[100,25]}')` が `75` を返します。

Playgroundは `/amber/playground/` にあります。検証コアの純粋な式を評価し、契約違反や生成したGoコードを表示できます。コンパイラとSMTソルバーはWeb Worker内で動きます。
