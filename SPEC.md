# Amber 言語仕様

単一ファイルまたはプロジェクトディレクトリを入力にできる。各ソースファイルは一つのモジュールを含む。処理系に渡すソース全体の上限は65,536バイトである。識別子はASCII英字または下線で始まり、続いてASCII英数字と下線を使える。空白と `//` コメントを無視する。診断位置は、処理系に渡す入力の先頭から数えた0始まりのバイト位置である。

## 実行と検証

[ブートストラップ用の構文](compiler/SPEC.md) は、整数、真偽値、文字列、構造体を持つ。コンパイラ自身はこの構文で書かれている。本仕様の検証用コアは整数、真偽値、文字列、整数を基底型とする篩型、列挙型に対応する。ファイルに篩型、列挙型、契約、プロパティ、`private fn` または空でないエフェクト集合がある場合は、ファイル全体を検証用コアとして扱う。`run`、`snapshot`、`gate`、`package` は明示的に検証用コアを使用する。

```ebnf
module     = "module" ID "layer" ID ";" { declaration } ;
declaration = refinement | enum | function | property ;
test_file   = { test | property | fuzz | simulation | benchmark } ;
refinement = "type" ID "=" "Int" "where" expr ";" ;
enum       = "enum" ID "{" nonempty(variant) "}" ;
variant    = ID [ "(" list(type_ref) ")" ] ;
function   = [ "private" ] "fn" ID [ "<" nonempty(ID) ">" ] "(" parameters ")" "->" type_ref
             "effects" "{" list(effect) "}" { clause } body ;
effect     = "Storage" | "Clock" | "Random" | "Schedule" | "Network" | "Process" ;
property   = "property" ID "(" parameters ")" [ "effects" "{" "}" ]
             { "requires" expr ";" }
             "{" ( assertions | "cases" INTEGER ";" "expect" expr ";" ) "}" ;
test       = "test" ID [ capabilities ] "{" assertions "}" ;
fuzz       = "fuzz" ID "(" parameters ")" [ capabilities ] { "requires" expr ";" }
             "{" [ "cases" INTEGER ";" ] assertions "}" ;
benchmark  = "benchmark" ID [ capabilities ] "{" assertions "}" ;
assertions = "assert" expr ";" { "assert" expr ";" } ;
capabilities = "effects" "{" list(effect) "}" ;
simulation = "simulation" ID [ capabilities ]
             "{" "seeds" INTEGER ";" [ "fail_writes" "{" list(INTEGER) "}" ]
             [ "faults" "{" { fault "(" list(INTEGER) ")" ";" } "}" ]
             ( assertions | "invariant" expr ";" ) "}" ;
fault      = "write" | "delay" | "partition" | "crash" ;
parameters = [ parameter { "," parameter } [ "," ] ] ;
parameter  = ID ":" type_ref ;
type_ref   = ID [ "." ID ] | ("Pair" | "Result") "<" type_ref "," type_ref ">" | "Option" "<" type_ref ">" ;
clause     = ("requires" | "ensures") expr ";" ;
body       = "{" { "let" ID "=" expr ";" } "return" expr ";" "}" ;
expr       = prefix { binary-op prefix } ;
prefix     = ID | INTEGER | STRING | "true" | "false" | "self" | "result"
           | "?" ID
           | "(" expr ")" | ("!" | "-") prefix
           | "if" expr "{" expr "}" "else" "{" expr "}"
           | "match" expr "{" nonempty(arm) "}"
           | "parallel" body "and" body
           | "Pair" "::" "<" type_ref "," type_ref ">" "." "Both" "(" expr "," expr ")"
           | "Option" "::" "<" type_ref ">" "." ( "None" | "Some" "(" expr ")" )
           | "Result" "::" "<" type_ref "," type_ref ">" "." ("Ok" | "Err") "(" expr ")"
           | ID "(" list(expr) ")"
           | ID [ "." ID ] "::" "<" nonempty(type_ref) ">" "(" list(expr) ")"
           | ID "." ID [ "." ID ] [ "(" list(expr) ")" ]
           | "sim" "." "load" "(" expr ")"
           | "sim" "." "save" "(" expr "," expr ")"
           | "sim" "." ("now" | "roll") "(" ")" ;
arm        = ID [ "(" list(ID) ")" ] "=>" expr ;
list(X)    = [ X { "," X } [ "," ] ] ;
nonempty(X) = X { "," X } [ "," ] ;
```

