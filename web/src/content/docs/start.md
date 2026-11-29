---
title: はじめる
description: Go 1.27でAmberをビルドし、契約付きプログラムを実行する。
---

## 処理系のビルド

Go 1.27を用意します。契約を検証する場合は `z3` がPATHから実行できるようにします。

```sh
git clone https://github.com/a-kaibu/amber.git
cd amber
go run ./bootstrap
```

初期シードからコンパイラを作り、そのコンパイラで自身のAmberソースを再コンパイルします。第2世代と第3世代のGo出力が一致すると `build/amber` が生成されます。Windowsでは `build/amber.exe` です。

## 課金サンプルを試す

```amber title="ledger.amber"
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

```sh
./build/amber check examples/verified/ledger.amber
./build/amber examples/verified/ledger.amber build/ledger.go
go build -o build/ledger build/ledger.go
echo '{"function":"debit","args":[100,25]}' | ./build/ledger
```

結果は `75` です。Windows PowerShellでは実行ファイルに `.exe` を付けます。残高を4、金額を5に変えると、入力境界で事前条件違反になります。

[サンプル全体を読む](../source/examples/verified/ledger/)
