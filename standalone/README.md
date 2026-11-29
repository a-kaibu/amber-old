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

この実行器の対象は構造体、関数、任意精度整数、真偽値、バイト列です。契約付きアプリケーションの通常ビルド、製品版のネイティブ AOT、WASI Component、ブラウザ用モジュールは移植中です。
