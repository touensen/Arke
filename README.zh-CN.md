<p align="center"><img src="crates/app/assets/brand/arke.svg" width="96" alt="Arke 标志"></p>

<h1 align="center">Arke</h1>

<p align="center"><b>永远不卡的 Windows 文件管理器。</b><br>
GPU 渲染，用 Rust 写成，只有一个小小的 exe。</p>

<p align="center"><a href="https://arke.page/zh-CN"><b>arke.page</b></a> · <a href="https://arke.page/zh-CN/docs">使用说明</a></p>

<p align="center">
  <a href="https://github.com/Koimsurai/Arke/releases"><img src="https://img.shields.io/github/v/release/Koimsurai/Arke?label=version&color=c2410c" alt="最新版本"></a>
  <a href="https://github.com/Koimsurai/Arke/stargazers"><img src="https://img.shields.io/github/stars/Koimsurai/Arke?style=flat&label=stars&color=c2410c" alt="GitHub 星标数"></a>
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011-c2410c" alt="Windows 10 和 11">
  <a href="#linux-预览版"><img src="https://img.shields.io/badge/Linux-beta-c2410c" alt="Linux 测试版"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-c2410c" alt="AGPL-3.0"></a>
</p>

<p align="center">
  <a href="https://trendshift.io/repositories/358399"><picture><source media="(prefers-color-scheme: dark)" srcset="https://trendshift.io/api/badge/trendshift/repositories/358399/daily?language=Rust&theme=dark"><img src="https://trendshift.io/api/badge/trendshift/repositories/358399/daily?language=Rust" width="250" height="55" alt="Trendshift：Rust 项目日榜第 1"></picture></a>
  <a href="https://upstar.dev/r/Koimsurai/Arke"><picture><source media="(prefers-color-scheme: dark)" srcset="https://upstar.dev/badge/Koimsurai/Arke/award/windows-dark.svg"><img src="https://upstar.dev/badge/Koimsurai/Arke/award/windows.svg" width="250" height="55" alt="Upstar：Windows 类别上升最快周榜第 1"></picture></a>
</p>

<p align="center"><a href="README.md">English</a> · <b>简体中文</b> · <a href="README.zh-TW.md">繁體中文</a> · <a href="README.ja.md">日本語</a> · <a href="README.de.md">Deutsch</a> · <a href="README.es.md">Español</a> · <a href="README.pt-BR.md">Português (Brasil)</a> · <a href="README.ru.md">Русский</a> · <a href="README.fr.md">Français</a> · <a href="README.ko.md">한국어</a></p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/assets/hero-dark.webp">
  <img src=".github/assets/hero.webp" alt="Arke 显示一个文件夹，带预览窗格和右键菜单">
</picture>

<div align="center">

### 下载

| | x64 | ARM64 |
| --- | --- | --- |
| **安装版** | [arke-setup.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-setup.exe) | [arke-arm64-setup.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-arm64-setup.exe) |
| **便携版** | [arke.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke.exe) | [arke-arm64.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-arm64.exe) |

不确定选哪个？大多数电脑是 x64。需要 Windows 10 1809、Windows Server 2019 或更新的版本。

