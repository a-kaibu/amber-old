---
title: 契約と変更の検証
description: 証明義務、ストレージの状態、gateによる変更受理。
---

## 契約と型

`requires` は呼び出す側が守る条件、`ensures` は実装が返り値や状態に対して守る条件です。`type Balance = Int where self >= 0;` と書くと、値が非負であることも検査対象にできます。

## 更新前と更新後の状態

```amber title="storage.amber"
fn write_and_read(key: Int, amount: Int, other: Int) -> Int
    effects {Storage}
    requires key != other;
    ensures result == amount;
    ensures state(key) == amount;
    ensures state(other) == old_state(other);
{
    let saved = sim.save(key, amount);
    return sim.load(key);
}
```

`state(other)` は終了時の値、`old_state(other)` は開始時の値です。異なるキーが保持されるかを、すべての初期ストレージについて検証します。

## 変更を承認する

```sh
"$amber" snapshot examples/verified/ledger.amber build/ledger.approved
"$amber" gate examples/verified/ledger.amber build/ledger.approved build/ledger.ir
```

`gate` は公開契約、篩型、プロパティ、テスト宣言をベースラインと照合し、実装の検証と承認済みテストの実行を行います。成功時に保存した IR は `run-ir` で実行できます。契約に反する入力が見つかると、ソース位置と反例を返します。

[検証が信頼する構成要素](../reference/specification/#受理と信頼範囲)
