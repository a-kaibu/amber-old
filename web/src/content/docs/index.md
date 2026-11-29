---
title: Amber
description: 型と契約を記述し、実装の変更を検証するプログラミング言語。
template: splash
hero:
  title: 型と契約で、<br />実装を検証する。
  tagline: Amberは、事前条件・事後条件・プロパティを明示し、プログラムの変更がその約束を守るかを検査するプログラミング言語です。
  image:
    html: |
      <figure class="amber-hero-code">
        <figcaption><span class="amber-mark" aria-hidden="true"></span>ledger.amber</figcaption>
        <pre><code><span class="amber-keyword">type</span> Balance = Int
          <span class="amber-keyword">where</span> self &gt;= <span class="amber-number">0</span>;

      <span class="amber-keyword">fn</span> <span class="amber-function">debit</span>(
          balance: Balance, amount: Int,
      ) -&gt; Balance <span class="amber-keyword">effects</span> {}
          <span class="amber-keyword">requires</span> amount &gt;= <span class="amber-number">0</span>;
          <span class="amber-keyword">requires</span> balance &gt;= amount;
          <span class="amber-keyword">ensures</span> result ==
              balance - amount;
      {
          <span class="amber-keyword">return</span> balance - amount;
      }</code></pre>
      </figure>
  actions:
    - text: はじめる
      link: /amber/start/
      icon: right-arrow
    - text: 言語仕様
      link: /amber/reference/specification/
      variant: secondary
    - text: Playground
      link: /amber/playground/
      variant: minimal
---

<div class="amber-links">
  <a href="/amber/verification/">
    <strong>検証と変更の承認</strong>
    <span>契約の反例を読み、承認済みの仕様を gate で守る。</span>
  </a>
  <a href="/amber/source/">
    <strong>Amberで書いた処理系を読む</strong>
    <span>字句解析、型検査、SMT、Go生成をソースでたどる。</span>
  </a>
</div>
