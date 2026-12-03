# Amber ブートストラップ実行器

Amber の構文解析器が出力する IR を、ネイティブと WASI で実行する開発用ブートストラップです。ソースから実行器を作るときは Rust を使います。ビルド済み実行器だけでコンパイラのソースを再コンパイルし、生成した IR で次の世代を実行できます。

```sh
cargo build --manifest-path standalone/Cargo.toml --release --locked
rustup target add wasm32-wasip3
cargo build --manifest-path standalone/Cargo.toml --release --locked --target wasm32-wasip3

mkdir -p build
amber=standalone/target/release/amber-standalone
wasm=standalone/target/wasm32-wasip3/release/amber-standalone.wasm
"$amber" assemble compiler build/compiler.amber
"$amber" self-compile build/compiler.amber build/native.ir
wasmtime run --dir . "$wasm" self-compile build/compiler.amber build/wasi.ir
cmp build/native.ir build/wasi.ir
```

WASI 版の作成には Rust 1.100 以降を使います。コンパイラは Wasmtime 51 で実行できます。7 ターゲットの実行器を内蔵したビルド済みコンポーネントは、GitHub Actions の `amber-portable-wasip3` 成果物に入っています。

`self-compile` は、実行中の AOT コンパイラが自分自身と同じ IR を出力した場合、その一致で固定点を確認します。比較に使う IR の SHA-256 は AOT リンク時に記録されます。`self-compile SOURCE OUTPUT --require-aot` はこの確認ができたときに出力を保存します。通常の `self-compile` では、ソースの変更後や初期実行器からの起動時に、生成した IR を実行して次の世代を作り、第2世代と第3世代の一致を確認します。`emit-ir SOURCE OUTPUT` で単一モジュールのブートストラップ用構文をコンパイルし、`run-ir IMAGE` で `main(String) -> String` を実行できます。

`self-compile SOURCE OUTPUT --aot --target TARGET` は、ソースを Amber IR に変換するブートストラップコンパイラを直接生成します。Linux・Windows（各 x86-64・ARM64）、macOS（ARM64）、WASI Preview 3 の生成物は標準入出力を使います。`wasm32-browser` の生成物には、`browser.mjs` の `application` 操作でソースを渡すと IR が返ります。次の例では、生成物を使ってコンパイラの全ソースを再コンパイルします。

```sh
"$amber" self-compile build/compiler.amber build/amber-bootstrap --aot --target x86_64-linux
build/amber-bootstrap < build/compiler.amber > build/compiled-by-native.ir
"$amber" self-compile build/compiler.amber build/amber-bootstrap.wasm --aot --target wasm32-wasip3
wasmtime run build/amber-bootstrap.wasm < build/compiler.amber > build/compiled-by-wasi.ir
cmp build/compiled-by-native.ir build/compiled-by-wasi.ir
```

同じバックエンドはブートストラップ構文の `main(String) -> String` を持つプログラムにも使えます。標準入出力ではバイト列、ブラウザ API では UTF-8 文字列を受け渡します。レコードに入ったバイト列、結合・比較・切り出し、引用、整数のバイト列への変換に対応します。コンパイラ専用の `text.solve` は同梱の証明器を呼び出します。

`emit-core PROJECT OUTPUT` は型、契約、エフェクトを含む検証済みの実行 IR を JSON で保存します。`gate PROJECT BASELINE OUTPUT` が保存する IR も同形式です。`run-ir IMAGE` は実行ファイルと同じ引数形式でこの IR を実行できます。

GitHub Actions の `amber-portable-<arch>-<os>` 成果物から Linux と Windows の x86-64・ARM64 版、macOS の ARM64 版を取得できます。Linux 版は外部共有ライブラリを必要としません。Linux x86-64 版をソースから作る場合は `rustup target add x86_64-unknown-linux-musl` を実行し、Cargo に `--target x86_64-unknown-linux-musl` を指定します。

`link-compiler SOURCE TEMPLATE OUTPUT` は、先ほどの IR を既存のネイティブまたは WASI 実行器に組み込み、次世代のコンパイラ実行ファイルを生成します。生成時に外部コンパイラやリンカーを起動しません。テンプレートのランタイムが組み込まれ、Amber のコンパイラ部分はその中で IR として動きます。

```sh
"$amber" link-compiler build/compiler.amber "$amber" build/amber-next
wasmtime run --dir . "$wasm" link-compiler build/compiler.amber "$wasm" build/amber-next.wasm
```

`link-compiler SOURCE TEMPLATE OUTPUT --aot` は、ネイティブと WASI Preview 3 の CLI やブラウザ用モジュールに Amber コンパイラの直接生成コードをリンクします。生成した CLI は `check`、`certify`、`audit`、`build` から Amber のコンパイラコードを呼び出し、証明キャッシュと独立した証明書検査を使えます。配布された AOT 版そのものをテンプレートにして、次世代をリンクできます。

ソースを変更した後も、AOT 版から `link-compiler --aot` で次の世代を作れます。新しい版で同じソースを `self-compile ... --require-aot` に渡すと、生成済みの IR と再コンパイルの結果が一致するか確認できます。

```sh
sh standalone/build-compiler-template.sh x86_64-linux build/linux-template
sh standalone/build-compiler-template.sh wasm32-wasip3 build/preview3-template.wasm
"$amber" link-compiler build/compiler.amber build/linux-template build/amber-aot --aot
"$amber" link-compiler build/compiler.amber build/preview3-template.wasm build/amber-aot.wasm --aot
build/amber-aot check examples/billing
wasmtime run --dir . build/amber-aot.wasm build examples/billing --aot --entry adapter.count_flags
build/amber-aot link-compiler build/compiler.amber build/amber-aot build/amber-next-aot --aot
cmp build/amber-aot build/amber-next-aot
```

Windows では PowerShell で `./standalone/build-windows-template.ps1 x86_64-windows build/compiler-template.exe` を実行してテンプレートを作り、`link-compiler` に渡します。ARM64 の場合はターゲットを `aarch64-windows` にします。macOS ではシェルスクリプトに `aarch64-macos` を渡します。Amber はリンク時に Mach-O のアドホック署名を生成します。

