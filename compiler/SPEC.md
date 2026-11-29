# Amber ブートストラップ仕様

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

ソースには `fn main(input: String) -> String effects {} { … }` を1つ定義する。起動時に入力全体を `input` に渡し、戻り値を出力する。モジュール名とレイヤー名はヘッダーとして構文検査する。実行プロファイルは単一モジュールである。

## 型と評価

`Int` は任意精度の符号付き整数、`Bool` は真偽値、`String` は不変のバイト列である。構造体は宣言ごとに別の型を持つ。`new T(…)` は宣言順に各フィールドの値を受け取り、`value.field` でフィールドを読む。値を直接含む構造体の循環は型エラーになる。

関数の引数と戻り値は型を明記し、`let` の型は初期化式から決まる。`let` は不変で、宣言位置から同じブロックの末尾まで有効になる。内側のブロックで同名の変数を定義できる。同じスコープでの再宣言はエラーになる。再帰呼び出しを許容する。関数の終了には戻り値が必要で、全経路で戻るかどうかをGoバックエンドで検査する。

優先順位は高い順に単項 `!` と `-`、`*`、`+` と `-`、`< <= > >=`、`== !=`、`&&`、`||` とする。二項演算子は左結合で、論理演算は短絡する。算術と順序比較のオペランドは `Int`、論理演算と分岐の条件は `Bool` とする。等値比較には同じ組み込み型の値を2つ渡す。文字列の等値はバイト単位で比較する。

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

生成コードは `go build PATH.go` でファイルを指定してビルドする。Goの型検査や名前解決で拒否されたコードの実行ファイルは生成されない。契約、篩型、列挙型、エフェクト宣言の拡張、複数モジュールは現在のブートストラップ文法では構文エラーになる。0.18 の検証機能を使う場合は [0.18 の参照実装](../README.md#amber-018-の参照実装)を使用する。

[初期シード](../bootstrap/seed/compiler.go) はコンパイラのGo変換結果である。`go run ./bootstrap` はシードから第1世代を生成・ビルドし、第1世代で第2世代を生成・ビルドする。第2世代が生成した第3世代のGoソースと、第2世代のGoソースがバイト単位で一致した場合に第2世代の実行ファイルをインストールする。