`Int` は任意精度の整数。整数リテラルは十進表記で最大1,000桁である。`Bool` は真偽値。篩型は `self` をその整数で置き換えたときに述語が成り立つ値を持つ。異なる篩型間の直接変換は拒否する。篩型を `Int` として使用できる。`Int` を篩型が要求される位置に渡すには、述語が成立する必要がある。

`String` はバイト列を表す。二重引用符で囲んだリテラルは、ブートストラップ用の構文と同じエスケープを受け付ける。`==` と `!=` はバイト列を比較する。JSON を使う実行時の入出力では UTF-8 の文字列として渡す。

演算子の優先順位は高い順に単項 `!` と `-`、`*`、`+` と `-`、`< <= > >=`、`== !=`、`&&`、`||` とする。二項演算子は左結合。関数の引数とローカル変数の初期化式は左から右へ評価し、`if` と短絡演算では選ばれた式だけを評価する。

`requires` は引数を、`ensures` は引数と `result` を参照できる。各節は真偽値を返す。契約からユーザー定義関数は呼び出せない。本体とプロパティから純粋な関数を呼び出せる。本体で時計や乱数を使う関数を呼び出す場合、呼び出し元にも対応するエフェクトを宣言する。再帰や16段以上の呼び出しは拒否する。

`?implementation` は未記入の式を表す。検証用コアは `E_HOLE` を報告し、分かる範囲で期待型、参照できる名前と型、許可されるエフェクトを表示する。ホールを含む関数は検証やGoコード生成に進めない。

## モジュールとレイヤー

プロジェクトディレクトリの直下にあるUTF-8の `.amber` ファイルを読み込む。モジュール名はプロジェクト内で一意で、`sim` は予約されている。修飾のない型名と関数名は同じモジュールで解決する。別モジュールの宣言には `stock.Quantity`、`stock.remove(...)`、`stock.State.Ready` のようにモジュール名を付ける。`private fn` は宣言したモジュール内から呼び出せる。

`policy.json` の `layers` に各レイヤーの `depends_on` と `effects` を配列で指定する。同じレイヤー間の参照は許可される。異なるレイヤーの関数・型・列挙コンストラクタへの参照には、参照元の `depends_on` に参照先を直接指定する必要がある。宣言するエフェクトはモジュールのレイヤーで許可されている必要がある。レイヤー名とポリシーはベースラインに含まれる。

コンパイル、`build`、`check`、`test`、`bench`、`snapshot`、`gate`、`package` にディレクトリを指定できる。プロジェクトから生成した実行ファイルでは、呼び出す関数を `orders.fulfill` のような修飾名で指定する。

## テストファイルとアサーション

`inventory.amber` のテストは同じディレクトリの `inventory_test.amber` と `inventory_sim_test.amber` に置く。どちらも同じ実装モジュールに所属するので、モジュールヘッダーを省き、実装の非公開関数も参照できる。ファイル名は配置を、宣言キーワードは検査方法を決める。`test`、`fuzz`、`simulation`、`benchmark` はテストファイルでのみ宣言できる。`build` はテストファイルを入力から除き、実装からテスト宣言への参照を拒否する。

| 宣言 | `assert` の検査 |
|---|---|
| `test NAME { assert expr; }` | 具体値で一度実行する |
| `property NAME(args) requires cond; { assert expr; }` | 型と事前条件を満たすすべての入力について証明する |
| `fuzz NAME(args) requires cond; { cases N; assert expr; }` | SMTから型と事前条件を満たす入力を生成し、実行する。既定は16件で、1〜256件を指定できる |
| `simulation NAME { seeds N; faults { … } assert expr; }` | シードと障害計画を変数として実行する |
| `benchmark NAME { assert expr; }` | 指定回数実行して経過ナノ秒を測る |

