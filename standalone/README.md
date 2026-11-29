# Amber ブートストラップ実行器

Amber の構文解析器が出力する IR を、ネイティブと WASI で実行する開発用ブートストラップです。ソースから実行器を作るときは Rust を使います。ビルド済み実行器だけでコンパイラのソースを再コンパイルし、生成した IR で次の世代を実行できます。

```sh
cargo build --manifest-path standalone/Cargo.toml --release --locked
rustup target add wasm32-wasip1
cargo build --manifest-path standalone/Cargo.toml --release --locked --target wasm32-wasip1

mkdir -p build
amber=standalone/target/release/amber-standalone
wasm=standalone/target/wasm32-wasip1/release/amber-standalone.wasm
"$amber" assemble compiler build/compiler.amber
"$amber" self-compile build/compiler.amber build/native.ir
node standalone/run-wasi.mjs "$wasm" self-compile build/compiler.amber build/wasi.ir
cmp build/native.ir build/wasi.ir
```

各 `self-compile` は同梱のシードから三世代の IR を生成し、第2世代と第3世代が一致した場合に出力を保存します。`emit-ir SOURCE OUTPUT` で単一モジュールのブートストラップ用構文をコンパイルし、`run-ir IMAGE` で `main(String) -> String` を実行できます。

実行器で構造体、関数、任意精度整数、真偽値、バイト列を扱えます。直接コード生成は、`main() -> Bool` から到達する純粋な真偽値の関数を対象に、Linux x86-64 ELF とブラウザ用 Wasm を生成します。ELF は Linux の終了システムコールを使い、`true` で終了コード 0 を返します。Wasm はインポートを持たず、`main()` から `true` を `1` として返します。

```sh
"$amber" build --target x86_64-linux standalone/tests/truth.amber -o build/truth
"$amber" build --target wasm32-browser standalone/tests/truth.amber -o build/truth.wasm
```

契約付きアプリケーションの通常ビルド、全ての型とエフェクトの AOT、WASI Component、残りのネイティブ形式は移植中です。

## 証明書

`certify` はプロジェクトの検証義務を再生成し、線形整数算術と真偽値の範囲で証明書を作ります。`audit` は同じ検証義務に証明書を照合し、充足例と線形不等式の矛盾を独立して検査します。両コマンドは外部ソルバーを起動しません。`--cache` から読み出した証拠も再検査してから使います。

```sh
"$amber" certify examples/certified build/ledger.proof.json --cache build/proof-cache
"$amber" audit examples/certified build/ledger.proof.json
```

現在の証明書形式は単一ファイルまたは実装モジュールを含むプロジェクトに対応します。非線形算術やストレージの配列を含む未対応の証明義務があれば、コマンドは失敗します。
