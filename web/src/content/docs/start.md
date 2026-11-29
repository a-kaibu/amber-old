---
title: はじめる
description: スタンドアロンの Amber を使い、契約付きプログラムをビルドして実行する。
---

## Amber を用意する

CI の Artifacts から、使用する OS と CPU に合った `amber-portable-<arch>-<os>` を取得します。Linux と Windows は x86-64 と ARM64、macOS は ARM64 に対応します。単一ファイルに 7 ターゲットのアプリケーション実行器が含まれます。Linux と macOS では展開後に `chmod +x amber-standalone` を実行します。Windows のファイル名は `amber-standalone.exe` です。 [GitHub Actions の CI](https://github.com/a-kaibu/amber/actions/workflows/ci.yml)

リポジトリには、このページで使うサンプルが入っています。

```sh
git clone https://github.com/a-kaibu/amber.git
cd amber
amber=/path/to/amber-standalone
```

ソースから初期実行器を作る手順も公開しています。 [ソースからのビルド](https://github.com/a-kaibu/amber/tree/main/standalone)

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
"$amber" build examples/verified/ledger.amber -o build/debit
```

結果の JSON に `"result":75` が含まれます。残高を 4、金額を 5 に変えると、入力境界で事前条件違反になります。

[サンプル全体を読む](../source/examples/verified/ledger/)

## WebAssembly を生成する

`wasm32-wasip3` と `wasm32-wasi` は WASI Preview 3 の Component を出力します。`wasm32-browser` はブラウザ向けのモジュールを出力します。

```sh
"$amber" build standalone/tests/truth.amber --target wasm32-wasip3 -o build/truth.component.wasm
wasmtime run build/truth.component.wasm
```
