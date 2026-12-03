# Amber Machine PoC

新設計の最初の実装。既存 Amber と同じリポジトリの `new-amber/` に置く。

## 起点と再利用

起点は `ec46f9e8eb58aece21b2fb1cbcb1b5d775a7d38e`。既存の Windows ネイティブの作業環境で開始した。既存の Rust 実行器には `gate`、証明証拠の検査、入力再生があり、Amber のバックエンドには静的 ELF 出力がある。既存の証明入力はソースとコンパイラの IR に結び付く。この PoC は最終ファイルの命令を読み直して義務を導出するため、既存の処理系と別の Rust crate にした。証拠と実行テストを分ける設計、表示用の JSON、ELF の固定配置は既存資産を参考にした。

## 実行の流れ

Rust 1.100.0、Python 3.11 以降、Node 26.14.0 で確認する。Rust はツールのビルドに使う。Node と Python は実行試験に使う。x86-64 Linux 上でテストを全部実行すると配布ゲートも検査できる。

```sh
cargo build --manifest-path new-amber/Cargo.toml --release --locked
python3 new-amber/tests/p0.py \
  --tool new-amber/target/release/amber-machine \
  --prover new-amber/target/release/amber-prover \
  --node "$(command -v node)" --out new-amber/target/p0
```

テストは候補、レイアウト、証拠、実行記録、反例を指定先に保存する。Windows で開発する場合は `--tool`、`--prover`、`--node` に各実行ファイルの絶対パスを渡す。Linux 実行は `not_run` となり、ゲートは失敗する。Wasm は同じ最終モジュールを Node の WebAssembly エンジンで実行する。Linux では最終 ELF を通常のローダーで起動し、同じファイルを RX マップして関数入口に境界入力を渡す。

```text
amber-machine check SOURCE
amber-machine build SOURCE TARGET OUTPUT
amber-machine verify ARTIFACT LAYOUT LOCK GENERATOR PROOF [--fuel N] [--timeout-ms N]
amber-machine audit ARTIFACT LAYOUT LOCK PROOF
amber-machine model ARTIFACT LAYOUT LOCK INPUT
amber-machine replay ARTIFACT LAYOUT LOCK RECORD
amber-machine gate ARTIFACT_DIR LOCK CORPUS
```

`build` は候補と `.layout.json` を出力する。承認する契約とターゲットは別入力の `examples/contract-set.json` で選ぶ。`verify` は独立したプロセスで `amber-prover` を起動する。`audit` は候補を読んで義務を再導出し、証拠を自分で検査する。Go、LLVM のプログラム向けコード生成、外部リンカー、外部ソルバーは通常の符号化・リンクと監査の経路に含まれない。

## 形式検証の範囲

| 対象 | 入口 | 保証する性質 |
| --- | --- | --- |
| x86-64 Linux 静的 ELF | `start` | Linux の初期スタック条件から、相対 call で到達した `add` の戻り値を終了コードに渡して 1 を返す |
| x86-64 Linux 静的 ELF | `add`、`copy` | SysV AMD64 ABI 下での全 u64 加算と、0〜8 バイトのコピー |
| core Wasm | `add`、`copy` | i64 加算の全入力と、wasm32 の論理領域に対する 0〜8 バイトのコピー |

コピーは、長さ以上の有効で非重複な領域、入力の初期化、呼出し中の寿命と排他、領域内と許可した一つ先のポインター計算がラップしないことを前提にする。長さゼロのポインターは参照しない。モデルは全バイト値を記号で保ち、各長さで書込み量、書き込んだ値、未使用部分の保存を確認する。制御フローは有限の各長さを実際の命令でたどり、残った実行経路を `unknown` にする。

証拠形式は有限の P0 義務向けに選んだ。加算は mod 2⁶⁴ のアフィン式、コピーは記号バイトを用いる。別プロセスが差分ゼロの係数または一致するバイトを証拠として返し、独立検査は最終バイト列から再生成した義務に対して各規則を照合する。加算を減算に置き換えた場合は新しい成果物の digest に結び付く反例を保存し、モデルと各実行環境で再生できる。一般のビットベクトル、帰納的な状態証明、SMT/LRAT は未実装。

信頼基盤にはデコーダー、Wasm 部分集合の型検査、ELF ローダーの解釈、命令モデル、義務生成、証拠規則の検査が含まれる。実行テストの記録は、信頼したドライバーが作った内容としてゲートが扱う。コーパスは承認済み契約セットが digest で固定する。記録の署名や外部発行者の検証は未実装。