複数の `assert` は記述順に評価する。実行する宣言は、`effects` で明示的に制限することもできる。省略した場合は所属するレイヤーで許可されるエフェクトを使う。形式証明の `property` は純粋である。テストファイルには上の5種の宣言を書ける。実装の `fn`、`requires`、`ensures` は実装ファイルに残す。実装側の既存の `property` も通常ビルドで証明する。

`amber test . --filter reserve` は修飾名の部分一致で選ぶ。`--kind` には `test`、`property`、`simulation`、`fuzz` を指定できる。`amber bench . --iterations 100` はベンチマークを選ぶ。失敗時は終了コード1を返し、実行したテストはJSONに結果を記録する。`snapshot` と `gate` は選択フィルターを使わず、全テスト宣言を比較する。

## 列挙型とパターンマッチ

`enum Outcome { Paid(Amount), Declined }` は、`Paid` と `Declined` のどちらかのタグを持つ名目的な型を宣言する。タグは一意とし、宣言した順で型付きのペイロードを保持する。`Outcome.Paid(amount)` と `Outcome.Declined` で値を作る。ペイロードに別の列挙型を使用できる。型の依存が循環する宣言は拒否する。

`match` は対象を一度だけ評価し、対応するタグの腕から値を得る。すべてのタグをちょうど一度記述する必要がある。腕のパターンはタグのペイロードと同数の識別子を持ち、その腕だけで使える。タグと全フィールドが等しい場合に、同じ列挙型の値同士は等しい。

コンストラクタで篩型のフィールドに整数を渡すときは、篩型の述語を証明する。本体の `match` が対象のタグから取り出したフィールドは、その宣言型と篩型の条件を引き継ぐ。SMTには代数的データ型として表現し、タグに応じてペイロードの型制約を適用する。組み込み型 `Pair<L, R>` は `Both(L, R)`、`Option<T>` は `None` または `Some(T)`、`Result<T, E>` は `Ok(T)` または `Err(E)` を持つ。型を明示する場合は `Result::<Int, Bool>.Ok(42)` のように書く。JSON 境界では `{"tag":"Ok","values":[42]}` のようにタグとペイロードを渡す。

`fn identity<T>(value: T) -> T effects {} { return value; }` のように関数の型パラメーターを宣言し、`identity::<Int>(42)` のように型引数を指定する。宣言時にはパラメーターを未解釈ソートとして契約と本体を証明し、呼び出し時には実際の型や篩型条件を使って再検証する。実行用コードは呼び出し元に具体化される。CLI や生成 Go パッケージから呼び出す場合は、型を指定した通常の関数を入口にする。

## Index と Vector

`Index<limit>` は `0 <= value && value < limit` を満たす整数の引数型または戻り値型である。引数の上限式では、それより前に宣言した引数を参照できる。戻り値の上限式では全引数を参照できる。検証器は呼び出しと戻り値の境界で制約を証明し、外部から受け取る引数は実行時にも検査する。

`Vector<T, N>` は `T` 型の要素を固定個数持ち、`N` は0から256までの定数整数式である。`Vector::<Int, 2>.Items(10, 20)` で構築し、`match` の `Items` で分解できる。`at(values, index)` は添字が範囲内であることを証明したうえで要素を返す。`concat(first, second)` は同じ要素型を持つ2つのベクターを連結し、長さを型に反映する。

## 線形値とプロトコル

`linear enum` の値と、その値を保持するコンテナは所有権を持つ。実装では、引数、ローカル変数、パターンで取得した線形値を各経路で一度だけ消費または返す。引数への移動、戻り値、`match` で所有権を移す。分岐の腕は同じ外側の線形値を消費する。並列レーンの消費集合は重複してはならない。契約は線形値を参照できる。線形型がシグネチャに現れる関数は Amber 内部から呼び出す。

`protocol` は状態に対応する線形列挙型と、開始・遷移・終了を担当するローカル関数を指定する。宣言された操作だけが担当する状態を生成または分解できる。`protocols` はグラフと実装を検証し、到達可能状態をJSONで表示する。到達可能な禁止状態、非終端での行き止まり、無限に遷移できる循環を拒否する。[取引プロトコル](examples/linear/transaction.amber)

## 検査付き Go バインディング

