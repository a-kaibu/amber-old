# Amber PoC 受け入れ報告

対象は 2026-12-03 revision 1 の P0〜P2。起点は `ec46f9e8eb58aece21b2fb1cbcb1b5d775a7d38e`。実装は `new-amber/` の Rust クレートに置き、旧処理系と分離した。添付文書にあった別ファイルの EBNF は作業ディレクトリで確認できなかったため、この PoC が対応する外側構文を [amber-poc.ebnf](amber-poc.ebnf) に確定した。

## 再実行

Ubuntu の x86-64 Linux で [Machine-first Amber ワークフロー](../.github/workflows/machine-poc.yml) と同じコマンドを使う。Rust 1.100.0 と `Cargo.lock` でビルドする。core Wasm の試験は Node 26.14.0、FFI は C++17 をビルドできる g++、Go 1.27.4 と cgo、Python 3.11 以降を用いる。GNU `time` は Linux での計測に使う。ほかの環境でもプログラムの符号化、リンク、証拠確認は Rust でビルド済みのツールから実行できる。Go と C++ コンパイラーは FFI クライアントの試験にだけ使う。

```sh
cargo +1.100.0 build --manifest-path new-amber/Cargo.toml --release --locked
D=new-amber/target/release
O=new-amber/target/reproduce
python3 new-amber/tests/p0.py --tool "$D/amber-machine" --prover "$D/amber-prover" --node "$(command -v node)" --out "$O/p0"
python3 new-amber/tests/p1_parts.py --tool "$D/amber-machine" --prover "$D/amber-prover" --node "$(command -v node)" --out "$O/p1-parts"
python3 new-amber/tests/p1_stream.py --tool "$D/amber-machine" --prover "$D/amber-prover" --node "$(command -v node)" --out "$O/p1"
python3 new-amber/tests/p1_parts.py --simd --tool "$D/amber-machine" --prover "$D/amber-prover" --node "$(command -v node)" --out "$O/p2-parts"
python3 new-amber/tests/p1_stream.py --workspace --simd --tool "$D/amber-machine" --prover "$D/amber-prover" --node "$(command -v node)" --out "$O/p2"
python3 new-amber/tests/workspace_runner.py --regressions --tool "$D/amber-machine" --prover "$D/amber-prover" --node "$(command -v node)" --out "$O/p2"
python3 new-amber/tests/p2_ffi.py --workspace --release --tool "$D/amber-machine" --prover "$D/amber-prover" --cxx "$(command -v g++)" --go "$(command -v go)" --out "$O/p2"
```

ゲートのポリシーは P0 が `examples/contract-set.json`、P1 が `examples/p1-stream-contract-set.json`、P2 のワークスペースが `examples/workspace/p2.contract-set.json`。CI は候補、レイアウト、証拠、入力・出力の digest を含む実行記録、反例、計測レポートを保存する。Windows の再監査では、Linux の記録を候補と同じディレクトリに置いて `gate` を実行する。Windows 自身で Linux 実行が済んだという記録は生成しない。

## 成果物と保証

| 段階とターゲット | SHA-256 | 範囲 | 義務 | モデル・実行 | FFI | ゲート |
| --- | --- | --- | ---: | --- | --- | --- |
| P0 x86-64-linux | `e5c2334a328d02848d313e514523372af5297719ef65579e1bd097a6c9f85833` | `whole_program` | 74 | 37 ケース一致 | — | 成功 |
| P0 wasm32-core | `947d19772045b2255c397a29c53bbf92db45bb504ed9269a36269a8f374f459b` | `component` | 73 | 37 ケース一致 | — | 成功 |
| P1 x86-64-linux | `2f71bce0d55caebb1f4f579cbf84f8c5d057173e1806fd9f53acb321b575a7cc` | `component` | 8539 | 797 ケース一致 | — | 成功 |
| P1 wasm32-core | `b71c56b27c7cd95ef55bb6a993fc5165012cde8280869a8d3c0d7fecf93b2328` | `component` | 8538 | 797 ケース一致 | — | 成功 |
| P2 x86-64-linux | `dbdf3556f9ac806090b90b5f1de201c2f2994ee5daf1e7de89e207750f29cbe1` | `component` | 9684 | 797 ケース一致 | — | 成功 |
| P2 wasm32-core | `b71c56b27c7cd95ef55bb6a993fc5165012cde8280869a8d3c0d7fecf93b2328` | `component` | 8538 | 797 ケース一致 | — | 成功 |
| P2 libamber_up.so | `b4b33597562d0a8b5ee946ac1f8495c6c44156008ea550fda89a2266f5c09c62` | `component` | 9683 | 監査済み | C++・Go・Python と guard page 付きネイティブ実行器 | 成功 |
| P2 libamber_up.a | `43b4d914091dfb5a1622a6ca0fab824fdd573a72cf8c6623e2e3a881fd8f824e` | `component` | 9683 | 監査済み | 静的ホストにリンク | 成功 |
| P2 static-client | `cea3327cd8399025ea01fa74174ef8a51d5118dd930e3a4800a5b75c889b595a` | `component` | 9683 | 監査済み | 外部リンク後の C++ ホスト | 成功 |

