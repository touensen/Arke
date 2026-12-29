<p align="center"><img src="crates/app/assets/brand/arke.svg" width="96" alt="Arke 로고"></p>

<h1 align="center">Arke</h1>

<p align="center"><b>멈추지 않는 Windows용 파일 탐색기.</b><br>
GPU 렌더링, Rust로 작성, 작은 exe 하나.</p>

<p align="center"><a href="https://arke.page/ko"><b>arke.page</b></a> · <a href="https://arke.page/ko/docs">도움말</a></p>

<p align="center">
  <a href="https://github.com/Koimsurai/Arke/releases"><img src="https://img.shields.io/github/v/release/Koimsurai/Arke?label=version&color=c2410c" alt="최신 릴리스"></a>
  <a href="https://github.com/Koimsurai/Arke/stargazers"><img src="https://img.shields.io/github/stars/Koimsurai/Arke?style=flat&label=stars&color=c2410c" alt="GitHub 별"></a>
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011-c2410c" alt="Windows 10 및 11">
  <a href="#linux-미리-보기"><img src="https://img.shields.io/badge/Linux-beta-c2410c" alt="Linux(베타)"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-c2410c" alt="AGPL-3.0"></a>
</p>

<p align="center">
  <a href="https://trendshift.io/repositories/358399"><picture><source media="(prefers-color-scheme: dark)" srcset="https://trendshift.io/api/badge/trendshift/repositories/358399/daily?language=Rust&theme=dark"><img src="https://trendshift.io/api/badge/trendshift/repositories/358399/daily?language=Rust" width="250" height="55" alt="Trendshift: 오늘의 Rust 저장소 1위"></picture></a>
  <a href="https://upstar.dev/r/Koimsurai/Arke"><picture><source media="(prefers-color-scheme: dark)" srcset="https://upstar.dev/badge/Koimsurai/Arke/award/windows-dark.svg"><img src="https://upstar.dev/badge/Koimsurai/Arke/award/windows.svg" width="250" height="55" alt="Upstar, Windows: 주간 급상승 1위"></picture></a>
</p>

<p align="center"><a href="README.md">English</a> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.zh-TW.md">繁體中文</a> · <a href="README.ja.md">日本語</a> · <a href="README.de.md">Deutsch</a> · <a href="README.es.md">Español</a> · <a href="README.pt-BR.md">Português (Brasil)</a> · <a href="README.ru.md">Русский</a> · <a href="README.fr.md">Français</a> · <b>한국어</b></p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/assets/hero-dark.webp">
  <img src=".github/assets/hero.webp" alt="미리 보기 창과 바로 가기 메뉴가 열린 폴더를 표시하는 Arke">
</picture>

<div align="center">

### 다운로드

| | x64 | ARM64 |
| --- | --- | --- |
| **설치 프로그램** | [arke-setup.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-setup.exe) | [arke-arm64-setup.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-arm64-setup.exe) |
| **휴대용** | [arke.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke.exe) | [arke-arm64.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-arm64.exe) |

어느 것인지 모르겠다면, 대부분의 PC는 x64입니다. Windows 10 버전 1809, Windows Server 2019 이상이 필요합니다.