`extern go checked "math/bits" OnesCount64 fn count_flags(mask: FlagMask as uint64) -> FlagCount as int effects {Foreign}` の後に、波括弧で契約を記述する。対応する Go ABI は `bool`、`int`、`int64`、`uint64` である。Amber は、事前条件を満たす入力が ABI の範囲内にあり、その入力ごとに型・ABI・事後条件を満たす出力が存在することを証明する。`Foreign` は宣言と呼び出し元の双方に必要であり、プロジェクトのレイヤーポリシーも適用する。

実行時にはホストから返った値の型・篩型・事後条件を検査し、呼び出し名、引数、値をトレースに記録する。`run --replay` は同じ呼び出し順・引数に対してトレースから結果を供給し、その値にも同じ検査を適用する。[請求サンプルのアダプター](examples/billing/adapter.amber)

## ストレージの状態

`effects {Storage}` を宣言した関数の本体で、`sim.load(key)` は現在の整数値を読む。`sim.save(key, value)` は成功すると値を更新して `true` を返す。失敗すると既存の値を保ち、`false` を返す。キーと値は整数で、実行時に初期化されていないキーの値は0である。ストレージを使う関数を呼び出すには、呼び出し元にも `Storage` を宣言する。引数、分岐、短絡演算、入れ子の呼び出しを通じて評価順どおりに状態を引き継ぐ。

事前条件と事後条件では `state(key)` と `old_state(key)` を使える。事前条件ではどちらも関数開始時、事後条件では前者が本体終了時、後者が開始時の値を返す。入れ子の呼び出しでも、`old_state` はその関数の開始時に対応する。検証は任意の初期ストレージを量化の対象とする。たとえば、書き換えたキーと異なるキーで `state(other) == old_state(other)` を証明できる。

`run` と `sweep` の `--faults '{"write":[1,3]}'` は、実行順で1回目と3回目の書き込みを失敗させる。`--faults '[1,3]'` も同じ計画を表す。番号は1から数え、重複を拒否する。`simulation` 宣言では `fail_writes {1, 3}` または `faults { write(1); write(3); }` を使える。記録には失敗した書き込みの引数と `false`、および正規化した `faults` が入り、`--replay` は記録された計画も使う。生成済み実行ファイルのJSON入力でも `"faults":{"write":[1]}` を指定できる。

障害を注入するには、各書き込みの成功と失敗のどちらでも契約が成立する必要がある。この条件を証明できない関数は通常実行に使え、障害計画付きの実行では `E_FAULT_CONTRACT` を返す。障害計画を持つ宣言の呼び出しがこの条件を満たさない場合は処理系が拒否する。

実行ファイルは起動ごとに空のストレージを作る。Goパッケージのストレージ関数はランタイムの `*Storage` を受け取り、同じストレージの事前条件検査から本体終了までをロックで直列化する。Goの呼び出し側が渡した整数を呼び出し中に別の処理から変更することは契約の対象外である。

## 仮想時計と乱数

`sim.now()` は `Clock`、`sim.roll()` は `Random` を要求し、どちらも本体で使う。時計は実行開始時に `1700000000` に設定され、読み出すたびに1進む。乱数の初期値は32ビット符号なし整数のシードで、既定値は1。状態を `s = (1664525 * s + 1013904223) mod 2^32` で更新し、`s mod 100` を返す。呼び出し先も同じ時計と乱数を使う。

契約検証では、時計の各読み出しに `1700000000` 以上の任意の整数、乱数の各読み出しに `0` 以上 `100` 未満の任意の整数を割り当てる。検証は特定のシード、二つの読み出しの順序や値の差などに依存する保証を証明しない。

`amber run PROJECT FUNCTION --args '[1,true]' --seed 7` は検証済みの関数を実行し、`result`、`seed`、`trace` をJSONで返す。トレースに時計、乱数、ストレージ、スケジュール、ノード操作の結果と、あれば引数を評価順に記録する。保存した出力を `--replay FILE` に指定すると、記録のシードを既定値に使い、結果とトレースを照合する。生成済み実行ファイルのJSON入力では `"seed":7` と `"trace":true` を指定できる。Goパッケージでは `Clock`、`Random`、`Schedule`、`Network`、`Process` のいずれかを宣言する関数の先頭に、ランタイムの `NewSimulation(seed)` で作った `*Simulation` を渡す。

