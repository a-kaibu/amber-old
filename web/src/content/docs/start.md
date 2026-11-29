---
title: はじめる
description: スタンドアロンの Amber コンパイラをビルドし、契約付きプログラムを実行する。
---

## 処理系のビルド

初期の実行器をソースから作るには Rust を用意します。

```sh
git clone https://github.com/a-kaibu/amber.git
cd amber
cargo build --manifest-path standalone/Cargo.toml --release --locked
amber=standalone/target/release/amber-standalone
```

この実行器は、Go を起動せずに Amber ソースを検証して実行できます。Windows の実行ファイル名は `amber-standalone.exe` です。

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
"$amber" check examples/verified/ledger.amber
"$amber" run examples/verified/ledger.amber debit --args '[100,25]'
```

結果の JSON に `"result":75` が含まれます。残高を 4、金額を 5 に変えると、入力境界で事前条件違反になります。

[サンプル全体を読む](../source/examples/verified/ledger/)