P2 のワークスペース宣言から追加で13ケースを発見し、各ターゲットで証明済みモデルと実機・エンジンの結果を照合した。共有 ELF の全4種類のランナーと静的ホストの公開トレースは797操作すべてで一致した。Linux で生成した最終成果物と証拠は PATH を空にした Windows ネイティブ環境でも P2 ゲートを通過した。[成果物と CI ログ](https://github.com/a-kaibu/amber/actions/runs/47145200519)

共通の前提は、生存中の非重複領域、排他利用、初期化済み入力。P0 のバッファー上限は 8。P1・P2 は幅 1〜64、1回の入出力上限は64バイト、予算はオーバーフローを検査した u64。Wasm は1ページのリニアメモリ。SSE2 は x86-64 の対応プロファイルで利用し、CPU と OS の自動検出は行わない。外部静的ホストで証明した範囲は `.amber.up` 成分。ホスト側の挙動は契約の前提に含む。

## 拒否試験

| ID | 改変 | 拒否理由 |
| --- | --- | --- |
| N01 | 最終命令を減算に変更 | 全 u64 加算または SSE2 レーンの復元式に反例。反例を保存して再生 |
| N02 | コピーの境界確認または SSE2 の各残量確認を除去 | 論理領域の範囲外、または16バイト呼出しの前提が未成立 |
| N03 | コード変更前の証拠を添付 | 成果物と証拠の結び付けが不一致 |
| N04 | 実際の call 先を変更、または契約に必要な値を渡さない | 解決済み call 先、ABI、依存契約の不一致 |
| N05 | フィールドオフセットと整数幅を変更、または外部リンク後のコードページを RWX 化 | 状態表現またはロード条件の不一致 |
| N06 | アフィン証拠や状態遷移の節を改変 | 再導出した義務と証拠ステップが不一致 |
| N07 | ISA モデル、ABI、ローダー、CPU 機能、依存ロックを変更 | 独立に承認されたポリシーと不一致 |
| N08 | 公開契約の定義または指定 ID を `true` に置換 | 固定された公開契約のモデルが不明、または承認条件と不一致 |
| N09 | 証明処理量を縮小 | 存続経路に対して `unknown` |
| N10 | 前行のゼロ化または復元した前行への書込みを除去 | 初期化、状態更新、必要な部品呼出しを確認できない |
| N11 | 出力の未使用部分へ書込む、または保存レジスターを入れ替える | 許可された副作用と ABI の違反 |
| N12 | Wasm のリニアメモリ内で論理領域を越える | ページ内でも領域外アクセス |
| N13 | 未対応 opcode、未知の対象モデル、同名の別パッケージの非公開実装を指定 | 未対応または解決違反 |
| N14 | タイムアウト、生成器エラー、未実行・改変済みの試験記録 | 証拠または配布ゲートが未成立 |

N01 の記録を再生するには、変異後の成果物・そのレイアウト・対応する契約セット・`.replay.json` を同じ順で `amber-machine replay` に渡す。安全でない範囲外アクセスの変異はモデルに渡し、実機の成功記録は作らない。

## 計測の読み方

Intel(R) Xeon(R) 6975P-C の Linux CI で、同じ入力による2回目の計測を抜粋した。P2 の ELF は 808 バイト、証拠は 4,635,813 バイト。

| P2 x86-64 の工程 | 時間 ms | ピーク生存ヒープ KiB |
| --- | ---: | ---: |
| 構文・名前解決 | 0.556 | 136.3 |
| 符号化 | 0.026 | 49.6 |
| リンク | 0.010 | 50.9 |
| 義務生成 | 3.551 | 3112.0 |
| 証拠生成器内部 | 0.788 | 9067.4 |
| 証拠生成器との通信を含む処理 | 77.920 | 31029.8 |
| 復号を除く独立監査 | 17.322 | 6580.9 |

| 幅 | スカラー ns/行 | SSE2 ns/行 | 参照ループ ns/行 |
| ---: | ---: | ---: | ---: |
| 1 | 6.1 | 6.4 | 2.1 |
| 15 | 50.2 | 52.1 | 7.3 |
| 16 | 51.6 | 11.5 | 7.6 |
| 17 | 54.3 | 17.0 | 5.9 |
| 64 | 159.5 | 38.7 | 2.1 |

共有ライブラリの小さい `requirements` 呼出しは 1.1 ns/回。完全な結果、各ドライバーの時間とピークメモリ、初回起動、再利用実験は CI の `report.json` にある。[計測レポート付き CI](https://github.com/a-kaibu/amber/actions/runs/47145200519)

SSE2 の効果は16バイト未満では現れない。復元ループだけを実行する参照器は API の状態検査や ABI の費用を含まない。比較では同じ出力を確認した。固定上限64の測定を PNG 全体の性能へ外挿できない。キャッシュ再利用では毎回独立監査を行い、同一成果物では外部生成を省く。依存、モデル、レイアウト、外部リンク後の配置を変えたケースでは証拠を再生成した。

## 方針と限界

検証の信頼基盤は、対象の復号と型検査、領域・ABI・ロード条件、状態表現、記号演算、状態遷移とランクの規則、証拠検査器。検査器は最終バイト列から義務を再構築する。P0 の代数証拠と Up の専用状態遷移証拠を採用し、一般の SMT/LRAT には依存しない。試験の発行者は CI の信頼済みドライバー。証拠と試験記録の結び付きは digest を照合し、発行者署名はこの PoC の対象外。

対応命令と未対応範囲は [ISA.md](ISA.md) を参照。WASI、完全な PNG、別の ISA、汎用の外部リンカー再配置、ネットワーク取得は指示書の後続範囲。限定 PNG へ進むには、各 chunk の境界と CRC、展開処理、他フィルターの契約を追加し、領域・状態を実際の部品呼出しへ接続する。別 ISA には命令意味と ABI と成果物ローダーが必要。証明サイズとプロセス間転送量が今後の規模の制約になる。
