<p align="center"><img src="crates/app/assets/brand/arke.svg" width="96" alt="Arke ロゴ"></p>

<h1 align="center">Arke</h1>

<p align="center"><b>フリーズしない Windows 用ファイル マネージャー。</b><br>
GPU レンダリング、Rust 製、小さな exe 1 つ。</p>

<p align="center"><a href="https://arke.page/ja"><b>arke.page</b></a> · <a href="https://arke.page/ja/docs">ヘルプ</a></p>

<p align="center">
  <a href="https://github.com/Koimsurai/Arke/releases"><img src="https://img.shields.io/github/v/release/Koimsurai/Arke?label=version&color=c2410c" alt="最新リリース"></a>
  <a href="https://github.com/Koimsurai/Arke/stargazers"><img src="https://img.shields.io/github/stars/Koimsurai/Arke?style=flat&label=stars&color=c2410c" alt="GitHub のスター数"></a>
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011-c2410c" alt="Windows 10 および 11">
  <a href="#linux-プレビュー版"><img src="https://img.shields.io/badge/Linux-beta-c2410c" alt="Linux（ベータ）"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-c2410c" alt="AGPL-3.0"></a>
</p>

<p align="center">
  <a href="https://trendshift.io/repositories/358399"><picture><source media="(prefers-color-scheme: dark)" srcset="https://trendshift.io/api/badge/trendshift/repositories/358399/daily?language=Rust&theme=dark"><img src="https://trendshift.io/api/badge/trendshift/repositories/358399/daily?language=Rust" width="250" height="55" alt="Trendshift: Rust リポジトリのデイリー 1 位"></picture></a>
  <a href="https://upstar.dev/r/Koimsurai/Arke"><picture><source media="(prefers-color-scheme: dark)" srcset="https://upstar.dev/badge/Koimsurai/Arke/award/windows-dark.svg"><img src="https://upstar.dev/badge/Koimsurai/Arke/award/windows.svg" width="250" height="55" alt="Upstar: Windows 部門の週間急上昇 1 位"></picture></a>
</p>

<p align="center"><a href="README.md">English</a> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.zh-TW.md">繁體中文</a> · <b>日本語</b> · <a href="README.de.md">Deutsch</a> · <a href="README.es.md">Español</a> · <a href="README.pt-BR.md">Português (Brasil)</a> · <a href="README.ru.md">Русский</a> · <a href="README.fr.md">Français</a> · <a href="README.ko.md">한국어</a></p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/assets/hero-dark.webp">
  <img src=".github/assets/hero.webp" alt="プレビュー ペインとコンテキスト メニューを表示してフォルダーを開いた Arke">
</picture>

<div align="center">

### ダウンロード

| | x64 | ARM64 |
| --- | --- | --- |
| **インストーラー** | [arke-setup.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-setup.exe) | [arke-arm64-setup.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-arm64-setup.exe) |
| **ポータブル版** | [arke.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke.exe) | [arke-arm64.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-arm64.exe) |

どちらか迷ったら、ほとんどの PC は x64 です。Windows 10 バージョン 1809、Windows Server 2019 以降が必要です。

