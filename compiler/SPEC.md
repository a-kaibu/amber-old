# Amber ブートストラップ用の構文

この仕様は [Amberで書いたコンパイラ](compiler.amber) が実装するソース言語を定める。構文解析とGoコード生成はAmberで記述する。Goは、生成コードの型検査、実行ファイルのビルド、文字列と任意精度整数のランタイムを担当する。

## ソースとプログラム

入力は最大65,536バイトの単一ファイルとする。識別子はASCIIの英字か `_` で始まり、以降にASCIIの英数字と `_` を使える。空白、タブ、改行、`//` から改行までのコメントを読み飛ばす。整数リテラルは1,000桁までの十進数字列で表す。負号は単項演算子とする。文字列のリテラルは二重引用符で囲み、Goの二重引用符文字列と同じエスケープを使う。診断位置はソースの先頭から数えた0始まりのバイトオフセットで表す。

```ebnf
file       = "module" ID "layer" ID ";" { declaration } ;
declaration = "struct" ID "{" list(field) "}"
            | "fn" ID "(" list(field) ")" "->" type "effects" "{" "}" block ;
field      = ID ":" type ;
type       = "Int" | "Bool" | "String" | ID ;
block      = "{" { statement } "}" ;
statement  = "let" ID "=" expr ";" | "return" expr ";"
           | "if" expr block [ "else" block ] ;
expr       = prefix { binary-op prefix } ;
prefix     = ("!" | "-") prefix | primary { "(" list(expr) ")" | "." ID } ;
primary    = ID | INTEGER | STRING | "true" | "false" | "(" expr ")"
           | "new" ID "(" list(expr) ")" | ("text" | "num") "." ID ;
list(X)    = [ X { "," X } [ "," ] ] ;
```

アプリケーションの入口に `fn main(input: String) -> String effects {} { … }` を定義すると、起動時に入力全体を `input` に渡し、戻り値を出力する。`fn main() -> Bool effects {} { … }` を定義すると、結果を終了ステータスで返す。モジュール名とレイヤー名はヘッダーとして構文検査する。実行プロファイルは単一モジュールである。

## 型と評価

`Int` は任意精度の符号付き整数、`Bool` は真偽値、`String` は不変のバイト列である。構造体は宣言ごとに別の型を持つ。`new T(…)` は宣言順に各フィールドの値を受け取り、`value.field` でフィールドを読む。値を直接含む構造体の循環は型エラーになる。

関数の引数と戻り値は型を明記し、`let` の型は初期化式から決まる。`let` は不変で、宣言位置から同じブロックの末尾まで有効になる。内側のブロックで同名の変数を定義できる。同じスコープでの再宣言はエラーになる。再帰呼び出しを許容する。関数が終了する全経路に戻り値が必要になる。

優先順位は高い順に単項 `!` と `-`、`* / %`、`+` と `-`、`< <= > >=`、`== !=`、`&&`、`||` とする。二項演算子は左結合で、論理演算は短絡する。算術と順序比較のオペランドは `Int`、論理演算と分岐の条件は `Bool` とする。等値比較には同じ組み込み型の値を2つ渡す。文字列の等値はバイト単位で比較する。`/` と `%` はユークリッド除算を行う。

| 組み込み | 型と意味 |
| --- | --- |
| `text.byte(s, i)` | `String, Int → Int`。バイト値を返し、範囲外なら `-1` を返す |
| `text.length(s)` | `String → Int`。バイト数を返す |
| `text.slice(s, first, end)` | `String, Int, Int → String`。半開区間を返す。範囲外は実行エラー |
| `text.concat(a, b)`、`text.equal(a, b)` | 文字列の結合と等値比較 |
| `text.quote(s)`、`text.literal(s, i)` | 文字列リテラルへの変換と、そのリテラルの検査・正規化。不正なリテラルは位置 `i` で実行エラー |
| `text.fail(message)` | `String → String`。メッセージを標準エラー出力に書き、終了コード1で終了する |
| `num.add(a, b)`、`num.sub(a, b)`、`num.mul(a, b)` | 整数の加算、減算、乗算 |
| `num.less(a, b)`、`num.equal(a, b)` | 整数の順序比較、等値比較 |
| `num.format(n)` | `Int → String`。符号付き十進表記を返す |

## ビルドとセルフホスト

スタンドアロン版の `build SOURCE` はネイティブまたは Wasm の実行ファイルを生成する。契約や篩型を使うファイルには[検証用コア](../SPEC.md)の規則を適用する。コンパイラモジュールの名前 `compiler` は処理系の入口を生成するために予約する。

スタンドアロン版は [同梱の Amber IR](../standalone/seed/compiler.ir) からコンパイラを読み込む。`self-compile` は Amber ソースから再生成した二世代の IR がバイト単位で一致することを検査する。`link-compiler` でその IR を実行器に組み込み、次世代のコンパイラを作る。旧 Go バックエンドは `go run ./bootstrap` から再現できる。 [スタンドアロンの手順](../standalone/README.md)

ブートストラップでは `compiler.amber` を先頭に置き、`compiler/` 内の残りのAmberソースをファイルパス順で連結する。先頭のファイルはモジュール宣言と入口を持ち、`lexer.amber` は字句解析、`syntax/` はブートストラップ用の構文処理、`verify/` は検証用コアの型と式、証明義務、コード生成を担当する。プロジェクトから与える単一のソースは65,536バイトまで、処理系自身の連結ソースは1,048,576バイトまで受理する。