## シード範囲のテスト

`amber sweep PROJECT FUNCTION --args '[100]' --start-seed 0 --seeds 100` は、公開の `Bool` 関数を指定された連続シードで実行する。既定の開始値は0、回数は100。シード範囲は空でなく、32ビット符号なし整数の範囲内に収める。時計、乱数、ストレージはシードごとに初期化する。最初の `false` で停止し、`ok`、`tested`、失敗時の `first_failure` を返す。失敗時の終了コードは1。`--record FILE` を指定すると、失敗した実行の記録を保存し、同じ引数を渡した `run --replay FILE` で照合できる。

`simulation` 宣言には、シード0から試す回数を `seeds` に、期待する `Bool` 式を `assert` に記述する。回数は1以上2³²以下。処理系は式の型、エフェクト、評価時の呼び出し前提を検証する。`amber simulate PROJECT NAME` で一つの宣言を実行し、名前を省略すると宣言の名前順で最初の失敗まで実行する。`--record FILE` はどちらの形式でも使える。テストファイルのシミュレーションを個別に再現するには `amber run PROJECT NAME --tests --replay FILE` を使う。ベースラインにはシミュレーション宣言全体を含める。

## 協調スケジューリング

`parallel { … } and { … }` は、`Schedule` を宣言した本体で使える。各本体は外側の値を参照し、自分のローカル変数を持つ。それぞれの `let` 初期化式と最後の `return` 式を一単位として、二つの本体を実行する。入れ子の `parallel` と式内の関数呼び出しは、外側の一単位の中で最後まで実行する。結果は実行順にかかわらず、構文上の左右順で `Pair<L, R>.Both` に入る。

スケジューラの乱数状態は `seed XOR 0x9e3779b9` から始まり、`sim.roll` と同じ漸化式で各単位の実行前に更新する。状態の上位16ビットを実行可能な本体の数で割った余りで、左から並べた実行可能な本体を選ぶ。`sim.schedule` はグループ番号と本体内の単位番号を引数に、選択した本体を左0、右1で記録する。グループ番号は最初のグループを0として、入れ子も実行が始まる順に数える。

契約検証では、ストレージを書き換えうるグループの各単位の開始状態と合流後の状態を任意とする。書き換えがないグループでは、開始時の状態を各本体に引き継ぐ。読み出しから書き込みまでの順序に依存する性質は、シードを指定したシミュレーションで検査できる。

## ノードと通信のシミュレーション

`Network` と `Process` の操作は、実行開始時に0の論理時刻を一つ進めてから処理する。時計、ストレージ、スケジューラは別の状態を使う。ノードID、キー、メッセージは `Int`。

| 操作 | エフェクト | 戻り値 |
|---|---|---|
| `sim.send(from, to, value)` | `Network` | 両端が稼働し、リンクが接続中なら `true` |
| `sim.receive(node)` | `Network` | 配信可能な最初のメッセージを `Some` で返し、他の場合は `None` |
| `sim.alive(node)` | `Process` | 稼働中なら `true` |
| `sim.get_local(node, key)` | `Process` | 稼働中で値があれば `Some`、他の場合は `None` |
| `sim.put_local(node, key, value)` | `Process` | 稼働中なら揮発状態に保存して `true` |

配信可能なメッセージは登録順に取り出す。分断したリンクの待機メッセージは再接続まで待ち、宛先が停止すると揮発状態とともに失われる。停止したノードが以前に別のノードへ送信したメッセージと、`Storage` の値は保持される。停止・復旧は通常の操作より前に記録し、同じ時刻では停止、復旧の順で、それぞれノードID順に `sim.crash`、`sim.restart` を記録する。

`simulation` では `faults { delay(call, ticks); partition(a, b, start, end); crash(node, start, end); }` と宣言できる。`run` と `sweep` は `--faults '{"delay":[[1,2]],"partition":[[1,2,3,5]],"crash":[[2,7,9]]}'` を受け取る。生成したネイティブ実行ファイルも `PROGRAM -seed 7 -faults JSON FUNCTION` で実行できる。番号と期間は32ビット符号なし整数で、送信番号と開始時刻は1以上。送信番号は失敗した送信も数える。分断と停止の期間は `[start, end)` で、重複する停止期間中は停止が続く。