Windows で Rust の GNU LLVM ツールチェーンと `rust-mingw` を使う場合は、PowerShell で `$env:CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_LINKER = 'rust-lld'` を設定し、テンプレート作成時に `-RustAbi gnullvm` を指定します。 [Rust の Windows GNU LLVM ターゲット](https://doc.rust-lang.org/rustc/platform-support/windows-gnullvm.html)

Windows から Wasm のコンパイラテンプレートを作る場合は、PowerShell で `./standalone/build-wasm-template.ps1 wasm32-wasip3 build/preview3-template.wasm` を実行します。ブラウザ向けには `wasm32-browser` を指定します。

テンプレートをソースから用意する工程では Rust とターゲットのリンカーを使います。GitHub Actions の `amber-portable-*` には、アプリ用の実行器を同梱した AOT 版が入ります。各実行ファイルから同じターゲットの次世代を生成できます。

`amber-portable-*` のコンパイラテンプレートは、AOT リンク用の小さな識別子を持ちます。初期実行器用の IR シードと 4 MiB の書き換え領域は、初期実行器だけに含まれます。配布版から次の世代を作るときは `link-compiler --aot` を使います。同じ構成のテンプレートをソースから作るには、シェルスクリプトに `--compact`、PowerShell スクリプトに `-Compact` を渡し、ビルド済みの初期実行器で最初の AOT リンクを実行します。

CI の `standalone-portable-clean-room` は、配布成果物の Linux x86-64 版と Preview 3 版を使います。ツールチェーンとネットワークのない環境で、両版が生成した次世代の一致、請求サンプルの AOT ビルドと実行、証明書、パッチ、失敗入力の再生を検査します。

`standalone-portable-windows-clean-room` は、Windows x86-64・ARM64 の配布版と Preview 3 版を Windows 上で検査します。配布版と Wasmtime、検証用のファイルを専用ディレクトリに置き、`PATH` を空にして両版を相互に AOT リンクします。生成した実行ファイルと IR の一致、証明キャッシュの共有、請求サンプルの実行とトレース、パッチの事前検証、記録したテスト入力の再生を確認します。

Preview 3 版で Linux や macOS 向けの実行ファイルを生成した場合は、ホストで `chmod +x OUTPUT` を実行してから起動します。WASI のファイルシステム API は Unix の実行権限をホストに委ねています。 [WASI Filesystem](https://github.com/WebAssembly/WASI/blob/main/proposals/filesystem/imports.md)

実行器で構造体、関数、任意精度整数、真偽値、バイト列を扱えます。`main() -> Bool` の AOT 成果物は標準入力を読みません。ネイティブと WASI Preview 3 は `true` を成功、`false` を失敗の終了状態として返します。ブラウザ用 Wasm の `main()` は `true` を `1`、`false` を `0` で返します。エフェクト付きの入口では事前条件を評価してから本体を実行し、エフェクトや再生には型付き JSON コマンドと同じ実行器を使います。

純粋な関数の直接コード生成では、`Bool`、`Int`、それらを含む入れ子の構造体を扱います。構造体はフィールドに展開して関数の引数と戻り値に使います。WASI Preview 3 とブラウザ用 Wasm は任意精度の加減乗算と比較に対応します。Linux ELF、Windows PE、macOS Mach-O では中間値の範囲を検査し、符号付き 64 ビット、128 ビット、または 30 ビット単位に分けた固定幅の整数を使います。直接コード生成の範囲や命令数を超える場合も、通常のビルドは任意精度で動く実行器を組み込みます。

x86-64、ARM64、Wasm の直接コード生成は共通の型付き SSA を使います。短い純粋関数を呼び出し元に展開し、引数が定数なら任意精度で簡約します。到達しない分岐と関数を取り除きます。同じ純粋演算が繰り返される場合は、すべての到達経路で計算済みの値を再利用します。整数幅は、簡約後に実行時へ残る演算と値について検査します。値が使われる範囲をもとにスタックや Wasm のローカルを再利用します。

x86-64、ARM64、Wasm の関数本体は Amber でエンコードします。同じ命令セットを使うターゲット間で、制御フロー、呼び出し、整数演算のエンコーダを共有します。

直接コード生成では、引数と戻り値の表現、演算、呼び出し先、分岐がすべて同じ関数を一つにまとめます。ネイティブのリンクは、関数と命令の位置を確定してから呼び出しと分岐にアドレスを割り当てます。再配置が多い場合は、互いに重ならない出力範囲を並行して書き換えます。

`build --artifact-cache DIRECTORY` は、検証後の関数単位の命令エンコードと、リンク済みの実行ファイルを保存します。編集後も命令列が同じ関数のオブジェクトを使い、ネイティブの呼び出し先アドレスをリンク時に割り当てます。入力の IR、コンパイラ、ターゲット、実際に使うランタイムが一致すれば、リンク済みファイルを再利用します。破損した項目は再生成します。ビルドを管理するユーザーが書き込むディレクトリを指定してください。

`--target` を複数指定すると、検証済み IR を各ターゲットで共有します。ネイティブ版のコンパイラは利用可能な CPU に合わせてコード生成とリンクを並行して行います。出力ディレクトリには `x86_64-linux` や `wasm32-wasip3.wasm` など、ターゲット名のファイルを作ります。埋め込み実行器が必要なターゲットでは同梱の実行器を使います。Preview 3 ホストの設定でコンパイラの場所を解決できない場合は、公開した実行器のディレクトリを `--runtime-dir DIR` で指定できます。

ネイティブ版の `check` と `build` は、複数モジュールの型とレイヤーポリシーを共有して、各モジュールを並行検証できます。`emit-core` と `gate` の IR 出力にもこの検証経路を使います。ワーカーは同じ入力の字句解析と名前解決の結果を再利用します。診断と検証済み IR はファイル順に結合するため、逐次版と同じ結果になります。

プロジェクトとして読み込むソースは、ポリシーや同梱の依存モジュールを含めて最大 4 MiB です。`test` や `gate` で読み込むテストファイルもこの容量に含まれます。単一ファイルを指定して検証する場合の上限は 64 KiB です。

```sh
"$amber" build examples/certified --target x86_64-linux --target wasm32-wasip3 --out-dir build/dist
```

`test --cache DIRECTORY` は、独立に検査できる証明と決定論的なテスト結果を保存します。各テストはその入力、検証済みの実行プラン、推移的な呼び出し先が一致する場合に再利用します。`--record` はキャッシュからも失敗入力を出力でき、`--replay` と `gate` はテストを実行します。テストを管理するユーザーが書き込むディレクトリを指定してください。

ネイティブでは独立したテストを並行して実行します。結果の表示順と `--record` が選ぶ最初の失敗は、テスト名の順で決まります。

Linux ELF、Windows PE、macOS Mach-O、ブラウザ用 Wasm、WASI Preview 3 Component の組み立ては Amber で実装しています。Mach-O の署名に使うハッシュ計算は実行器が担当します。次世代のコンパイラにもこのリンカーが含まれます。

検証済みの純粋関数では、`Index` の範囲制約を証明し、固定長の `Vector` を構造体と同じ方式でコンパイルします。添字アクセス、結合、等価比較、パターン分解、型引数を具体化した呼び出しに対応します。列挙型はタグとフィールドへ展開し、線形型の所有権とプロトコルを検証してからコードを生成します。

`Vector<Option<Int>, 256>` のようにタグ付きの要素を持つベクターも直接生成できます。AOT で展開できるレコードは最大2,048スカラーフィールドです。検証済みプログラムを WASI Preview 3 またはブラウザ向けに生成するときは、展開後の引数と戻り値がそれぞれ1,000ワード以内なら Wasm の関数シグネチャで直接渡し、それを超える場合は線形メモリを介して渡します。線形メモリを使う自己末尾呼び出しは入力領域を再利用します。

型付きコマンドの AOT では、自己末尾再帰と、展開後の戻り値のワード列が一致する相互末尾再帰でフレームを再利用します。引数のワード数が異なる場合、ネイティブと線形メモリ経由の Wasm は再帰グループ内の最大幅を確保します。JSON に渡す引数は、呼び出す公開関数の宣言に従います。

```sh
"$amber" build --target x86_64-linux standalone/tests/truth.amber -o build/truth
"$amber" build --target aarch64-windows standalone/tests/truth.amber -o build/truth.exe
"$amber" build --target wasm32-wasi standalone/tests/truth.amber -o build/truth.component.wasm
wasmtime run build/truth.component.wasm
"$amber" build --target wasm32-browser standalone/tests/truth.amber -o build/truth.wasm
```

`build PROJECT` は実行中のプラットフォーム向けにビルドします。`wasm32-wasip3` は `wasm32-wasi` と同じ出力を生成します。直接コード生成の対象外では、検証済みの実行計画とスタンドアロン実行器を成果物に組み込みます。`--aot` を指定すると直接コード生成が可能な場合だけビルドします。

`self-compile --aot` と同じターゲットでは、整数・真偽値・文字列・列挙型・固定長ベクターを JSON で受け取り、結果も JSON で返すアプリケーションを直接生成できます。通常のビルドでは実行可能な公開関数を一つの成果物にまとめ、リクエストの `function` で呼び出し先を選びます。一つの公開関数を入口に指定する場合は `--aot --entry <公開関数名>` を使います。固定幅の実行経路では、許容される入力と中間値が符号付き 64 ビットに収まることをビルド時に確認します。型付き JSON 入口では、整数を任意精度で扱います。実行時は関数本体の前に、入れ子の値も含めて引数の篩型を検査し、続けて事前条件を評価します。ネイティブと WASI Preview 3 は標準入力で `function` と引数の配列 `args` を受け付けます。`seed` と `trace` は省略できます。ディレクトリのプロジェクトでは `function` にモジュール修飾名を指定します。

この経路では `Clock`、`Random`、`Storage` を使用できます。x86-64 と ARM64 の Linux では、これらのエフェクトを使う固定幅の JSON コマンドにシステムコール直結の小型ランナーを組み込みます。整数と `Bool` の引数を同じコマンドに指定でき、入力契約に従って実行します。生成された ELF は libc や動的ローダーを必要としません。時計と乱数は既定でシードから再現できる値を返し、`--wall-clock` と `--system-random` を指定すると実行ホストから値を取得します。`--storage FILE` を指定すると通常版と共通のスナップショットを読み書きします。固定幅の実行経路では、スナップショット内のキーと値も符号付き 64 ビットに収まる必要があります。リクエストの `"faults":{"write":[2]}` を使うと、証明が許す範囲で指定した回の書き込みを失敗させられます。

Linux の `--aot` では、公開関数すべてが固定幅で実行できる場合、一つの小型ランナーで各関数を呼び出せます。JSON の `function` で選択し、選んだ関数の引数の型と契約を検査します。WASI Preview 3 版のコンパイラからも同じ Linux ELF を生成できます。

これらのターゲットでは `Network` と `Process` にも対応します。既定のシミュレーターで遅延・分断・ノードのクラッシュを注入できます。ネイティブと WASI Preview 3 では `--network FILE` で UDP も利用できます。固定幅の実行経路では、受信値とノードローカルの値も符号付き 64 ビットの範囲で扱います。UDP の記録はソケットを開かずに再生できます。

`Schedule` を使う JSON コマンドもこれらのターゲットに直接生成できます。各レーンの処理をコンパイルし、通常版と同じスケジューラーがシードに応じて次の文を選びます。この経路はストレージのキー・値と中間の整数演算を任意精度で扱います。

`requires` の `state(key)` と `old_state(key)` は、入口と内部呼び出しの両方で実行時に評価します。参照した初期値は再生用の記録に含めます。AOT の整数範囲検査では、短絡評価と分岐ごとの比較条件を使います。

`"trace":true` で出力した記録は、通常版と AOT 版のどちらでも `--replay FILE` で再生できます。再生時は記録された初期ストレージ・時計・乱数を使い、実行したエフェクトの順序、引数、値と最終結果を照合します。再生中のストレージはメモリ上に保持します。

WASI Preview 3 上のコンパイラから Linux や macOS 向けの実行ファイルを生成した場合は、ホスト側で `chmod +x OUTPUT` を実行します。実行許可の設定にはホストのファイルシステム API を使います。[WASI 0.3 のファイルシステム仕様](https://github.com/WebAssembly/WASI/blob/v0.3.0/proposals/filesystem/wit/types.wit)

```amber
module command layer app;
type Balance = Int where self >= 0 && self <= 1000000;
fn main(balance: Balance, amount: Int) -> Int effects {}
    requires amount >= 0 && amount <= balance;
{ return balance - amount; }
```

```sh
"$amber" build command.amber --aot --target x86_64-linux -o build/command
printf '%s\n' '{"function":"main","args":[100,25]}' | build/command

"$amber" build command.amber --aot --target wasm32-wasip3 -o build/command.wasm
printf '%s\n' '{"function":"main","args":[100,25]}' | wasmtime run build/command.wasm
```

Linux の小型ランナーは `sh standalone/src/ir/aot/verified_command/rebuild.sh <x86_64-linux|aarch64-linux>` で更新します。Windows では `standalone/src/ir/aot/verified_command/rebuild.ps1` に `-Target` で Linux ターゲットを指定し、Zig 0.15.2、`rust-lld`、作業ディレクトリを渡します。ネットワークとノードを扱う Linux と macOS のランナーは `sh standalone/src/ir/aot/native_command/rebuild.sh <x86_64-linux|aarch64-linux|aarch64-macos>`、WASI Preview 3 のランナーは `sh standalone/src/ir/aot/wasi_command/rebuild.sh` で更新します。Windows のランナーは `./standalone/build-windows-template.ps1 x86_64-windows standalone/src/ir/aot/native_command/runner-x86_64.exe -CommandRuntime` を使います。ARM64 の場合はターゲットを `aarch64-windows`、出力ファイル名を `runner-aarch64.exe` にします。ランナーの再生成には各ターゲットの開発用ツールチェーンを使います。CI の Native command runners ワークフローは Linux と macOS のネイティブランナーを生成し、成果物として保存します。

Windows の PowerShell から Preview 3 のランナーを更新するには `./standalone/build-wasm-template.ps1 wasm32-wasip3 standalone/src/ir/aot/wasi_command/runner.wasm -CommandRuntime` を実行します。UDP 対応版は出力先を `standalone/src/ir/aot/wasi_command/network.wasm` にして `-Network` を追加します。ブラウザー版は `wasm32-browser` と `-CommandRuntime` を指定し、`standalone/src/ir/aot/wasi_command/browser.wasm` に出力します。

`init [DIRECTORY]` は最小の `policy.json` と `main.amber` を作成します。`run PROJECT` は成果物を作らずに、`build PROJECT` で生成する実行ファイルと同じ入口を実行します。`run PROJECT FUNCTION` で関数名、引数、シードを指定できます。

Wasm の任意精度演算を変更したら、同梱するバイトコードも更新します。

```sh
wasm-tools parse standalone/src/ir/aot/wide/integers.wat -o standalone/src/ir/aot/wide/integers.wasm
```

請求プロジェクトは、標準入力から公開関数名と引数を受け取る実行ファイルとして生成できます。`amber-portable` の各成果物には 7 ターゲット向けのアプリケーション専用実行器が含まれます。ソースから同じ構成を作る場合は、`amber-runtime-bundle` を展開し、`AMBER_RUNTIME_BUNDLE_DIR` に `amber-runtimes` の絶対パスを設定して Cargo でビルドします。実行器のファイルを個別に指定する場合は `--runtime-template` を使います。

Preview 3 のコンパイラは `wasmtime run --dir . ./amber-standalone.wasm build PROJECT` で動きます。`amber-standalone-<arch>-<os>` などの実行器を外付けする成果物では、コンパイラの隣に `amber-runtimes` を置くか、`--runtime-dir` でディレクトリを指定できます。同じターゲットの専用実行器が見つからない場合は、コンパイラ自身のランタイムを使います。

```sh
"$amber" build examples/billing -o build/billing
printf '%s' '{"function":"adapter.count_flags","args":[255],"trace":true}' | build/billing
"$amber" build examples/billing --target wasm32-wasip3 --runtime-template "$wasm" -o build/billing.wasm
printf '%s' '{"function":"adapter.count_flags","args":[255]}' | wasmtime run build/billing.wasm
```

## 証明書

`decreases` を使うと、再帰の終了性と事後条件を検証できます。スカラー、文字列、線形型を含む列挙型を引数や戻り値に使えます。エフェクトを使う場合は `Tcp` と `Entropy` に対応し、別々の呼び出しの結果を独立に扱います。次の関数は、各呼び出しで `n` が減り、戻り値が `n + acc` になることを証明します。

```amber
module counted layer app;
fn count(n: Int, acc: Int) -> Int effects {}
    decreases n;
    requires n >= 0;
    ensures result == n + acc;
{
    return if n == 0 { acc } else { count(n - 1, acc + 1) };
}
```

`certify` で生成した証明書を `audit` で検査できます。`run` は末尾呼び出しで現在のフレームを再利用します。

`certify` はプロジェクトの検証義務を再生成し、線形整数算術と真偽値の範囲で証明書を作ります。整数ストレージの読み書き、有限個のスカラー関数呼び出し、ゼロ以外の定数による除算と剰余、整数の積とゼロの比較も線形の検証義務に変換します。多項式の展開で非線形項が相殺され、差が線形になる比較も検査できます。`audit` は同じ検証義務に証明書を照合し、充足例と線形不等式の矛盾を独立して検査します。両コマンドは外部ソルバーを起動しません。`--cache` から読み出した証拠も再検査してから使います。

`Int` の `/` と `%` は負数でもユークリッド除算を行います。定数の計算は直接コード生成時に簡約します。64 ビットで除算の安全性を証明できれば、ネイティブと Wasm の除算命令を生成します。さらに広い値の除算では、WASI Preview 3 とブラウザの直接コード生成が任意精度整数用の Wasm 関数をリンクします。ネイティブの通常ビルドは任意精度の実行器を組み込みます。

証明キャッシュのキーは正規化した検証義務から作ります。式の並びが変わっても正規形が一致すれば、既存の証拠を再利用できます。出力する証明書は、現在のソースと正規化前の検証義務に結び付けます。

`check` と `build` にも `--cache DIR` を指定できます。ネイティブ版と WASI 版は同じ検証義務の証拠を共有します。破損した証拠は独立検査で検出し、再検証します。

```sh
"$amber" certify examples/certified build/ledger.proof.json --cache build/proof-cache
"$amber" check examples/certified --cache build/proof-cache
"$amber" build examples/certified --cache build/proof-cache -o build/ledger
"$amber" audit examples/certified build/ledger.proof.json
"$amber" certify examples/indexed build/indexed.proof.json
"$amber" certify examples/linear build/linear.proof.json
"$amber" protocols examples/linear
"$amber" certify examples/billing build/billing.proof.json
```

検査器は、列挙型をタグとフィールドに展開し、対応する線形な量化式から整数・真偽値の束縛変数を除去します。`extern go checked` では、その契約を満たせる戻り値がすべての許可された入力に存在することと、各呼び出しの契約を検査します。

検証済みの関数と契約で `String` を使えます。`+` の連結と等価比較はバイト単位で行い、列挙型や `Option` の中に入れた文字列も比較できます。CLI の JSON 入力は UTF-8 の文字列と `{"bytes":"80ff00"}` のような16進オブジェクトを受け付けます。UTF-8 として無効な結果は16進オブジェクトで返します。証明器が返した文字列の反例は `check --json` で取得でき、fuzz テストの記録からも再生できます。

純粋な `main() -> Bool` から到達する関数では、リテラルの連結、リテラルに由来する文字列の受け渡しと等価比較を直接コード生成できます。各バイト列に整数の識別子を割り当てるため、生成物に文字列比較用のランタイムは不要です。引数によって結果が変わる連結は内蔵ランタイムで実行します。

現在の証明書形式は単一ファイルまたは実装モジュールを含むプロジェクトに対応します。変数を除数に使う場合も、ユークリッド除算の商と剰余の関係、および符号と範囲を証明できます。検証条件から小さな有限範囲が分かる場合は、範囲内の値ごとに商と剰余を正確に検査します。一般の非線形算術、配列全体の等価性、未対応の量化式を含む検証義務では、対応する証明を生成できないことを報告します。

通常の正規化が上限に達した場合は、定数の除数から決まる剰余の範囲や、固定長スライスの長さから判定できる比較を先に処理します。

線形不等式の整数解を調べるときは、偶奇の矛盾も証明できます。証明探索では不等式の正の線形結合を作り、その係数の最大公約数で両辺を割って右辺を切り下げます。`audit` は証明書の各段階をたどり、元の不等式から最終的な矛盾が導けることを再計算します。 [Chvátal–Gomory カットの導出規則](https://ir.cwi.nl/pub/10071/10071D.pdf)

定数のバイトテーブルを少数の等差区間に分けられる場合は、区間ごとの位置と値の関係を使って `text.byte` を検証します。昇順、降順、同じ値が続く区間を一つのテーブルに混在させられます。範囲外の位置では `-1` を返すことも検査します。

スライスや連結で作った短い文字列の等価比較では、長さと各位置のバイトを検査します。たとえば、1 バイトの `value` に対して `Option::<String>.Some(bytes.from_byte(text.byte(value, 0)))` が `Option::<String>.Some(value)` と等しいことを証明できます。

同じ部分式が多数現れて正規化が上限に達した場合は、同じ構造の部分式を共有し、局所変数に依存しない項の変換結果を再利用します。証明書の検査でも同じ変換を行います。

分岐の展開が上限に達した場合は、前提で整数入力が最大 8 通りに絞られていれば、その値ごとに条件式を評価します。各場合でも不等式から導いた範囲を使い、矛盾する分岐を除きます。反例には、該当する場合の入力値が残ります。

線形等式が係数 1 または -1 の変数を決める場合は、その等式を使って変数を消去できます。代入は既存の整数証明書の規則で記録し、`audit` が元の不等式から各段階を確認します。

整数解を絞り込むときは、範囲が分かる変数について `x <= k` と `x >= k + 1` に分けられます。矛盾を示す証明書には両方の場合の証明が入り、`audit` が各場合の制約を再構築して検査します。

定数テーブルの `text.byte` が別のバイト検索の結果を添字として読む場合は、テーブルを合成してから分岐を展開できます。範囲外の読み取りは `-1` のまま扱います。この変換により、`text.length(value) <= 3` の全入力で `base64.decode_block(base64.encode_block(value))` が `Option::<String>.Some(value)` と等しいことを証明できます。

論理式や条件付きの整数式で分岐が増える場合は、一つの経路に後続の条件を順に適用します。矛盾する経路を除いてから、残りの経路を証明探索と証明書の検査に渡します。

同じ不等式が複数の経路に現れる場合は、その不等式から導いた矛盾を共有できます。`audit` は参照先の証明を検査し、再利用先の経路にその証明が使った前提と同じか、それより強い不等式があることを確かめます。

同じ検証器で、対応する関数とシミュレーションを検証して実行できます。引数の型、篩型、事前条件を実行時にも検査します。クロック、乱数、ストレージ、スケジューラ、メッセージ配送、ノード障害の実行順序はトレースに記録されます。

ネイティブの `parallel` は、外部状態を使わないレーンを複数の CPU で実行できます。シードから計算する実行順序を記録するため、WASI Preview 3 の逐次実行でも同じトレースを再生できます。

`stdlib` の `channel` は、`Storage` 上の固定容量 FIFO で任意精度整数を受け渡します。呼び出し元のレイヤーは `stdlib_io` に依存し、`Storage` を許可します。`channel.open(base, capacity)` は容量を設定します。`base` から `base + capacity` までのキーはそのチャネル専用にし、複数のチャネルを作る場合は範囲を重ねません。`try_send` と `try_receive` は待機せず、送受信の結果、満杯・空、閉鎖、書き込み失敗などを列挙型で返します。`close` 後もキューに残っている値は到着順に取り出せます。

`parallel` の各レーンでチャネル操作を1文で呼ぶと、操作全体が同じスケジューラーステップに入ります。送信は値を書いてから管理情報を確定します。確定時に障害が起きた場合、その値はキューに現れず、次の送信で同じスロットを再利用できます。受信の確定に失敗した場合は、同じ値を再試行できます。`--storage` を指定するとキューは呼び出し間で保持され、エフェクトの記録を `--replay` で再現できます。

`stdlib` の `atomic` は、同じ `Storage` モデルで任意精度整数の読み書き、`swap`、`fetch_add`、`compare_exchange` を提供します。呼び出し元のレイヤーは `stdlib_io` に依存し、`Storage` を許可します。`parallel` の各レーンで操作を1文で呼ぶと、値を読んでから条件付きで更新するまでの間に、別レーンの文は実行されません。`swap` と `fetch_add` は更新前の値を返します。`compare_exchange` は `Swapped`、`Different(previous)`、`WriteFailed` を区別し、後ろの2つの場合は値を保持します。

`stdlib` の `sync` は `atomic` を読み込み、専用の `Storage` キー1個で動くミューテックスを提供します。未使用のキーは値0から始まります。`sync.try_lock(key)` は待機せず、取得したときだけ `Acquired(guard)` を返します。`guard` は線形で、作成と分解を `sync` 内に限定します。`sync.release(guard, retry_once)` は `retry_once` が真なら書き込みを一度再試行し、それでも失敗すると `Retry(guard)` でハンドルを返します。

解放を後の呼び出しに引き継ぐ場合、`sync.defer_release(guard)` は保留中のロックに対応する回収票を返します。回収票を受け取った側が `sync.recover(ticket)` を呼びます。ロックの世代番号が一致するときだけ解放するため、以前の回収票で次の取得を解除することはありません。呼び出し元はキーを他の用途に使わず、回収票はそのロックの回収を任せる相手に渡します。

`stdlib` の `task` は、`parallel` などで協調実行するタスクの進行状態を管理します。`stdlib_io` に依存し `Storage` を許可したレイヤーで、`task.start(key)` にタスク専用キーを渡して登録します。ワーカーと制御側は `Started(handle)` のハンドルを共有できます。制御側は `task.request_cancel(handle)` でキャンセルを要求し、ワーカーは処理の区切りで `task.status(handle)` を確認します。`task.finish(handle, outcome)` は成功か失敗を記録し、先にキャンセル要求が記録されていた場合は `Cancelled` になります。

タスク完了後に同じキーを再利用すると、次の世代のハンドルが発行されます。古いハンドルに対し、`status` は `Stale`、更新操作は `Unchanged(Stale)` を返します。状態更新の書き込みに失敗すると `WriteFailed` が返り、次の呼び出しで再試行できます。`parallel` の競合はスケジューラーの実行順で決まり、同じ記録を各実行環境で再生できます。

```sh
"$amber" check examples/certified
"$amber" run examples/certified ledger.debit --args '[100,25]'
"$amber" eval examples/verified/outcome.amber 'credited(issue(42))'
"$amber" simulate examples/verified/sampling.amber
"$amber" sweep examples/verified/sampling.amber below_limit --args '[0]' --start-seed 7 --record build/failure.json
"$amber" run examples/verified/sampling.amber below_limit --args '[0]' --replay build/failure.json
```

`run PROJECT FUNCTION --storage FILE` と `APPLICATION --storage FILE` は、検証済みプログラムの `Storage` をローカルファイルに保存します。Preview 3 ではファイルのあるディレクトリを Wasmtime の `--dir` で公開します。実行がエラーなく完了した時点で書き込みを反映します。トレースには実行が参照した初期値が含まれるため、`--replay` ではファイルを指定せずに再現できます。

`fs.read(name)` は `FileSystem` エフェクトを宣言する関数で使えます。プロジェクトではレイヤーの `effects` にも `FileSystem` を指定します。`run PROJECT --files MANIFEST`、`run PROJECT FUNCTION --files MANIFEST`、および `APPLICATION --files MANIFEST` は、実行側で指定した名前ごとの読み取り先を提供します。名前が登録されていない場合や登録先のファイルが見つからない場合は `None`、空ファイルは空の `String` を含む `Some` になります。

```json
{
  "settings": {"file": "settings.json"},
  "example": {"text": "雪"},
  "packet": {"bytes": "00ff"},
  "report": {"output": "report.json"},
  "draft": {"update": "draft.json"}
}
```

`file` の相対パスはマニフェストのあるディレクトリを基準に解決します。Preview 3 では Wasmtime の `--dir` で対象を公開します。`text` と `bytes` は固定入力を提供します。トレースは読み取りの名前と結果を保持し、`--replay` はその読み取りをディスクにアクセスせず再現します。Linux・Windows（x86-64・ARM64）、macOS（ARM64）、Preview 3 の AOT 成果物はマニフェストから読み取れます。ブラウザー AOT はトレースを再生できます。

`fs.read_at(name, offset, limit)` は同じ読み取り許可を使い、`offset` バイト目から最大 `limit` バイトを読みます。成功時の長さが上限以下であることを契約で検証できます。終端を越えた分は返さず、終端以降や上限がゼロの場合は空の `String` を含む `Some` になります。負の位置・上限や、許可またはファイルがない場合は `None` になります。UTF-8 文字の途中もバイト単位で読み取れます。トレースには位置と上限も残り、再生時は引数と返るバイト数を照合します。

`fs.write(name, data)` は `FileSystem` エフェクトを使い、`output` と `update` で許可した通常ファイルを作成または全体置換します。相対パスは `file` と同じ基準で解決します。バイナリや空の `String` もそのまま書き込めます。成功時は `true`、有効な書き込み許可がなければ `false`、OS が書き込みを拒否すると `E_FILES` になります。`update` は `fs.read` でも使えます。データは同じディレクトリの一時ファイルに書いてから移動します。トレースに名前・データ・結果が残り、再生時は記録と照合して同じ結果を返します。再生はファイルを変更しません。書き込みも通常実行と Linux・Windows・macOS・Preview 3 の AOT で使えます。ブラウザー AOT は記録を再生できます。

分割出力では `fs.stage(name, chunk)` を呼ぶたびに、その実行で同じ名前に対応する一時ファイルへバイトを追記します。`fs.commit(name)` で同期して出力先を置き換え、`fs.discard(name)` で途中の出力を破棄できます。通常終了時や実行エラー時には、処理系が未確定の出力を破棄します。確定まで `fs.read` は既存の出力を参照し、同じ名前を確定後に再度使うと新しい一時ファイルを作ります。書き込み許可がない場合や確定・破棄する出力がない場合は `false`、OS のエラーは `E_FILES` になります。各チャンクはトレースにバイト数と SHA-256 を残し、再生時に内容と操作順を照合します。

`stdlib` で `io` または `fs` を選ぶと、これらのファイル効果を使う標準ライブラリが読み込まれます。`fs` は `io` も読み込みます。呼び出し元のレイヤーは `stdlib_io` に依存し、`FileSystem` を許可します。

`io.reader(name, offset)` はファイルの許可名とバイト位置を保持するカーソルを作ります。`io.read(cursor, limit)` は正の上限を受け取り、空でないバイト列と読み取り後のカーソルを `Chunk` で返します。終端は `End`、許可やファイルがない場合は `Unavailable` です。`io.read_exact_at` は指定した位置から指定バイト数を読み取れた場合に `Some` を返します。これらの読み取りは、生のバイト列を維持します。カーソルを繰り返し読む関数は `decreases` で停止条件を検証できます。

`io.read_bounded(name, maximum)` はファイルの先頭から最大 `maximum + 1` バイトを読み、データ、上限超過、読み取り不可を区別します。`fs.copy_bounded(source, destination, maximum)` は上限内のデータを出力側に一括で置き換え、成功するとコピーしたバイト数を返します。上限超過や読み取り不可の場合は書き込みを行いません。実行時の読み取りと書き込みは、どちらもトレースで再生できます。

`fs.begin(name)` は空の未確定出力を作ります。同じ名前に未確定出力がある場合や、書き込み許可がない場合は `false` を返します。`fs.copy_stream(source, destination, maximum, chunk_size)` はこの操作で出力を確保し、正の `chunk_size` 以下の単位で読み書きします。終端で出力を確定し、上限超過や読み取り不可の場合は中間出力を破棄します。同じ名前を使う先行の未確定出力があれば、その内容を保持したまま `DestinationUnavailable` を返します。

結果だけを返すアプリケーションの通常実行では、コピーの読み取り結果をトレースとして保持しません。`trace: true` では読み取り結果を含むトレースを生成します。`--replay` は記録ファイルを分割して読み込み、実行中のイベントごとに、解析済みの記録の該当位置と照合します。再生結果でトレースを返す場合も、同じ記録を使います。

`stdlib` で `log` を選ぶと、`log.Event.Record(timestamp, level, target, message)` を `log.encode_line(event)` で JSON Lines の1行に変換できます。時刻は呼び出し元が指定する整数です。`log.Level` は `Debug`、`Info`、`Warn`、`Error` を持ちます。変換結果には LF が付き、メッセージに含まれる改行や制御文字は JSON のエスケープで保持します。`target` または `message` が不正な UTF-8 の場合は `None` になります。変換は純粋関数なので、時計やファイルへの許可は不要です。

`stdlib` で `log_io` を選ぶと `log` も読み込みます。呼び出し元のレイヤーは `stdlib` と `stdlib_io` に依存し、`FileSystem` を許可します。`log_io.stage(name, event)` は1行を未確定出力へ追記し、`Staged`、`InvalidText`、`DestinationUnavailable` のいずれかを返します。複数行をまとめて公開するには `fs.begin(name)` で出力を確保し、各行の `Staged` を確認して `fs.commit(name)` を呼びます。中断時は `fs.discard(name)` で破棄できます。書き込みはネイティブ版と Preview 3 で実行でき、記録はブラウザー版でも再生できます。

`stdlib` の `trace` は処理の区間を表すスパンを提供します。`trace.Context.SpanId(trace_id, span_id)` に正の整数 ID を入れ、ルートは `trace.begin(context, trace.Parent.Root, name, started)`、子は `trace.begin_child(parent_context, span_id, name, started)` で開始します。`trace.child_context` は同じトレース ID の子コンテキストを作ります。ID の割り当ては呼び出し元が行います。`trace.finish(open, ended, status)` は線形ハンドルを消費し、終了時刻が開始時刻以上であることを検証します。時刻は呼び出し元が同じ単位で指定します。`trace.duration` は2つの時刻の差を返します。

`trace_io` は `trace` も読み込みます。`trace_io.encode_line` は完了したスパンの名前・ID・親 ID・開始時刻・終了時刻・結果を JSON Lines の1行に変換します。ルートの親 ID は `null` です。`trace_io.stage` で `FileSystem` の未確定出力に追記し、`fs.commit` で公開できます。書き込み記録は別の実行環境でも再生でき、出力する行の内容と順序を照合します。

ネイティブ版のパッチ・整形・永続ストレージは OS のファイルロックを使い、中断されたネイティブ書き込みのマーカーを次回に回収します。ネイティブ版は、WASI 版と排他制御を共有するマーカーをハードリンクで公開します。WASI 上の中断や旧版から空のロックファイルが残った場合は、対象への書き込みをすべて停止してから、`E_CONCURRENT` が示すマーカーを削除して再実行します。WASI のマーカーには取得時刻が記録されます。

`--wall-clock` を指定すると、ネイティブ実行器と Preview 3 の `Clock` はホストの Unix 時刻を秒単位で読みます。時刻の下限は既存の契約どおり 1700000000 秒です。`--replay` はトレースから時刻を復元します。

`--system-random` を指定すると、ネイティブ実行器と Preview 3 の `sim.roll()` はホストの乱数源から 0〜99 を一様に選びます。ほかのエフェクトと同じ順序で記録し、`--replay` で再現できます。

`stdlib` の `random` は検証・シミュレーション用の疑似乱数を提供します。`random.seed(value)` は整数を32ビットの状態に正規化します。`random.next(state)` は状態を1回進め、`random.roll(state)` は既定の `sim.roll()` と同じ 0〜99 の値と次状態を `Both(value, next_state)` で返します。`random.advance(state, steps)` は二分累乗法で指定回数分だけ進めます。これらの関数は状態を明示的に受け渡し、エフェクトを使いません。

`random.sample_below(state, bound, attempts)` は、1 以上 2³² 以下の `bound` を受け取ります。状態を進めながら候補を調べ、剰余ごとの候補数が等しくなる範囲だけから `0` 以上 `bound` 未満を選びます。成功時は `Draw(value, next_state)`、指定した回数内に成功しなければ `Exhausted(next_state)` を返します。どちらも返された状態から続行できます。

`Entropy` を宣言した関数は `random.bytes(size)` で暗号用乱数を取得できます。プロジェクトではレイヤーの `effects` にも `Entropy` を追加します。ネイティブと Preview 3 では、`--system-random` を指定すると OS または WASI の暗号用乱数源から指定バイト数を取得します。サイズ 0 は `Some("")`、範囲外（0〜65,536 バイト）は `None` です。既定のシミュレーションとブラウザーでは、正のサイズに対して `None` が返ります。

実際の乱数は既定でトレース上の `"redacted"` に置き換えられます。そのトレースを再生して乱数取得に到達すると `E_REPLAY_ENTROPY` が返ります。再現用の環境で乱数値まで記録するときは `--system-random --record-entropy` を指定します。生成済みの JSON コマンドではリクエストに `"trace":true` も含めます。その記録には鍵の生成に使ったバイトも含まれます。

検証済み実行器を組み込んだアプリは、記録を `APPLICATION --replay FILE` で直接再生できます。標準入力で元の関数名と引数を渡します。シードと障害計画を省略すると記録の値を使います。`run-ir IMAGE --replay FILE` も同じ形式で再生できます。

`run PROJECT FUNCTION --network FILE` と `APPLICATION --network FILE` は `sim.send` と `sim.receive` に UDP を使います。設定の `id` は 32 ビット符号なし整数です。`bind` を有効にしたノードだけがその実行プロセスでソケットを開きます。別プロセスのノードも同じアドレスで記載します。

```json
{"nodes":[{"id":1,"address":"127.0.0.1:40001","bind":true},{"id":2,"address":"127.0.0.1:40002"}]}
```

Preview 3 では、設定ファイルのあるディレクトリを公開し、ホストから UDP ソケットの利用を許可します。Wasmtime CLI では `--dir . -S inherit-network=y` で実行できます。送信が OS に受理された場合は `true` を返します。受信は待機せず、登録済みの送信元から届いたデータグラムを読みます。記録した送受信の結果は、設定ファイルやソケットの権限なしで `--replay` できます。遅延、分断、クラッシュを注入するテストには既定のシミュレーターを使います。

`Udp` を宣言した関数は、`udp.exchange(id, request, timeout_ms)` で標準 UDP のバイト列を1件送信し、同じ相手の応答を受け取れます。プロジェクトのレイヤーの `effects` にも `Udp` を追加します。`--network MANIFEST` の `datagrams` で相手の IP アドレスとポートを指定します。例えば `{"datagrams":[{"id":7,"address":"127.0.0.1:53"}]}` です。送信元ポートは OS が問い合わせごとに割り当てます。`request` と応答は最大65,507バイト、待ち時間は1〜60,000ミリ秒です。応答の取得に失敗した場合や、実通信を設定していない場合は `None` が返ります。記録には要求の長さと SHA-256、待ち時間と応答が含まれ、`--replay` で再生できます。

`Tcp` を宣言した関数は、`tcp.connect(id)`、`tcp.read(id, limit)`、`tcp.write(id, bytes)`、`tcp.close(id)` を使えます。プロジェクトではレイヤーの `effects` にも `Tcp` を追加します。ネイティブと Preview 3 の `run`、`run-ir`、生成済みアプリに `--tcp MANIFEST` を渡すと、登録した IP アドレスとポートへの接続が有効になります。

```json
{"timeout_ms":1000,"endpoints":[{"id":7,"address":"127.0.0.1:8080"}]}
```

ID は符号なし 32 ビット整数です。`timeout_ms` は接続と各読み書きの待機時間で、省略値は 1,000 ミリ秒、範囲は 1〜30,000 ミリ秒です。`tcp.read` は 1〜1,048,576 バイトの上限を取り、受信したバイト列を `Some`、EOF を `Some("")`、タイムアウトやエラーを `None` で返します。`tcp.write` は最大 1,048,576 バイトを受け取り、OS が受理したバイト数を `Some` で返します。部分書き込みでは残りを呼び出し側で送信できます。空の書き込みは `Some(0)`、接続や送信に問題があれば `None` を返します。

Preview 3 のライブ接続も Wasmtime の `--dir . -S inherit-network=y` で実行できます。トレースには受信バイト列と、送信データの長さ・SHA-256・結果が入ります。`--replay` はソケットを開かずにこれらを照合し、ブラウザー AOT でも同じトレースを再生できます。

請求、線形型、添字型のサンプルは内蔵の検査器で検証・実行できます。

```sh
"$amber" check examples/billing
"$amber" run examples/indexed series.final_sample
"$amber" run examples/linear checkout.pay --args '[42]'
"$amber" run examples/billing adapter.count_flags --args '[18446744073709551615]'
"$amber" simulate examples/billing
```

Linux のブートストラップ作成時に `bundled-z3` を選ぶと、内蔵の検査器が扱えない検証義務を、実行ファイルに静的リンクされた Z3 へ渡します。`audit` は対応する証明書を内蔵の検査器で独立して検査します。

```sh
AMBER_Z3_STATIC_DIR=/absolute/path/containing/libz3.a \
  cargo build --manifest-path standalone/Cargo.toml --release --locked --features bundled-z3
```

スタンドアロン版は Amber で実装した `math/bits` の `OnesCount64`、`Len64`、`LeadingZeros64`、`TrailingZeros64` を同梱しています。これらに結び付く宣言の ABI も読み込み時に照合します。`extern go checked` のトレース再生では、記録した引数、ABI の範囲、結果の契約、トレース全体を照合します。外部シンボルのライブ実行には、対応するホスト実装が必要です。

プロジェクトの `policy.json` に `"extern_go": {"adapter.adjust": "arithmetic.double"}` を追加すると、スタンドアロン実行器は `adapter.adjust` のライブ呼び出しを Amber 関数の `arithmetic.double` に結び付けます。コンパイラはレイヤーの依存関係、引数と戻り値の型、実装の純粋性を検査し、外部宣言の許容入力と事後条件を実装の契約が満たすことを証明します。承認後に結び付きが変わると `gate` が検出します。

JSON コマンドの `--aot` は、検査付き外部関数が使う Amber の実装と契約を直接生成します。検査付き外部関数を使う入口では、JSON の整数を任意精度で読み、真偽値も受け付けます。たとえば `adapter.count_flags` には `18446744073709551615` を渡せます。実装が割り当てられていない外部関数は、ABI と契約を満たす記録を使って再生できます。

ビット演算の実装を変更したら、同梱の IR を再生成します。

```sh
"$amber" emit-ir runtime/portable_bits.amber standalone/seed/portable_bits.ir
```

## テストとパッチ

`test` は単体テスト、property、fuzz、シミュレーションを実行します。`--record FILE` で最初の失敗を保存し、`--replay FILE` で同じ引数、シード、障害計画、外部関数の戻り値を使います。`bench` はベンチマークを実行します。

修正によって `--replay` が成功した場合も、結果に再生した `seed` が入ります。引数や障害計画を使った場合は `arguments` や `faults` も返します。

`snapshot PROJECT` はプロジェクトの `amber.approved` を作成します。単一ファイルでは `SOURCE.amber.approved` です。`gate PROJECT` と `patch PROJECT CANDIDATE` は同じ承認ファイルを読み込みます。承認ファイルの保存先や読み込み先は、引数で個別に指定できます。

```sh
"$amber" test examples/verified/sampling.amber
"$amber" snapshot examples/verified/sampling.amber build/baseline
"$amber" gate examples/verified/sampling.amber build/baseline build/verified.ir
"$amber" patch examples/verified/sampling.amber --body-hash below_limit
```

`gate` は承認済みインターフェースを照合し、承認済みテストを通した後に検証済み IR を出力します。`patch PROJECT CANDIDATE --baseline FILE` は、指定した本体ハッシュ、契約、承認済みテストを検査します。`--write` を指定すると、検査を通過した関数本体だけを保存します。

`compare CURRENT PREVIOUS` は公開契約とプロジェクトの互換性を JSON で報告します。互換性違反があれば終了コード 1 を返します。`spec-check PROJECT [FUNCTION]` は事後条件が戻り値を一意に定めるかを検査し、複数の値が許される場合は例を出力します。

`api PROJECT [SYMBOL]` は検証済みモジュール、レイヤーの依存関係、宣言、型、契約、エフェクトを `amber-api-v1` の JSON で出力します。`name_bytes` は各モジュールの先頭から数えた宣言名の UTF-8 バイト範囲です。契約式には引数ごとの `contract_symbol` と戻り値の `compat_result` を使います。対応する Amber 実装を割り当てた外部関数は、その修飾名も含みます。

`fmt [PATH]` は指定ファイル、またはディレクトリ以下の `.amber` ファイルを整えます。インデントは半角スペース2個で、コードのトークン間にも半角スペースを使います。`if (条件)` と `match (式)` の丸括弧を補います。既定の対象はカレントディレクトリです。再帰探索では隠しディレクトリ、`vendor`、`build`、`target`、シンボリックリンクを除外します。既存の改行、BOM、文字列リテラルを保持します。型引数と比較に共通する `<`・`>` の前後は、既存の空白の有無を保持します。`fmt PATH --check` は変更せず、整形が必要なファイル名を出力して終了ステータス 1 を返します。LSP の整形も同じ処理を使います。

`lint [PROJECT]` は実装と対応するテストの型・契約・レイヤー規則を検査し、整形差分（`L_FORMAT`）と使われていないローカル束縛（`L_UNUSED_LOCAL`）を報告します。意図的に未使用のローカル名には先頭に `_` を付けられます。`--json` では指摘のファイル名、バイト位置、行・列を出力し、指摘または検証エラーがあれば終了ステータス 1 を返します。`--cache DIRECTORY` で証明キャッシュを指定できます。

`check PROJECT --json` は実装の検証結果を標準出力に返します。型付きホールの診断には名前、期待する型、スコープ内の束縛、利用できるエフェクトが含まれます。検証義務の反例がある場合は `counterexample` を含めます。

`amber lsp` は標準入出力で Language Server Protocol 3.17 を使います。エディターの言語サーバー設定に実行器のパスと引数 `["lsp"]` を指定します。保存前の変更と新規ファイルを含めてプロジェクトを検証し、開いているファイルへ診断を返します。編集前後で同じ検証義務には、保持した証明を独立検査器で照合して再利用します。関数の呼び出しと宣言ではホバー表示と定義への移動を利用でき、アウトラインには関数、列挙型、制約型、プロトコルを表示します。エディターからの整形には `fmt` と同じ規則を使います。 [LSP 3.17 の仕様](https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/)

## 標準ライブラリ

`policy.json` の `stdlib` で同梱モジュールを選びます。利用するレイヤーは `stdlib` への依存を宣言します。`math` は Amber で実装した `abs`、`min`、`max`、`clamp` を提供します。呼び出し元とライブラリの契約は同じ検査器で検証されます。

`big.gcd(left, right)` は符号付きの任意精度整数を受け取り、非負の最大公約数を返します。片方がゼロなら、もう片方の絶対値が結果です。`stdlib` で `big` を選ぶと、絶対値の計算に使う `math` も読み込みます。`big.pow(base, exponent)` と `big.mod_pow(base, exponent, modulus)` は、指数を半分にしながら平方を使って計算します。指数は非負で、剰余累乗の法は正である必要があります。指数がゼロなら `pow` は 1、`mod_pow` は 1 を法で割った剰余を返します。剰余累乗の結果は 0 以上かつ法未満であることを契約で検証します。

`checksum.crc32(value)` と `checksum.adler32(value)` は、任意のバイト列から IEEE CRC-32 と Adler-32 を計算します。`crc32_update(previous, chunk)` と `adler32_update(previous, chunk)` には前回の戻り値を渡して続きを処理できます。初回の状態はそれぞれ 0 と 1 で、空のチャンクで更新しても状態は変わりません。`AdlerState` は上下の 16 ビットがそれぞれ 65521 未満の整数です。状態の範囲、空チャンクの結果、範囲走査の停止性を検証します。

`stdlib` で `sha256` を選ぶと、`sha256.digest(value)` で32バイトの SHA-256 ダイジェストを計算できます。分割入力は `sha256.init()` から始め、`sha256.update(context, chunk)` の戻り値を次の呼び出しに渡し、最後に `sha256.finish(context)` を呼び出します。コンテキストはハッシュの中間状態と最大63バイトの未処理データを保持します。 [NIST FIPS 180-4](https://csrc.nist.gov/pubs/fips/180-4/upd1/final)

`word32.bit_xor(left, right)` と `word32.bit_and(left, right)` は、各整数の下位32ビットの排他的論理和と論理積を符号なしの値で返します。両演算は固定回数の算術演算で実装されており、SHA-256 の圧縮処理に使われます。

`hmac_sha256.digest(key, value)` は32バイトの MAC を計算します。分割入力は `hmac_sha256.init(key)`、`update(context, chunk)`、`finish(context)` を使います。鍵とコンテキストは秘密データとして扱ってください。SHA-256 と HMAC のバイト出力には `text.octet` を使います。タイミング耐性は対象の実行環境で別途検証が必要です。 [RFC 2104](https://www.rfc-editor.org/rfc/rfc2104.html#section-2)

`hkdf_sha256.extract(salt, key_material)` は32バイトの PRK を返します。ソルトを省略する場合は空の `String` を渡します。`hkdf_sha256.expand(prk, info, length)` は32バイト以上の PRK と0〜8,160バイトの出力長を受け付け、有効な入力には `Some`、範囲外の入力には `None` を返します。 [RFC 5869 §2](https://www.rfc-editor.org/rfc/rfc5869.html#section-2)

`tls13_kdf.expand_label(secret, label, context, length)` は、渡したラベルに TLS 1.3 の接頭辞を付けて鍵素材を導出します。`derive_secret(secret, label, transcript_hash)` は32バイトのトランスクリプトハッシュを使って秘密値を導出し、`finished_data(secret, transcript_hash)` は Finished メッセージに入れる32バイトの値を計算します。`stdlib` で `tls13_kdf` を選ぶと、HKDF・HMAC・SHA-256 も組み込まれます。 [RFC 8446 §4.4.4](https://www.rfc-editor.org/rfc/rfc8446.html#section-4.4.4) · [RFC 8446 §7.1](https://www.rfc-editor.org/rfc/rfc8446.html#section-7.1)

`x25519.public_key(secret)` は32バイトの秘密入力から公開鍵を計算します。`shared_secret(secret, peer)` は32バイトの共有秘密を返し、入力長が違う場合と共有秘密が全ゼロの場合は `None` を返します。スカラー乗算 `multiply(secret, coordinate)` は RFC 7748 の出力をそのまま返します。演算の手順はスカラーの値によらず固定で、多倍長整数の実行時のタイミング耐性は別途検証が必要です。 [RFC 7748 §5–§6](https://www.rfc-editor.org/rfc/rfc7748.html#section-5)

`stdlib` で `tls13_kex` を選ぶと、X25519 の `KeyShareEntry` と TLS 1.3 の SHA-256 鍵スケジュールを利用できます。`public_share(secret)` は公開鍵を含むエントリーを生成し、`handshake_secret_no_psk(secret, peer_entry)` は事前共有鍵を使わないハンドシェイク秘密を導出します。`handshake_traffic(secret, transcript_hash)` にはそのハンドシェイク秘密と ServerHello までのハッシュを渡すと、クライアント側とサーバー側のトラフィック秘密を順に返します。 [RFC 8446 §4.2.8](https://www.rfc-editor.org/rfc/rfc8446.html#section-4.2.8) · [RFC 8446 §7.1](https://www.rfc-editor.org/rfc/rfc8446.html#section-7.1)

`stdlib` で `tls13_hello` を選ぶと、`client_hello(secret, random, session, host)` で X25519 と `TLS_CHACHA20_POLY1305_SHA256` を提示する初回の ClientHello を生成できます。鍵の秘密入力と random はそれぞれ32バイトです。セッション ID は最大32バイトで、host が空の場合は SNI を省きます。`client_record(hello)` は送信用のレコードヘッダーを付けます。`tls13_handshake.read_at(bytes, first, limit)` は組み立て済みのストリームからメッセージの種別・本体・終了位置を返し、続きを待つ場合は `Pending` を返します。 [RFC 8446 §4.1.2](https://www.rfc-editor.org/rfc/rfc8446.html#section-4.1.2)

`tls13_hello.negotiate(secret, client, server)` には送受信した元の Hello メッセージを渡します。事前共有鍵を使わない初回の X25519 交換で、選択された暗号スイート、セッション ID の照合、送信した鍵共有を検証し、元のバイト列からトランスクリプトハッシュと双方のハンドシェイクトラフィック秘密を導出します。接続の認証には証明書、CertificateVerify、Finished の検証も必要です。 [RFC 8446 §4.1.3](https://www.rfc-editor.org/rfc/rfc8446.html#section-4.1.3) · [RFC 8448 §3](https://www.rfc-editor.org/rfc/rfc8448.html#section-3)

`chacha20_poly1305.seal(key, nonce, aad, plaintext)` は暗号文に16バイトの認証タグを付けます。`open(key, nonce, aad, sealed)` はタグの照合に成功した場合だけ平文を返します。鍵は32バイト、ノンスは12バイトです。同じ鍵でノンスを再利用しないでください。`poly1305.tag` の32バイトの鍵も一度だけ使用します。タイミング耐性は対象の実行環境で別途検証が必要です。 [RFC 8439](https://www.rfc-editor.org/rfc/rfc8439.html)

`stdlib` で `tls13_record` を選ぶと、`TLS_CHACHA20_POLY1305_SHA256` の暗号化レコードを扱えます。`seal(key, iv, sequence, kind, content, padding)` はヘッダーを含む1件を生成し、`open(key, iv, sequence, frame)` は認証済みの種別と内容を返します。種別は 21 がアラート、22 がハンドシェイク、23 がアプリケーションデータです。`ciphertext_size(header)` は5バイトのヘッダーから暗号文の長さを取得します。接続側が送受信別に鍵・IV・連番を管理し、鍵の切り替え時は連番をゼロに戻します。 [RFC 8446 §5](https://www.rfc-editor.org/rfc/rfc8446.html#section-5)

`stdlib` で `http` を選ぶと、受信したバイト列から HTTP/1.1 のメッセージを1件読み取れます。`http.read_request(input, header_limit, body_limit)` はメソッド、リクエストターゲット、ヘッダー、本体、消費バイト数を返します。`http.read_response(input, request_method, eof, header_limit, body_limit)` はステータス、ヘッダー、本体、消費バイト数を返します。接続の終了で本体の終わりが決まるレスポンスでは、入力が終了した時点で `eof` を `true` にします。`http.header_at(headers, offset)` はヘッダー1行分の名前、前後の空白を除いた値、次の位置を返します。 [RFC 9112 §2–§6](https://www.rfc-editor.org/rfc/rfc9112.html#section-2)

固定長と chunked の本体を読み取り、chunked の拡張とトレーラーの構文も検査します。本体の上限は復号後に適用し、ヘッダーの上限は最初のヘッダー部、各チャンクのサイズ行、トレーラー部に適用します。重複した `Content-Length`、`Content-Length` と `Transfer-Encoding` の併用、不正な改行はエラーになります。本体を持たないレスポンスはヘッダー末尾で読み取りを終えます。 [RFC 9110 §8.6](https://www.rfc-editor.org/rfc/rfc9110.html#section-8.6) [RFC 9112 §6.3・§7.1](https://www.rfc-editor.org/rfc/rfc9112.html#section-6.3)

`http.encode_request(method, target, host, fields, body)` と `http.encode_response(status, request_method, fields, body)` は HTTP/1.1 のバイト列を生成します。`fields` には CRLF で終わる追加ヘッダーを並べます。エンコーダーがリクエストの `Host` と、必要な場合の `Content-Length` を組み立て、競合するフレーミング指定や不正なヘッダーを拒否します。HEAD のレスポンスでは `body` の長さを `Content-Length` に使い、ヘッダーだけを出力します。 [RFC 9112 §3・§6](https://www.rfc-editor.org/rfc/rfc9112.html#section-3)

`stdlib` で `der` を選ぶと、`der.read_at(value, offset, limit)` で DER 要素のタグクラス、タグ番号、構築形式フラグ、内容の開始位置と終了位置を取得できます。`limit` は親要素の終了位置です。クラスの 0〜3 は universal・application・context-specific・private に対応します。タグと長さの最短表現を検査し、タグ番号は最大63ビット、長形式の長さは最大8バイトを扱います。不正な入力は `None` を返します。内容の検査には `integer_contents`、`boolean_contents`、`bit_string_contents`、`valid_oid_contents` を使えます。 [ITU-T X.690](https://www.itu.int/rec/T-REC-X.690-202102-I/en)

`stdlib` で `x509` を選ぶと `der` も組み込まれます。`x509.read_envelope(value)` は証明書の外側を読み取り、署名対象の `TBSCertificate` と署名アルゴリズムの元の DER、および署名の未使用ビット数とバイト列を返します。証明書の信頼性を判断するには、この読み取りに加えて署名・チェーン・有効期間の検証が必要です。 [RFC 5280 §4.1](https://www.rfc-editor.org/rfc/rfc5280.html#section-4.1)

`rsa.verify_pkcs1_sha256` と `rsa.verify_pss_sha256` は、公開鍵とメッセージから RSA 署名を検証します。法は2048〜8192ビットで、公開指数は32ビットに収まる3以上の奇数です。`verify_pss_sha256` では SHA-256、MGF1 SHA-256、32バイトのソルトを使います。 [RFC 8017 §8–9](https://www.rfc-editor.org/rfc/rfc8017.html#section-8)

`x509_rsa.read_certificate_key(certificate)` は証明書から `rsaEncryption` 公開鍵を取り出します。`verify_certificate_signature(certificate, issuer)` は明示した発行者証明書の公開鍵で SHA-256 の PKCS #1 v1.5 署名を検証します。チェーン・有効期間・用途・ホスト名の判定は接続側で行います。 [RFC 5280 §4.1](https://www.rfc-editor.org/rfc/rfc5280.html#section-4.1) · [RFC 4055 §5](https://www.rfc-editor.org/rfc/rfc4055.html#section-5)

`stdlib` で `tls13_auth` を選ぶと、`verify_rsae_sha256(certificate, transcript_hash, body, server)` で TLS 1.3 の `rsa_pss_rsae_sha256` を検証できます。接続側が承認した相手証明書、CertificateVerify 直前までの SHA-256 トランスクリプトハッシュ、CertificateVerify の本体を渡します。最後の引数は署名者がサーバーの場合に `true` です。 [RFC 8446 §4.4.3](https://www.rfc-editor.org/rfc/rfc8446.html#section-4.4.3)

`stdlib` で `tls13_session` を選ぶと、証明書を固定した TLS 1.3 クライアントを組み立てられます。`start(secret, random, id, host, pin)` に新しい X25519 秘密入力と乱数、セッション ID、SNI、事前に取得した相手の DER 証明書の SHA-256 を渡します。`Initial(client, record)` のレコードを送信し、受信した各レコードを `handshake_step(client, record)` に渡します。`Reading(client)` で返る新しい状態を次の呼び出しに使い、`Connected(connection, record)` に達したら返されたクライアント側の Finished を送信してからアプリケーションデータへ進みます。

`read_record(bytes, first, limit)` は TCP などで受け取ったバイト列から1件を切り出します。`send(connection, content)` と `receive(connection, record)` は線形の接続状態を受け取り、次に使う状態を返します。レコードは最大16,384バイトの平文を送れます。`Control(connection)` はチケット処理後の状態を返し、`Closed(record)` は相手の close_notify を受け取ったときに返信用のレコードを返します。`close(connection)` からも終了通知を生成できます。現在の接続プロファイルは X25519、ChaCha20-Poly1305、RSA-PSS/SHA-256、証明書の固定を使う初回クライアント接続です。 [RFC 8446 §4.4.4](https://www.rfc-editor.org/rfc/rfc8446.html#section-4.4.4) · [RFC 8446 §6.1](https://www.rfc-editor.org/rfc/rfc8446.html#section-6.1)

`stdlib` に `tls13_tcp` を指定すると、同じ TLS プロファイルで TCP 接続から暗号化通信まで実行できます。呼び出し元のレイヤーは `stdlib_io` に依存し、`Tcp` と `Entropy` を許可します。ネイティブ実行器または WASI Preview 3 で `--tcp MANIFEST --system-random` を指定し、`connect(endpoint, host, pin, budget)` に接続先 ID、SNI、証明書の SHA-256、処理できるレコード数の上限を渡します。

`send(connection, content)` は最大16,384バイトの平文を1レコードで送り、`Ready(connection)` に次の状態を返します。`receive(connection, budget)` はチケットを処理し、平文を受け取ると `Data(connection, content)` を返します。認証済みの終了通知には返信してソケットを閉じます。`close(connection)` は終了通知を送信して閉じ、`abort(connection)` は直ちに TCP を閉じます。ハンドシェイクと受信の `budget` はそれぞれ 1〜512 です。`tcp_io.read_exact` と `tcp_io.write_all` を使うと、最大1 MiB の TCP データの部分読み書きを扱えます。

`xxhash.xxh64(value)` と `xxhash.xxh64_seed(value, seed)` はバイト列の XXH64 を返します。seed を省略する場合は 0 です。`Word` は 0 以上 2⁶⁴ 未満の整数です。 [xxHash の XXH64 仕様](https://github.com/Cyan4973/xxHash/blob/dev/doc/xxhash_spec.md#xxh64-algorithm-description)

`stdlib` で `gzip` を選ぶと、`gzip.compress(value)` でバイナリを含む `String` を単一の gzip メンバーに符号化できます。LZ77 の一致を固定 Huffman ブロックとして符号化し、出力が小さくなる場合に採用します。ほかの入力には非圧縮 DEFLATE ブロックを使います。`gzip.decompress(input, limit)` は非圧縮ブロック、固定および動的 Huffman ブロックを展開し、同じメンバー内ではブロックをまたぐ最大32 KiB の履歴参照を処理します。連結メンバーは順に展開し、出力全体に上限を適用します。gzip ヘッダーの補助フィールドとヘッダー CRC、各メンバーの CRC-32 と ISIZE も検査します。 [RFC 1951](https://www.rfc-editor.org/rfc/rfc1951.html) [RFC 1952](https://www.rfc-editor.org/rfc/rfc1952.html)

`zlib.compress(value)` は DEFLATE と Adler-32 を含む単一の zlib ストリームを生成します。`zlib.decompress(input, limit)` はヘッダー、ストリームの終端、Adler-32 を検査し、出力を指定バイト数に制限します。辞書指定は `Dictionary` を返します。プロジェクトポリシーの `stdlib` に `zlib` を指定すると利用できます。 [RFC 1950](https://www.rfc-editor.org/rfc/rfc1950.html)

`stdlib` に `png` を指定すると、`png.decode(input, pixel_limit)` と `png.decode_native(input, pixel_limit)` を使えます。画素は上から行順に並び、各行に余白はありません。チャネル数 1、2、3、4 は順にグレースケール、グレースケールとアルファ、RGB、RGBA を表します。`decode` は 8 ビットの `Image.Pixels(width, height, channels, pixels)` を返し、16 ビット入力は最も近い 8 ビット値へ丸めます。`decode_native` は `Raster.Native(width, height, channels, depth, pixels)` を返します。16 ビット入力にはビッグエンディアンの 16 ビットサンプルを返し、1・2・4 ビットのグレースケールとパレットは 8 ビットに展開します。`tRNS` は元のサンプル精度で適用し、パレット画像は RGB または RGBA になります。Adam7 の各パスを個別にフィルター解除し、行順に復元します。走査線フィルターの全 5 種類と分割された `IDAT` に対応し、チャンクの CRC、展開後の長さ、画素数の上限を検査します。 [PNG 第3版](https://www.w3.org/TR/png/)

`png.encode(width, height, channels, pixels)` は 8 ビット PNG を生成します。`png.encode16(width, height, channels, pixels)` はビッグエンディアンの 16 ビットサンプルを受け取り、16 ビット PNG を生成します。どちらも非インターレースです。`png.encode_interlaced(width, height, channels, pixels)` と `png.encode16_interlaced(width, height, channels, pixels)` は、同じ画素形式から Adam7 のインターレース PNG を生成します。 [PNG 仕様](https://www.w3.org/TR/png/)

`stdlib` に `jpeg` を指定すると、`jpeg.encode(width, height, channels, pixels)` と `jpeg.encode_quality(width, height, channels, pixels, quality)` を使えます。画素は上から行順に並べた 8 ビットのグレースケール（1 チャネル）または RGB（3 チャネル）です。出力はベースライン JPEG の JFIF で、RGB は YCbCr 4:4:4 になります。品質は 1〜100 で、`encode` の既定値は 85 です。RGB 画像では `jpeg.encode_rgb(width, height, pixels, quality, sampling)` で色差のサンプリングを指定できます。`jpeg.Sampling.Y444`、`Y422`、`Y420` は順に 4:4:4、4:2:2、4:2:0 です。 [JPEG 規格 ITU-T T.81](https://www.itu.int/itu-t/recommendations/rec.aspx?rec=2633) [JPEG T.81](https://www.itu.int/rec/T-REC-T.81-199209-I/en) [JFIF](https://www.w3.org/Graphics/JPEG/jfif3.pdf)

`jpeg.decode(data, pixel_limit)` は、ベースライン JPEG、拡張逐次 JPEG、プログレッシブ JPEG を読み、行順の `Image.Pixels(width, height, channels, pixels)` を返します。逐次形式では、全成分を一つの走査にまとめた画像と、成分を複数の走査に分けた画像を扱います。8 ビットサンプル、8 ビット量子化表、ハフマン符号を使うグレースケール、YCbCr、Adobe RGB、CMYK、Adobe YCCK に対応します。クロマは最近傍で拡大します。CMYK と YCCK は Adobe マーカーに従って成分の極性を解釈し、黒成分を反映した RGB の画素を返します。ICC プロファイルによる色管理は今後の対応です。リスタート間隔を処理し、プログレッシブ形式では DC と AC の個別走査、帯域の選択、逐次近似を扱います。展開前に画素数の上限を検査します。算術符号化と 12 ビットサンプルは今後の対応です。 [JPEG T.81 の附属書 B・F・G](https://www.w3.org/Graphics/JPEG/itu-t81.pdf) [Adobe APP14 の変換規則](https://afpcinc.org/wp-content/uploads/2016/08/Presentation-Object-Subsets-for-AFP-03.pdf#page=25)

`stdlib` に `webp` を指定すると、`webp.decode(data, pixel_limit)` で可逆（VP8L）と非可逆（VP8）の WebP 静止画を読み込めます。行順の 8 ビット RGBA を `Image.Pixels(width, height, 4, pixels)` として返します。画素数は画像データの復号前に検査します。可逆画像は 4 種類の可逆変換、LZ77、カラーキャッシュ、画像内で切り替わるハフマン表に対応しています。 [VP8L 仕様](https://developers.google.com/speed/webp/docs/webp_lossless_bitstream_specification)

非可逆画像は、フィルター適用済みの YUV 4:2:0 の色差を補間して RGBA に変換します。`ALPH` チャンクがある場合は、非圧縮または VP8L 圧縮のアルファ値に水平・垂直・勾配フィルターの逆変換を適用し、ストレートアルファで返します。ICC プロファイルによる色管理と Exif の向きの適用は今後の対応です。 [RIFF コンテナ仕様](https://developers.google.com/speed/webp/docs/riff_container)

`stdlib` に `webp_animation` を指定すると、`webp_animation.info(data)` は `Info.Header(width, height, loops, background, frames, duration)` を返します。背景色は 4 バイトの RGBA、`duration` は 1 周分の合計ミリ秒です。`loops == 0` は無限ループを表します。

`webp_animation.open(data, pixel_limit, use_background)` はキャンバスの画素数を検査し、1 周分を読むカーソルを返します。`next(cursor)` は、合成済みキャンバスと次のカーソルを `Step.Display(duration, end_time, image, next_cursor)` として返し、1 周の終端で `Step.End` を返します。各フレームの時間はミリ秒で、`end_time` は周回開始からそのフレームの表示終了までの累積時間です。VP8・VP8L をフレームごとに復号し、上書き・アルファ合成・表示後の消去を反映します。`use_background` が真なら `ANIM` の背景色で初期化と消去を行い、偽なら透明な黒を使います。合成の丸めは libwebp の RGBA 出力に合わせています。 [RIFF アニメーション仕様](https://developers.google.com/speed/webp/docs/riff_container#animation)

`vp8.keyframe(data)` は VP8 キーフレームの寸法、版、表示指定、圧縮ヘッダーと係数パーティションを読み取ります。`vp8.token_range(parts, number)` は 0 始まりのパーティション番号から `Range(offset, size)` をバイト単位で返します。ヘッダーにはセグメント設定、ループフィルター、量子化、係数確率表、係数のスキップ確率、マクロブロックの読み取り開始状態が含まれます。`Cursor(position, range, value)` の位置はビット単位です。符号付きの調整値は 128 を加えた 1 バイトで格納し、係数のスキップ指定がない場合は確率欄に `-1` を返します。 [RFC 6386 §7、§9、§13](https://www.rfc-editor.org/rfc/rfc6386)

`stdlib` に `vp8_blocks` を指定すると、`vp8_blocks.decode(data, pixel_limit)` は VP8 キーフレームのペイロードから `Frame.Coded(width, height, columns, rows, modes, coefficients)` を返します。`columns` と `rows` はマクロブロック単位です。`modes` の各 20 バイトに、セグメント番号、係数スキップ、輝度モード、色差モード、16 個の 4×4 輝度モードが行順に入ります。`coefficients` は Y2、16 個の Y、4 個の U、4 個の V の順で、各 4×4 ブロックの量子化済み係数をジグザグ順の符号付き 16 ビット、リトルエンディアンで返します。Y2 がない場合、その領域はゼロです。1・2・4・8 パーティションを読み取り、ブロックを復号する前に画像の画素数を `pixel_limit` と照合します。 [RFC 6386 §10、§11、§13](https://www.rfc-editor.org/rfc/rfc6386)

`stdlib` に `vp8_pixels` を指定すると、`vp8_pixels.reconstruct(data, pixel_limit)` は VP8 キーフレームのペイロードを逆量子化し、逆 DCT・逆 WHT の結果とブロック予測を合成します。`Image.Yuv420(width, height, y, u, v)` はループフィルター適用前の 8 ビット画素を行順に返します。Y の寸法は `width × height`、U と V はそれぞれ幅と高さを半分にして切り上げた寸法です。 [RFC 6386 §12、§14](https://www.rfc-editor.org/rfc/rfc6386)

`vp8_pixels.decode(data, pixel_limit)` は、セグメント別の強度、モード別の補正、シャープネスを反映して通常または簡易ループフィルターを適用し、同じ形式で復号済みの Y・U・V を返します。フィルターはマクロブロック境界と内部の 4×4 ブロック境界を処理してから表示寸法に切り出します。 [RFC 6386 §15](https://www.rfc-editor.org/rfc/rfc6386#section-15)

`stdlib` に `vp8_inter` を指定すると、`vp8_inter.start(keyframe)` でキーフレームから継続用の状態を作れます。`vp8_inter.header(data, previous)` は差分フレームのペイロードからバージョン、表示指定、係数パーティション、量子化とフィルター、参照フレームの更新指示、確率表、次フレームへ引き継ぐ状態を読み取ります。`vp8_inter.update(buffers, current, references)` は last・golden・alternate のコピーと更新を適用します。`vp8_motion.delta` は指定した確率表と算術復号の位置から、輝度 1/8 画素単位の差分ベクトルを縦・横の順に読みます。 [RFC 6386 §9、§16–§18](https://www.rfc-editor.org/rfc/rfc6386)

`stdlib` に `vp8_inter_blocks` を指定すると、`vp8_inter_blocks.decode(data, header, width, height, previous, pixel_limit)` で差分フレームの予測モード、動きベクトル、量子化済み残差係数を取得できます。寸法は直前のキーフレームから、`previous` は前フレームのセグメント ID から取得します。キーフレームのセグメント ID は `vp8_inter_modes.key_segments(modes)` で抽出でき、差分フレームの ID は `Picture.Prepared(blocks, segments)` に含まれます。

各マクロブロックのモードレコードは 88 バイトです。先頭の 20 バイトは `vp8_blocks` と同じ配置で、差分予測の輝度モード番号 5〜9 は NEARESTMV・NEARMV・ZEROMV・NEWMV・SPLITMV の順です。続いて参照番号（0 は intra、1 は last、2 は golden、3 は alternate）、分割形状（16×8、8×16、8×8、4×4 の順で 0〜3、それ以外は 255）、参照境界の補正が必要かを示すフラグ、予約バイトが並びます。残りの 64 バイトは 16 個の動きベクトルで、縦・横の符号付き 16 ビット値をリトルエンディアンで格納します。残差レコードはキーフレームと同じ 800 バイトです。[RFC 6386 §13、§16–§18](https://www.rfc-editor.org/rfc/rfc6386)

`stdlib` に `vp8_video` を指定すると、`vp8_video.decode(data, decoder, pixel_limit)` で VP8 動画を 1 フレームずつ復号できます。最初に `Decoder.Empty` を渡し、以降は `Step.Decoded(show, image, next_decoder)` の `next_decoder` を引き継ぎます。入力はコンテナから取り出した VP8 ペイロードの復号順です。画像は行順の 8 ビット YUV 4:2:0 で、`show` が偽のフレームも参照バッファを更新します。キーフレームでは寸法と参照バッファを初期化します。差分フレームではサブピクセル補間、残差の合成、ループフィルターを適用します。 [RFC 6386 §9、§15–§18](https://www.rfc-editor.org/rfc/rfc6386)

`stdlib` に `webp_vp8` を指定すると、`webp_vp8.keyframe(data)` は非可逆 WebP の静止画から `Image.Coded(offset, size, header)` を返します。透明度付き静止画も VP8 ヘッダーを取得でき、拡張キャンバスの寸法を照合します。ヘッダー内の位置は VP8 ペイロードの先頭を基準にします。取り出したペイロードから `vp8_pixels.decode` で YUV を取得できます。RGBA と透明度を含む静止画の復号には `webp.decode` を使います。[WebP RIFF コンテナ仕様](https://developers.google.com/speed/webp/docs/riff_container)

`stdlib` に `avif` を指定すると、`avif.primary(data, byte_limit)` は静止画の主画像項目を読み、`Image.Coded(item_id, width, height, configuration, bytes)` を返します。`configuration` は `av1C` のペイロードで、`bytes` は `mdat` または `idat` 内の区間を項目の順に連結した AV1 データです。`width` と `height` は `ispe` の寸法です。上限は連結した AV1 データのバイト数に適用します。対象はファイル内に AV1 ビットストリームを持つ単一の主画像です。主画像を画素に復号するには `avif_pixels` を使います。表示変換、補助画像の合成、グリッド画像、画像シーケンスは今後の対応です。 [AVIF 仕様](https://aomediacodec.github.io/av1-avif/)

`avif.sequence(data, byte_limit)` は同じ主画像から `Sequence.Coded(item_id, width, height, header)` を返します。シーケンスヘッダーと `av1C` のプロファイル・レベル・色形式を照合し、`ispe` の寸法がシーケンスの最大寸法を超えていれば拒否します。

`stdlib` に `av1_sequence` を指定すると、`av1_sequence.read(bytes)` は低オーバーヘッド形式の AV1 データから最初のシーケンスヘッダーを読み取ります。`av1_sequence.payload(bytes)` はシーケンスヘッダー OBU のペイロードを直接読み取ります。結果にはプロファイル、最大寸法、8・10・12 ビットの色形式、タイミング、オペレーティングポイント、符号化ツールの設定が含まれます。オペレーティングポイントの各エントリーは 6 バイトで、ID がビッグエンディアン 2 バイト、レベル、ティア、初期表示までのフレーム数（指定なしは 0）、デコーダーモデルの有無が各 1 バイトです。`av1_obu.read(bytes, offset)` は OBU の種別、時間・空間レイヤー ID、ペイロードの半開区間、サイズフィールドの有無を返します。 [AV1 ビットストリーム仕様](https://aomediacodec.github.io/av1-spec/) [AV1 ISOBMFF 仕様](https://aomediacodec.github.io/av1-isobmff/)

`stdlib` に `av1_frame` を指定すると、`av1_frame.read(bytes)` はシーケンスに続く最初のフレーム OBU から、表示されるキーフレームのヘッダー前半を読み取ります。`av1_frame.key_payload(payload, sequence, temporal_id, spatial_id)` はフレームヘッダーのペイロードを直接受け取ります。`Header.Key(size, tools, tiles, next_bit)` の `next_bit` はペイロード先頭から量子化パラメーターまでのビット位置です。`Size.Raster(width, height, upscaled_width, render_width, render_height, superres_denominator)` で符号化寸法と表示寸法を取得できます。

`Layout.Grid(columns, rows, column_bits, row_bits, column_starts, row_starts, context_update, size_bytes, uniform)` は均等配置と明示配置を扱います。行と列の境界は 4 画素単位の座標をビッグエンディアン 2 バイトずつ連結したもので、末尾の境界も含みます。単一タイルでは `size_bytes` が 0 です。 [AV1 フレームヘッダーとタイル構文](https://aomediacodec.github.io/av1-spec/#uncompressed-header-syntax)

`av1_frame.quantized(bytes)` は表示キーフレームの量子化、セグメント、ブロックごとの量子化とループフィルターの差分設定まで読みます。`open(bytes)` でヘッダーと OBU のペイロードを合わせて取得し、`quantize(frame)` に渡すこともできます。返り値の `Quantized.Key(header, quantization, segments, all_lossless)` に、セグメントごとの可逆フラグとループフィルターヘッダーの開始ビット位置が含まれます。`segments` の `Map.Features` はセグメント順に各8機能を格納し、各機能を有効フラグ1バイトと符号付きビッグエンディアン2バイトで表します。画素復号と参照フレームを使うフレームの解析は今後の対応です。 [AV1 量子化パラメーターの構文](https://aomediacodec.github.io/av1-spec/#quantization-params-syntax)

`av1_frame.complete(bytes)` と `finish_key(frame)` は、表示キーフレームの非圧縮ヘッダーを末尾まで読みます。ループフィルター、CDEF、ループ復元、変換モード、フィルムグレインの設定を取得できます。`Complete.Key` の末尾のビット位置を、フレーム OBU のペイロードと一緒に `tile_offset(payload, header_bits)` に渡すと、ゼロパディングを検査してタイルグループの開始バイト位置を返します。別個のフレームヘッダー OBU には AV1 の trailing bits が付きます。 [AV1 非圧縮ヘッダーとフレーム OBU](https://aomediacodec.github.io/av1-spec/#frame-obu-syntax)

`stdlib` に `av1_picture` を指定すると、`av1_picture.open(bytes)` が最初の表示キーフレームの圧縮タイルの境界を検査し、`Picture.Key(header, count, directory)` を返します。フレーム OBU に内包するグループと、フレームヘッダー OBU に続く複数のタイルグループに対応します。範囲が連続し、全タイルがそろうことを確認します。`av1_picture.tile(bytes, picture, ordinal, byte_limit)` に同じ入力と 0 始まりの番号を渡すと、指定タイルの圧縮データを取得できます。上限は取得するタイルのバイト数に適用されます。`directory` は各タイルの開始・終了オフセットをそれぞれリトルエンディアン 8 バイトで保持します。 [AV1 タイルグループ OBU](https://aomediacodec.github.io/av1-spec/#tile-group-obu-semantics)

`av1_entropy.open(tile_bytes)` はタイルの算術復号を初期化します。`symbol(decoder, cdf, update)` は復号したシンボル、次の復号状態、次の CDF を返します。CDF は累積値と観測回数を並べたビッグエンディアン 16 ビットの列で、最後の累積値は32768です。`literal(decoder, width)` は等確率のビットを復号し、`finish(decoder)` は末尾マーカーとパディングを検査します。 [AV1 算術復号](https://aomediacodec.github.io/av1-spec/#parsing-process-for-symbol-decoder)

`stdlib` に `av1_partition` を指定すると、`defaults()` がタイル開始時のブロック分割 CDF を返します。`read(decoder, model, width, context, right, bottom, update)` は、4〜128画素の正方形ブロックで分割種別と次の状態を返します。`right` と `bottom` はブロックの右半分と下半分がタイル内に始まるかを表します。コンテキストの導出と分割木の走査は呼び出し側が行います。 [AV1 ブロック分割](https://aomediacodec.github.io/av1-spec/#decode-partition-syntax)

`av1_blocks.open(width, cols, rows, above, left, model, update)` は、64×64 または128×128のスーパーブロックを走査するカーソルを返します。寸法と座標は4画素単位です。`cols`・`rows` は有効範囲で、`above`・`left` は隣接ブロックの幅・高さを詰めた各32バイトの列です。隣接なしは0で表します。`next(cursor, decoder)` は葉ブロックとその符号化データの開始時点の復号状態を返します。呼び出し側がそのブロックのデータを消費した後、返されたカーソルと更新後の復号状態を使って続行できます。走査の終端では、次のスーパーブロックに引き継ぐ境界コンテキストと分割 CDF を返します。

`stdlib` に `av1_tile` を指定すると、`av1_tile.open(bytes, picture, ordinal, byte_limit)` が、タイル先頭スーパーブロックの原点・復号状態・走査カーソルを用意します。ループ復元を使うタイルでは、分割の前に復元パラメーターを復号する処理が必要です。 [AV1 タイル復号](https://aomediacodec.github.io/av1-spec/#decode-tile-syntax)

`av1_tile.predict_first(bytes, picture, decoder, width, height)` は、タイル先頭の葉ブロックのスキップ、CDEF インデックス、輝度・色差の予測モード、角度差分、CfL の係数、フィルターイントラのモードを読み取ります。`av1_intra.read` にはブロック寸法、周囲のモード、更新済み CDF を渡せます。戻り値には予測情報と、その直後の復号状態・CDF が含まれます。先頭ブロックの API は、セグメント、ブロックごとの差分、イントラブロックコピーを使う設定や、パレットが選ばれたブロックで `Unsupported` を返します。 [AV1 イントラフレームのモード情報](https://aomediacodec.github.io/av1-spec/#intra-frame-mode-info-syntax)

`av1_tile.transform_first(picture, mode, width, height)` は先頭イントラブロックの予測情報を受け取り、輝度の変換サイズとその直後の復号状態を返します。`av1_transform.read` には上と左のコンテキストと更新済み CDF を渡せます。`chroma_size` は色差のサブサンプリングから変換サイズを求めます。寸法の単位はいずれも4画素です。

`stdlib` に `av1_coeff` を指定すると、`defaults(base_q_idx)` が量子化パラメーターに応じた係数スキップ用 CDF を返します。`all_zero(decoder, model, transform, context, update)` は、変換ブロック内の全係数がゼロかを示すフラグを読みます。ブロック自体のスキップが真なら、このフラグは読みません。 [AV1 残差と係数構文](https://aomediacodec.github.io/av1-spec/#coefficients-syntax)

`av1_tile.residual_first(picture, mode, transform, width, height)` は、先頭の輝度変換について、変換種別と EOB を返します。EOB が正のとき、最後の非ゼロ係数は走査順で `EOB - 1` 番目です。戻り値には係数値の直前の復号状態と、更新された3種類の CDF が含まれます。 [AV1 変換種別](https://aomediacodec.github.io/av1-spec/#transform-type-syntax)

`av1_tile.levels_first(picture, transform, header)` にそのヘッダーを渡すと、`Quantized(coefficients, level, dc_category, next_decoder, next_model)` が得られます。`coefficients` は EOB までの符号付き32ビット整数を走査順に並べたリトルエンディアンのバイト列です。 `level` は係数の絶対値の合計を最大63に丸めた値、`dc_category` は DC 係数の符号を表す 0（ゼロ）、1（負）、2（正）です。独自に組み立てる場合は、`stdlib` に `av1_levels` を指定して `defaults(base_q_idx)` と `read(decoder, model, transform, kind, eob, chroma, dc_context, update)` を使えます。`av1_scan.geometry(transform, kind)` は、走査順を行優先の位置番号へ変換する符号なし16ビットのビッグエンディアン列を返します。 [AV1 係数構文](https://aomediacodec.github.io/av1-spec/#coefficients-syntax) [AV1 走査順](https://aomediacodec.github.io/av1-spec/#scan-tables)

`av1_tile.dequant_first(picture, transform, header, levels, depth)` は、先頭の輝度ブロックの係数を逆量子化して `Raster(width, height, coefficients)` を返します。係数は行優先の符号付き32ビット値をリトルエンディアンで並べ、EOB より後はゼロで埋めます。幅と高さはそれぞれ最大32です。セグメンテーションやブロック単位の量子化差分を使う場合は、実効量子化インデックスとセグメントの可逆フラグを指定して `av1_dequant.for_plane(input, settings, transform, kind, depth, qindex, plane, lossless)` を使えます。8・10・12ビットと規格の輝度・色差の量子化行列に対応します。 [AV1 逆量子化](https://aomediacodec.github.io/av1-spec/#reconstruction-and-dequantization) [AV1 量子化行列](https://aomediacodec.github.io/av1-spec/#quantizer-matrix-tables)

同じ行列を複数のブロックで再利用する場合は、`av1_quant_matrix.weights(level, chroma, transform)` が返す行順のバイト列を `av1_dequant.apply(input, transform, kind, depth, qindex, dc_delta, ac_delta, weights)` に渡せます。レベル15の均一行列は空のバイト列で表します。 [AV1 量子化行列](https://aomediacodec.github.io/av1-spec/#quantizer-matrix-tables)

`av1_tile.inverse_first(picture, transform, header, coefficients, depth)` は逆量子化済みの係数から、元の変換幅・高さで `Residual(width, height, values)` を返します。残差は行優先の符号付き32ビット値をリトルエンディアンで並べます。一般のブロックは `av1_inverse.apply(coefficients, transform, kind, depth, lossless)` で処理でき、DCT、ADST、FlipADST、恒等変換と可逆4×4 Walsh–Hadamard 変換を扱います。`av1_reconstruct.compose(prediction, residual, depth)` は、行優先の符号なし16ビットリトルエンディアンの予測画素に残差を加え、指定ビット深度の範囲に収めて同じ形式で返します。 [AV1 逆変換](https://aomediacodec.github.io/av1-spec/#inverse-transform-process) [AV1 画素の再構成](https://aomediacodec.github.io/av1-spec/#reconstruction-and-dequantization)

`av1_tile.reconstruct_first(data, mode, residual)` は、タイルの左上にある最初の輝度変換ブロックを再構成します。ビット深度と境界フィルターの設定はシーケンスヘッダーから、予測モードは復号済みの `mode` から取得します。一般のブロックでは `av1_intra_predict.predict` または `av1_intra_predict.filtered` に、上側と左側の利用可能な画素と左上の画素を渡せます。境界画素と予測結果は符号なし16ビットリトルエンディアンで、境界が利用できない側は空のバイト列を渡します。方向予測、DC、Smooth、Paeth、境界フィルターとアップサンプリング、Filter Intra を扱います。`av1_cfl.predict` は再構成済みの輝度と DC 予測済みの色差から色差を予測し、サブサンプリングと画像端の繰り返しを適用します。色差を含む画像全体の復号は今後の対応です。 [AV1 イントラ予測](https://aomediacodec.github.io/av1-spec/#intra-prediction-process) [AV1 輝度からの色差予測](https://aomediacodec.github.io/av1-spec/#predict-chroma-from-luma-process)

`stdlib` に `av1_inter_prediction` を指定すると、8・10・12ビットの AV1 参照予測をブロック単位で利用できます。`scale(Axis.Motion(current, reference, origin, motion, subsampled))` は、現在フレームと参照フレームの輝度サイズ、現在のプレーンのサンプル座標、クランプ済みの1/8輝度サンプル単位の動きベクトル成分から、参照座標と間隔を1/1024プレーンサンプル単位で求めます。
`predict(reference, width, height, Block.At(x, y, w, h, dx, dy, horizontal_filter, vertical_filter, depth, compound))` は、符号なし16ビット LE の参照プレーンから最大128×128のブロックを予測します。フィルターの番号は順に Regular、Smooth、Sharp、Bilinear です。戻り値は符号付き32ビット LE で、`pixels(prediction, depth, blend)` に渡すと、単一参照、2参照の平均、表示順の距離による加重のいずれかで符号なし16ビット LE の画素を得られます。 [AV1 参照予測](https://aomediacodec.github.io/av1-spec/#inter-prediction-process)


`stdlib` に `av1_video_header` を指定すると、`start(sequence)` が `av1_sequence.payload` で解析したシーケンスから参照状態を作ります。`read(decoder, payload, temporal, spatial)` はフレーム OBU かフレームヘッダー OBU のペイロードを量子化パラメーターまで読み、`Read(header, next_decoder)` を返します。`header` には表示種別、画像寸法、動き補償とタイルの設定、参照スロット番号、量子化開始と終了のビット位置が含まれます。後続の OBU には `next_decoder` を渡し、シーケンスが変わる場合は `start` で初期化します。表示・非表示・既存参照の再表示を処理し、必要な参照が得られない場合は `MissingReference` を返します。 [AV1 フレームヘッダー構文](https://aomediacodec.github.io/av1-spec/#uncompressed-header-syntax)


`stdlib` に `av1_video_picture` を指定すると、`start(sequence)` で参照状態を作れます。`read(decoder, data, position)` は指定バイト位置のフレーム OBU、またはフレームヘッダーと後続のタイルグループを読み、`Read(picture, next_decoder, next_position)` を返します。変換モード、セグメンテーション、ループフィルター、大域動き、フィルムグレインを読み、再利用される設定を参照スロットに保存します。`Coded` のタイル範囲は元の `data` を参照する64ビット LE の開始・終了位置の列です。終了位置は範囲に含みません。`Existing` は再表示する参照と保存済みのフィルムグレイン設定を返します。 [AV1 フレーム OBU とタイルグループ](https://aomediacodec.github.io/av1-spec/#frame-obu-syntax)

`av1_tile_begin.read` はタイルの範囲とレイアウトから最初のスーパーブロックを開きます。`av1_inter_block_header` はスキップとイントラ／インターのフラグを読み、`av1_inter_motion.references` は上・左のブロックに応じて単一参照または複合参照を読みます。選んだ参照の動きベクトル候補から `av1_inter_mode.contexts` でコンテキストを作り、`av1_inter_motion.selected` で予測モード、候補インデックス、各参照の動きベクトル差分を読みます。後続ブロックには、返されたエントロピー復号器と更新済みの確率テーブルを渡せます。 [AV1 のモード情報](https://aomediacodec.github.io/av1-spec/#mode-info-syntax)

フレームで時間方向の動きベクトル参照が無効な場合、`av1_inter_vectors.read_spatial` は周辺ブロックの候補を順位付けし、大域動きモデル、予測モード、符号化された差分から最終ベクトルを求めます。返されたタイル状態を後続ブロックに渡し、イントラブロックは `av1_mv_spatial.store` で記録します。座標とブロック寸法の単位は輝度4サンプルで、ベクトルの単位は輝度1/8サンプルです。 [AV1 の動きベクトル候補探索](https://aomediacodec.github.io/av1-spec/#find-mv-stack-process)

時間方向の候補を使うフレームでは、`av1_mv_history.project` にフレームヘッダーの参照スロット対応と出力順ヒントを渡し、得られた投影と参照方向を `av1_inter_vectors.read` で使います。`av1_mv_field.save` は復号したブロックから次のフレーム用のベクトルを8×8輝度格子に保存します。フレームの復号後に `av1_mv_history.save` へ更新マスクと格子を渡すと、対応する参照スロットが更新されます。 [AV1 の動きベクトル場の推定](https://aomediacodec.github.io/av1-spec/#motion-field-estimation-process)

`av1_inter_frame.configuration` は、シーケンスとフレームのヘッダーから、動きベクトル確定後に必要な予測設定を組み立てます。`av1_inter_tail.read` はブロックと周辺の情報を受け取り、イントラ予測との合成、動きモード、複合予測のマスク、垂直・水平の補間フィルターをビットストリーム順に読みます。返された復号器は変換サイズの構文を読む位置にあり、確率テーブルと周辺用の設定は後続ブロックで再利用できます。 [AV1 インターブロックのモード情報](https://aomediacodec.github.io/av1-spec/#inter-block-mode-info-syntax)

`av1_inter_pixels.predict` は参照プレーン、動きベクトル、補間設定から、単一参照または平均・距離加重の複合予測画素を生成します。`av1_inter_reconstruct.luma` は予測画素と復号器を受け取り、変換サイズと変換種別を読み、係数の逆量子化と逆変換を経て輝度ブロックを再構成します。出力は符号なし16ビット LE の画素列と、後続ブロックが使う復号器、変換グリッド、確率テーブル、係数コンテキストです。 [AV1 の再構成と逆量子化](https://aomediacodec.github.io/av1-spec/#reconstruction-and-dequantization)

動画デコーダーは、差分加重とウェッジによるマスク付き複合予測に対応します。`av1_inter_pixels.masked_luma` は輝度の予測画素とマスクを返し、`av1_compound_mask.sample` は同じマスクを色差のサブサンプリングに合わせて平均化します。`av1_inter_pixels.masked_chroma` はそのマスクを U と V の予測に使います。補間で保持した小数精度は、マスクによる合成後に丸めます。 [AV1 のマスク付き予測](https://aomediacodec.github.io/av1-spec/#mask-blend-process)

`av1_inter_reconstruct.block` は輝度と色差の予測画素を受け取り、64×64 輝度領域ごとに Y・U・V の順で残差を復号します。`Subsampling.Color(sx, sy)` は色差の水平・垂直サブサンプリングの有無を指定します。モノクロと色差を持たない小ブロックには空の U・V を渡します。復号器と確率テーブルは3プレーンで共有し、係数コンテキストはプレーン別に返します。 [AV1 の残差構文](https://aomediacodec.github.io/av1-spec/#residual-syntax)

`av1_inter_pixels.predict_frame` に復号したブロックのモード、フレームのグローバル動きモデル、整数動きベクトルの強制フラグを渡すと、参照ごとにアフィンワープか平行移動を選びます。ワープは8・10・12ビットの輝度・色差に対応し、複合予測では後段のブレンド用の精度を保持します。 [AV1 のブロックワープ](https://aomediacodec.github.io/av1-spec/#block-warp-process)

`av1_inter_tail.read_spatial` は復号済みの隣接ブロックを調べ、重なり候補とローカルワープ候補から動きモードを読みます。ローカルワープが選ばれると、候補から推定した変換を返します。`av1_inter_pixels.spatial_frame` を通してその結果を画素予測に渡せます。有効な変換を推定できない場合は平行移動を使います。 [AV1 のワープ候補と推定](https://aomediacodec.github.io/av1-spec/#find-warp-samples-process)

`av1_inter_tile.read` は解析済みのピクチャと参照プレーンを使ってタイルの分割木を走査し、インターとイントラのブロックを復号してフィルター適用前の Y・U・V を返します。イントラ予測は同じタイルで復号済みの画素を参照します。小さなインターブロックが色差を共有する場合は、各ブロックの動きベクトルと補間フィルターを使います。共有範囲にイントラブロックを含む場合は、最後のブロックの設定で色差範囲全体を予測します。出力はタイルの可視領域の LE16 画素列、復号器、更新後の CDF、復号したブロック数です。`av1_inter_tile.read_padded` はパディング込みの画素、変換サイズ、CDEF インデックス、デブロッキング用のブロック情報、フレーム内の位置で索引付けした復元単位も返します。初期 CDF はフレームが指定する参照から渡します。リセット時は `av1_inter_tile.defaults(base_q_idx)` を使えます。量子化差分はスーパーブロックごとに読み、イントラブロックとインターブロックの逆量子化に同じ量子化インデックスを使います。ループフィルター差分もスーパーブロックごとに読み、デブロッキングの強度に反映します。セグメントごとの量子化、可逆変換、デブロッキング差分、参照先、スキップ、大域動きの指定を読みます。前のフレームのセグメントマップを使う場合は `av1_inter_tile.read_segmented` にそのマップを渡します。パレットには `Unsupported` を返します。 [AV1 のタイル復号](https://aomediacodec.github.io/av1-spec/#decode-tile-syntax)

`av1_inter_frame_pixels.read` はインターフレームのタイルを結合し、デブロッキング、CDEF、超解像、ループ復元を順に適用します。ループ復元は Wiener と自己誘導フィルターに対応し、復元単位ごとの切り替えとタイルをまたぐ復元単位を扱えます。結果には次のフレームの参照に使える可視領域の Y・U・V と、`context_update_tile_id` が選んだ CDF が含まれます。フレーム終了時の CDF 更新が無効な場合は入力の CDF を返します。出力と参照には拡大後の画素を使い、フィルムグレインの合成は呼び出し側が行います。 [AV1 のループフィルター](https://aomediacodec.github.io/av1-spec/#loop-filter-process) [AV1 のループ復元](https://aomediacodec.github.io/av1-spec/#loop-restoration-process)

`stdlib` に `av1_video_pixels` を指定すると、`start()` と `read(data, position, state, pixel_limit)` で AV1 の OBU 列を順に復号できます。最初はオフセット 0 と `start()` の結果を渡し、以降は `Frame(image, display, next_state, next_offset)` の状態とオフセットを使います。`image` は 16 ビットリトルエンディアンの Y・U・V プレーンを含みます。`display` には順序ヒントと表示フラグ、保存済みフレームを表示するフラグ、フィルムグレインの合成パラメーターが入ります。非表示フレームも参照スロットを更新します。キーフレームとインターフレームは、スーパーブロックごとの量子化差分とループフィルター差分に対応します。

参照スロットにはフレームの画素と CDF を保存します。動きベクトルの再利用を有効にしたシーケンスでは、参照に使うインターフレームの 8×8 動きベクトルも保存します。次のフレームでは、指定されたスロットの確率を読み出して観測回数を初期化し、フレームヘッダーの指定に従って参照の動きベクトルを現在のフレームへ投影します。量子化差分、ループフィルター差分、セグメント ID と時間予測の確率も同じスロットから引き継ぎます。セグメントを持つ参照には符号化時の輝度4サンプル格子も保存します。時間予測はこの格子を使い、マップの更新指定がないフレームは参照の格子をそのまま保存します。`pixel_limit` は拡大後の画素数に適用します。動きベクトルは符号化時の 8×8 格子に保存します。 [AV1 のフレームヘッダー](https://aomediacodec.github.io/av1-spec/#uncompressed-header-syntax) [AV1 の動きベクトルの推定](https://aomediacodec.github.io/av1-spec/#motion-field-estimation-process)

`stdlib` に `avif_pixels` を指定すると、`decode_lossless(data, pixel_limit)` が可逆 AVIF のプライマリ画像を `Pixels(width, height, depth, mono, subx, suby, Samples(y, u, v))` として返します。8・10・12ビットのモノクロ、4:2:0、4:2:2、4:4:4 に対応します。各プレーンは行優先の符号なし16ビットリトルエンディアンです。`subx`・`suby` が真の軸ではクロマの寸法を半分に切り上げます。モノクロ画像の `u`・`v` は空です。`pixel_limit` は画像の幅と高さの積に適用し、超過時は `OutputLimit` を返します。

複数タイルのキーフレームと、全セグメントが可逆の画像を扱います。超解像、フィルムグレイン、パレット、イントラブロックコピーを使う入力や、非可逆のセグメントを含む画像は `Unsupported` を返します。`decode_lossless_mono` は従来どおりモノクロ画像を `Pixels(width, height, depth, samples)` で返します。AV1 の OBU 列は `av1_lossless.decode(data, pixel_limit)` または `av1_lossless_mono.decode(data, pixel_limit)` で直接扱えます。 [AVIF ファイル形式](https://aomediacodec.github.io/av1-avif/) [AV1 タイル復号](https://aomediacodec.github.io/av1-spec/#decode-tile-syntax)

`avif_pixels.decode(data, pixel_limit)` は上記の可逆画像に加え、非可逆のキーフレームを同じ `Pixels` 形式で返します。8・10・12ビットのモノクロ、4:2:0、4:2:2、4:4:4 と複数タイルに対応します。非可逆入力ではタイルを結合した後にデブロッキング、CDEF、超解像、ループ復元を順に適用します。ループ復元は Wiener と自己誘導フィルターに対応し、拡大後の寸法を使って復元単位を組み立てます。復元単位ごとの切り替えとタイルをまたぐ復元単位も扱います。`pixel_limit` は拡大後の幅と高さの積で判定します。ブロック単位の量子化差分に対応します。各タイルの量子化インデックスはフレームの基準値から始まり、差分が指定されたスーパーブロックで更新されます。ブロック単位のループフィルター差分は、輝度の各方向と色差のデブロッキング強度に反映します。非可逆キーフレームでブロックごとのセグメント ID を復号し、セグメント別の量子化パラメーターと、輝度の各方向・色差のデブロッキング差分を適用します。可逆・非可逆セグメントが混在する画像では、ブロックごとに変換サイズ、色差予測の条件、可逆変換を切り替えます。AV1 の OBU 列には `av1_lossless.decode_picture(data, pixel_limit)` を使用します。 [AV1 セグメンテーション仕様](https://aomediacodec.github.io/av1-spec/#intra-segment-id-syntax) [AV1 超解像仕様](https://aomediacodec.github.io/av1-spec/#upscaling-process) [AV1 ループ復元仕様](https://aomediacodec.github.io/av1-spec/#loop-restoration-process)

`avif.photo(data, byte_limit)` は AV1 静止画のプライマリ項目、任意のアルファ項目、色がアルファで乗算済みかどうかを `Items(primary, alpha, premultiplied)` で返します。バイト上限は両項目の圧縮データの合計です。`avif_pixels.decode_with_alpha(data, pixel_limit)` は両項目を復号して `Raster(color, alpha, premultiplied)` を返します。`color` は `decode` と同じ `Pixels` 形式です。`alpha` は `Option<String>` で、各サンプルは色と同じビット深度の符号なし16ビットリトルエンディアンです。`premultiplied` はファイルの `prem` 参照を反映します。 [AVIF の補助画像項目](https://aomediacodec.github.io/av1-avif/#auxiliary-images-and-sequences)

`stdlib` に `jxl` を指定すると、`jxl.codestream(data, byte_limit)` は JPEG XL のサイズヘッダーを読み、`Image.Coded(width, height, bytes)` を返します。生のコードストリームと、単一の `jxlc` または番号順の `jxlp` に格納されたコンテナを扱います。上限は取り出したコードストリームのバイト数に適用します。コンテナの版1で番号順に並んでいない `jxlp` は `Unsupported` を返します。`jxl.metadata(data, byte_limit)` は画像の向き、ビット深度、色設定、追加チャンネル、アニメーション情報を読み取ります。`jxl.first_frame(data, byte_limit)` は埋め込み ICC やプレビューを使わない単一の全画面静止フレームについて、Modular／VarDCT の符号化設定とグループのサイズを取得します。`jxl.group(frame, index, byte_limit)` は 0 から数えた論理順でグループの圧縮データを返します。目次でグループの格納順が変更されている場合も、同じ番号で取得できます。 [JPEG XL ファイル形式](https://www.iso.org/standard/91379.html) [JPEG XL 形式の概要](https://github.com/libjxl/libjxl/blob/main/doc/format_overview.md)

`jxl.decode(data, byte_limit, pixel_limit)` は、JPEG XL 静止画像から `Pixels.Raster(width, height, channels, depth, bytes)` を返します。各辺が 1,024 画素以下の単一グループと複数グループを復号します。出力はコードストリームの画素順で、1 サンプルはリトルエンディアンの 2 バイトです。チャンネルは画素ごとに並びます。

Modular は 1〜16 ビットの整数グレースケールと RGB、同じ深度の非乗算アルファに対応します。予測木、HybridUint、加重予測と可逆色変換を適用します。コンテキストマップは直接表現と、Move-to-Front を含むエントロピー符号化に対応します。Huffman と ANS の両方で LZ77 を展開し、行やチャンネルをまたぐ参照を処理します。明示パレット、暗黙の色と差分パレットを復元し、加重予測や可逆色変換と組み合わせられます。Squeeze は既定と明示の変換順に対応し、水平方向と垂直方向で、残差を対象チャンネルの直後または末尾に置く形式を処理します。復号する中間チャンネルは最大 4,096 本で、サンプル列は 18 MiB までです。グループごとの予測木や変換を適用し、フレーム共通の変換はチャンネルを合成してから戻します。複数パスと、並べ替えて格納されたグループにも対応します。

VarDCT は既定の XYB 変換を使う 1〜16 ビットの整数画像を、D65 の sRGB またはグレースケールで返します。追加チャンネルのない画像で、標準 AC 量子化行列、カスタム DC 量子化重み、輝度から色差を復元するカスタム色相関、矩形 DCT、Identity、DCT2、DCT4、DCT4×8、DCT8×4、AFV の全4方向、DC 平滑化と並べ替えグループに対応します。カスタム係数順序は、矩形 DCT を含む全13の変換グループで使えます。最大11の AC パスを読み取り、周波数帯で分割した係数とシフトで精度を分けた係数を合成して、最終パスの画素を返します。既定パラメーターの Gaborish と EPF を適用でき、EPF は 1〜3 回の設定に対応します。カスタムフィルター、プログレッシブ DC フレーム、カスタム XYB 変換は実装対象に残っています。 [libjxl の AFV 基底](https://github.com/libjxl/libjxl/blob/bd5cb94d34b5ae32c5e909b0e3f70093d5f98274/lib/jxl/dec_transforms-inl.h#L95) [libjxl ライセンス](../stdlib/third-party/libjxl-LICENSE.txt)


`stdlib` に `webm` を指定すると、`webm.video_track(data, ordinal)` は VP8・VP9・AV1 の映像トラックについて `Track.Video(number, codec, width, height, timestamp_scale, default_duration, codec_delay, codec_private)` を返します。映像トラックの番号 `ordinal` は 0 から始まり、`number` はコンテナ内のトラック番号です。`timestamp_scale` はタイムスタンプ単位あたりのナノ秒で、`default_duration` と `codec_delay` もナノ秒です。

`webm.open(data, ordinal)` が返すカーソルを `webm.next(cursor, byte_limit)` に渡すと、`Step.Packet(sample, next_cursor)` または `Step.End` を返します。各 `Sample.Coded(timestamp_ns, duration_ns, keyframe, bytes)` はコンテナ順です。時間はコーデック遅延を反映し、表示時間の指定が得られない場合は `duration_ns` が 0 になります。サイズ不定の Segment・Cluster、SimpleBlock と BlockGroup に対応しています。VP8 パケットは取得順に `vp8_video.decode` へ渡せます。映像ブロックの lacing とトラックの圧縮・暗号化は現在 `Unsupported` を返します。 [WebM コンテナ仕様](https://www.webmproject.org/docs/container/) [RFC 8794](https://www.rfc-editor.org/rfc/rfc8794)

`stdlib` に `mp4` を指定すると、`mp4.video_track(data, ordinal)` は `Track.Video(id, codec, width, height, timescale, sample_count, configuration)` を返します。`mp4.video_sample(data, ordinal, number, byte_limit)` は `Sample.Coded(dts, pts, duration, sync, bytes)` を返します。動画トラックとサンプルの番号は 0 から始まり、サンプルは復号順です。時刻と期間は編集リスト適用前のメディア時刻で、1 秒は `timescale` 単位です。設定とサンプルは MP4 に格納されたバイト列で返します。対象はファイル内にデータを持ち、サンプル記述が一つの AVC、HEVC、AV1、VP8、VP9 動画トラックです。

通常のサンプル表、フラグメント MP4、両者が混在するファイルを読み取れます。フラグメントは初期化情報の `moov` と一緒に渡します。`trex`・`tfhd` の既定値、`trun` のサンプル情報と符号付き表示時刻オフセット、`tfdt` の復号時刻を扱います。QuickTime の `jpeg` トラックでは空の `configuration` を返し、取り出したサンプルを `mjpeg.decode_frame` で復号できます。AVC・HEVC・VP9 の MP4 サンプルからの画素復号、音声トラックの取り出し、暗号化サンプルの処理は今後の対応です。 [ISO Base Media File Format](https://www.iso.org/standard/85596.html) [AV1 の格納仕様](https://aomediacodec.github.io/av1-isobmff/) [QuickTime の動画サンプル](https://developer.apple.com/documentation/quicktime-file-format/video_sample_data)

`stdlib` に `video_nal` を指定すると、MP4 から取得した AVC（H.264）と HEVC（H.265）の圧縮データを Annex B 形式に変換できます。`video_nal.codec(tag)` にトラックのコーデック識別子を渡すと、`avc1`・`avc3` は `Avc`、`hvc1`・`hev1` は `Hevc` になります。`configuration(codec, data, byte_limit)` は `avcC` または `hvcC` を読み、`AnnexB(length_width, headers)` を返します。`convert(codec, sample, length_width, byte_limit)` はサンプル内の長さフィールドを4バイトの開始コードに置き換え、NAL ユニットの元の順序を保ちます。バイト上限には開始コードも含まれます。ストリームの開始時など、設定情報が必要な位置では `headers` をサンプルと一緒に出力できます。 [FFmpeg の Annex B 変換](https://www.ffmpeg.org/ffmpeg-bitstream-filters.html)

`stdlib` に `av1_containers` を指定すると、`open_mp4(data, ordinal, pixel_limit)`、`open_webm(data, ordinal, pixel_limit)`、`open_ivf(data)` で AV1 映像トラックを開けます。`Open.Ready(track, cursor)` のカーソルを `read(data, cursor, byte_limit, pixel_limit)` に順に渡すと、復号順に `Step.Packet(picture, timing, sync, next_cursor)` が返ります。MP4 と IVF では開いたときと同じデータを渡します。WebM の入力はカーソルが保持するため、`read` のデータには空文字列を渡せます。

`picture` は表示する画像と表示情報を含む `Some(Output(image, display))`、または表示画像がない `None` です。非表示フレームも内部で復号し、参照状態を次に渡します。MP4 の時刻は `Ticks(dts, pts, duration, timescale)`、WebM の時刻は `Nanoseconds(pts, duration)`、IVF の時刻はヘッダーの時間単位で `IvfTicks(timestamp)` を返します。IVF の `sync` は `false` です。表示順が必要な呼び出し側は、返された PTS を使います。圧縮パケットのサイズには `byte_limit`、拡大後の画素数には `pixel_limit` を適用します。コンテナなしでパケットを渡す場合は、`av1_video_packets.configure(record, pixel_limit)` と `av1_video_packets.read(data, decoder, pixel_limit)` を使えます。 [AV1 の MP4 格納仕様](https://aomediacodec.github.io/av1-isobmff/#av1-sample-format) [Matroska の V_AV1 マッピング](https://www.matroska.org/technical/codec_specs.html#v_av1)

`stdlib` に `ivf` を指定すると、`ivf.open(data)` で VP8・VP9・AV1 の IVF ヘッダーを読み取れます。`Info.Video(codec, width, height, numerator, denominator, declared_frames)` の時刻単位は `numerator / denominator` 秒です。最初の位置に 32 を渡し、`ivf.read(data, position, byte_limit)` が返す `Step.Frame(timestamp, payload, next_position)` の位置を順に使います。フレーム数はヘッダーの値を返し、読み取りは実際のファイル末尾で `Step.End` になります。 [IVF のヘッダーとフレーム形式](https://chromium.googlesource.com/chromium/src/+/refs/heads/main/media/parsers/ivf_parser.h)

`ivf.write_header(info)` に続けて `ivf.write_packet(timestamp, payload)` の結果を連結すると、既に符号化されたフレームを IVF に格納できます。タイムスタンプは符号なし 64 ビットで、フレーム数が不明なときはヘッダーに `4294967295` を指定できます。 [FFmpeg の IVF マルチプレクサー](https://github.com/FFmpeg/FFmpeg/blob/master/libavformat/ivfenc.c)

`stdlib` に `vp9_packet` と `vp9_header` を指定すると、IVF・WebM・MP4 から取得した VP9 パケットのフレーム境界とヘッダーを読み取れます。`vp9_packet.open(data)` が返すインデックスを `frame(data, packet, index, byte_limit)` に渡すと、0 始まりの番号で `Coded(start, end, payload)` を取り出せます。インデックスのあるスーパーフレームは最大8フレームを格納でき、開始・終了位置は元のパケットに対するバイトオフセットです。

`vp9_header.prefix(payload)` はプロファイル、キーフレーム・表示・誤り耐性・イントラ専用のフラグと次のビット位置を返します。参照済みフレームを再表示する場合は `Existing(profile, slot)` を返します。`key(payload)` は4つのプロファイルのキーフレームについて、符号化サイズ・表示サイズ・色空間・サブサンプリング・8／10／12ビットの画素深度を読みます。 [VP9 ビットストリーム仕様 §6.2・附属書 B](https://storage.googleapis.com/downloads.webmproject.org/docs/vp9/vp9-bitstream-specification-v0.7-20170222-draft.pdf)

`vp9_frame.open_key(payload)` はキーフレームのループフィルター、量子化、セグメンテーション、フレームコンテキストのフラグとパーティションを返します。`Partitions.Coded(log2_cols, log2_rows, compressed_start, tiles_start)` の各位置は元のペイロードに対するバイトオフセットです。`vp9_frame.tile(payload, partitions, ordinal, byte_limit)` で行順に並んだタイルを取得できます。フィルター差分、セグメント確率、機能値の表は 1 要素ごとに値へ 32768 を加えた LE16 で、無効なセグメント機能は 65535 です。

`vp9_entropy.begin(payload, first, end)` は圧縮ヘッダーまたはタイルを開き、先頭のマーカービットを検査します。圧縮ヘッダーでは `transform_mode(payload, end, reader, lossless)` が変換サイズモードと次の復号器を返します。`finish(payload, end, reader)` は構文を読み終えた位置からパーティション末尾までのゼロパディングを確認します。 [VP9 ビットストリーム仕様 §6.2–6.4・§9.2](https://storage.googleapis.com/downloads.webmproject.org/docs/vp9/vp9-bitstream-specification-v0.7-20170222-draft.pdf)

`stdlib` に `vp8_containers` を指定すると、`open_ivf(data)`、`open_webm(data, ordinal)`、`open_mp4(data, ordinal)` で VP8 の映像を開けます。`Open.Ready(track, cursor)` が返すカーソルを `read(data, cursor, byte_limit, pixel_limit)` に渡すと、復号済みの Y・U・V、表示フラグ、時刻と次のカーソルが `Step.Frame(show, image, timing, next_cursor)` に入ります。IVF の `Ticks(timestamp)` はヘッダーの時刻単位を使用し、WebM の `Nanoseconds(timestamp, duration)` はナノ秒です。表示フラグが無効なフレームも参照状態を更新します。IVF と MP4 は毎回元データを渡し、WebM はカーソルがデータを保持するため空文字列を渡せます。

MP4 は通常のサンプル表とフラグメントから `vp08` トラックを読み取ります。`MediaTicks(dts, pts, duration, timescale, sync)` の時刻と期間は、1 秒を `timescale` 単位とするメディア時刻です。`sync` はコンテナの同期サンプルフラグです。 [VP Codec ISO Media File Format Binding](https://www.webmproject.org/vp9/mp4/)

`stdlib` に `avi` を指定すると、`avi.video_track(data, ordinal)` は `Track.Video(stream, codec, width, height, timescale, frame_duration, start_time, sample_count)` を返します。`ordinal` は映像トラック内の 0 始まりの番号で、`stream` は音声などを含むファイル内のストリーム番号です。`avi.video_sample(data, ordinal, number, byte_limit)` は `Sample.Coded(time, duration, bytes)` を返します。`avi.video_frame(data, ordinal, number, byte_limit, pixel_limit)` は `MJPG` を復号し、`Frame.Pixels(time, duration, width, height, channels, pixels)` を返します。ドロップされたフレームは生サンプルでは空のバイト列、画素の取得では `Dropped` になります。時刻は `timescale` 単位です。

AVI は `movi`、その中の `rec ` リスト、後続の OpenDML `AVIX` をファイル順に読みます。サンプルをチャンクごとに格納した映像ストリームを扱います。インデックスで指定された並び順が必須のファイルは `Unsupported` を返します。音声とインターレース Motion JPEG は今後の対応です。 [AVI RIFF 仕様](https://learn.microsoft.com/en-us/windows/win32/directshow/avi-riff-file-reference) [OpenDML 拡張](https://www.jmcgowan.com/odmlff2.pdf)

`stdlib` に `avi_writer` を指定すると、`avi_writer.encode_mjpeg(width, height, channels, pixels, rate, scale, quality, byte_limit)` が、映像 1 トラックと `idx1` インデックスを含む AVI のバイト列を返します。入力は同じ寸法の 8 ビットのグレースケールまたは RGB フレームを詰めて連結したものです。フレームレートは `rate / scale`、JPEG の品質は 1〜100 です。チャンクのパディングとインデックスを含むファイル全体に出力上限を適用します。書き出しは単一 RIFF の AVI 1.0 形式に対応しています。 [AVI RIFF 仕様](https://learn.microsoft.com/en-us/windows/win32/directshow/avi-riff-file-reference) [AVI 1.0 のインデックス](https://learn.microsoft.com/en-us/previous-versions/ms779634(v=vs.85))

`stdlib` に `mjpeg` を指定すると、`mjpeg.decode_frame(data, pixel_limit)` はベースライン JPEG で符号化された1フレームを復号します。AVI の Motion JPEG DIB でハフマン表が省略されている場合は既定表を使います。`mjpeg.encode_frame(width, height, channels, pixels, quality)` は 8 ビットのグレースケールまたは RGB ラスターから、復号時に必要な表を含む JPEG フレームを生成します。 [OpenDML の Motion JPEG DIB](https://www.jmcgowan.com/odmlff2.pdf#page=36) [JPEG T.81 附属書 K](https://www.w3.org/Graphics/JPEG/itu-t81.pdf)

`stdlib` に `mjpeg_containers` を指定すると、`open_avi(data, ordinal)` と `open_mp4(data, ordinal)` で AVI の `MJPG` と QuickTime の `jpeg` トラックを開けます。QuickTime は通常のサンプル表とフラグメントの両方を扱います。`read(data, track, index, byte_limit, pixel_limit)` に元データ、取得したトラック、0 始まりのサンプル番号を渡すと、`Frame(image, timing)` を返します。欠落した AVI サンプルは `Dropped(timing)` となり、そのサンプルの時刻と期間を保持します。`AviTicks(timestamp, duration, rate)` と `MediaTicks(dts, pts, duration, timescale, sync)` の時刻は、それぞれ 1 秒あたり `rate` 単位と `timescale` 単位です。 [QuickTime の映像コーデック識別子](https://developer.apple.com/documentation/quicktime-file-format/quicktime_video_codec_type)

`stdlib` で `zstd` を選ぶと、`zstd.compress(value)` でバイナリを含む `String` を Zstandard の単一フレームに符号化できます。最大128 KiB の各ブロックを、生データ、同一バイトの連長符号化（RLE）、最大33件の LZ77 一致を使う圧縮表現のうち最小の形式で格納します。複数の一致は Zstandard の既定 FSE 表で符号化します。`zstd.compress_checksummed(value)` は XXH64 の下位 32 ビットをフレーム末尾に付けます。`zstd.decompress_basic(frame, limit)` は生データと RLE で構成された単一フレームを復号し、出力上限、宣言された内容サイズ、チェックサムを検査します。チェックサムが一致しなければ `ChecksumMismatch` が返ります。圧縮ブロック、辞書を指定するフレーム、スキップ可能フレームには `Unsupported` を返します。 [RFC 8878 §3.1.1](https://www.rfc-editor.org/rfc/rfc8878.html#section-3.1.1)

`zstd.frame_header(input, offset)` は通常フレームのウィンドウサイズ、内容サイズ、辞書 ID、チェックサムの有無と最初のブロック位置を読み取ります。スキップ可能フレームでは末尾の位置を返します。`zstd.block_header(input, offset)` はブロックの種別、ペイロード範囲、最終ブロックかどうかを読み取ります。これらの読み取りで、不明な形式や途切れたヘッダーは `None` になります。 [RFC 8878 §3](https://www.rfc-editor.org/rfc/rfc8878.html#section-3)

`zstd.decompress(input, limit)` は、単一または連結されたフレームを入力順に展開し、スキップ可能フレームを読み飛ばします。チェックサムをフレームごとに検査し、連結後の出力全体に上限を適用します。圧縮ブロックは生データ、RLE、Huffman のリテラルに対応しています。Huffman の重みは直接表現と FSE 符号化に対応し、1本または4本のビット列を読みます。同じフレーム内で過去のブロックのデータ、復号表、繰り返しオフセットを参照できます。辞書を指定するフレームには `Unsupported` を返します。 [RFC 8878 §3.1](https://www.rfc-editor.org/rfc/rfc8878.html#section-3.1)

`zstd.decompress_with_dictionary(input, dictionary, limit)` は、生データの辞書と学習済み辞書を使って展開します。学習済み辞書から Huffman・FSE 表と繰り返しオフセットを読み込み、フレームに辞書 ID があれば一致を検査します。形式が壊れた辞書や8バイト未満の辞書は `InvalidDictionary`、ID が違う場合は `DictionaryMismatch` を返します。 [RFC 8878 §5](https://www.rfc-editor.org/rfc/rfc8878.html#section-5)

`zstd.decompress_with_raw_dictionary(input, dictionary, limit)` は、辞書を生データとして指定する API です。先頭4バイトが学習済み辞書の識別値と一致する生データも扱えます。

`zstd_fse` は確率分布ヘッダーを読み、状態ごとのシンボル、消費ビット数、次の状態の基準値を持つ FSE 復号表を生成します。`step` は表と後方ビット列からシンボル、次の状態、次のビット位置を返します。入力の欠落やシンボル数・精度の上限超過は `None` です。 [RFC 8878 §4.1](https://www.rfc-editor.org/rfc/rfc8878.html#section-4.1)

`stdlib` で `dns` を選ぶと、DNS のワイヤー形式を読み書きできます。`dns.dotted_name` はドット区切りのラベルを未圧縮の名前に変換し、`dns.query` はその名前から質問を1件含むメッセージを生成します。`header` は ID・フラグ・件数、`message` は検証したメッセージの各レコード区分の開始位置を返します。`question_at` と `record_at` は指定位置から1件読み、`name_at` と `name_data` は圧縮名を展開します。展開結果には長さ付きラベルと終端のゼロを含めます。`name_data` は NS・CNAME・PTR のデータ範囲を検査します。 [RFC 1035 §4.1](https://www.rfc-editor.org/rfc/rfc1035.html#section-4.1)

`policy.json` の `stdlib` で `dns_tcp` を選び、呼び出し元のレイヤーで `Tcp` エフェクトと `stdlib_io` への依存を宣言します。`dns_tcp.exchange(endpoint, id, name, kind, cls, recursive)` は、`--tcp` のマニフェストで指定したエンドポイントへ問い合わせを1件送ります。`name` には未圧縮の名前を渡します。応答の ID・方向・オペコードを確認し、質問が1件なら名前・型・クラスを照合します。名前の比較では ASCII の大文字・小文字を同一視します。ヘッダーでエラーを示し、質問を省略した応答も返します。成功時は検証済みの応答バイト列を返し、`dns.message` で各区分の開始位置を取得できます。接続、書き込み、読み取り、応答照合、切断の結果は TCP の記録から再生できます。 [RFC 1035 §4.2.2](https://www.rfc-editor.org/rfc/rfc1035.html#section-4.2.2) · [RFC 7766 §7](https://www.rfc-editor.org/rfc/rfc7766.html#section-7) · [RFC 4343 §2](https://www.rfc-editor.org/rfc/rfc4343.html#section-2)

`dns_udp` を選ぶと、`dns_udp.exchange(endpoint, id, name, kind, cls, recursive, timeout_ms)` から UDP で問い合わせできます。呼び出し元のレイヤーには `Udp` と `Tcp`、`stdlib_io` への依存を指定します。応答元、ID、質問名、型、クラスを照合し、一致した応答に切り詰めフラグがあれば TCP で問い合わせ直します。両方のマニフェストに同じ ID とアドレスを登録します。`timeout_ms` は UDP の待ち時間で、再試行時の TCP の待ち時間は `--tcp` の設定に従います。成功時は応答バイト列を返します。 [RFC 1035 §4.2.1](https://www.rfc-editor.org/rfc/rfc1035.html#section-4.2.1) · [RFC 7766 §5](https://www.rfc-editor.org/rfc/rfc7766.html#section-5) · [RFC 5452 §9.1](https://www.rfc-editor.org/rfc/rfc5452.html#section-9.1)

`stdlib` で `dns_cache` を選ぶと、`dns_cache.remember(endpoint, received, packet)` で `dns_tcp.exchange` や `dns_udp.exchange` の応答から保存用エントリーを作れます。エントリーは呼び出し側で保持します。`dns_cache.lookup(entry, endpoint, now, id, name, kind, cls, recursive)` は、同じ相手への同じ質問が有効期間内にあれば応答の ID を付け替え、TTL から経過秒を引いて返します。`received` と `now` は同じ単調時計の秒値を使います。いずれかのレコードが期限切れなら応答全体を失効させます。質問名を含むゾーンの SOA がある NXDOMAIN と NODATA には、SOA の TTL と MINIMUM の小さい方を上限に使います。OPT、TSIG、SIG(0) などを含むメッセージはキャッシュ対象外です。 [RFC 2181 §8](https://www.rfc-editor.org/rfc/rfc2181.html#section-8) · [RFC 2308 §5](https://www.rfc-editor.org/rfc/rfc2308.html#section-5) · [RFC 6891 §6.1.1](https://www.rfc-editor.org/rfc/rfc6891.html#section-6.1.1)

`collections` は `Vector<T, 2>` の `first`、`second`、`swap` と、整数を昇順に並べる `ordered_pair` を提供します。型引数とベクターの境界は呼び出し時に検証します。

`metrics` は `counter_add` で非負の任意精度カウンターを加算します。`histogram(lower, upper)` は `lower < upper` を満たす2つの境界で、`lower` 未満、`lower` 以上 `upper` 未満、`upper` 以上の3区間を作ります。`observe` は観測値が属する区間だけを1増やし、`count` は全区間の合計を返します。`merge` は同じ境界を持つヒストグラムの区間ごとの件数を加算し、境界が異なる場合は `None` を返します。集計は純粋関数で、観測値と集計値を呼び出し元が管理します。

`stdlib` で `iter` を選ぶと、`iter.range(start, stop, stride)` で整数の半開区間を作れます。`start` を含み、`stop` は含みません。刻み幅が正なら昇順、負なら降順になり、進む向きに要素がなければ空の範囲を返します。刻み幅がゼロなら `None` です。

`iter.remaining` は残り件数、`iter.next` は先頭の値と残りの範囲、`iter.nth` は指定した0始まりの位置の値を返します。`next` は空の場合、`nth` は位置が範囲外の場合に `None` を返します。`iter.split_at(span, count)` は先頭から指定件数を取り出し、前半と後半の範囲を返します。分割位置は0から残り件数までです。各操作は要素を列挙せず、任意精度整数で計算します。

`stdlib` で `sort` を選ぶと、`sort.int2`、`sort.int3`、`sort.int4` で固定長の整数ベクターを昇順に並べられます。`sort.indices2`、`sort.indices3`、`sort.indices4` は、整列後の各位置に対応する元の添字を返します。添字の範囲と重複がないこと、値の昇順、同値の要素が元の順に並ぶことを契約で検証します。ベクターの `at(values, index)` は事前条件と事後条件でも使えます。検証器は、その式を評価する経路で添字が範囲内にあることを確認します。

`strings` は空文字を判定する `is_empty`、空文字に既定値を使う `or_else`、真偽値を変換する `bool_text` と `parse_bool` を提供します。`parse_bool` が受け付ける表記は `"true"` と `"false"` です。

`strings.first_byte` は `Option<Index<256>>` を返します。空の列なら `None`、それ以外なら先頭のバイト値が `Some` に入ります。`strings.split_at(value, cut)` は 0 からバイト長までの位置で列を分けます。返した二つの列の長さと、連結すると元に戻ることを契約で検証します。

`strings.find_byte(value, byte, start)` は指定位置から終端までを前方検索し、`strings.rfind_byte(value, byte, end)` は先頭から `end` の直前までを後方検索します。バイトが見つからない場合や範囲外の位置を指定した場合は `None` を返します。成功時は位置が検索範囲にあり、指定のバイトと一致することを契約で検証します。

`path` は `/` 区切りの論理パスを、ファイルシステムへのアクセスなしで扱います。`path.clean` は重複する区切りと `.` を取り除き、解決できる `..` を処理します。絶対パスはルートを越えず、相対パスに残った先頭の `..` は保持します。空の結果は `.` です。`path.join` は空でない二つの引数を `/` でつないでから正規化し、両方が空の場合は空文字を返します。`path.is_absolute` は先頭が `/` かを判定します。

`path.split` は最後の `/` の直後で分け、末尾の区切りを含むディレクトリ部分と名前を返します。`path.dir` はディレクトリ部分を正規化し、`path.base` は末尾の区切りを除いた最後の要素を返します。`path.extension` は最後の要素の最後のドットから末尾までを返します。`stdlib` で `path` を選ぶと `strings` も読み込みます。

`winpath.root` は Windows の相対パス、現在のドライブ基準、ドライブ相対、ドライブ絶対、UNC、デバイス形式を区別します。`UNC(end)` の `end` は共有名の直後のバイト位置です。`winpath.is_absolute` は現在のドライブやディレクトリに依存しない形式を判定します。`winpath.clean` は区切りをバックスラッシュに統一して `.` と `..` を処理し、ドライブや UNC 共有のルートを保持します。デバイスパスの文字列はそのまま返し、不完全な UNC・デバイス接頭辞には `None` を返します。これらは字句操作です。`stdlib` の `winpath` は `path` と `strings` も読み込みます。 [Windows のパス形式](https://learn.microsoft.com/en-us/dotnet/standard/io/file-path-formats)

`bytes.from_byte` は `Index<256>` から1バイトの `String` を作ります。`encode_u16_be`、`encode_u32_be`、`encode_u64_be` は符号なし整数をビッグエンディアンのバイト列に変換します。対応する `decode_u*_be` は指定幅の列から整数を復元します。値とバイト数は契約で検証します。

`utf8.decode(value, offset)` は、0 からバイト長までの位置を受け取ります。終端では `End`、壊れた列や途中で切れた文字では `Invalid`、文字を読めた場合は `Scalar(codepoint, width)` を返します。最短形より長い符号化、サロゲート、U+10FFFF を超える値を拒否します。各バイト列を受理する条件、返すコードポイント、1 から 4 のバイト数とその範囲を契約で検証します。

`utf8.encode(point)` は Unicode スカラー値を最短の UTF-8 バイト列に変換します。入力型の `utf8.CodePoint` はサロゲートと Unicode の範囲外を拒否し、出力の長さと各バイトの値を契約で検証します。`stdlib` で `utf8` を選ぶと、符号化に使う `bytes` も読み込みます。

`utf8.is_valid(value)` はバイト列全体を検査し、`utf8.is_valid_range(value, start, end)` は `start` から `end` の直前までを検査します。範囲外の指定、途中で切れた文字、継続バイトから始まる列には `false` を返します。各ステップが読み取り位置を進め、指定した終端を越えないことを契約で検証します。 [RFC 3629 §4](https://www.rfc-editor.org/rfc/rfc3629.html#section-4)

`json.encode_string(value)` と `json.decode_string(value)` は UTF-8 と引用符付きの JSON 文字列トークンを相互変換し、成功時は `Some` を返します。引用符、バックスラッシュ、制御文字をエスケープし、復号では短いエスケープと `\uXXXX` のサロゲートペアを扱います。孤立したサロゲート、無効な UTF-8、閉じていない引用符を拒否します。`json.read_string(value, offset)` は指定したバイト位置から一つのトークンを読み、復号した値と閉じ引用符の直後の位置を `Quoted.Token` で返します。`decode_string` はトークンの前後に空白などの追加バイトがある場合も拒否します。`stdlib` で `json` を選ぶと `utf8` と `bytes` も読み込みます。 [RFC 8259 §7・§8](https://www.rfc-editor.org/rfc/rfc8259.html#section-7)

`json.number_end(value, offset)` は指定したバイト位置から JSON 数値を走査し、成功時は直後の位置を `Some` で返します。先頭のマイナス、小数部、符号付き指数を扱い、先頭ゼロや数字が欠けた小数部・指数は拒否します。`json.is_number(value)` は入力全体が一つの数値トークンかを確認します。数値の精度は元のバイト列のまま保たれます。 [RFC 8259 §6](https://www.rfc-editor.org/rfc/rfc8259.html#section-6)

`json.value_end(value, offset)` は指定位置から空白を読み飛ばし、JSON 値を一つ読み進めます。入れ子の配列・オブジェクト、文字列、数値、`true`、`false`、`null` に対応します。成功時は値の直後のバイト位置を `Some` で返します。`json.is_value(value)` は前後の JSON 空白を含む入力全体がちょうど一つの値かを確認します。オブジェクトのキーの重複は、値を利用する側で扱います。 [RFC 8259 §2–§5](https://www.rfc-editor.org/rfc/rfc8259.html#section-2)

`json.object_get(value, key)` はトップレベルのオブジェクトからキーの値を、`json.array_at(value, index)` はトップレベルの配列から 0 始まりで要素を取得します。文書全体が妥当なら、選択した値の元のバイト列を `Some` で返します。`null` も `Some("null")` になります。キーはエスケープを復号して比較し、指定キーが複数回現れる場合は `None` を返します。入力が不正な場合、キーが存在しない場合、添字が範囲外の場合も `None` を返します。 [RFC 8259 §4・§8.3](https://www.rfc-editor.org/rfc/rfc8259.html#section-4)

`json.decode_bool(value)` と `json.decode_integer(value)` はそれぞれ真偽値と符号付き整数を `Option<Bool>` と `Option<Int>` に復号します。整数は任意精度で扱い、小数部や指数を含む数値には `None` を返します。`json.is_null(value)` は `null` を識別します。3 関数ともトークンの前後に JSON 空白を許します。

`json.encode_integer(value)` は任意精度整数を十進表記に変換し、必要な場合だけマイナス符号を付けます。`json.encode_bool(value)` と `json.encode_null()` は対応するリテラルを返します。

`json.encode_member(key, value)` は文字列のキーをエスケープして、検証済みの JSON 値と組み合わせます。`json.wrap_array(items)` と `json.wrap_object(members)` はカンマ区切りの要素列とメンバー列をそれぞれ囲み、文書全体を検査してから `Some` を返します。不正な入力には `None` を返します。値の数値表記、エスケープ、空白は保持します。 [RFC 8259 §4–§7](https://www.rfc-editor.org/rfc/rfc8259.html#section-4)

文字列と整数の符号化だけを使うプロジェクトは `stdlib` で `json_write` を選び、`json_write.encode_string` と `json_write.encode_integer` を利用できます。入力と出力は `json` の同名関数と同じです。

`base64.encode_block(value)` は、0〜3 バイトを標準 Base64 の1ブロックに変換します。空の入力は空の結果になり、1・2 バイトの入力には `=` が付きます。`base64.decode_block(value)` は空の入力または4文字のブロックを `Option<String>` に復号し、アルファベット外の文字、不正なパディング、非ゼロのパッドビットを `None` で拒否します。符号化結果と復号のバイト再構成を契約で検証し、0〜3 バイトすべての往復についても証明書を生成できます。`stdlib` で `base64` を選ぶと `bytes` も読み込みます。 [RFC 4648 §3.5・§4](https://www.rfc-editor.org/rfc/rfc4648.html#section-3.5)

`base64.encode(value)` と `base64.decode(value)` はバイナリを含む任意長の `String` を扱います。空の入力は空の結果になり、復号時は最後のブロックに限って正規のパディングを受け付けます。復号に成功すると `Some` が返り、長さが4の倍数でない入力や、途中にパディングがある入力は `None` になります。ブロック数に対して再帰の深さは対数で増え、符号化後のバイト数と復号後のバイト数の範囲を契約で検証します。 [RFC 4648 §3・§4](https://www.rfc-editor.org/rfc/rfc4648.html#section-4)

`cbor` は CBOR の整数とバイト文字列を最短形式で符号化します。`encode_int` と `decode_int` は `-2^64` から `2^64 - 1` までの整数を扱い、`encode_bytes` と `decode_bytes` はバイナリを含む `String` を扱います。復号関数は非最短形式、途切れた入力、後続バイトのある入力を `None` で拒否します。 [RFC 8949 §3・§4.1](https://www.rfc-editor.org/rfc/rfc8949.html#section-3)

`cbor.encode_head` と `cbor.decode_head` は、主型 0〜6 の確定長ヘッダーを扱います。読み取った `Head.Argument` には主型、符号なし引数、ヘッダーのバイト数が入ります。契約は成功時の読み取り範囲、形式の最短性、元のバイトから復元した引数を検証します。ヘッダーに続くバイトは呼び出し元が処理します。`stdlib` で `cbor` を選ぶと `utf8` と `bytes` も読み込みます。 [RFC 8949 §3.1](https://www.rfc-editor.org/rfc/rfc8949.html#section-3.1)

`cbor.decode_head_at(value, offset)` は、元のバイト列の指定位置からヘッダーを読みます。`cbor.item_end(value, offset)` は確定長のデータ項目を一つ読み進め、成功時はその直後の位置を `Some` で返します。入れ子の配列・マップ・タグ、単純値、浮動小数点のバイト幅を処理し、途切れた入力や不正なヘッダーは `None` で拒否します。`is_well_formed_item` は入力全体が一つの項目かを確認します。検証する契約には、成功時に位置が進むことと、位置が入力の範囲内に収まることが含まれます。 [RFC 8949 §3](https://www.rfc-editor.org/rfc/rfc8949.html#section-3)

`cbor.encode_text` と `cbor.decode_text` は、UTF-8 テキストと主型 3 のデータ項目を変換します。無効な UTF-8 や、宣言されたバイト範囲内で文字が完結しない入力には `None` を返します。`cbor.validate_text` は入力がちょうど一つの項目であることを確認し、入れ子にあるすべてのテキストを検査します。バイト文字列は任意のバイトを保持します。 [RFC 8949 §3.1・§5.3.1](https://www.rfc-editor.org/rfc/rfc8949.html#section-5.3.1)

`cbor.wrap_array(count, items)`、`cbor.wrap_map(count, items)`、`cbor.wrap_tag(tag, item)` は、既に符号化した項目列にヘッダーを付けます。配列では `count` が要素数になり、マップではキーと値の組数になります。個数が合わない場合、途中で切れた項目を含む場合、無効な UTF-8 テキストを含む場合は `None` を返します。キーの重複や並び順、タグ固有の意味は対応するデータモデルの検査に委ねます。 [RFC 8949 §5.3](https://www.rfc-editor.org/rfc/rfc8949.html#section-5.3)

`decimal.Fixed2` は、100 分の 1 単位までの数を任意精度整数で表します。`from_parts(whole, fraction)` は `whole * 100 + fraction` を保存し、`fraction` の範囲を `Index<100>` で検証します。たとえば `-1.25` は整数部 `-2` と小数部 `75` に分解されます。`add` は同じ単位で正確に加算します。

`stdlib` に `time` を指定すると、0000 年から 9999 年までの UTC 時刻を `time.Instant.Unix(秒, ナノ秒)` として扱えます。`from_unix` と `from_utc` は、Unix 時刻またはグレゴリオ暦の日付と時刻を検査し、範囲外や存在しない日付には `None` を返します。`to_utc` は年月日時分秒とナノ秒に分解し、`weekday` は月曜を 1、日曜を 7 として返します。`add_nanoseconds` と `elapsed_nanoseconds` は整数で計算します。

`time.parse_rfc3339` は数値オフセット付きの時刻を UTC に換算し、`format_rfc3339` は末尾が `Z` の UTC 表記を返します。内部表現は POSIX 時刻です。うるう秒と、ナノ秒までの精度に収まらない入力は `None` を返します。時計の読み取りには `Clock` エフェクトを使用し、取得した秒を `time.from_unix` に渡せます。 [RFC 3339 §5.6–5.7](https://www.rfc-editor.org/rfc/rfc3339.html#section-5.6)

`byteorder` は、2 または 4 要素の `Vector<Byte, N>` と符号なし 16 または 32 ビット整数を相互に変換します。`read_u16_be`、`write_u16_be` などの末尾 `be` はビッグエンディアン、`le` はリトルエンディアンです。バイトが 0 から 255 に収まることと、変換前後で表す整数が等しいことを契約で検証します。

```json
{"stdlib":["math"],"layers":{"app":{"depends_on":["stdlib"],"effects":[]}}}
```

## ローカルパッケージ

依存パッケージはプロジェクトの `vendor/名前` に置き、`amber package hash DIRECTORY` が出力する SHA-256 指紋を `policy.json` の `packages` に登録します。パッケージのモジュールもプロジェクトのレイヤー規則で検証します。`gate` は承認された指紋も検査します。

```json
{"packages":{"fees":"sha256:ここに package hash が返した値のハッシュ部分を指定"}}
```

```sh
"$amber" api examples/billing checkout.attempt
"$amber" api examples/linear transaction.Payment
```

## Go 変換の検証

`validate-go` は生成した Go コードのインポート、エントリーポイント、シグネチャを照合します。整数、真偽値、文字列、対応する列挙型を受け渡す関数では、事前条件の下で結果、呼び出しの安全性、エフェクトの順番と引数を比較します。列挙型のタグ、入れ子のペイロード、パターン分解を検査します。時計、乱数、ストレージ、通信、ノードの操作、検査付き外部呼び出しに対応します。条件分岐と短絡評価に加え、`parallel` のスケジュールと各レーンの戻り値を検査します。対応する列挙型と固定長ベクターをレーン内の変数や結果に使え、並行グループの入れ子も検査します。外部ラッパーはトークンを照合して `checked_externals` に報告し、呼び出し側は外部関数の ABI と契約を記号モデルに含めて検査します。差があればモデルを出力します。`--strict` は未検証の関数が残ると失敗します。Go コンパイラの起動は不要です。

`decreases` を持つ非再帰の補助関数と、純粋な自己再帰・相互再帰を比較できます。再帰の比較では、両方の本体について、再帰呼び出しの事前条件と終了尺度の減少を検査します。小さい尺度の呼び出しには元の関数の契約を使い、比較が依存する再帰関数も証明できた場合に検証済みとします。トレース式が上限を超える場合を含め、証明できない関数は `unverified` に報告します。

固定長の `Vector` を受け渡す関数では、入れ子の要素、結合、分解、添字アクセスも比較します。同じ値が返る可能性があっても、Go 側が有効な入力で範囲外アクセスを起こす候補は拒否します。

ストレージ付きの関数では、共通の初期状態から始め、成功した書き込みと分岐を反映して呼び出しごとの事前条件を検査します。書き込み失敗を許可する入口では、失敗時に元の値が残る経路も検査します。戻り値とエフェクトの順序が一致していても、内部呼び出しが事前条件に違反する候補は拒否します。

```sh
"$amber" emit-go examples/certified build/ledger.go
"$amber" validate-go examples/certified build/ledger.go --strict
"$amber" emit-go examples/billing build/billing.go
"$amber" validate-go examples/billing build/billing.go --strict
"$amber" package examples/certified ledgerpkg build/ledgerpkg.go
```

## ブラウザ版のコンパイラ

Playground はコンパイラを直接生成した Wasm を使います。配布モジュールには AOT リンク用の小さな識別子を置き、初期実行器用の IR シードと固定領域を省いています。式を評価し、`emit-core` と同じ形式で単一モジュールの検証済み IR を表示できます。ブラウザ API の `core` が検証済み IR を、`ir` が自己コンパイル用の IR を返します。内蔵の検証器で扱えない問い合わせは、Playground が同梱する Z3 の Wasm に渡します。外部ソルバーから応答を受け取ると、記録済みの照会と応答を照合しながら同じコンパイルを再開します。

```sh
rustup target add wasm32-unknown-unknown
sh standalone/build-compiler-template.sh wasm32-browser build/browser-template.wasm --compact
"$amber" assemble compiler build/compiler.amber
"$amber" link-compiler build/compiler.amber build/browser-template.wasm build/browser-compiler.wasm --aot
"$amber" link-compiler build/compiler.amber build/browser-compiler.wasm build/browser-next.wasm --aot
cmp build/browser-compiler.wasm build/browser-next.wasm
```

ブラウザ向けの型付き JSON コマンドは、ホストインポートのない単一の Wasm モジュールです。

```sh
"$amber" build examples/verified/ledger.amber --aot --entry debit --target wasm32-browser -o build/ledger.wasm
```

```js
import { createBrowserCompiler } from './standalone/browser.mjs';

const bytes = await (await fetch('./build/ledger.wasm')).arrayBuffer();
const run = await createBrowserCompiler(bytes);
const result = await run('application', '{"function":"debit","args":[100,25]}');
```

`result` は JSON の文字列です。リクエストに `"trace":true` を指定すると再生用の記録が返ります。記録を再生する場合は、同じリクエストと記録の JSON 文字列を `run('application', request, recording)` に渡します。時計・乱数・ネットワーク・ノードはシミュレーターを使い、ストレージは呼び出しごとにメモリ上に用意します。ブラウザ用ランナーの再生成には `sh standalone/src/ir/aot/wasi_command/rebuild-browser.sh` を使います。

ビルド済み Wasm を Web サイトのビルドで使う場合は、`AMBER_BROWSER_WASM` にそのファイルのパスを指定します。