[모든 릴리스](https://github.com/Koimsurai/Arke/releases) · [Scoop](#설치) · [Linux 미리 보기](#linux-미리-보기)

</div>

> [!IMPORTANT]
> Arke는 [GitHub Releases](https://github.com/Koimsurai/Arke/releases)와 [Scoop bucket](https://github.com/Koimsurai/scoop-bucket), 미러인 [SourceForge](https://sourceforge.net/projects/arke/)에서만 배포됩니다. [arke.page](https://arke.page/ko)는 공식 웹사이트이며, 그곳의 다운로드 단추도 같은 GitHub 릴리스로 연결됩니다. 다른 사이트는 제가 운영하지 않으며, 그곳의 파일은 공식 릴리스와 일치하지 않습니다. `arke-explorer.com`과 `github.com/arke-file-explorer`는 [악성 코드를 배포합니다](https://github.com/Koimsurai/Arke/issues/1034). 모든 릴리스에는 확인용 SHA-256 체크섬이 있고, 공식 Arke는 처음 실행할 때 관리자 권한을 요구하지 않습니다.

<table align="center">
  <tr>
    <td align="center" width="25%"><h3>22초</h3>작은 파일 20,000개 복사<br><sub>파일 탐색기: 3분 30초</sub></td>
    <td align="center" width="25%"><h3>0.2초</h3>파일 20,000개가 든 폴더를 휴지통으로<br><sub>파일 탐색기: 22초</sub></td>
    <td align="center" width="25%"><h3>3초</h3>C: 어디에 있든 파일 하나 찾기<br><sub>파일 탐색기: 90초 후에도 결과 없음</sub></td>
    <td align="center" width="25%"><h3>0</h3>원격 분석, 계정, 광고<br>없음<br><sub>무료 오픈 소스</sub></td>
  </tr>
</table>

## Arke를 선택하는 이유

- **항상 빠르게 반응합니다.** 목록 표시, 정렬, 미리 보기 그림, 검색, 파일 작업이 모두 UI 스레드
  밖에서 실행됩니다. 응답 없는 네트워크 공유나 파일이 100,000개인 폴더가 있어도 스크롤, 입력,
  탭 전환이 멈추지 않습니다.
- **파일 작업도 빠릅니다.** 복사는 여러 파일을 동시에 처리하고, 폴더 전체를 파일이 몇 개든 한 번에
  휴지통으로 보냅니다.
- **무엇이든 즉시 찾습니다.** Arke는 로컬 드라이브의 파일 이름 인덱스를 유지하며, 열자마자
  최신 상태입니다.
- **여러 폴더를 동시에 다루는 작업에 맞게 만들었습니다.** 탭은 세로 사이드바에 있고,
  작업 영역은 클릭 한 번으로 바꾸며, 폴더 두 개를 나란히 볼 수 있습니다.
- **시스템에 안전합니다.** 요청하지 않는 한 Windows에서 아무것도 바뀌지 않습니다
  ([바뀔 수 있는 것과 되돌리는 방법](docs/system-changes.md), 영어). 다른 프로그램의 셸 확장은
  별도의 프로세스에서 실행되므로 결함이 있는 확장이 Arke를 중단시킬 수 없습니다.

Arke가 도움이 되었다면 GitHub에서 ⭐를 눌러 다른 사람들이 찾을 수 있게 도와주세요.

## 기능

<table>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/layout-editor-dark.webp"><img src=".github/assets/layout-editor.webp" alt="도구 모음의 삭제 단추를 레이아웃 편집기의 휴지통으로 끌어 놓는 모습"></picture><br><b>레이아웃 편집기</b><br>도구 모음의 단추와 사이드바의 섹션을 창에서 바로 끌어 옮기고, 쓰지 않는 것은 숨길 수 있습니다.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/photos-dark.webp"><img src=".github/assets/photos.webp" alt="사진 보기를 스크롤하는 모습. 옆에 월과 연도가 표시됨"></picture><br><b>사진 보기</b><br>사진을 각자의 비율대로, 잘라 내지 않고 표시하며, 옆에 월과 연도가 나타납니다.</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/split-view-dark.webp"><img src=".github/assets/split-view.webp" alt="나란히 놓인 두 폴더. 왼쪽은 자세히 보기, 오른쪽은 아이콘 보기"></picture><br><b>분할 보기</b><br>폴더 두 개를 나란히 놓고 동기화하여 탐색하거나 비교합니다. 탭을 위쪽에 두면 양쪽에 각각의 탭이 있습니다.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/quick-look-dark.webp"><img src=".github/assets/quick-look.webp" alt="Markdown 파일을 표시하는 빠른 미리 보기"></picture><br><b>빠른 미리 보기</b><br>Space 키로 이미지, 카메라 RAW 파일, PDF, Office, Markdown, 코드, 압축 파일, 동영상, 오디오를 미리 봅니다.</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/tags-dark.webp"><img src=".github/assets/tags.webp" alt="태그에 포인터를 올리면 그 태그가 붙은 파일이 두드러지는 모습"></picture><br><b>태그</b><br>파일이나 폴더에 끌어다 놓거나 메뉴에서 몇 개든 붙일 수 있습니다. 태그에 포인터를 올리면 어떤 항목에 붙어 있는지 보이고, 태그로 검색할 수도 있습니다.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/search-dark.webp"><img src=".github/assets/search.webp" alt="이름을 입력하는 동안 컴퓨터 전체의 결과가 표시되는 모습"></picture><br><b>검색</b><br>입력하는 대로 폴더 또는 컴퓨터 전체를 검색하며, 종류, 크기, 날짜 필터와 파일 내용 검색을 지원합니다(<a href="docs/search.md">검색 구문</a>, 영어).</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/shelf-dark.webp"><img src=".github/assets/shelf.webp" alt="임시 보관함의 파일 두 개를 열려 있는 폴더로 복사하는 모습"></picture><br><b>임시 보관함</b><br>여러 폴더의 파일을 모아 두었다가 목적지에 한꺼번에 놓으세요.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/workspaces-dark.webp"><img src=".github/assets/workspaces.webp" alt="사이드바 아래쪽에서 작업 영역을 전환하는 모습"></picture><br><b>작업 영역</b><br>탭 묶음을 아이콘 하나로 저장합니다. 클릭하면 다른 묶음으로 바뀝니다.</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/context-menu-dark.webp"><img src=".github/assets/context-menu.webp" alt="Arke의 바로 가기 메뉴"></picture><br><b>빠른 바로 가기 메뉴</b><br>항목 순서를 직접 정하고, 내 프로그램과 스크립트도 넣을 수 있습니다. Windows의 전체 메뉴도 한 번의 클릭으로 열 수 있습니다.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/themes-dark.webp"><img src=".github/assets/themes.webp" alt="밝은 테마와 어두운 테마, 강조 색 설정"></picture><br><b>원하는 색</b><br>밝은 테마, 어두운 테마, 어두운 회색 테마, 순수 검정 테마, 강조 색, 배경 색조 또는 이미지.</td>
  </tr>
</table>

- **사이드바**: 그룹으로 나누는 즐겨찾기. 탭은 여기나 창 위쪽에 둘 수 있습니다.
- **보기**: 자세히, 목록, 아이콘, 열, 사진. 폴더마다 보기, 정렬, 그룹, 열을 기억합니다.
- **파일**: 하나씩 일시 중지할 수 있는 작업, 실행 취소와 다시 실행, 일괄 이름 바꾸기.
- **위치**: 오프라인일 때 즉시 실패하고 작은 파일 여러 개를 동시에 전송하는 네트워크 공유, OneDrive
  상태, 휴대폰, SFTP, WebDAV 및 FTP(실험적), zip, 7z, tar, RAR 압축 파일.
- **Windows**: 원하면 파일 탐색기 대신 폴더를 열고, 스크립트와 런처가 Arke와 연동할 수 있습니다
  ([연동](docs/integration.md), 영어).
- **키보드와 화면 읽기 프로그램**: 모든 기능을 키보드로 사용할 수 있고, 모든 바로 가기 키를
  변경할 수 있으며([키보드 가이드](docs/keyboard.md), 영어), 화면 읽기 프로그램도 지원합니다
  (NVDA로 확인).

[모든 기능](docs/features.md)(영어) · [변경 내역](CHANGELOG.md)

## 성능

<p align="center"><img src=".github/assets/responsive.gif" alt="파일 100,000개가 있는 폴더에서의 Arke: 목록을 불러오는 동안 스크롤하고, 정렬을 뒤집고, 검색을 연 뒤, 탐색을 계속하면서 오프라인 서버를 알리는 모습(실시간)"></p>

같은 PC, 같은 파일로 나란히 비교했으며, 모두 키를 누른 순간부터 쟀습니다(타이머는 실제 초).

<p align="center"><img src=".github/assets/copy-compare.gif" alt="파일 20,011개(154 MB)가 든 폴더를 다른 폴더로 복사하기: Arke는 22.2초, 파일 탐색기는 208.1초(8배속. 타이머는 실제 초)"><br><sub>파일 20,011개(154 MB)를 다른 폴더로 복사 · 8배속</sub></p>

<p align="center"><img src=".github/assets/delete-compare.gif" alt="파일 20,011개가 든 폴더를 휴지통으로 보내기: Arke는 0.2초, 파일 탐색기는 22.0초(2배속. 타이머는 실제 초)"><br><sub>그 폴더를 휴지통으로 보내기 · 2배속</sub></p>

<p align="center"><img src=".github/assets/search-compare.gif" alt="Windows Search가 인덱싱하는 폴더 밖에 있는 mintty.exe를 C: 전체에서 검색하기: Arke는 3.4초 만에 찾았고, 파일 탐색기는 90초 후에도 결과가 없음(6배속. 타이머는 실제 초)"><br><sub>C:의 어딘가에 있는 파일 하나 찾기 · 6배속</sub></p>

| | Arke 0.14 | 비교 대상 |
| --- | --- | --- |
| 파일 20,011개(154 MB)를 다른 폴더로 복사 | 22.2초 | 파일 탐색기: 208.1초 |
| 파일 20,011개가 든 폴더를 휴지통으로 보내기 | 0.2초 | 파일 탐색기: 22.0초 |
| 파일 20,011개가 든 폴더를 완전히 삭제(Shift+Delete) | 9.1초 | 파일 탐색기: 35.3초 |
| 파일 20,000개를 같은 드라이브의 다른 폴더로 이동 | 33.6초 | 파일 탐색기: 82.1초 |
| ZIP에서 파일 10,019개 압축 풀기 | 7.7초 | 파일 탐색기: 120.2초 |
| 작은 파일 2,050개를 네트워크 공유로 복사‡ | 21.8초 | 파일 탐색기: 85.5초 |
| 1 GB 텍스트 로그를 네트워크 공유로 복사‡ | 15.8초 | 파일 탐색기: 46.0초 |
| C:의 어딘가에 있는 파일 하나 찾기\* | 3.4초 | 파일 탐색기: 90초 후에도 결과 없음 |
| 파일 1,000,000개가 있는 폴더 열기† | 2.5초, 319 MB | File Pilot 0.8.5: 3.1초, 667 MB · 파일 탐색기: 5.7초 |
| ReFS 드라이브(항목 130만 개) 인덱스를 처음부터 생성 | 10.2초 | Everything 1.4.1: 118초 |

모두 회사에서 관리하는 백신이 설치된 PC 한 대에서 쟀으며, 이 백신은 모든 프로그램을 느리게 만듭니다.
Microsoft Defender만 있으면 차이가 더 작습니다: [다른 PC의 결과](docs/benchmarks.md#with-microsoft-defender-alone)(영어).<br>
\* Windows Search가 인덱싱하는 폴더 밖의 경우입니다. 인덱싱 대상 안에서는 파일 탐색기가 훨씬
빠릅니다.<br>
† Arke 창은 백신이 검사하는 동안 실행할 때마다 나타나기까지 2~4초가 걸렸습니다. 창이 나타난
시점부터 전체 목록이 표시될 때까지는 Arke 0.3초, File Pilot 2.7초, 파일 탐색기 5.3초였습니다.<br>
‡ Wi-Fi로 연결된 노트북의 Windows 공유(약 20 MB/s)입니다. Arke는 여러 파일을 동시에 복사하고 SMB
압축을 요청하므로 텍스트에서 효과가 가장 크고, 이미 압축된 파일은 이득이 적습니다.<br>
[측정 방법](docs/benchmarks.md)(영어)

## 설치

두 다운로드는 같은 Arke이며 기능과 업데이트도 같습니다.

- **설치 프로그램**: 시작 메뉴와 설정 › 앱에 Arke를 추가합니다. 관리자 승인 없이 내 계정용으로,
  또는 모든 사용자용으로 설치할 수 있습니다.
- **휴대용**: 어느 폴더에서나 실행할 수 있는 단일 exe입니다. 설정 › 정보 및 업데이트 ›
  **이 PC에서 Arke 제거**로 제거할 수 있습니다.

[Scoop](https://scoop.sh)을 사용하면 이후 업데이트도 Scoop이 관리합니다.

```bash
scoop bucket add arke https://github.com/Koimsurai/scoop-bucket
scoop install arke/arke
```

Arke는 약 1시간마다 GitHub에서 새 버전을 확인하며, 자체 키로 서명된 파일만 설치합니다. exe에는
Windows용 코드 서명이 없으므로 처음 실행할 때 SmartScreen이 확인을 요청할 수 있습니다
([단계별 안내](https://arke.page/ko/docs)).

### Linux 미리 보기

Arke는 Linux에서도 실행됩니다. 지금은 릴리스 후보(RC)와 함께 나오는 미리 보기 버전이며 X11과 Wayland,
x86_64와 ARM64를 지원합니다. 다음 명령은 root 없이 홈 폴더에 설치합니다.

```bash
curl -fsSL https://github.com/Koimsurai/Arke/releases/latest/download/install.sh | sh
```

[패키지, 지원 배포판, 현재 사용할 수 있는 기능](https://github.com/Koimsurai/Arke/issues/65)(영어)

## FAQ

<details>
<summary><b>집이나 직장에서 그냥 사용하기만 해도 AGPL이 영향을 주나요?</b></summary>

아니요. 라이선스가 의무를 부과하는 것은 수정한 Arke를 배포하는 경우(또는 네트워크를 통해
제공하는 경우)뿐입니다. 회사 안에서를 포함하여 사용하기만 한다면 의무는 없습니다.

</details>

<details>
<summary><b>시스템에서 무엇이 바뀌며, 어떻게 제거하나요?</b></summary>

요청하지 않는 한 아무것도 바뀌지 않습니다. 설치 프로그램, 선택 사항인 검색 서비스, 선택 사항인
'Arke에서 폴더 열기' 설정은 레지스트리에 쓰며, 각각 제거하거나 끄면 원래대로 돌아갑니다.
[What Arke changes on your system](docs/system-changes.md)(영어)에 모든 키와 파일이 나열되어
있습니다. 설정 › 정보 및 업데이트 › **이 PC에서 Arke 제거**를 쓰면 모두 제거됩니다.

</details>

<details>
<summary><b>SmartScreen이나 바이러스 백신이 경고하는 이유는 무엇인가요?</b></summary>

exe에 코드 서명이 없으며, 서명 없는 새 exe는 SmartScreen에서 평판이 없기 때문입니다. 각 릴리스에는
SHA-256 체크섬과 VirusTotal 검사 결과가 함께 제공되고,
`gh attestation verify arke-<version>.exe -R Koimsurai/Arke`로 exe가 이 저장소의 릴리스 워크플로로
빌드되었는지 확인할 수 있으며, 소스에서 직접 빌드할 수도 있습니다.

일부 바이러스 백신 소프트웨어는 허용할 때까지 새 버전마다 차단합니다. 업데이트 후 새 버전이
차단되면 Arke는 원래 버전으로 되돌리고 그 사실을 알려 줍니다. `arke.exe`를 허용한 다음 다시
업데이트하세요.

</details>

<details>
<summary><b>Linux 버전이나 macOS 버전도 나오나요?</b></summary>

Linux는 [미리 보기](#linux-미리-보기) 버전이 있습니다. macOS는 그다음입니다. 첫 조사에서 Mac에서도 실행할 수
있음을 확인했지만 아직 일정은 없습니다([현재 상황](https://github.com/Koimsurai/Arke/discussions/1314)).

</details>

## Arke가 하지 않는 것

자주 들어오는 요청이지만 답이 정해져 있는 것들입니다. [이유와 대신 쓸 수 있는
것](docs/what-arke-wont-do.md)(영어).

- **Arke 안에서 실행되는 플러그인.** 다른 프로그램은 [연동 API](docs/integration.md)를 통해
  Arke와 함께 작동합니다.
- **기본적으로 다른 프로그램에 코드를 넣는 것.** 열기 및 저장 대화 상자를 대체하려면 그래야 합니다
  ([현재 상황](https://github.com/Koimsurai/Arke/discussions/1288)).
- **스스로 관리자 권한으로 실행하는 것.** 필요한 작업에서만 권한을 요청합니다.
- **특정 프로그램만을 위한 특별 대응.**
- **Windows 자체의 바로 가기 메뉴로 바꾸는 것.** 다른 프로그램의 항목은 Arke 메뉴에도 있으며,
  원하면 모두 첫 단계에 표시할 수 있습니다.
- **요청하지 않은 네트워크 연결**, 그리고 원격 분석.
- Arke 안의 **웹 브라우저**.
- **취향마다의 설정**, 그리고 **Arke를 느리게 하는 모든 것**.
- **끌어오기 요청(pull request)**, 1.0 즈음까지.

## 피드백

**설정 › 정보 및 업데이트 › 문제 보고**는 사용 중인 버전, 주요 설정, 최신 로그 줄을 채운 issue를
만들며, 계정, 컴퓨터, 서버, 파일 이름은 제거됩니다. Arke 설치 방식(폴더 이름은 가림)과 메모리
사용량, Windows 보안에 표시되는 바이러스 백신 제품과 켜짐 여부, 바이러스 백신 파일 시스템 필터,
드라이브마다 종류, 파일 시스템, Dev Drive 여부, BitLocker 잠금, 남은 공간(레이블은 가림)도
포함됩니다. 보내기 전에 정확한 내용을 볼 수 있습니다. Arke가 시작되지 않으면 로그는
`%LOCALAPPDATA%\Arke\arke.log`(Linux에서는 `~/.local/state/arke/arke.log`)에 있습니다. 아이디어와 표현 수정도
[issue](https://github.com/Koimsurai/Arke/issues)로 환영합니다.

## Arke 후원하기

Arke는 무료 오픈 소스이고 유료 버전이 없으며, 모든 기능을 누구나 쓸 수 있습니다. 감사의 마음을 전하고 싶다면
[Ko-fi](https://ko-fi.com/koimsurai)나 [爱发电(Afdian)](https://afdian.com/a/koimsurai)(WeChat Pay, Alipay)에서
후원할 수 있습니다. 받은 돈은 개발에 쓰는
AI 도구와 테스트용 컴퓨터에만 씁니다. 후원해도 추가되는 기능은 없고, 후원하지 않아도 전혀 괜찮습니다.

## 소스에서 빌드

Windows 10 또는 11, MSVC 빌드 도구, rustup이 필요합니다.

```bash
cargo arke                     # run
cargo nextest run --workspace  # tests
```

규칙과 릴리스 절차는 [CONTRIBUTING.md](CONTRIBUTING.md)(영어)에, 코드 구성은
[docs/architecture.md](docs/architecture.md)(영어)에 있습니다.

## 코드 서명 정책 (Code signing policy)

Arke는 SignPath Foundation에 코드 서명을 신청 중입니다. 릴리스에는 아직 서명이 없습니다.

승인된 후: Free code signing provided by [SignPath.io](https://about.signpath.io/), certificate by
[SignPath Foundation](https://signpath.org/) (SignPath.io가 무료 코드 서명을 제공하고, 인증서는 SignPath Foundation이 발급합니다).

- 커밋 및 리뷰: [Koimsurai](https://github.com/Koimsurai)
- 승인: [Koimsurai](https://github.com/Koimsurai)

이 저장소의 GitHub Actions 릴리스 워크플로가 태그된 커밋에서 빌드한 exe만 서명할 예정이며, 모든 릴리스는
서명 전에 제가 직접 승인합니다.

## 개인정보 보호

Arke는 사용자나 사용자의 파일에 관한 어떤 데이터도 수집하거나 전송하지 않습니다. 온라인에 연결하는
것은 GitHub에서 새 버전을 확인할 때(끌 수 있음), 새 버전을 다운로드할 때, 그리고 사용자가 직접 여는
네트워크 위치에 연결할 때뿐입니다([자세한 내용](docs/system-changes.md#network-access), 영어).

## 감사의 말

Arke는 Zed 편집기의 UI 프레임워크인 [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui)
위에 만들어졌습니다. 검색 구문은 [Everything](https://www.voidtools.com/)을 따랐고, 모양은
[Files](https://files.community/) 앱에서 많이 배웠으며, 탭 사이드바는 Arc 브라우저에 대한
오마주입니다. [LINUX DO](https://linux.do) 커뮤니티에 감사드립니다.

Arke는 [Windows Weekly 1013](https://twit.tv/shows/windows-weekly/episodes/1013)의 추천 앱으로 선정되었고,
[Thurrott](https://www.thurrott.com/windows/windows-11/344630/tip-get-this-free-rust-based-file-explorer-replacement)(영어),
[Neowin](https://www.neowin.net/news/all-new-windows-11-file-explorer-shows-insane-speed-feats-vs-official-microsoft-app/)(영어),
[Wccftech](https://wccftech.com/this-free-rust-based-windows-11-file-explorer-alternative-sends-20000-files-to-the-recycle-bin-in-just-0-2-seconds-over-200x-faster-than-microsofts-own/)(영어),
[窓の杜](https://forest.watch.impress.co.jp/docs/review/2163895.html)(일본어),
[WinFuture](https://winfuture.de/news,163197.html)(독일어),
[IT-Connect](https://www.it-connect.fr/arke-alternative-explorateur-fichiers-windows/)(프랑스어),
[阮一峰의 기술 주간지 #420](https://www.ruanyifeng.com/blog/2026/11/weekly-issue-420.html)(중국어)에
소개되었습니다. [awesome-rust](https://github.com/rust-unofficial/awesome-rust),
[awesome-gpui](https://github.com/zed-industries/awesome-gpui), 그리고
[AlternativeTo](https://alternativeto.net/software/arke/about/)에 등록되어 있습니다.

## 이름의 유래

아르케(Arke)는 그리스 신화에서 무지개의 여신이자 신들의 전령인 이리스의 쌍둥이 자매입니다. 처음에는
Iris라고 부르려고 했습니다. 빠르고 아름다우며, 늘 무언가를 이곳에서 저곳으로 나르니까요. 하지만
이리스는 이미 모두가 압니다. 아르케에게도 무지갯빛 날개가 있었지만, 티탄의 편에 서면서 제우스에게
빼앗겼습니다. 이리스의 무지개 옆에 희미하게 보이는 두 번째 무지개가 아르케라는 이야기도 있으니,
다음에 쌍무지개를 보면 찾아보세요. 이 이름은 Arc 브라우저에 대한 오마주이기도 합니다.

## 스타 수 변화

<a href="https://www.star-history.com/#Koimsurai/Arke&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=Koimsurai/Arke&type=Date&theme=dark">
    <img src="https://api.star-history.com/svg?repos=Koimsurai/Arke&type=Date" alt="Arke의 GitHub 스타 수 변화">
  </picture>
</a>

## 라이선스

[AGPL-3.0](LICENSE). 서드파티 고지는 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)에, 의존성의
라이선스 전문은 [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md)에 있습니다.

Arke를 포크해서 수정할 수 있습니다. 수정한 버전을 공개할 때는 저작권 표시를 유지하고, 수정한 버전임을
밝히고, 고유한 이름과 로고를 사용하세요. [NOTICE](NOTICE)와 [TRADEMARK.md](TRADEMARK.md)를 참고하세요.

Copyright © 2026 Koimsurai ([NOTICE](NOTICE))