契約検証は通信状態の代わりに各操作の戻り値型を使う。配信順や復旧後の揮発状態は実行時のシミュレーションで検査する。

## 受理と信頼範囲

コンパイラは型付きの項から、Goで実行する式、SMT上の値、安全に評価できる条件を導く。SMTの整数と真偽値をそれぞれAmberの `Int` と `Bool` に対応させる。ストレージは整数から整数へのSMT配列で、読み出しは `select`、書き込みは `store` に対応する。分岐では選択した経路で成立すべき義務を条件付きで生成する。純粋な呼び出しは実引数を仮引数へ代入して本体の式を展開する。

1. 篩型の述語と、引数の型制約・事前条件を満たす値が少なくとも一つあることを確認する。
2. 条件を満たす入力に対して、到達する呼び出しの前提、戻り値の型制約、事後条件のいずれかに違反するモデルが存在しないことを確認する。
3. プロパティも同様に、型制約と事前条件を満たすすべての入力で期待式が成り立つことを検査する。`cases` は正の整数を記載し、承認済み宣言として保存される。検証にサンプリングは使わない。

反例がある場合は、ソース位置とZ3のモデルを返す。Z3の `unknown`、タイムアウト、失敗も受理しない。現行の検証は、Amberの型検査と証明義務生成、Z3の判定、Goコード生成、Goコンパイラとランタイムを信頼する。独立証明書の検査、生成Goの独立した意味比較、証明キャッシュは移植中である。自己再コンパイルの出力一致はブートストラップの固定点を検査する。

`gate` は、公開関数のシグネチャと契約、篩型、列挙型、プロパティ、モジュールヘッダーをベースラインと比較する。空白とコメントは比較から除く。関数本体と非公開関数は対象外だが、候補に存在する関数は全て検証する。違反時は成果物を出力しない。`check`、`gate`、`package` は生成コードをGoコンパイラで検査する。

検証用コアの実行ファイルは、一つのJSONオブジェクト `{"function":"name","args":[1,true]}` を入力として受け、結果をJSONで出力する。整数引数は、指数部と小数部を持たないJSON数値を使う。ペイロードが空の列挙値はタグ名の文字列で表し、ペイロードがあれば `{"tag":"Paid","values":[42]}` 形式を使う。入力時にタグ、フィールド数、入れ子を含むフィールド型を検査する。Goパッケージでは公開関数ごとに `Amber_<関数名>` を生成し、事前条件を満たす入力で結果と `nil` を返す。違反時はGoの `error` を返す。

## 契約の分析

`validate-go PROJECT SOURCE.go` は生成 Go の入口、インポート、シグネチャを照合する。対応する `Int`・`Bool` 関数について、Amber の検証済みの本体と Go 本体から別々に得た式を比較し、有効な引数で結果または呼び出しの安全性が異なる反例を探索する。スタンドアロン実装はクロック、乱数、ストレージ、検査付き外部呼び出しも記号化し、分岐ごとにエフェクトの順番と引数を照合する。対応外の関数は `unverified` に表示し、`--strict` は未検証の関数が残ると失敗する。

`amber compare CURRENT PREVIOUS` は両方の実装を検証し、新版が旧版の公開契約と互換かをJSONで報告する。公開関数の削除、引数や戻り値の型の変更、エフェクトの追加を互換性違反とする。引数は名前に依存せず位置で対応させる。旧版の事前条件を満たす入力について新版の事前条件が成り立つことと、双方の事前条件を満たす入力で新版の事後条件が旧版の事後条件を保証することを検査する。反例の整数は十進文字列で出力する。モジュールのレイヤー、既存の型定義、ポリシーの変更は構造変更として別に報告する。非互換の終了コードは1である。

`amber spec-check PROJECT [FUNCTION]` は公開関数の事後条件を分析する。`type_only` は型と事前条件だけで事後条件が成り立つかを表す。`unique_result` は同じ入力に対して事後条件を満たす異なる二つの戻り値が存在しないかを表す。異なる値が見つかれば、共通の引数と二つの戻り値を示す。SMTで判定できない場合は該当項目を `null` とする。
