# Amber

Amber は、型と契約をソースに記述するプログラミング言語です。現在のセルフホスト処理系は [Amber のソース](compiler/compiler.amber) からビルドでき、[ブートストラップ仕様](compiler/SPEC.md) のプログラムを Go に変換します。

## セルフホスト版をビルドして使う

Go 1.18 以降があれば、リポジトリのルートで次を実行できます。Windows PowerShell での例です。

```powershell
go run ./bootstrap
.\build\amber.exe examples/bootstrap/receipt.amber build/receipt.go
go build -o build/receipt.exe build/receipt.go
[IO.File]::WriteAllText("$PWD/build/receipt.in", "balance=")
.\build\receipt.exe build/receipt.in build/receipt.out
Get-Content build/receipt.out
```

課金サンプルは残高 100 から 25 を引き、`balance=75` を出力します。macOS と Linux では、ビルドした実行ファイルの拡張子を省きます。Amber の実行ファイルと、そこから生成した実行ファイルは、引数なしなら標準入出力を使います。入力パスと出力パスを渡して実行することもできます。

`go run ./bootstrap` は、同梱の初期シードから Amber コンパイラを作り、そのコンパイラで同じソースを再コンパイルします。第2世代と第3世代のGo出力がバイト単位で一致すると、第2世代の実行ファイルを保存します。この手順に必要な言語ツールチェーンはGoです。`go test ./bootstrap/...` で再コンパイルと生成プログラムの実行を検査できます。

## Amber 0.18 の参照実装

以下は契約のSMT検証、エフェクト、シミュレーションを含む 0.18 の参照実装の使い方です。現在のセルフホスト版が受理する文法と型はブートストラップ仕様に記載しています。

Amber は、型と契約をソースに書き、実装を検証してから実行するプログラミング言語の PoC です。[言語仕様](SPEC.md) · [課金サンプル](examples/billing/ledger.amber)

```amber
module ledger layer domain;

type Balance = Int where self >= 0;
type Amount = Int where self > 0;

fn debit(balance: Balance, amount: Amount) -> Balance
    effects {}
    requires balance >= amount;
    ensures result == balance - amount;
{
    return balance - amount;
}
```

引数には名目的な篩型を使っています。引き落とし額が残高以下であることを呼び出し先に入る前に確認し、差額を返すことと、戻り値が非負であることを SMT で検証します。課金サンプルには列挙型の網羅的な `match`、モジュールをまたぐ契約、仮想時計と乱数も含まれています。

## 課金プログラムを動かす

Python 3.11 以降と、ネイティブプログラムを作る場合は Go 1.18 以降が必要です。以下は Windows PowerShell で実行できます。

```powershell
python -m venv .venv
$amberPython = ".\.venv\Scripts\python.exe"
& $amberPython -m pip install -r requirements.txt
& $amberPython -m amber run examples/billing checkout.pay --args '[100,25]' --seed 7
& $amberPython -m amber build examples/billing -o build/billing.go
go run build/billing.go -seed 7 checkout.pay 100 25
```

両方で残高 `75` が得られます。トレースには `sim.now → 1700000000`、`sim.roll → 98` が並びます。入力を残高 `4`、金額 `5` にすると、残高 `4` と空のトレースを返します。

[`checkout.attempt`](examples/billing/checkout.amber) は、課金成功時に新しい残高・時刻・監査用サンプルを持つ `Paid(Receipt)`、残高不足時に元の残高を持つ `Declined(Balance)` を返します。`match` でタグと中の値を取り出せます。

同じモジュールの `authorize` は標準型 `Result<Receipt, Balance>` を返し、`successful_receipt` はジェネリック関数 `forget_error<T, E>` を使って `Option<Receipt>` に変換します。型引数を指定した呼び出しの例は `forget_error::<Receipt, ledger.Balance>(authorization)` です。

```powershell
& $amberPython -m amber run examples/billing checkout.attempt --args '[100,25]' --seed 7
go run build/billing.go -seed 7 checkout.attempt 4 5
```

## Go の外部関数を使う

[`adapter.amber`](examples/billing/adapter.amber) は `math/bits.OnesCount64` を型と契約付きで宣言しています。次の例は、Goコンパイラで実行ファイルを作り、`uint64` の最大値を渡したときの呼び出しを記録してAmberのインタープリタで再生します。