[所有版本](https://github.com/Koimsurai/Arke/releases) · [Scoop](#安装) · [Linux 预览版](#linux-预览版)

</div>

> [!IMPORTANT]
> Arke 只在 [GitHub Releases](https://github.com/Koimsurai/Arke/releases) 和 [Scoop bucket](https://github.com/Koimsurai/scoop-bucket) 发布，[SourceForge](https://sourceforge.net/projects/arke/) 上有镜像。[arke.page](https://arke.page/zh-CN) 是官方网站，上面的下载按钮也是链接到 GitHub 上的同一份文件。其他网站都不是我经营的，上面的文件也和官方版本不一致；`arke-explorer.com` 和 `github.com/arke-file-explorer` [提供的文件带有木马](https://github.com/Koimsurai/Arke/issues/1034)。每个版本都附有 SHA-256 校验值可以核对；官方的 Arke 第一次启动时也不会要求管理员权限。

<table align="center">
  <tr>
    <td align="center" width="25%"><h3>22 秒</h3>复制 2 万个小文件<br><sub>文件资源管理器：3 分半</sub></td>
    <td align="center" width="25%"><h3>0.2 秒</h3>2 万个文件的文件夹进回收站<br><sub>文件资源管理器：22 秒</sub></td>
    <td align="center" width="25%"><h3>3 秒</h3>在整个 C 盘找到一个文件<br><sub>文件资源管理器：90 秒后仍没有结果</sub></td>
    <td align="center" width="25%"><h3>0</h3>没有遥测、账号<br>和广告<br><sub>免费、开源</sub></td>
  </tr>
</table>

## 为什么用 Arke

- **不会卡住。** 列目录、排序、缩略图、搜索和文件操作全都不在界面线程上运行。离线的网络共享、十万个文件的文件夹，都不会让你滚动、打字或切换标签页时停住。
- **处理文件也很快。** 复制时会同时处理好几个文件，整个文件夹不管有多少文件，都一次放进回收站。
- **什么都找得到，而且马上。** Arke 为本地磁盘维护一份文件名索引，打开时就是最新的。
- **同时开很多文件夹也顺手。** 标签页放在竖排侧边栏里，工作区点一下就能切换，两个文件夹也能左右并排。
- **不乱动你的系统。** 你没要求就不会更改 Windows（[会改动什么、怎么还原](docs/system-changes.md)，英文）。其他程序的 Shell 扩展在独立进程里运行，出问题的扩展不会让 Arke 崩溃。

如果 Arke 对你有帮助，在 GitHub 点个 ⭐，能让更多人找到它。

## 功能

<table>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/layout-editor-dark.webp"><img src=".github/assets/layout-editor.webp" alt="把工具栏的删除按钮拖进布局编辑器的垃圾桶"></picture><br><b>布局编辑器</b><br>直接在窗口上拖动工具栏的按钮和侧边栏的区块，用不到的可以隐藏。</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/photos-dark.webp"><img src=".github/assets/photos.webp" alt="滚动浏览照片视图，旁边标出月份和年份"></picture><br><b>照片视图</b><br>照片按原本的长宽比排列，不裁切，旁边标出月份和年份。</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/split-view-dark.webp"><img src=".github/assets/split-view.webp" alt="左右并排的两个文件夹，左边详细信息、右边图标"></picture><br><b>拆分视图</b><br>两个文件夹左右并排，可以同步浏览或比较内容。标签页放在顶部时，左右两边各有自己的标签页。</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/quick-look-dark.webp"><img src=".github/assets/quick-look.webp" alt="快速预览 Markdown 文件"></picture><br><b>快速预览</b><br>按空格键就能查看图片、相机 RAW 文件、PDF、Office、Markdown、代码、压缩包、视频和音频。</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/tags-dark.webp"><img src=".github/assets/tags.webp" alt="鼠标停在标签上，有这个标签的文件就变得醒目"></picture><br><b>标签</b><br>一个文件或文件夹可以贴任意多个标签，拖上去或从右键菜单添加都行。鼠标停在标签上，就能看出哪些文件有它；也能用标签搜索。</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/search-dark.webp"><img src=".github/assets/search.webp" alt="输入文件名时列出整台电脑的结果"></picture><br><b>搜索</b><br>边打边找，范围可以是文件夹或整台电脑，能按类型、大小、日期筛选，也能搜索文件内容（<a href="docs/search.md">搜索语法</a>，英文）。</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/shelf-dark.webp"><img src=".github/assets/shelf.webp" alt="把暂存架上的两个文件复制到打开的文件夹"></picture><br><b>暂存架</b><br>从不同文件夹收集文件，到了目的地一次放下。</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/workspaces-dark.webp"><img src=".github/assets/workspaces.webp" alt="在侧边栏底部切换工作区"></picture><br><b>工作区</b><br>一组标签页存成一个图标，点一下就换一组。</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/context-menu-dark.webp"><img src=".github/assets/context-menu.webp" alt="Arke 的右键菜单"></picture><br><b>快速的右键菜单</b><br>顺序自己排，也能加入自己的程序和脚本。完整的 Windows 菜单再点一下就有。</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/themes-dark.webp"><img src=".github/assets/themes.webp" alt="浅色与深色的主题和强调色设置"></picture><br><b>自己的配色</b><br>浅色、深色、深灰、纯黑四种主题，可以换强调色、背景色调或背景图片。</td>
  </tr>
</table>

- **侧边栏**：收藏夹可以分组；标签页放在这里，或放在窗口顶部。
- **视图**：详细信息、列表、图标、分栏和照片；每个文件夹会记住自己的视图、排序、分组和列。
- **文件操作**：每个任务都能单独暂停，能撤销和重做；批量重命名。
- **位置**：网络共享离线时马上告诉你，大量小文件会同时传输；也支持 OneDrive 状态、手机、SFTP、WebDAV 和 FTP（实验性），以及 zip、7z、tar、RAR 压缩包。
- **Windows 集成**：可以选择让文件夹改用 Arke 打开；启动器和脚本也能跟它交互（[集成说明](docs/integration.md)，英文）。
- **键盘与屏幕阅读器**：所有操作都能用键盘完成，快捷键都能更改（[键盘指南](docs/keyboard.md)，英文）；支持屏幕阅读器，已用 NVDA 检查过。

[完整功能](docs/features.md)（英文）· [更新日志](CHANGELOG.zh-CN.md)

## 性能

<p align="center"><img src=".github/assets/responsive.gif" alt="Arke 面对十万个文件的文件夹：列出文件的同时滚动、反向排序、打开搜索；接着报告离线的服务器，浏览则照常进行（真实速度）"></p>

在同一台电脑、同样的文件上并排比较，从按下按键开始计时（计时器是真实秒数）：

<p align="center"><img src=".github/assets/copy-compare.gif" alt="把一个有 20,011 个文件（154 MB）的文件夹复制到另一个文件夹：Arke 22.2 秒，文件资源管理器 208.1 秒（8 倍速，计时器是真实秒数）"><br><sub>复制 20,011 个文件（154 MB）到另一个文件夹 · 8 倍速</sub></p>

<p align="center"><img src=".github/assets/delete-compare.gif" alt="把一个有 20,011 个文件的文件夹删除到回收站：Arke 0.2 秒，文件资源管理器 22.0 秒（2 倍速，计时器是真实秒数）"><br><sub>把那个文件夹删除到回收站 · 2 倍速</sub></p>

<p align="center"><img src=".github/assets/search-compare.gif" alt="在 Windows Search 没有建立索引的位置，搜索整个 C 盘里的 mintty.exe：Arke 3.4 秒找到，文件资源管理器 90 秒后仍没有结果（6 倍速，计时器是真实秒数）"><br><sub>在整个 C 盘找一个文件 · 6 倍速</sub></p>

| | Arke 0.14 | 对照 |
| --- | --- | --- |
| 复制 20,011 个文件（154 MB）到另一个文件夹 | 22.2 秒 | 文件资源管理器：208.1 秒 |
| 把有 20,011 个文件的文件夹删除到回收站 | 0.2 秒 | 文件资源管理器：22.0 秒 |
| 永久删除有 20,011 个文件的文件夹（Shift+Delete） | 9.1 秒 | 文件资源管理器：35.3 秒 |
| 把 20,000 个文件移到同一个磁盘的另一个文件夹 | 33.6 秒 | 文件资源管理器：82.1 秒 |
| 从 ZIP 解压 10,019 个文件 | 7.7 秒 | 文件资源管理器：120.2 秒 |
| 复制 2,050 个小文件到网络共享文件夹‡ | 21.8 秒 | 文件资源管理器：85.5 秒 |
| 复制 1 GB 的文本日志文件到网络共享文件夹‡ | 15.8 秒 | 文件资源管理器：46.0 秒 |
| 在整个 C 盘找一个文件\* | 3.4 秒 | 文件资源管理器：90 秒后仍没有结果 |
| 打开一个有 100 万个文件的文件夹† | 2.5 秒，319 MB | File Pilot 0.8.5：3.1 秒，667 MB · 文件资源管理器：5.7 秒 |
| 从零建好 ReFS 磁盘的索引（130 万个项目） | 10.2 秒 | Everything 1.4.1：118 秒 |

以上都在同一台装有公司统一管理的杀毒软件的电脑上测得，杀毒软件会拖慢每个程序。只有 Microsoft Defender 时差距较小：[另一台电脑的数据](docs/benchmarks.md#with-microsoft-defender-alone)（英文）。<br>
\* 文件放在 Windows Search 没有建立索引的位置；在有索引的文件夹里，文件资源管理器会快很多。<br>
† 每次启动时，杀毒软件检查期间 Arke 的窗口要 2 到 4 秒才会出现。从窗口出现到完整列出：Arke 0.3 秒，File Pilot 2.7 秒，文件资源管理器 5.3 秒。<br>
‡ 笔记本电脑通过 Wi-Fi（约 20 MB/s）连到 Windows 共享文件夹。Arke 会同时复制好几个文件，并请求 SMB 压缩，对文本文件帮助最大；已经压缩过的文件提升较小。<br>
[测量方式](docs/benchmarks.md)（英文）

## 安装

两种下载是同一个 Arke，功能和更新方式都一样：

- **安装版**：添加到开始菜单和“设置 › 应用”。装给自己的账户不需要管理员批准，也可以装给所有用户。
- **便携版**：只有一个 exe，放在哪个文件夹都能运行。要删除就用 设置 › 关于与更新 › **从这台电脑卸载 Arke**。

用 [Scoop](https://scoop.sh) 安装，之后也由它负责更新：

```bash
scoop bucket add arke https://github.com/Koimsurai/scoop-bucket
scoop install arke/arke
```

Arke 大约每小时向 GitHub 检查一次新版本，而且只安装用自己密钥签名过的文件。exe 没有 Windows 的代码签名，第一次运行时 SmartScreen 可能会让你确认（[分步说明](https://arke.page/zh-CN/docs)）。

### Linux 预览版

Arke 也能在 Linux 上运行，目前是随候选版（RC）发布的预览版，支持 X11 和 Wayland、x86_64 和 ARM64。下面的命令会装到你的主目录，不需要 root：

```bash
curl -fsSL https://github.com/Koimsurai/Arke/releases/latest/download/install.sh | sh
```

[安装包、支持的发行版和目前可用的功能](https://github.com/Koimsurai/Arke/issues/65)（英文）

## 常见问题

<details>
<summary><b>AGPL 对我有影响吗？我只是在家里或公司里用。</b></summary>

没有。许可证只在你分发修改过的 Arke（或通过网络提供它）时才有义务；单纯使用，包括在公司内部使用，都没有任何义务。

</details>

<details>
<summary><b>它会改动我的系统吗？怎么移除？</b></summary>

你不要求就不会。安装程序、可选的搜索服务和可选的“用 Arke 打开文件夹”设置会写注册表，移除或关掉时都会还原。每个注册表项和文件都列在 [What Arke changes on your system](docs/system-changes.md)（英文）。用 设置 › 关于与更新 › **从这台电脑卸载 Arke** 就能全部移除。

</details>

<details>
<summary><b>为什么 SmartScreen 或杀毒软件会警告？</b></summary>

exe 没有代码签名，新的未签名 exe 在 SmartScreen 那里没有信誉。每个版本都附 SHA-256 校验值和 VirusTotal 扫描结果；`gh attestation verify arke-<版本>.exe -R Koimsurai/Arke` 可以确认 exe 是由这个仓库的发布流程构建的，你也可以从源代码自己编译。

有些杀毒软件会拦截每个新版本，直到你允许为止。如果更新后新版本被拦截，Arke 会换回你原来的版本并告诉你；允许 `arke.exe` 后再更新一次即可。

</details>

<details>
<summary><b>会有 Linux 或 macOS 版吗？</b></summary>

Linux 已经有[预览版](#linux-预览版)。macOS 版会晚一些：第一轮研究确认 Arke 能在 Mac 上运行，但还没有时间表（[目前进展](https://github.com/Koimsurai/Arke/discussions/1314)）。

</details>

## Arke 不会做的事

这些需求经常被提出，答案也已经确定；[原因和替代做法](docs/what-arke-wont-do.md)（英文）。

- **在 Arke 里运行的插件。** 其他程序通过[集成 API](docs/integration.md)（英文）与它配合。
- **默认把代码放进其他程序。** 替换它们的“打开”和“保存”对话框就得这么做，[目前的情况看这里](https://github.com/Koimsurai/Arke/discussions/1288)。
- **自己以管理员身份运行。** 只有需要权限的那项操作才会询问。
- **为单个程序做专门支持。**
- **换成 Windows 原生的右键菜单。** 其他程序的项目在 Arke 的菜单里也有，想全部放在第一层，打开 设置 › 右键菜单 ›“直接在菜单中显示‘更多选项’的项目”。
- **你没要求的网络连接**，或遥测。
- **网页浏览器**。
- **每个偏好都有设置**，或**任何让 Arke 变慢的东西**。
- **Pull request**，大约到 1.0 才会开放。

## 反馈

**设置 › 关于与更新 › 反馈问题** 会填好版本信息、主要设置和最近的日志，账户、计算机、服务器和文件名都会先去掉。另外也会附上 Arke 的安装方式（文件夹名称去掉）和内存用量、Windows 安全中心列出的杀毒软件及是否开启、杀毒的文件系统筛选器，以及每个磁盘的类型、文件系统、是否为 Dev Drive、BitLocker 是否锁定和剩余空间（卷标去掉）。发送前会先看到完整内容。如果 Arke 打不开，日志文件在 `%LOCALAPPDATA%\Arke\arke.log`（Linux 上是 `~/.local/state/arke/arke.log`）。想法和翻译用词的指正也欢迎提交 [issue](https://github.com/Koimsurai/Arke/issues)。

## 支持 Arke

Arke 免费、开源，没有付费版，所有功能每个人都能用。如果想表达感谢，可以通过[爱发电](https://afdian.com/a/koimsurai)（微信支付、支付宝）或 [Ko-fi](https://ko-fi.com/koimsurai) 支持。收到的钱只会花在开发用的 AI 工具和测试用的机器上。赞助不会解锁任何东西，不赞助也完全没关系。

## 从源代码编译

需要 Windows 10 或 11、MSVC 生成工具和 rustup。

```bash
cargo arke                     # run
cargo nextest run --workspace  # tests
```

开发约定和发版流程见 [CONTRIBUTING.md](CONTRIBUTING.md)，代码结构见 [docs/architecture.md](docs/architecture.md)（均为英文）。

## 代码签名政策（Code signing policy）

Arke 正在向 SignPath Foundation 申请代码签名，目前发布的版本还没有签名。

通过之后：Free code signing provided by [SignPath.io](https://about.signpath.io/), certificate by
[SignPath Foundation](https://signpath.org/)（由 SignPath.io 免费提供代码签名，证书由 SignPath Foundation 颁发）。

- 提交与审查：[Koimsurai](https://github.com/Koimsurai)
- 批准：[Koimsurai](https://github.com/Koimsurai)

只有本仓库的 GitHub Actions 发版流程从 tag 构建出的 exe 才会签名，每个版本签名前都由我亲自批准。

## 隐私

Arke 不会收集或发送任何关于你或你的文件的数据。它只会在这些时候联网：到 GitHub 检查新版本（可以关闭）、下载新版，以及连接到你自己打开的网络位置（[详细说明](docs/system-changes.md#network-access)，英文）。

## 致谢

Arke 基于 Zed 编辑器的界面框架 [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui)。搜索语法参考了 [Everything](https://www.voidtools.com/)，外观深受 [Files](https://files.community/) 影响，标签页侧边栏则致敬了 Arc 浏览器。感谢 [LINUX DO](https://linux.do) 社区。

Arke 是播客 [Windows Weekly 第 1013 期](https://twit.tv/shows/windows-weekly/episodes/1013)的推荐应用，登上了[阮一峰《科技爱好者周刊》第 420 期](https://www.ruanyifeng.com/blog/2026/11/weekly-issue-420.html)，[Thurrott](https://www.thurrott.com/windows/windows-11/344630/tip-get-this-free-rust-based-file-explorer-replacement)、[Neowin](https://www.neowin.net/news/all-new-windows-11-file-explorer-shows-insane-speed-feats-vs-official-microsoft-app/)、[Wccftech](https://wccftech.com/this-free-rust-based-windows-11-file-explorer-alternative-sends-20000-files-to-the-recycle-bin-in-just-0-2-seconds-over-200x-faster-than-microsofts-own/)、日本的[窗之杜](https://forest.watch.impress.co.jp/docs/review/2163895.html)、德国的 [WinFuture](https://winfuture.de/news,163197.html) 和法国的 [IT-Connect](https://www.it-connect.fr/arke-alternative-explorateur-fichiers-windows/) 也介绍过它。Arke 还收录在 [awesome-rust](https://github.com/rust-unofficial/awesome-rust)、[awesome-gpui](https://github.com/zed-industries/awesome-gpui) 和 [AlternativeTo](https://alternativeto.net/software/arke/about/)。

## 名字的由来

在希腊神话里，Arke（读作 AR-kee）是彩虹女神、众神信使 Iris 的双胞胎姐妹。我一开始想叫它 Iris：快、漂亮，总是把东西从一个地方带到另一个地方。但 Iris 大家都认识了。Arke 原本也有闪着虹光的翅膀，后来她站到了泰坦那一边，翅膀被宙斯收走。也有人说，她就是姐妹身旁那道比较淡的第二道彩虹，下次看到双彩虹，不妨找找她。这个名字也是在向 Arc 浏览器致敬。

## Star 趋势

<a href="https://www.star-history.com/#Koimsurai/Arke&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=Koimsurai/Arke&type=Date&theme=dark">
    <img src="https://api.star-history.com/svg?repos=Koimsurai/Arke&type=Date" alt="Arke 的 GitHub star 数变化">
  </picture>
</a>

## 许可证

[AGPL-3.0](LICENSE)。第三方声明见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)，依赖项的许可证文本见 [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md)。

你可以 fork 并修改 Arke。公开发布修改版时，请保留版权声明、注明是修改版，并换上自己的名称和标志：见 [NOTICE](NOTICE) 和 [TRADEMARK.md](TRADEMARK.md)。

Copyright © 2026 Koimsurai ([NOTICE](NOTICE))