[すべてのリリース](https://github.com/Koimsurai/Arke/releases) · [Scoop](#インストール) · [Linux プレビュー版](#linux-プレビュー版)

</div>

> [!IMPORTANT]
> Arke を公開しているのは [GitHub Releases](https://github.com/Koimsurai/Arke/releases) と [Scoop bucket](https://github.com/Koimsurai/scoop-bucket)、ミラーの [SourceForge](https://sourceforge.net/projects/arke/) だけです。[arke.page](https://arke.page/ja) は公式サイトで、ダウンロード ボタンのリンク先も同じ GitHub のリリースです。それ以外のサイトは私が運営しているものではなく、そこにあるファイルは公式リリースと一致しません。`arke-explorer.com` と `github.com/arke-file-explorer` は[マルウェアを配布しています](https://github.com/Koimsurai/Arke/issues/1034)。各リリースには確認用の SHA-256 チェックサムがあります。また、公式の Arke が初回起動時に管理者権限を求めることはありません。

<table align="center">
  <tr>
    <td align="center" width="25%"><h3>22 秒</h3>2 万個の小さなファイルをコピー<br><sub>エクスプローラー：3 分半</sub></td>
    <td align="center" width="25%"><h3>0.2 秒</h3>2 万個のファイルがあるフォルダーをごみ箱へ<br><sub>エクスプローラー：22 秒</sub></td>
    <td align="center" width="25%"><h3>3 秒</h3>C: のどこにあるファイルでも見つける<br><sub>エクスプローラー：90 秒たっても見つからず</sub></td>
    <td align="center" width="25%"><h3>0</h3>テレメトリ、アカウント、<br>広告なし<br><sub>無料でオープンソース</sub></td>
  </tr>
</table>

## Arke を選ぶ理由

- **常に軽快に動きます。** 一覧表示、並べ替え、サムネイル、検索、ファイル操作はすべて UI スレッドの外で実行されます。応答のないネットワーク共有や 100,000 個のファイルがあるフォルダーがあっても、スクロールも入力もタブの切り替えも止まりません。
- **ファイル操作も速いです。** コピーは複数のファイルを同時に処理し、フォルダーはファイルがいくつあっても丸ごと 1 回でごみ箱へ移動します。
- **何でも一瞬で見つかります。** Arke はローカル ドライブのファイル名インデックスを保持していて、開いた時点で最新です。
- **たくさんのフォルダーを同時に扱う作業向けです。** タブは縦型のサイドバーに並び、ワークスペースはワンクリックで切り替えられます。2 つのフォルダーを左右に並べることもできます。
- **システムに対して安全です。** こちらから求めない限り、Windows の設定は何も変わりません（[変更される内容と元に戻す方法](docs/system-changes.md)、英語）。他のプログラムのシェル拡張は別プロセスで実行されるため、不具合のある拡張で Arke が落ちることはありません。

Arke が役に立ったら、GitHub で ⭐ を付けていただけると、ほかの人が見つけやすくなります。

## 機能

<table>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/layout-editor-dark.webp"><img src=".github/assets/layout-editor.webp" alt="ツール バーの削除ボタンをレイアウト エディターのごみ箱へドラッグしている様子"></picture><br><b>レイアウト エディター</b><br>ツール バーのボタンやサイドバーのセクションをウィンドウ上で直接ドラッグして並べ替え、使わないものは非表示にできます。</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/photos-dark.webp"><img src=".github/assets/photos.webp" alt="写真表示をスクロールしている様子。横に月と年が表示されている"></picture><br><b>写真表示</b><br>写真を元の縦横比のまま、切り抜かずに並べ、横に月と年を表示します。</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/split-view-dark.webp"><img src=".github/assets/split-view.webp" alt="左右に並べた 2 つのフォルダー。左は詳細表示、右はアイコン表示"></picture><br><b>分割表示</b><br>2 つのフォルダーを左右に並べ、同期して閲覧したり、内容を比較したりできます。タブを上部に置くと、左右それぞれが自分のタブを持ちます。</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/quick-look-dark.webp"><img src=".github/assets/quick-look.webp" alt="Markdown ファイルを表示しているクイックルック"></picture><br><b>クイックルック</b><br>スペース キーで、画像、カメラの RAW ファイル、PDF、Office、Markdown、コード、アーカイブ、動画、音声をプレビューできます。</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/tags-dark.webp"><img src=".github/assets/tags.webp" alt="タグにポインターを合わせると、そのタグが付いたファイルが目立つ様子"></picture><br><b>タグ</b><br>ファイルやフォルダーに、ドラッグまたはメニューからいくつでも付けられます。タグにポインターを合わせると、そのタグが付いた項目がわかります。タグで検索することもできます。</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/search-dark.webp"><img src=".github/assets/search.webp" alt="名前の入力中に PC 全体の結果が表示されている様子"></picture><br><b>検索</b><br>入力に合わせて、フォルダーまたは PC 全体を検索します。種類、サイズ、日付でのフィルターや、ファイルの中身の検索にも対応します（<a href="docs/search.md">検索構文</a>、英語）。</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/shelf-dark.webp"><img src=".github/assets/shelf.webp" alt="シェルフの 2 つのファイルを、開いているフォルダーにコピーしている様子"></picture><br><b>シェルフ</b><br>あちこちのフォルダーからファイルを集めて、移動先でまとめて置けます。</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/workspaces-dark.webp"><img src=".github/assets/workspaces.webp" alt="サイドバーの下部でワークスペースを切り替えている様子"></picture><br><b>ワークスペース</b><br>タブの組をアイコン 1 つに保存。クリックで別の組に切り替わります。</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/context-menu-dark.webp"><img src=".github/assets/context-menu.webp" alt="Arke のコンテキスト メニュー"></picture><br><b>高速なコンテキスト メニュー</b><br>項目を好きな順に並べ、自分のプログラムやスクリプトも追加できます。Windows の完全なメニューもワンクリックで開けます。</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/themes-dark.webp"><img src=".github/assets/themes.webp" alt="ライトとダークのテーマとアクセント カラーの設定"></picture><br><b>好みの配色</b><br>ライト、ダーク、ダーク グレー、純黒のテーマ、アクセント カラー、背景の色合いや画像。</td>
  </tr>
</table>

- **サイドバー**：グループに分けられるお気に入り。タブはここか、ウィンドウの上部に置けます。
- **表示**：詳細、一覧、アイコン、カラム、写真。フォルダーごとに表示、並べ替え、グループ化、列を覚えます。
- **ファイル**：1 つずつ一時停止できるジョブ、元に戻すとやり直し、一括名前変更。
- **場所**：オフライン時にすぐ失敗し、多数の小さなファイルを同時に転送するネットワーク共有、OneDrive の状態、スマートフォン、SFTP、WebDAV、FTP（試験的）、zip、7z、tar、RAR のアーカイブ。
- **Windows**：エクスプローラーの代わりにフォルダーを開く設定（オプション）。ランチャーやスクリプトとも連携できます（[連携](docs/integration.md)、英語）。
- **キーボードとスクリーン リーダー**：すべての操作をキーボードで行え、ショートカットはすべて変更できます（[キーボード ガイド](docs/keyboard.md)、英語）。スクリーン リーダーにも対応しています（NVDA で確認済み）。

[すべての機能](docs/features.md)（英語）· [変更履歴](CHANGELOG.md)

## パフォーマンス

<p align="center"><img src=".github/assets/responsive.gif" alt="100,000 個のファイルがあるフォルダーでの Arke：一覧を表示している最中にスクロール、並べ替えの反転、検索を開き、その後、閲覧を続けたままオフラインのサーバーを報告する様子（実時間）"></p>

同じ PC、同じファイルで並べて比較し、キーを押した時点から計測しています（タイマーは実時間の秒数）。

<p align="center"><img src=".github/assets/copy-compare.gif" alt="20,011 個のファイル (154 MB) があるフォルダーを別のフォルダーにコピー：Arke は 22.2 秒、エクスプローラーは 208.1 秒（8 倍速。タイマーは実時間の秒数）"><br><sub>20,011 個のファイル (154 MB) を別のフォルダーにコピー · 8 倍速</sub></p>

<p align="center"><img src=".github/assets/delete-compare.gif" alt="20,011 個のファイルがあるフォルダーをごみ箱に移動：Arke は 0.2 秒、エクスプローラーは 22.0 秒（2 倍速。タイマーは実時間の秒数）"><br><sub>そのフォルダーをごみ箱に移動 · 2 倍速</sub></p>

<p align="center"><img src=".github/assets/search-compare.gif" alt="Windows Search がインデックス化するフォルダーの外で、C: 全体から mintty.exe を検索：Arke は 3.4 秒で見つけ、エクスプローラーは 90 秒たっても結果なし（6 倍速。タイマーは実時間の秒数）"><br><sub>C: のどこかにある 1 つのファイルを探す · 6 倍速</sub></p>

| | Arke 0.14 | 比較対象 |
| --- | --- | --- |
| 20,011 個のファイル (154 MB) を別のフォルダーにコピー | 22.2 秒 | エクスプローラー：208.1 秒 |
| 20,011 個のファイルがあるフォルダーをごみ箱に移動 | 0.2 秒 | エクスプローラー：22.0 秒 |
| 20,011 個のファイルがあるフォルダーを完全に削除（Shift+Delete） | 9.1 秒 | エクスプローラー：35.3 秒 |
| 20,000 個のファイルを同じドライブ内の別のフォルダーに移動 | 33.6 秒 | エクスプローラー：82.1 秒 |
| ZIP から 10,019 個のファイルを展開 | 7.7 秒 | エクスプローラー：120.2 秒 |
| 2,050 個の小さなファイルをネットワーク共有にコピー‡ | 21.8 秒 | エクスプローラー：85.5 秒 |
| 1 GB のテキスト ログをネットワーク共有にコピー‡ | 15.8 秒 | エクスプローラー：46.0 秒 |
| C: のどこかにある 1 つのファイルを探す\* | 3.4 秒 | エクスプローラー：90 秒たっても結果なし |
| 1,000,000 個のファイルがあるフォルダーを開く† | 2.5 秒、319 MB | File Pilot 0.8.5：3.1 秒、667 MB · エクスプローラー：5.7 秒 |
| ReFS ドライブ（130 万項目）のインデックスをゼロから作成 | 10.2 秒 | Everything 1.4.1：118 秒 |

すべて、会社管理のウイルス対策ソフトが入った 1 台の PC で測定しています。このソフトはどのプログラムも遅くします。Microsoft Defender だけの場合は差が小さくなります：[別の PC での結果](docs/benchmarks.md#with-microsoft-defender-alone)（英語）。<br>
\* Windows Search がインデックス化するフォルダーの外での結果です。対象のフォルダー内であれば、エクスプローラーははるかに速く見つけます。<br>
† 起動のたびに、ウイルス対策ソフトが確認している間、Arke のウィンドウが表示されるまで 2〜4 秒かかりました。ウィンドウが表示されてから一覧がすべて表示されるまで：Arke 0.3 秒、File Pilot 2.7 秒、エクスプローラー 5.3 秒。<br>
‡ ノート PC から Wi-Fi（約 20 MB/s）で Windows の共有フォルダーに接続した結果です。Arke は複数のファイルを同時にコピーし、SMB 圧縮を要求するため、テキストで最も効果が出ます。すでに圧縮されているファイルでは効果が小さくなります。<br>
[測定方法](docs/benchmarks.md)（英語）

## インストール

どちらのダウンロードも同じ Arke で、機能も更新も同じです。

- **インストーラー**：スタート メニューと 設定 › アプリ に Arke を追加します。管理者の承認なしで自分のアカウント用に、またはすべてのユーザー用にインストールできます。
- **ポータブル版**：任意のフォルダーから実行できる単一の exe です。設定 › バージョン情報と更新 › **この PC から Arke を削除** で削除できます。

[Scoop](https://scoop.sh) を使う場合は次のとおりです。以降は Scoop が最新の状態に保ちます。

```bash
scoop bucket add arke https://github.com/Koimsurai/scoop-bucket
scoop install arke/arke
```

Arke は新しいバージョンを GitHub で約 1 時間ごとに確認し、自身の鍵で署名されたファイルだけをインストールします。exe は Windows 向けにコード署名されていないため、初回は SmartScreen が確認を求めることがあります（[手順](https://arke.page/ja/docs)）。

### Linux プレビュー版

Arke は Linux でも動きます。今のところリリース候補版（RC）と一緒に公開するプレビュー版で、X11 と Wayland、x86_64 と ARM64 に対応しています。次のコマンドは root なしでホーム フォルダーにインストールします。

```bash
curl -fsSL https://github.com/Koimsurai/Arke/releases/latest/download/install.sh | sh
```

[パッケージ、対応ディストリビューション、現在使える機能](https://github.com/Koimsurai/Arke/issues/65)（英語）

## FAQ

<details>
<summary><b>自宅や職場でただ使うだけなら、AGPL は影響しますか?</b></summary>

いいえ。ライセンスによって義務が生じるのは、変更を加えた Arke を配布する場合（またはネットワーク経由で提供する場合）だけです。会社の中を含め、使うだけであれば義務はありません。

</details>

<details>
<summary><b>システムの何が変更されますか? どうすれば削除できますか?</b></summary>

こちらから求めない限り、何も変更されません。インストーラー、オプションの検索サービス、オプションの「フォルダーを Arke で開く」設定はレジストリに書き込みますが、削除したりオフにしたりすると元に戻ります。すべてのキーとファイルは [What Arke changes on your system](docs/system-changes.md)（英語）に載っています。設定 › バージョン情報と更新 › **この PC から Arke を削除** で、すべて削除できます。

</details>

<details>
<summary><b>SmartScreen やウイルス対策ソフトが警告するのはなぜですか?</b></summary>

exe はコード署名されておらず、署名のない新しい exe は SmartScreen での評価がないためです。各リリースには SHA-256 チェックサムと VirusTotal のスキャン結果が付いています。`gh attestation verify arke-<version>.exe -R Koimsurai/Arke` で、exe がこのリポジトリのリリース ワークフローでビルドされたことを確認でき、ソースから自分でビルドすることもできます。

ウイルス対策ソフトによっては、許可するまで新しいバージョンのたびにブロックされます。更新後に新しいバージョンが止められた場合、Arke は元のバージョンに戻してそのことを知らせます。`arke.exe` を許可してから、もう一度更新してください。

</details>

<details>
<summary><b>Linux 版や macOS 版は出ますか?</b></summary>

Linux は[プレビュー版](#linux-プレビュー版)があります。macOS はそのあとです。最初の調査で Mac でも動くことは確認できましたが、時期は未定です（[現在の状況](https://github.com/Koimsurai/Arke/discussions/1314)）。

</details>

## Arke がやらないこと

これらは何度も寄せられる要望で、答えはすでに決まっています。[理由と代わりに使えるもの](docs/what-arke-wont-do.md)（英語）。

- **Arke の中で動くプラグイン。** ほかのプログラムは[連携 API](docs/integration.md)（英語）を通じて Arke と連携します。
- **既定でほかのプログラムにコードを入れること。**「開く」「保存」ダイアログの置き換えにはそれが必要です（[現在の状況](https://github.com/Koimsurai/Arke/discussions/1288)）。
- **自分から管理者として実行すること。** 必要な操作のときだけ、その操作について確認します。
- **特定のプログラムだけの特別対応。**
- **Windows 標準のコンテキスト メニューへの切り替え。** ほかのプログラムの項目は Arke のメニューにもあり、すべてを最初の階層に表示することもできます。
- **頼んでいないネットワーク接続**、またはテレメトリ。
- Arke の中の **Web ブラウザー**。
- **好みごとの設定**、または **Arke を遅くするもの**。
- **プル リクエスト**。1.0 のころまでは受け付けません。

## フィードバック

**設定 › バージョン情報と更新 › 問題を報告** を使うと、バージョン、主な設定、最新のログ行が入力された issue が作成されます。アカウント名、コンピューター名、サーバー名、ファイル名は取り除かれます。Arke のインストール方法 (フォルダー名は伏せます) とメモリ使用量、Windows セキュリティに表示されるウイルス対策製品とそのオン/オフ、ウイルス対策のファイル システム フィルター、各ドライブの種類、ファイル システム、Dev Drive かどうか、BitLocker のロック状態、空き容量 (ラベルは伏せます) も含まれます。送信前に内容をそのまま確認できます。Arke が起動しない場合、ログは `%LOCALAPPDATA%\Arke\arke.log` (Linux では `~/.local/state/arke/arke.log`) にあります。アイデアや表現の修正も [issue](https://github.com/Koimsurai/Arke/issues) で歓迎します。

## Arke を支援する

Arke は無料のオープンソースで、有料版はなく、すべての機能を誰でも使えます。感謝の気持ちを伝えたい方は、[Ko-fi](https://ko-fi.com/koimsurai) または[爱发电（Afdian）](https://afdian.com/a/koimsurai)（WeChat Pay、Alipay）から支援できます。いただいたお金は、開発に使う AI ツールとテスト用のマシンにだけ使います。支援しても特別な機能は増えませんし、支援しなくてもまったく問題ありません。

## ソースからビルド

Windows 10 または 11、MSVC ビルド ツール、rustup が必要です。

```bash
cargo arke                     # run
cargo nextest run --workspace  # tests
```

規約とリリース手順は [CONTRIBUTING.md](CONTRIBUTING.md)、コードの構成は [docs/architecture.md](docs/architecture.md) にあります（どちらも英語）。

## コード署名ポリシー（Code signing policy）

Arke は SignPath Foundation にコード署名を申請中です。リリースにはまだ署名がありません。

承認後：Free code signing provided by [SignPath.io](https://about.signpath.io/), certificate by
[SignPath Foundation](https://signpath.org/)（SignPath.io による無償のコード署名、証明書は SignPath Foundation が発行）。

- コミットとレビュー：[Koimsurai](https://github.com/Koimsurai)
- 承認：[Koimsurai](https://github.com/Koimsurai)

承認後に署名されるのは、このリポジトリの GitHub Actions のリリースワークフローがタグ付きコミットからビルドした exe だけで、各リリースは署名前に私が手作業で承認します。

## プライバシー

Arke は、あなたやあなたのファイルに関するデータを一切収集も送信もしません。オンラインに接続するのは、新しいバージョンを GitHub で確認するとき（オフにできます）、ダウンロードするとき、そしてご自身で開くネットワークの場所に接続するときだけです（[詳細](docs/system-changes.md#network-access)、英語）。

## 謝辞

Arke は、Zed エディターの UI フレームワークである [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui) の上に作られています。検索構文は [Everything](https://www.voidtools.com/) に倣い、見た目は [Files](https://files.community/) アプリから多くを学び、タブのサイドバーは Arc ブラウザーへのオマージュです。[LINUX DO](https://linux.do) コミュニティに感謝します。

Arke はポッドキャスト [Windows Weekly 1013](https://twit.tv/shows/windows-weekly/episodes/1013) のおすすめアプリに選ばれ、[窓の杜](https://forest.watch.impress.co.jp/docs/review/2163895.html)、[Thurrott](https://www.thurrott.com/windows/windows-11/344630/tip-get-this-free-rust-based-file-explorer-replacement)（英語）、[Neowin](https://www.neowin.net/news/all-new-windows-11-file-explorer-shows-insane-speed-feats-vs-official-microsoft-app/)（英語）、[Wccftech](https://wccftech.com/this-free-rust-based-windows-11-file-explorer-alternative-sends-20000-files-to-the-recycle-bin-in-just-0-2-seconds-over-200x-faster-than-microsofts-own/)（英語）、[WinFuture](https://winfuture.de/news,163197.html)（ドイツ語）、[IT-Connect](https://www.it-connect.fr/arke-alternative-explorateur-fichiers-windows/)（フランス語）、[阮一峰のテック週刊 #420](https://www.ruanyifeng.com/blog/2026/11/weekly-issue-420.html)（中国語）で紹介されました。[awesome-rust](https://github.com/rust-unofficial/awesome-rust)、[awesome-gpui](https://github.com/zed-industries/awesome-gpui)、[AlternativeTo](https://alternativeto.net/software/arke/about/) に掲載されています。

## 名前の由来

Arke（アルケー）は、ギリシャ神話の虹の女神で神々の使者でもあるイリスの双子の姉妹です。最初は Iris と名付けるつもりでした。速く、美しく、いつもものをある場所から別の場所へ運んでいるからです。でも、イリスはもう誰もが知っています。アルケーにも虹色に輝く翼がありましたが、ティターン側についたため、ゼウスに取り上げられました。イリスの虹の隣に見える、淡い二本目の虹がアルケーだという話もあります。次に二重の虹を見たら、探してみてください。この名前は Arc ブラウザーへのオマージュでもあります。

## スター数の推移

<a href="https://www.star-history.com/#Koimsurai/Arke&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=Koimsurai/Arke&type=Date&theme=dark">
    <img src="https://api.star-history.com/svg?repos=Koimsurai/Arke&type=Date" alt="Arke の GitHub スター数の推移">
  </picture>
</a>

## ライセンス

[AGPL-3.0](LICENSE)。サードパーティの通知は [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) に、依存関係のライセンス全文は [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md) にあります。

Arke はフォークして変更できます。変更版を公開する場合は、著作権表示を残し、変更版であることを明記し、独自の名前とロゴを付けてください。詳しくは [NOTICE](NOTICE) と [TRADEMARK.md](TRADEMARK.md) をご覧ください。

Copyright © 2026 Koimsurai ([NOTICE](NOTICE))
