# Amber Language for VS Code

`.amber` ファイルを開くと、VS Codeが自動的にAmberモードを選びます。型や関数、`requires` と `ensures`、パターンマッチ、コメント、文字列などを色分けします。行コメントの切り替えと括弧・引用符の自動補完にも対応します。

## ローカルへインストール

VS Codeの拡張機能ビューで **VSIXからインストール** を選び、`amber-language-0.1.0.vsix` を指定します。

## ソースからパッケージを作る

リポジトリのルートから実行します。

```sh
cd editors/vscode
pnpm dlx @vscode/vsce@4.1.1 package --no-dependencies --skip-license
```

`syntaxes/amber.tmLanguage.json` は、Webのソース閲覧と同じ構文規則をパッケージに同梱するためのコピーです。構文を更新する場合は `web/syntax/amber.tmLanguage.json` の変更をここにも反映します。