```powershell
& $amberPython -m amber build examples/billing -o build/billing.go --binary build/billing.exe
.\build\billing.exe adapter.enabled_flags 18446744073709551615 |
  Set-Content -Encoding utf8 build/foreign-run.json
& $amberPython -m amber run examples/billing adapter.enabled_flags --args '[18446744073709551615]' --foreign-trace build/foreign-run.json
```

外部呼び出しは `64` を返し、`enabled_flags` の結果は `true` になります。篩型や事後条件を破る `checked` 宣言の結果は境界で拒否されます。 [Go標準ライブラリの仕様](https://pkg.go.dev/math/bits#OnesCount64)

## 並行処理の失敗を再現する

[`concurrency.amber`](examples/billing/concurrency.amber) には二つの処理が同じ領収書カウンターを読む例があります。読み取りと書き込みが別のスケジューリング単位の場合、シード `2` で更新が一件失われます。

```powershell
& $amberPython -m amber sweep examples/billing concurrency.racy_receipts --seeds 100 --record build/lost-receipt.json
& $amberPython -m amber run examples/billing concurrency.racy_receipts --replay build/lost-receipt.json
& $amberPython -m amber simulate examples/billing
```

最初のコマンドは不変条件違反を報告して終了コード `1` を返し、二つ目は同じシードとトレースを再現します。三つ目はソースで宣言されたテストを実行します。修正版は、一つのスケジューリング単位で更新を行い、最初の書き込みに失敗しても再試行します。宣言された100シードで、領収書カウンターが `2` になることを確認します。

[`replication.amber`](examples/billing/replication.amber) は遅延、分断、レプリカの停止と復旧を再現します。分断解除後の配達、停止で失われる揮発状態と受信待ちデータ、復旧後も読める永続ストレージを一つのシナリオで検査します。

```powershell
& $amberPython -m amber simulate examples/billing replication.recover_replica
& $amberPython -m amber build examples/billing -o build/billing.go --binary build/billing.exe
$faultPlan = '{"delay":[[1,2]],"partition":[[1,2,3,5]],"crash":[[2,7,9]]}'
.\build\billing.exe -faults $faultPlan replication.replication_recovers |
  Set-Content -Encoding utf8 build/replica-run.json
& $amberPython -m amber run examples/billing replication.replication_recovers --replay build/replica-run.json
```

## 実装候補を検証する

```powershell
$baseline = "examples/billing/baseline.json"
& $amberPython -m amber gate examples/billing --baseline $baseline
& $amberPython -m amber patch examples/billing examples/patches/debit-good.json --baseline $baseline
& $amberPython -m amber --json patch examples/billing examples/patches/debit-bad.json --baseline $baseline
```

最初のパッチは差額を計算する過程を `let` に分け、検証を通過します。足し算に書き換える二つ目のパッチは `E_POSTCONDITION` と反例を返します。`patch` の既定は検証のみです。書き込む場合は `--write` を指定します。パッチの作成に必要な本体ハッシュは `inspect` で取得できます。

新しいプロジェクトでは、モジュールを置くディレクトリに [ポリシー](examples/billing/policy.json) を用意します。承認済みのソースから `snapshot PROJECT --baseline PATH` でベースラインを作り、CI の `gate` に渡します。診断の JSON 形式はサブコマンドの前に `--json` を付けて選択します。

契約改訂をレビューするときは、`compare NEW_PROJECT PREVIOUS_PROJECT` で既存の呼び出し側にとって互換かを確認できます。事前条件を強めた場合や事後条件を弱めた場合は、失われた保証を示す反例が得られます。

## 生成された証明書を独立に検査する

[`examples/certified`](examples/certified/ledger.amber) の引き落とし処理は全証明義務を厳格モードで検査できます。

```powershell
& $amberPython -m amber certify examples/certified -o build/certified.proofs.json --strict
& $amberPython -m amber audit examples/certified build/certified.proofs.json --strict
```

`audit` はSMTソルバーを呼び出さずに証明書を照合します。課金サンプルの全47件も厳格モードで検査できます。以下はベースライン保護と証明書検査を組み合わせる例です。

```powershell
& $amberPython -m amber certify examples/billing -o build/billing.proofs.json --strict
& $amberPython -m amber gate examples/billing --baseline examples/billing/baseline.json --certificate build/billing.proofs.json
```

## 実装を変更しながら検証する

```powershell
& $amberPython -m amber lint examples/certified
& $amberPython -m amber check examples/certified --cache build/verify-cache
& $amberPython -m amber check examples/certified --cache build/verify-cache
```

`lint` は型・エフェクト・レイヤー制約までを調べます。`check` は契約まで検証します。キャッシュが空ならこのサンプルは8件の義務をSMTで検査します。2回目は保存された証明書を照合し、SMT問い合わせを省略します。`patch`、`gate`、`build` にも同じキャッシュを指定できます。

## 型と事前条件からテスト入力を作る

[`ledger.debit_conserves_amount`](examples/billing/ledger.amber) は、残高と金額の篩型を満たし、残高が金額以上になる入力を64件実行します。残高と金額が等しくなる境界も含まれます。

```powershell
& $amberPython -m amber test examples/billing --record build/regression.json
& $amberPython -m amber spec-check examples/billing ledger.debit
```

テストに失敗すると `--record` が具体的な入力とシードを保存します。修正後は `amber test examples/billing --replay build/regression.json` で同じ入力を再実行できます。`spec-check` は、一つの入力に対して契約が複数の戻り値を許す場合、その組を表示します。

## 生成したGoの意味を検査する

```powershell
& $amberPython -m amber build examples/certified -o build/certified.go --binary build/certified.exe --validate-go
& $amberPython -m amber validate-go examples/certified build/certified.go --strict
```

Goソースをパースし、各対象関数の戻り値やランタイム呼び出しの順序・引数がAmberの実装と異なる入力をSMTで探します。列挙型やパターンマッチ、並行処理の合流、Go外部関数のABI変換と契約チェックも検査します。外部ライブラリの実装は境界の外にあります。課金サンプルも `build --validate-go` で全関数を検査できます。

## 取引トークンを線形型で表す

[`transaction.amber`](examples/linear/transaction.amber) には `Open` と `Committed` があり、`commit` は `Open` のトークンを消費して `Committed` を返します。既に消費したトークンを二度使ったり、`Committed` を再び `commit` に渡したりすると、コンパイル時に拒否されます。

```powershell
& $amberPython -m amber run examples/linear checkout.pay --args '[42]'
& $amberPython -m amber build examples/linear -o build/linear.go --binary build/linear.exe --validate-go
.\build\linear.exe checkout.pay 42
```

## 値に依存する添字とベクトル長を使う

[`series.amber`](examples/indexed/series.amber) では、`last_index(length)` が `Index<length>` を返し、`Vector<T, 2>` と `Vector<T, 1>` の連結結果の型は `Vector<T, 3>` になります。添字が範囲内であることは、呼び出しとベクトルアクセスの両方で検証します。

```powershell
& $amberPython -m amber run examples/indexed series.final_sample
& $amberPython -m amber build examples/indexed -o build/indexed.go --binary build/indexed.exe --validate-go
.\build\indexed.exe series.final_sample
```

両方の結果は `30` です。`series.sample` へ添字 `3` を渡すと、外部入口で事前条件違反として拒否されます。

## 取引プロトコル全体を検査する

[`Payment`](examples/linear/transaction.amber) は、線形の取引トークンが `Open` からコミットまたはキャンセルの終端に進むプロトコルです。禁止状態、行き止まり、循環への経路を検査し、到達可能な状態に実行できる操作が残っていることをSMTで確かめます。

```powershell
& $amberPython -m amber protocols examples/linear
& $amberPython -m amber certify examples/linear --strict -o build/linear.proofs.json
& $amberPython -m amber audit examples/linear build/linear.proofs.json --strict
```

## テスト

```powershell
& $amberPython -m unittest discover -s tests -v
```

Go が利用できる場合は、生成したネイティブ実行ファイルの戻り値とエフェクトの順序をインタープリタと照合します。検証による拒否、反例、ベースライン保護、型付きの穴からの修正もテストに含まれます。
