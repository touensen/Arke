<p align="center"><img src="crates/app/assets/brand/arke.svg" width="96" alt="Arke 標誌"></p>

<h1 align="center">Arke</h1>

<p align="center"><b>永遠不卡的 Windows 檔案總管。</b><br>
GPU 繪製，用 Rust 寫成，只有一個小小的執行檔。</p>

<p align="center"><a href="https://arke.page/zh-TW"><b>arke.page</b></a> · <a href="https://arke.page/zh-TW/docs">使用說明</a></p>

<p align="center">
  <a href="https://github.com/Koimsurai/Arke/releases"><img src="https://img.shields.io/github/v/release/Koimsurai/Arke?label=version&color=c2410c" alt="最新版本"></a>
  <a href="https://github.com/Koimsurai/Arke/stargazers"><img src="https://img.shields.io/github/stars/Koimsurai/Arke?style=flat&label=stars&color=c2410c" alt="GitHub 星星數"></a>
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011-c2410c" alt="Windows 10 與 11">
  <a href="#linux-預覽版"><img src="https://img.shields.io/badge/Linux-beta-c2410c" alt="Linux 測試版"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-c2410c" alt="AGPL-3.0"></a>
</p>

<p align="center">
  <a href="https://trendshift.io/repositories/358399"><picture><source media="(prefers-color-scheme: dark)" srcset="https://trendshift.io/api/badge/trendshift/repositories/358399/daily?language=Rust&theme=dark"><img src="https://trendshift.io/api/badge/trendshift/repositories/358399/daily?language=Rust" width="250" height="55" alt="Trendshift：Rust 專案日榜第 1"></picture></a>
  <a href="https://upstar.dev/r/Koimsurai/Arke"><picture><source media="(prefers-color-scheme: dark)" srcset="https://upstar.dev/badge/Koimsurai/Arke/award/windows-dark.svg"><img src="https://upstar.dev/badge/Koimsurai/Arke/award/windows.svg" width="250" height="55" alt="Upstar：Windows 類別竄升週榜第 1"></picture></a>
</p>

<p align="center"><a href="README.md">English</a> · <a href="README.zh-CN.md">简体中文</a> · <b>繁體中文</b> · <a href="README.ja.md">日本語</a> · <a href="README.de.md">Deutsch</a> · <a href="README.es.md">Español</a> · <a href="README.pt-BR.md">Português (Brasil)</a> · <a href="README.ru.md">Русский</a> · <a href="README.fr.md">Français</a> · <a href="README.ko.md">한국어</a></p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/assets/hero-dark.webp">
  <img src=".github/assets/hero.webp" alt="Arke 開著預覽窗格和右鍵選單的資料夾">
</picture>

<div align="center">

### 下載

| | x64 | ARM64 |
| --- | --- | --- |
| **安裝版** | [arke-setup.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-setup.exe) | [arke-arm64-setup.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-arm64-setup.exe) |
| **免安裝版** | [arke.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke.exe) | [arke-arm64.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-arm64.exe) |

不確定選哪個？大多數電腦是 x64。需要 Windows 10 1809、Windows Server 2019 或更新的版本。