## 命令とロードの部分集合

- x86-64 は `mov rax,rdi`、`mov rdi,rax`、`mov edi/esi/eax,imm32`、`add/sub rax,rsi`、`test rdx,rdx`、`jz/jnz rel8`、`call rel32`、`ret`、`movzx eax,byte [rsi]`、`mov byte [rdi],al`、`inc rsi/rdi`、`dec rdx`、`nop`、Linux `exit` の明示的な `syscall` を扱う。許可する正確な符号化は `src/native.rs` にある。モデルが読み取るフラグは ZF。ELF は固定ベースの単一 RX `PT_LOAD` で、配置と rel8/rel32 の計算は内部リンカーが行う。
- Wasm は `local.get/set/tee`、小さい `i32.const`、32/64 ビットの `add/sub`、`i32.eqz`、`i32.load8_u/store8`、結果なしの `if/loop`、ループ向けの `br_if`、`return/end`、`nop` を扱う。P0 のシグネチャは加算とコピーの2つ。import、追加 locals、メモリ拡張を使わない。
- ソースでは一行に一命令を記述する。ラベルと明示的な相対参照を解決し、`@` に続く 16 進符号化があればリンク後に一致を検査する。曖昧な命令拡張は行わない。

参照資料
[Intel の命令リファレンス](https://www.intel.com/content/www/us/en/developer/articles/technical/intel-sdm.html)
[x86-64 psABI](https://gitlab.com/x86-psABIs/x86-64-ABI/-/blob/master/x86-64-ABI/low-level-sys-info.tex)
[WebAssembly の命令符号化](https://webassembly.github.io/spec/core/binary/instructions.html)

## 進捗

P0 の2対象向けに証拠を生成し、外部ソルバーのない監査、Wasm 実行、拒否試験 N01/N02/N03/N06/N07/N09/N12/N13/N14 の経路を実装した。Linux の実行結果とゲートは CI の記録で確認する。出力には、パース、符号化とリンクの合計、義務生成、証拠生成、監査にかかった時間とサイズを保存する。各段階のピークメモリ、符号化とリンクの個別時間、cold/warm 比較は未計測。

## P1 の行処理部品

`examples/p1-parts.amber` は、64 バイトまでの `copy` と PNG の Up フィルターの行処理を同じ二つのターゲットに出力する。`up_span(output, filtered, previous, len)` は各位置で `(filtered[i] + previous[i]) mod 256` を計算する。`up_commit` は `up_span` を呼んでから、実際にリンクされた `copy` で復元済みの接頭辞を `previous` に保存する。三領域は互いに重ならず、入力の寿命と排他が呼出し全体にわたって有効で、対象部分のアドレスと一つ先のポインター値がラップしないことを前提とする。x86-64 の複合入口は SysV のスタックアラインメント、データから分離された呼出しフレーム、入口のスタックポインターから下に最大 72 バイトの書込可能領域を前提とする。

独立検査は成果物の相対変位または Wasm の関数インデックスを解決し、対象入口と実引数、出力の初期化、呼出し順、x86-64 のスタック復元を照合する。すべての長さについて呼出し先自身の証拠も照合する。関数本体の `0..=64` の各長さで、異なるバイトの値を独立した変数とする mod 256 の等式を確認する。範囲外の読書きは領域検査で拒否する。

P0 と同じ引数で専用テストを実行できる。

```sh
python3 new-amber/tests/p1_parts.py \
  --tool new-amber/target/release/amber-machine \
  --prover new-amber/target/release/amber-prover \
  --node "$(command -v node)" --out new-amber/target/p1-parts
```

P1 の配布ゲートには、状態付きストリームの `requirements`、`init`、`step`、`reset` とその証明・実行記録が必要。P2 の SSE2、FFI、可視性とパッケージ解決、試験宣言の発見、完全な計測は今後の実装範囲。


### ストリームの参照仕様

`amber-machine oracle-up OPERATIONS.json` は、`init`、`step`、`reset` の操作配列から、各回の状態、消費量、書込み量、エラー、出力バッファーを JSON で返す。`step` には `input` と書込み前の `output` をバイト配列で渡し、`final_input` を真偽値で指定する。これは差分試験用の参照計算であり、証明状態は `unknown` のまま返す。

workspace の表現は 88 バイト、8 バイトアラインメントとした。予算はオフセット 0、累計処理量はオフセット 8 にリトルエンディアンの u64 で置く。幅、列、状態はオフセット 16、17、18 の各 1 バイト、前行はオフセット 24 から 64 バイトを使う。参照仕様は実メモリとの対応試験に使うこの表現のエンコードとデコードも持つ。


### 状態付き x86-64 Linux と core Wasm

`examples/up-stream.amber` には `up_requirements`、`up_init`、`up_step`、`up_reset` の x86-64 Linux と core Wasm 実装がある。`step` は復元のたびにリンク先の `up_commit` を呼び、workspace の前行、累計、列を更新する。

`up_requirements` の戻り値では下位 16 ビットがサイズ、上位 16 ビットがアラインメント。残りの入口は、下位から状態 4 ビット、エラー 4 ビット、消費量 8 ビット、書込み量 8 ビットを返す。`up_step` の引数は workspace のオフセット、入力オフセット、入力長、出力オフセット、出力長、最終入力フラグの順。x86-64 Linux ではオフセットの代わりにポインターを使う。長さと最終入力フラグは u32。バッファーと workspace は互いに重ならない有効領域とし、Wasm では同じリニアメモリ内で分離する。長さゼロのバッファーは参照されず、ネイティブ ABI では null を許す。

`tests/p1_stream.py --tool TOOL --prover PROVER --node NODE --out DIR` で、生成した Wasm を Node で実行する。x86-64 Linux では同じテストが最終 ELF を RX マップし、guard page でバッファーを囲んで関数を呼ぶ。両ターゲットで、初期化失敗、空入力、バッファー不足、行途中での終了、予算境界、リセット、幅 1〜64 の分割呼出しを参照仕様と照合する。

### 状態遷移の監査と配布ゲート

`p1-stream-contract-set.json` は4入口、内部部品、`up-le88-v1` の表現、両ターゲットの実行モデル、承認済み操作列を固定する。 `verify` と `audit` は最終 ELF/Wasm から命令と実際の分岐・呼出し先を復号し、到達する条件を比較式ごとに調べる。初期化の幅と64ビット積、リセットの保存とゼロ化、`step` の出口優先順位、ワークスペースの更新幅と位置を照合する。ソースコードや逐次参照器は監査の入力に使わない。

`step` の証明はループ入口の状態、1反復後の後退辺、各出口に分ける。入口では `k=0`、後退辺では `k+1` を検査する。帰納仮定は `k≤min(input_len,output_len)`、`total≤budget`、`col=total mod width` と、前行が最後に書いた復元済みバイトを保持すること。内部呼出しでは残り入力・出力・予算が正で、`previous[col]` は現在行内にある。実際の `up_commit` の証明に従って上下の範囲を越えず2つのバイトを書き、残り入力 `input_len-k` が1減る。`total<budget≤u64::MAX` から次の累計があふれず、列の剰余関係と復元済み接頭辞が保存される。証拠規則はこの帰納ステップと検査済みの呼出しを記録する。実行モデルはここで使う算術・ポインターの規則とデコーダーを信頼基盤に含む。AMD64 の呼出し規約には入口 `rsp` の下に最大136バイトの書込可能な私有スタックを要求する。

`model-up ARTIFACT LAYOUT LOCK OPERATIONS.json` は復号した命令を対象に、その操作列の物理 workspace と公開結果を出す。`tests/p1_stream.py --tool TOOL --prover PROVER --node NODE --out DIR` はモデル、実際の Linux ELF と Wasm、逐次参照仕様を照合する。幅の境界、複数の分割方法、呼出し先・状態表現・初期化・保存レジスター・出力範囲の変異も試験する。

`amber-machine gate DIR p1-stream-contract-set.json p1-stream-corpus.json` は両成果物の証明を再監査し、各モデルと実行環境が作成した操作列とトレースの digest を照合する。操作列は契約セットに含まれ、実行記録の作成者は信頼された試験ドライバーとする。Linux を実行していない出力ではゲートは通らない。

### SSE2 の行処理部品

`examples/p2-parts.amber` は x86-64 の `up_span` に SSE2 実装を追加する。コード中の比較と分岐で、残りが16バイト以上なら未整列ロードと `PADDB` で1ブロックを復元し、残りが16未満になったらスカラーで処理する。Wasm は同じ契約のスカラー実装を使う。[Intel の命令リファレンス](https://cdrdv2-public.intel.com/782151/253667-sdm-vol-2b.pdf#page=208)

`p2-parts-contract-set.json` はネイティブ側の SSE2 利用条件を固定する。監査では0〜64の各長さについて、読み書きした16レーンを独立した記号バイトとして追跡し、復元式と完全な16バイトブロックの選択を確認する。`tests/p1_parts.py --simd` はスカラー経路、15/16/17バイトの境界、複数ブロック、ガードページ、上位ビットあふれを試験する。減算への書換えは反例を再生でき、ガードの削除、ベクトル経路を常に迂回する分岐、SSE2 要件の欠落は拒否する。

状態付き P1 ストリームは1バイトずつ部品を呼ぶ。`examples/up-stream-sse2.amber` の x86-64 版は、残り入力・残り出力・残り行幅・残り処理予算がすべて16以上なら `up_commit` に16バイトを渡し、そのほかでは1バイトを渡す。Wasm 版は1バイトのまま、同じ公開契約に従う。検査器は各分岐の実際の被比較値と、選択された呼出し先・長さ、帰納ステップ、行末での列リセットを照合する。4つの条件を個別に外した成果物の証明も拒否する。

`tests/p1_stream.py --simd --tool TOOL --prover PROVER --node NODE --out DIR` が P2 の状態付き ELF/Wasm を比較する。P2 の状態付き実装と FFI を含む成分ゲートの手順は後述。

### C ABI とライブラリ出力

`amber-machine build-lib examples/up-stream-sse2.amber shared libamber_up.so` と、形式を `static` にした `libamber_up.a` を生成できる。どちらも位置独立の同じ Amber 命令列を持ち、通常の `verify` と `audit` に渡せる。共有 ELF は RX コードと RW 動的テーブルを分け、外部依存や再配置を持たない制限付きプロファイル。静的アーカイブは索引付き ELF オブジェクトを1個含む。公開シンボルは `amber_up_requirements`、`amber_up_init`、`amber_up_step`、`amber_up_reset` の4つ。検査器はコードの証明に加え、ファイル内の配置、公開シンボル表とロード条件を照合する。[ELF gABI](https://gabi.xinuos.com/elf/08-dynamic.html)

`ffi/amber_up.h` が C ABI を定義する。C++、Go、Python のクライアントは同一の共有ファイルを開き、同じ操作列の結果を返す。Go クライアントは workspace を C 側で確保し、Go のバイトスライスは同期呼び出しの間だけ渡す。[cgo のポインター規則](https://pkg.go.dev/cmd/cgo#hdr-Passing_pointers)

`tests/p2_ffi.py --tool TOOL --prover PROVER --cxx CXX --go GO --out DIR` はライブラリのビルド・監査、Linux での3言語の実行、C++ ホストへの静的リンクを確認する。ビルド済みライブラリと監査器を通常使う際に C++ コンパイラや Go は不要。外部リンク済みホストも Amber 成分を独立監査する。

### 外部リンク後の成分監査と P2 配布ゲート

`amber-machine attach-static HOST libamber_up.a libamber_up.a.layout.json LOCK HOST.layout.json` は、外部リンカーが残した `.amber.up` の実ファイル位置に入口を対応付ける。そのレイアウトで最終 `HOST` を `verify` と `audit` に渡す。対応するホスト形式は動的ローダーのない x86-64 ELF。実行・読込可能かつ書込不可のマッピング、4つの C エクスポート、Amber の領域と呼出し先、適用可能な再配置を再検査する。静的 glibc の IFUNC は書込み先とリゾルバーが Amber の範囲外の場合に限る。証明の範囲は最終ホスト中の Amber 成分とその呼出し契約であり、ホスト側の挙動は信頼の前提に含む。[ELF gABI](https://gabi.xinuos.com/elf/07-pheader.html)

`tests/p1_stream.py --simd` と `tests/p2_ffi.py --release` を同じ出力ディレクトリに実行すると、P2 の成分ゲートが両ターゲットのバイナリ、共有ライブラリ、静的アーカイブ、最終静的ホストを再監査する。C++・Go・Python が同一の共有 ELF を使用した記録と静的ホストの実行記録は、承認済み操作列、最終バイナリ、対応する証明、公開トレースの digest に結び付く。外部リンク後に加算命令を減算へ置換した場合は実際のバイト列で反例が再現され、実行ページを書込可能に変更したホストは拒否される。


共有 ELF は3言語の FFI に加え、同じファイルを RX でマップし、バッファーをガードページで囲う Linux 実行器でも試験する。ゲートは共有 ELF の digest と証明を検査し、実行器が返す公開結果を承認済み C ABI トレースと照合する。

## ローカルワークスペース

`examples/workspace/p1.json` と `p2.json` は、同じ契約・テスト・標準コピー部品から、スカラー版と SSE2 版を選ぶ。manifest はパッケージごとのソース、通常依存とテスト専用依存、対象ごとの実装と名義契約を指定する。実装名と契約名は `package::module::name` で区別される。別ファイルを同じモジュールに置ける。

- 省略時は同一モジュール、`pub(package)` は同一パッケージ、`pub` は明示した依存パッケージへの参照を許す。target recipe と実装が呼ぶ実際の ABI 入口の両方にこの制限を適用する。
- C ABI はエントリーモジュールの `export up_step as amber_up_step` などの4宣言を使う。宣言がないワークスペースから C ライブラリを作るとエラーになる。
- `test NAME contract CONTRACT corpus PATH` は宣言を含むファイルの拡張子に関係なく発見され、製品リンクの入口にならない。コピーと Up ストリームのコーパス形式を検査する。
- `lock` は manifest、入力ファイル、モデルと ABI、実装選択、C エクスポート、テストを固定する。通常の `check`、`build`、`build-lib` はそのロックと再解決結果が一致したときだけ進む。監査では成果物のレイアウトが承認済み契約セットに結び付く。ロックは名前解決の入力を固定し、最終命令列の安全性は独立した成果物証明で検査する。

```text
amber-machine lock examples/workspace/p2.json
amber-machine check examples/workspace/p2.json
amber-machine build examples/workspace/p2.json x86-64-linux DIR/up-stream.elf
amber-machine build examples/workspace/p2.json wasm32-core DIR/up-stream.wasm
amber-machine test-plan examples/workspace/p2.json
amber-machine test examples/workspace/p2.json DIR examples/workspace/p2.contract-set.json
```

`test` の入力は証明済み成果物。組込みのモデル実行と `tests/workspace_runner.py` の Linux・Wasm 実行が同じ宣言とコーパスを使い、ゲートは両記録を要求する。標準の `memory.copy` は `std-memory` の公開契約とターゲット実装として定義され、別パッケージの提供する同じ名義契約の実装を明示選択できる。ネットワーク取得、汎用の `record`・`enum`・`pub use` はこの構文範囲外。

## 計測と証拠再利用

通常のビルドは `phases` に構文・名前解決、符号化、リンクを分けて記録する。Wasm の関数番号の決定は符号化側、セクションの組立てはリンク側に含める。`check` は最終形式の検査を別に記録し、`verify` は復号、義務生成、証拠生成器との通信、生成器内部、独立検査を分ける。`audit` も復号と監査を分ける。

`cargo build --release --features metrics --manifest-path new-amber/Cargo.toml --target-dir DIR` で各段階の生存ヒープのピークも計測する。この値は Rust アロケーターに要求された容量。Linux の `tests/measure.py` は別途、実行プロセスのピーク RSS を `wait4` で取得し、CPU、OS、各ツールの版、サイズ、初回起動と同じ入力での再実行を `report.json` に保存する。計測の初回は OS キャッシュを消去した状態ではない。1・15・16・17・64バイト幅でスカラー、SSE2、逐次参照実装の1行処理を比較し、共有ライブラリの小さい `requirements` 呼び出しと各 FFI クライアントの一連の処理を別に記録する。

`verify ... --reuse true` は、既存の証拠を現在の最終成果物から再監査できた場合に限り外部生成を省く。アーティファクト、レイアウト、承認された契約セット、実行モデルが証明への結び付けに含まれる。CI の計測は、同一成果物、依存ソースの変更、モデル識別子の変更、レイアウトの変更、外部リンクで配置された成果物について再利用の有無も記録する。

### 明示した表現と証明の範囲

ワークスペースの `representation up_workspace up-le88-v1 88 8 { … }` は、フィールドの幅とオフセットをソースに記述する。選択された表現とターゲット recipe のモデル・ABI・ローダー・CPU 機能が検査器の対応範囲と一致するか確認する。ワークスペースを単一ターゲットに絞った場合、ビルドとテストも宣言されたターゲットだけを扱う。

証拠の `binding.guarantees` は保証範囲、実際の入口のコード範囲、直接呼出しの位置と解決先、契約 ID、workspace 表現、上限、外部操作、前提を記録する。P0 の Linux 起動経路の範囲は `whole_program`。公開関数の試験・証明を主目的とする Wasm、Up ライブラリ、外部リンク後の Amber 成分は `component`。証拠の各項目は検査対象の入口と最終バイト列内の位置に結び付く。