[所有版本](https://github.com/Koimsurai/Arke/releases) · [Scoop](#安裝) · [Linux 預覽版](#linux-預覽版)

</div>

> [!IMPORTANT]
> Arke 只在 [GitHub Releases](https://github.com/Koimsurai/Arke/releases) 和 [Scoop bucket](https://github.com/Koimsurai/scoop-bucket) 發布，[SourceForge](https://sourceforge.net/projects/arke/) 上有鏡像。[arke.page](https://arke.page/zh-TW) 是官方網站，上面的下載按鈕也是連到 GitHub 的同一份檔案。其他網站都不是我經營的，上面的檔案也和官方版本不一致；`arke-explorer.com` 和 `github.com/arke-file-explorer` [提供的檔案帶有木馬](https://github.com/Koimsurai/Arke/issues/1034)。每個版本都附有 SHA-256 校驗值可以核對；官方的 Arke 第一次啟動時也不會要求系統管理員權限。

<table align="center">
  <tr>
    <td align="center" width="25%"><h3>22 秒</h3>複製 2 萬個小檔案<br><sub>檔案總管：3 分半</sub></td>
    <td align="center" width="25%"><h3>0.2 秒</h3>2 萬個檔案的資料夾進資源回收筒<br><sub>檔案總管：22 秒</sub></td>
    <td align="center" width="25%"><h3>3 秒</h3>在整個 C 槽找到一個檔案<br><sub>檔案總管：90 秒後仍沒有結果</sub></td>
    <td align="center" width="25%"><h3>0</h3>沒有遙測、帳號<br>和廣告<br><sub>免費、開源</sub></td>
  </tr>
</table>

## 為什麼用 Arke

- **不會卡住。** 列目錄、排序、縮圖、搜尋和檔案操作全都在背景執行。離線的網路位置、十萬個檔案的資料夾，都不會讓你捲動、打字或切分頁時停住。
- **處理檔案也很快。** 複製時會同時處理好幾個檔案，整個資料夾不管有多少檔案，都一次丟進資源回收筒。
- **什麼都找得到，而且馬上。** Arke 替本機磁碟維護一份檔名索引，打開時就是最新的。
- **同時開很多資料夾也順手。** 分頁放在直式側邊欄，工作區點一下就切換，兩個資料夾也能左右並排。
- **不亂動你的系統。** 你沒要求就不會更動 Windows（[會動到什麼、怎麼還原](docs/system-changes.md)，英文）。其他程式的右鍵選單擴充在另一個行程執行，有問題也不會讓
  Arke 當掉。

如果 Arke 對你有幫助，在 GitHub 按個 ⭐，能讓更多人找到它。

## 功能

<table>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/layout-editor-dark.webp"><img src=".github/assets/layout-editor.webp" alt="把工具列的刪除按鈕拖進版面編輯器的垃圾桶"></picture><br><b>版面編輯器</b><br>直接在視窗上拖曳工具列的按鈕和側邊欄的區塊，用不到的可以隱藏。</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/photos-dark.webp"><img src=".github/assets/photos.webp" alt="捲動相片檢視，旁邊標出月份和年份"></picture><br><b>相片檢視</b><br>照片照原本的長寬比排列，不裁切，旁邊標出月份和年份。</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/split-view-dark.webp"><img src=".github/assets/split-view.webp" alt="左右並排的兩個資料夾，左邊詳細資料、右邊圖示"></picture><br><b>分割檢視</b><br>兩個資料夾左右並排，可以同步瀏覽或比對內容。分頁放在上方時，左右兩邊各有自己的分頁。</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/quick-look-dark.webp"><img src=".github/assets/quick-look.webp" alt="快速預覽 Markdown 檔案"></picture><br><b>快速預覽</b><br>按空白鍵就能看圖片、相機 RAW 檔、PDF、Office、Markdown、程式碼、壓縮檔、影片和音訊。</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/tags-dark.webp"><img src=".github/assets/tags.webp" alt="滑鼠停在標籤上，有這個標籤的檔案就變明顯"></picture><br><b>標籤</b><br>一個檔案或資料夾可以貼好幾個，用拖的或從右鍵選單加上。滑鼠停在標籤上，就看得出哪些檔案有它；也能用標籤搜尋。</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/search-dark.webp"><img src=".github/assets/search.webp" alt="輸入檔名時列出整台電腦的結果"></picture><br><b>搜尋</b><br>邊打邊找，範圍可以是資料夾或整台電腦，能依類型、大小、日期篩選，也能找檔案內容（<a href="docs/search.md">搜尋語法</a>，英文）。</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/shelf-dark.webp"><img src=".github/assets/shelf.webp" alt="把暫存架上的兩個檔案複製到開著的資料夾"></picture><br><b>暫存架</b><br>從不同資料夾收集檔案，到了目的地一次放下。</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/workspaces-dark.webp"><img src=".github/assets/workspaces.webp" alt="在側邊欄底部切換工作區"></picture><br><b>工作區</b><br>一組分頁存成一個圖示，點一下就換一組。</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/context-menu-dark.webp"><img src=".github/assets/context-menu.webp" alt="Arke 的右鍵選單"></picture><br><b>快速的右鍵選單</b><br>順序自己排，也能加進自己的程式和腳本。完整的 Windows 選單再點一下就有。</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/themes-dark.webp"><img src=".github/assets/themes.webp" alt="淺色與深色的主題和強調色設定"></picture><br><b>自己的配色</b><br>淺色、深色、深灰、純黑四種主題，可換強調色、背景色調或背景圖片。</td>
  </tr>
</table>

- **側邊欄**：最愛可以分組；分頁放在這裡，或放在視窗上方。
- **檢視**：詳細資料、清單、圖示、分欄和照片；每個資料夾會記住自己的檢視、排序、分組和欄位。
- **檔案操作**：每件工作都能單獨暫停，能復原與重做；一次重新命名多個檔案。
- **位置**：網路位置離線時馬上告訴你，大量小檔案會同時傳送；也有 OneDrive 狀態、手機、SFTP、WebDAV 和 FTP（實驗性），以及
  zip、7z、tar、RAR 壓縮檔。
- **Windows 整合**：可以選擇讓資料夾改用 Arke 開啟；啟動器和腳本也能跟它溝通（[整合說明](docs/integration.md)，英文）。
- **鍵盤與螢幕閱讀器**：全部都能用鍵盤操作，快速鍵都能改（[鍵盤指南](docs/keyboard.md)，英文）；支援螢幕閱讀器，已用 NVDA 檢查過。

[完整功能](docs/features.md)（英文）· [更新記錄](CHANGELOG.zh-TW.md)

## 效能

<p align="center"><img src=".github/assets/responsive.gif" alt="Arke 面對十萬個檔案的資料夾：列出檔案的同時捲動、反向排序、打開搜尋；接著回報離線的伺服器，同時照常瀏覽（真實速度）"></p>

在同一台電腦、同樣的檔案上並排比較，從按下按鍵開始計時（計時器是真實秒數）：

<p align="center"><img src=".github/assets/copy-compare.gif" alt="把一個有 20,011 個檔案（154 MB）的資料夾複製到另一個資料夾：Arke 22.2 秒，檔案總管 208.1 秒（8 倍速，計時器是真實秒數）"><br><sub>複製 20,011 個檔案（154 MB）到另一個資料夾 · 8 倍速</sub></p>

<p align="center"><img src=".github/assets/delete-compare.gif" alt="把一個有 20,011 個檔案的資料夾丟進資源回收筒：Arke 0.2 秒，檔案總管 22.0 秒（2 倍速，計時器是真實秒數）"><br><sub>把那個資料夾丟進資源回收筒 · 2 倍速</sub></p>

<p align="center"><img src=".github/assets/search-compare.gif" alt="在 Windows Search 沒有建立索引的位置，搜尋整個 C 槽裡的 mintty.exe：Arke 3.4 秒找到，檔案總管 90 秒後仍沒有結果（6 倍速，計時器是真實秒數）"><br><sub>在整個 C 槽找一個檔案 · 6 倍速</sub></p>

| | Arke 0.14 | 對照 |
| --- | --- | --- |
| 複製 20,011 個檔案（154 MB）到另一個資料夾 | 22.2 秒 | 檔案總管：208.1 秒 |
| 把有 20,011 個檔案的資料夾丟進資源回收筒 | 0.2 秒 | 檔案總管：22.0 秒 |
| 永久刪除有 20,011 個檔案的資料夾（Shift+Delete） | 9.1 秒 | 檔案總管：35.3 秒 |
| 把 20,000 個檔案移到同一個磁碟的另一個資料夾 | 33.6 秒 | 檔案總管：82.1 秒 |
| 從 ZIP 解壓縮 10,019 個檔案 | 7.7 秒 | 檔案總管：120.2 秒 |
| 複製 2,050 個小檔案到網路共用資料夾‡ | 21.8 秒 | 檔案總管：85.5 秒 |
| 複製 1 GB 的文字記錄檔到網路共用資料夾‡ | 15.8 秒 | 檔案總管：46.0 秒 |
| 在整個 C 槽找一個檔案\* | 3.4 秒 | 檔案總管：90 秒後仍沒有結果 |
| 開一個有 100 萬個檔案的資料夾† | 2.5 秒，319 MB | File Pilot 0.8.5：3.1 秒，667 MB · 檔案總管：5.7 秒 |
| 從零建好 ReFS 磁碟的索引（130 萬個項目） | 10.2 秒 | Everything 1.4.1：118 秒 |

以上都在同一台安裝了公司管理防毒軟體的電腦上量測，防毒軟體會拖慢每個程式。只有 Microsoft Defender 時差距較小：[另一台電腦的數據](docs/benchmarks.md#with-microsoft-defender-alone)（英文）。<br>
\* 檔案放在 Windows Search 沒有建立索引的位置；在有索引的資料夾裡，檔案總管會快很多。<br>
† 每次啟動時，防毒軟體檢查期間 Arke 的視窗要 2 到 4 秒才會出現。從視窗出現到完整列出：Arke 0.3 秒，File Pilot 2.7 秒，檔案總管 5.3 秒。<br>
‡ 筆電透過 Wi-Fi（約 20 MB/s）連到 Windows 共用資料夾。Arke 會同時複製好幾個檔案，並要求 SMB 壓縮，對文字檔幫助最大；已經壓縮過的檔案進步較少。<br>
[量測方式](docs/benchmarks.md)（英文）

## 安裝

兩種下載是同一個 Arke，功能和更新方式都一樣：

- **安裝版**：加到開始功能表和「設定 › 應用程式」。裝給自己的帳號不需要系統管理員權限，也可以裝給所有使用者。
- **免安裝版**：只有一個執行檔，放在哪個資料夾都能執行。要移除就用 設定 › 關於與更新 › **從這台電腦移除 Arke**。

用 [Scoop](https://scoop.sh) 安裝，之後也由它更新：

```bash
scoop bucket add arke https://github.com/Koimsurai/scoop-bucket
scoop install arke/arke
```

Arke 大約每小時向 GitHub 檢查一次新版本，而且只安裝用自己金鑰簽過的檔案。執行檔沒有 Windows 的程式碼簽章，第一次執行時
SmartScreen 可能會要你確認（[照著做](https://arke.page/zh-TW/docs)）。

### Linux 預覽版

Arke 也能在 Linux 上執行，目前是隨候選版（RC）推出的預覽版，支援 X11 和 Wayland、x86_64 和 ARM64。下面的指令會裝到你的家目錄，
不需要 root：

```bash
curl -fsSL https://github.com/Koimsurai/Arke/releases/latest/download/install.sh | sh
```

[安裝套件、支援的發行版和目前可用的功能](https://github.com/Koimsurai/Arke/issues/65)（英文）

## 常見問題

<details>
<summary><b>AGPL 對我有影響嗎？我只是在家裡或公司用。</b></summary>

沒有。授權只在你散布修改過的 Arke（或透過網路提供它）時才有義務；單純使用，包括在公司內使用，都沒有任何義務。

</details>

<details>
<summary><b>它會改動我的系統嗎？怎麼移除？</b></summary>

你沒要求就不會。安裝程式、選用的搜尋服務和選用的「用 Arke 開啟資料夾」會寫登錄檔，移除或關掉時都會還原。每個機碼和檔案都列在
[What Arke changes on your system](docs/system-changes.md)（英文）。用 設定 › 關於與更新 › **從這台電腦移除 Arke**
就能全部移除。

</details>

<details>
<summary><b>為什麼 SmartScreen 或防毒軟體會警告？</b></summary>

執行檔沒有程式碼簽章，新的未簽章執行檔在 SmartScreen 那裡沒有信譽。每個版本都附 SHA-256 校驗碼和 VirusTotal 掃描結果；
`gh attestation verify arke-<版本>.exe -R Koimsurai/Arke` 可以確認執行檔是由這個 repo 的發行流程建置的，你也可以從原始碼自己建置。

有些防毒軟體會擋下每個新版本，直到你允許為止。如果更新後新版本被擋下，Arke 會換回原本的版本並告訴你；允許 `arke.exe`
後再更新一次即可。

</details>

<details>
<summary><b>會有 Linux 或 macOS 版嗎？</b></summary>

Linux 已經有[預覽版](#linux-預覽版)。macOS 版會晚一點：第一輪研究確認 Arke 能在 Mac 上執行，但還沒有時程
（[目前進度](https://github.com/Koimsurai/Arke/discussions/1314)）。

</details>

## Arke 不會做的事

這些常有人提，答案已經確定；[原因和替代做法](docs/what-arke-wont-do.md)（英文）。

- **在 Arke 裡執行的外掛。** 其他程式透過[整合 API](docs/integration.md) 跟它搭配。
- **預設就把程式碼放進其他程式。** 取代它們的「開啟」和「儲存」對話方塊就得這麼做，[目前的情況看這裡](https://github.com/Koimsurai/Arke/discussions/1288)。
- **自己以系統管理員身分執行。** 只有需要權限的那項操作會詢問。
- **為單一程式特別支援。**
- **換成 Windows 原生的右鍵選單。** 其他程式的項目在 Arke 的選單裡也有，想全部放在第一層，打開 設定 › 右鍵選單 ›「直接在選單中顯示『更多選項』的項目」。
- **你沒要求的網路連線**，或遙測。
- **內嵌網頁瀏覽器。**
- **每個偏好都有設定**，或**任何讓 Arke 變慢的東西**。
- **Pull request**，大約到 1.0 才會開放。

## 意見回饋

**設定 › 關於與更新 › 回報問題** 會填好版本、主要設定和最近的記錄，帳戶、電腦、伺服器和檔案名稱都會先遮掉。另外也會附上 Arke 的安裝方式（資料夾名稱遮掉）和記憶體用量、Windows 安全性列出的防毒軟體與是否開啟、防毒的檔案系統篩選器，以及每個磁碟的類型、檔案系統、是否為 Dev Drive、BitLocker 是否鎖定和剩餘空間（標籤遮掉）。送出前會先看到完整內容。如果 Arke 打不開，記錄檔在 `%LOCALAPPDATA%\Arke\arke.log`（Linux 上是 `~/.local/state/arke/arke.log`）。想法和翻譯用詞的指正也歡迎開
[issue](https://github.com/Koimsurai/Arke/issues)。

## 支持 Arke

Arke 免費、開源，沒有付費版，所有功能每個人都能用。如果想表達感謝，可以透過[愛發電](https://afdian.com/a/koimsurai)（微信支付、支付寶）或 [Ko-fi](https://ko-fi.com/koimsurai) 支持。收到的錢只會花在開發用的 AI 工具和測試用的機器上。贊助不會解鎖任何東西，不贊助也完全沒關係。

## 從原始碼建置

需要 Windows 10 或 11、MSVC 建置工具與 rustup。

```bash
cargo arke                     # 執行
cargo nextest run --workspace  # 測試
```

開發慣例與發版流程見 [CONTRIBUTING.md](CONTRIBUTING.md)，程式架構見 [docs/architecture.md](docs/architecture.md)（皆為英文）。

## 程式碼簽章政策（Code signing policy）

Arke 正在向 SignPath Foundation 申請程式碼簽章，目前發布的版本還沒有簽章。

通過之後：Free code signing provided by [SignPath.io](https://about.signpath.io/), certificate by
[SignPath Foundation](https://signpath.org/)（由 SignPath.io 免費提供程式碼簽章，憑證由 SignPath Foundation 核發）。

- 提交與審查：[Koimsurai](https://github.com/Koimsurai)
- 核准：[Koimsurai](https://github.com/Koimsurai)

只有本 repo 的 GitHub Actions 發版流程從 tag 建置出的 exe 才會簽章，每個版本簽章前都由我親自核准。

## 隱私

Arke 不會收集或傳送任何關於你或你的檔案的資料。它只會在這些時候連網：到 GitHub 檢查新版本（可以關閉）、下載新版，以及連到你自己開啟的網路位置（[詳細說明](docs/system-changes.md#network-access)，英文）。

## 致謝

Arke 建立在 Zed 編輯器的介面框架 [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui) 上。搜尋語法參考
[Everything](https://www.voidtools.com/)，外觀深受 [Files](https://files.community/) 影響，側邊欄分頁則向 Arc 瀏覽器致敬。感謝 [LINUX DO](https://linux.do) 社群。

Arke 是播客 [Windows Weekly 第 1013 集](https://twit.tv/shows/windows-weekly/episodes/1013)的推薦程式，登上了[阮一峰《科技愛好者週刊》第 420 期](https://www.ruanyifeng.com/blog/2026/11/weekly-issue-420.html)，
[Thurrott](https://www.thurrott.com/windows/windows-11/344630/tip-get-this-free-rust-based-file-explorer-replacement)、
[Neowin](https://www.neowin.net/news/all-new-windows-11-file-explorer-shows-insane-speed-feats-vs-official-microsoft-app/)、
[Wccftech](https://wccftech.com/this-free-rust-based-windows-11-file-explorer-alternative-sends-20000-files-to-the-recycle-bin-in-just-0-2-seconds-over-200x-faster-than-microsofts-own/)、
日本的[窗之杜](https://forest.watch.impress.co.jp/docs/review/2163895.html)、德國的
[WinFuture](https://winfuture.de/news,163197.html) 和法國的
[IT-Connect](https://www.it-connect.fr/arke-alternative-explorateur-fichiers-windows/) 也介紹過它。Arke 還收錄在
[awesome-rust](https://github.com/rust-unofficial/awesome-rust)、
[awesome-gpui](https://github.com/zed-industries/awesome-gpui) 和 [AlternativeTo](https://alternativeto.net/software/arke/about/)。

## 名字的由來

在希臘神話裡，Arke（唸作 AR-kee）是彩虹女神、眾神信使 Iris 的雙胞胎姊妹。我一開始想叫它 Iris：快、漂亮，總是把東西從一個地方帶到
另一個地方。但 Iris 大家都認識了。Arke 原本也有閃著虹光的翅膀，後來她站到泰坦那一邊，翅膀被宙斯收走。也有人說，她就是姊妹身旁那道
比較淡的第二道彩虹，下次看到雙彩虹，不妨找找她。這個名字也是在向 Arc 瀏覽器致敬。

## 星星數變化

<a href="https://www.star-history.com/#Koimsurai/Arke&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=Koimsurai/Arke&type=Date&theme=dark">
    <img src="https://api.star-history.com/svg?repos=Koimsurai/Arke&type=Date" alt="Arke 的 GitHub 星星數變化">
  </picture>
</a>

## 授權

[AGPL-3.0](LICENSE)。第三方授權聲明見 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)，相依套件的授權條款見
[THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md)。

你可以 fork 並修改 Arke。公開發佈修改版時，請保留版權聲明、註明是修改版，並換上自己的名稱和標誌：見
[NOTICE](NOTICE) 和 [TRADEMARK.md](TRADEMARK.md)。

Copyright © 2026 Koimsurai ([NOTICE](NOTICE))
