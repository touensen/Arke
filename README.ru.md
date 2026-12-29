<p align="center"><img src="crates/app/assets/brand/arke.svg" width="96" alt="Логотип Arke"></p>

<h1 align="center">Arke</h1>

<p align="center"><b>Проводник для Windows, который никогда не зависает.</b><br>
Отрисовка на GPU, написан на Rust, один небольшой exe.</p>

<p align="center"><a href="https://arke.page/ru"><b>arke.page</b></a> · <a href="https://arke.page/ru/docs">Справка</a></p>

<p align="center">
  <a href="https://github.com/Koimsurai/Arke/releases"><img src="https://img.shields.io/github/v/release/Koimsurai/Arke?label=version&color=c2410c" alt="Последний выпуск"></a>
  <a href="https://github.com/Koimsurai/Arke/stargazers"><img src="https://img.shields.io/github/stars/Koimsurai/Arke?style=flat&label=stars&color=c2410c" alt="Звезды на GitHub"></a>
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011-c2410c" alt="Windows 10 и 11">
  <a href="#предварительная-версия-для-linux"><img src="https://img.shields.io/badge/Linux-beta-c2410c" alt="Linux (бета)"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-c2410c" alt="AGPL-3.0"></a>
</p>

<p align="center">
  <a href="https://trendshift.io/repositories/358399"><picture><source media="(prefers-color-scheme: dark)" srcset="https://trendshift.io/api/badge/trendshift/repositories/358399/daily?language=Rust&theme=dark"><img src="https://trendshift.io/api/badge/trendshift/repositories/358399/daily?language=Rust" width="250" height="55" alt="Trendshift: репозиторий дня № 1 на Rust"></picture></a>
  <a href="https://upstar.dev/r/Koimsurai/Arke"><picture><source media="(prefers-color-scheme: dark)" srcset="https://upstar.dev/badge/Koimsurai/Arke/award/windows-dark.svg"><img src="https://upstar.dev/badge/Koimsurai/Arke/award/windows.svg" width="250" height="55" alt="Upstar, Windows: № 1 по росту за неделю"></picture></a>
</p>

<p align="center"><a href="README.md">English</a> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.zh-TW.md">繁體中文</a> · <a href="README.ja.md">日本語</a> · <a href="README.de.md">Deutsch</a> · <a href="README.es.md">Español</a> · <a href="README.pt-BR.md">Português (Brasil)</a> · <b>Русский</b> · <a href="README.fr.md">Français</a> · <a href="README.ko.md">한국어</a></p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/assets/hero-dark.webp">
  <img src=".github/assets/hero.webp" alt="Arke показывает папку с областью просмотра и контекстным меню">
</picture>

<div align="center">

### Скачать

| | x64 | ARM64 |
| --- | --- | --- |
| **Установщик** | [arke-setup.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-setup.exe) | [arke-arm64-setup.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-arm64-setup.exe) |
| **Портативная версия** | [arke.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke.exe) | [arke-arm64.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-arm64.exe) |

Не знаете, что выбрать? Большинство ПК — x64. Требуется Windows 10 версии 1809, Windows Server 2019 или новее.

[Все релизы](https://github.com/Koimsurai/Arke/releases) · [Scoop](#установка) · [Предварительная версия для Linux](#предварительная-версия-для-linux)

</div>

> [!IMPORTANT]
> Arke публикуется только здесь, в [GitHub Releases](https://github.com/Koimsurai/Arke/releases), и в [Scoop bucket](https://github.com/Koimsurai/scoop-bucket), а зеркало находится на [SourceForge](https://sourceforge.net/projects/arke/). [arke.page](https://arke.page/ru) — официальный сайт, и его кнопки загрузки ведут на те же релизы на GitHub. Другие сайты не мои, и их файлы не совпадают с официальными релизами; `arke-explorer.com` и `github.com/arke-file-explorer` [распространяют вредоносное ПО](https://github.com/Koimsurai/Arke/issues/1034). К каждому релизу приложены контрольные суммы SHA-256 для проверки, а при первом запуске Arke никогда не запрашивает права администратора.

<table align="center">
  <tr>
    <td align="center" width="25%"><h3>22 с</h3>чтобы скопировать 20 000 мелких файлов<br><sub>Проводник: 3½ мин</sub></td>
    <td align="center" width="25%"><h3>0,2 с</h3>папка с 20 000 файлов в Корзину<br><sub>Проводник: 22 с</sub></td>
    <td align="center" width="25%"><h3>3 с</h3>чтобы найти файл где угодно на C:<br><sub>Проводник: ничего через 90 с</sub></td>
    <td align="center" width="25%"><h3>0</h3>телеметрии, учетных записей<br>и рекламы<br><sub>бесплатно, с открытым кодом</sub></td>
  </tr>
</table>

## Почему Arke

- **Он остается отзывчивым.** Построение списка, сортировка, эскизы, поиск и файловые операции
  выполняются вне потока интерфейса. Недоступная сетевая папка или папка со 100 000 файлов не
  мешает прокручивать, печатать и переключать вкладки.
- **С файлами он тоже быстр.** Копирование идет сразу по нескольким файлам, а целая папка уходит в
  Корзину за один шаг, сколько бы файлов в ней ни было.
- **Он мгновенно находит что угодно.** Arke ведет индекс имен файлов на ваших локальных дисках,
  актуальный уже в момент открытия.
- **Он создан для работы со многими папками одновременно.** Вкладки на вертикальной боковой панели,
  рабочие области, которые открываются одним щелчком, и две папки рядом.
- **Он бережно относится к вашей системе.** В Windows ничего не меняется, пока вы сами не попросите
  ([что может измениться и как это отменить](docs/system-changes.md), на английском). Расширения
  оболочки других программ работают в отдельном процессе, поэтому ошибка в одном из них не обрушит
  Arke.

Если Arke вам полезен, звезда ⭐ на GitHub поможет другим найти его.

## Возможности

<table>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/layout-editor-dark.webp"><img src=".github/assets/layout-editor.webp" alt="Кнопка «Удалить» перетаскивается с панели инструментов в корзину редактора макета"></picture><br><b>Редактор макета</b><br>Перетаскивайте кнопки панели инструментов и разделы боковой панели прямо в окне, а то, чем не пользуетесь, скрывайте.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/photos-dark.webp"><img src=".github/assets/photos.webp" alt="Прокрутка вида «Фото», рядом месяцы и годы"></picture><br><b>Вид «Фото»</b><br>Изображения в их собственных пропорциях, без обрезки, рядом месяцы и годы.</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/split-view-dark.webp"><img src=".github/assets/split-view.webp" alt="Две папки рядом: слева таблица, справа значки"></picture><br><b>Две панели</b><br>Две папки рядом: их можно просматривать синхронно или сравнивать. Когда вкладки сверху, у каждой стороны они свои.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/quick-look-dark.webp"><img src=".github/assets/quick-look.webp" alt="Быстрый просмотр показывает файл Markdown"></picture><br><b>Быстрый просмотр</b><br>Пробел показывает изображения, файлы RAW с камер, PDF, Office, Markdown, код, архивы, видео и аудио.</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/tags-dark.webp"><img src=".github/assets/tags.webp" alt="Указатель наведен на тег, и отмеченные им файлы выделяются"></picture><br><b>Теги</b><br>Сколько угодно на файле или папке, перетаскиванием или из меню. Наведите указатель на тег, чтобы увидеть, что им отмечено, или ищите по нему.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/search-dark.webp"><img src=".github/assets/search.webp" alt="Результаты со всего компьютера во время ввода имени"></picture><br><b>Поиск</b><br>Прямо по мере ввода, в папке или на всем компьютере, с фильтрами по типу, размеру и дате и поиском внутри файлов (<a href="docs/search.md">синтаксис поиска</a>, на английском).</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/shelf-dark.webp"><img src=".github/assets/shelf.webp" alt="Два файла с полки копируются в открытую папку"></picture><br><b>Полка</b><br>Соберите файлы из разных папок и положите их все сразу в нужное место.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/workspaces-dark.webp"><img src=".github/assets/workspaces.webp" alt="Переключение рабочих областей внизу боковой панели"></picture><br><b>Рабочие области</b><br>Набор вкладок под одним значком. Щелчок переключает на другой набор.</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/context-menu-dark.webp"><img src=".github/assets/context-menu.webp" alt="Контекстное меню Arke"></picture><br><b>Быстрое контекстное меню</b><br>Порядок пунктов задаете вы, и туда можно добавить свои программы и скрипты. Полное меню Windows — в один щелчок.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/themes-dark.webp"><img src=".github/assets/themes.webp" alt="Параметры темы и цвета выделения, светлая и темная"></picture><br><b>Ваши цвета</b><br>Светлая, темная, темно-серая и черная темы, цвета выделения, а также оттенок или изображение фона.</td>
  </tr>
</table>

- **Боковая панель**: избранное по группам и ваши вкладки, здесь или сверху окна.
- **Представления**: таблица, список, значки, столбцы и фотографии. Каждая папка помнит свое
  представление, сортировку, группировку и столбцы.
- **Файлы**: операции, которые можно приостанавливать по одной, отмена и повтор действий и
  пакетное переименование.
- **Расположения**: сетевые папки, которые быстро выдают ошибку, если сервер не в сети, и принимают
  много мелких файлов одновременно, состояние OneDrive, телефоны, SFTP, WebDAV и FTP (экспериментально), а также архивы zip, 7z, tar и RAR.
- **Windows**: по желанию открывает папки вместо Проводника, а сценарии и лаунчеры могут
  взаимодействовать с ним ([интеграция](docs/integration.md), на английском).
- **Клавиатура и средства чтения с экрана**: все доступно с клавиатуры, любое сочетание клавиш можно
  изменить ([руководство по клавиатуре](docs/keyboard.md), на английском), а со средствами чтения с
  экрана Arke работает (проверено с NVDA).

[Все возможности](docs/features.md) (на английском) · [Журнал изменений](CHANGELOG.md)

## Производительность

<p align="center"><img src=".github/assets/responsive.gif" alt="Arke в папке со 100 000 файлов: прокручивает, меняет порядок сортировки на обратный и открывает поиск, пока папка еще строит список, а затем сообщает, что сервер не в сети, пока просмотр продолжается (в реальном времени)"></p>

Рядом друг с другом, на одном и том же ПК и с одними и теми же файлами, время отсчитывается от
нажатия клавиши (таймеры показывают реальные секунды):

<p align="center"><img src=".github/assets/copy-compare.gif" alt="Копирование папки с 20 011 файлов (154 МБ) в другую папку: Arke за 22,2 с, Проводник за 208,1 с (скорость 8×; таймеры показывают реальные секунды)"><br><sub>Копирование 20 011 файлов (154 МБ) в другую папку · скорость 8×</sub></p>

<p align="center"><img src=".github/assets/delete-compare.gif" alt="Отправка папки с 20 011 файлов в Корзину: Arke за 0,2 с, Проводник за 22,0 с (скорость 2×; таймеры показывают реальные секунды)"><br><sub>Отправка этой папки в Корзину · скорость 2×</sub></p>

<p align="center"><img src=".github/assets/search-compare.gif" alt="Поиск mintty.exe по всему диску C: вне папок, которые индексирует поиск Windows: Arke находит его за 3,4 с, у Проводника нет результата через 90 с (скорость 6×; таймеры показывают реальные секунды)"><br><sub>Поиск одного файла где угодно на C: · скорость 6×</sub></p>

| | Arke 0.14 | Для сравнения |
| --- | --- | --- |
| Скопировать 20 011 файлов (154 МБ) в другую папку | 22,2 с | Проводник: 208,1 с |
| Отправить папку с 20 011 файлов в Корзину | 0,2 с | Проводник: 22,0 с |
| Удалить папку с 20 011 файлов навсегда (Shift+Delete) | 9,1 с | Проводник: 35,3 с |
| Переместить 20 000 файлов в другую папку на том же диске | 33,6 с | Проводник: 82,1 с |
| Распаковать 10 019 файлов из ZIP | 7,7 с | Проводник: 120,2 с |
| Скопировать 2050 мелких файлов в сетевую папку‡ | 21,8 с | Проводник: 85,5 с |
| Скопировать текстовый лог в 1 ГБ в сетевую папку‡ | 15,8 с | Проводник: 46,0 с |
| Найти один файл где угодно на C:\* | 3,4 с | Проводник: нет результата через 90 с |
| Открыть папку с 1 000 000 файлов† | 2,5 с, 319 МБ | File Pilot 0.8.5: 3,1 с, 667 МБ · Проводник: 5,7 с |
| Проиндексировать диск ReFS (1,3 миллиона элементов) с нуля | 10,2 с | Everything 1.4.1: 118 с |

Всё на одном ПК с корпоративным антивирусом, который замедляет любые программы. Только с Microsoft
Defender разница меньше: [результаты с другого ПК](docs/benchmarks.md#with-microsoft-defender-alone) (на английском).<br>
\* Вне папок, которые индексирует поиск Windows; внутри них Проводник находит файлы намного быстрее.<br>
† Окно Arke появлялось от 2 до 4 с при каждом запуске, пока его проверял антивирус. От появления
окна до полного списка: Arke 0,3 с, File Pilot 2,7 с, Проводник 5,3 с.<br>
‡ Общая папка Windows, ноутбук по Wi-Fi (около 20 МБ/с). Arke копирует несколько файлов одновременно
и запрашивает сжатие SMB, которое лучше всего помогает с текстом; уже сжатые файлы выигрывают меньше.<br>
[Как это измерялось](docs/benchmarks.md) (на английском)

## Установка

Обе загрузки — один и тот же Arke, с теми же возможностями и обновлениями:

- **Установщик**: добавляет Arke в меню «Пуск» и в Параметры › Приложения, для вашей учетной записи
  без разрешения администратора или для всех пользователей.
- **Портативная версия**: один exe, который запускается из любой папки. Параметры › О программе и
  обновления › **Удалить Arke с этого компьютера** удаляет его.

Через [Scoop](https://scoop.sh), который потом сам обновляет Arke:

```bash
scoop bucket add arke https://github.com/Koimsurai/scoop-bucket
scoop install arke/arke
```

Arke проверяет GitHub на наличие новой версии примерно раз в час и устанавливает только файлы,
подписанные его собственным ключом. Для exe нет подписи кода Windows, поэтому при первом запуске
SmartScreen может запросить подтверждение ([пошаговая инструкция](https://arke.page/ru/docs)).

### Предварительная версия для Linux

Arke работает и в Linux, пока как предварительная версия, которая выходит вместе с кандидатами в релизы
(RC): X11 и Wayland, x86_64 и ARM64. Эта команда устанавливает его в домашнюю папку, без root:

```bash
curl -fsSL https://github.com/Koimsurai/Arke/releases/latest/download/install.sh | sh
```

[Пакеты, дистрибутивы и что уже работает](https://github.com/Koimsurai/Arke/issues/65) (на английском)

## Вопросы и ответы

<details>
<summary><b>Затрагивает ли меня AGPL, если я просто пользуюсь программой дома или на работе?</b></summary>

Нет. Лицензия накладывает обязательства только тогда, когда вы распространяете измененный Arke (или
предоставляете его по сети); использование, в том числе внутри компании, никаких обязательств не
налагает.

</details>

<details>
<summary><b>Что он меняет в моей системе и как это убрать?</b></summary>

Ничего, пока вы сами не попросите. Установщик, дополнительная служба поиска и дополнительный
параметр «Открывать папки в Arke» пишут в реестр, и каждое из этих изменений отменяется, когда вы
удаляете Arke или отключаете параметр. В документе
[What Arke changes on your system](docs/system-changes.md) (на английском) перечислены все ключи и
файлы. Параметры › О программе и обновления › **Удалить Arke с этого компьютера** удаляет все.

</details>

<details>
<summary><b>Почему SmartScreen или мой антивирус предупреждает об этом?</b></summary>

Для exe нет подписи кода, а у нового неподписанного exe нет репутации в SmartScreen. К каждому
выпуску прилагаются контрольные суммы SHA-256 и результат проверки в VirusTotal, команда
`gh attestation verify arke-<version>.exe -R Koimsurai/Arke` подтверждает, что exe собран рабочим
процессом выпуска этого репозитория, а собрать Arke можно и самостоятельно из исходного кода.

Некоторые антивирусы блокируют каждую новую версию, пока вы ее не разрешите. Если антивирус
останавливает новую версию после обновления, Arke возвращает прежнюю версию и сообщает об этом;
разрешите `arke.exe` и обновитесь снова.

</details>

<details>
<summary><b>Будет ли версия для Linux или macOS?</b></summary>

Для Linux есть [предварительная версия](#предварительная-версия-для-linux). Версия для macOS будет
позже: первое исследование показало, что Arke может там работать, но сроков пока нет
([текущее состояние](https://github.com/Koimsurai/Arke/discussions/1314)).

</details>

## Чего Arke делать не будет

Эти просьбы возникают часто, и ответ на них определен; [причины и чем пользоваться
вместо этого](docs/what-arke-wont-do.md) (на английском).

- **Плагины, работающие внутри Arke.** Другие программы работают с ним через
  [API интеграции](docs/integration.md).
- **Внедрение кода в другие программы по умолчанию.** Без него не заменить их диалоги «Открыть» и
  «Сохранить»; [текущее состояние](https://github.com/Koimsurai/Arke/discussions/1288).
- **Самостоятельный запуск от имени администратора.** Разрешение запрашивает только та операция,
  которой оно нужно.
- **Особая поддержка отдельной программы.**
- **Собственное контекстное меню Windows** вместо меню Arke. Пункты других программ есть и в меню Arke,
  при желании все на первом уровне.
- **Доступ к сети, о котором вы не просили**, и телеметрия.
- **Веб-браузер** внутри Arke.
- **Параметр на каждое предпочтение** и **все, что замедляет Arke.**
- **Pull request** — примерно до версии 1.0.

## Обратная связь

**Параметры › О программе и обновления › Сообщить о проблеме** заполняет задачу вашими версиями,
основными параметрами и последними строками журнала, удаляя из них вашу учетную запись, а также
имена компьютера, серверов и файлов. Еще в нем указано, как установлен Arke (имена папок скрыты), и
сколько памяти он занимает, какие антивирусы видит «Безопасность Windows» и включены ли они,
антивирусные фильтры файловой системы, а для каждого диска — тип, файловая система, Dev Drive,
блокировка BitLocker и свободное место (метки скрыты). Перед отправкой вы видите точный текст.
Если Arke не запускается, журнал находится в
`%LOCALAPPDATA%\Arke\arke.log` (в Linux — `~/.local/state/arke/arke.log`). Идеи и правки формулировок тоже приветствуются в виде
[задач](https://github.com/Koimsurai/Arke/issues).

## Поддержать Arke

Arke бесплатен, его код открыт, платной версии нет, и все функции доступны всем. Если хотите сказать
спасибо, это можно сделать на [Ko-fi](https://ko-fi.com/koimsurai) или на
[爱发电 (Afdian)](https://afdian.com/a/koimsurai), где принимают WeChat Pay и Alipay.
Деньги идут только на ИИ-инструменты для разработки Arke и на компьютеры для тестирования. Они ничего не
открывают, и не поддерживать деньгами совершенно нормально.

## Сборка из исходного кода

Нужны Windows 10 или 11, инструменты сборки MSVC и rustup.

```bash
cargo arke                     # run
cargo nextest run --workspace  # tests
```

В [CONTRIBUTING.md](CONTRIBUTING.md) (на английском) описаны соглашения и процесс выпуска, в
[docs/architecture.md](docs/architecture.md) (на английском) — устройство кода.

## Политика подписи кода (Code signing policy)

Arke подает заявку на подпись кода в SignPath Foundation. Выпуски пока не подписаны.

После одобрения: Free code signing provided by [SignPath.io](https://about.signpath.io/), certificate by
[SignPath Foundation](https://signpath.org/) (бесплатная подпись кода от SignPath.io, сертификат
выдан SignPath Foundation).

- Коммиты и ревью: [Koimsurai](https://github.com/Koimsurai)
- Утверждение: [Koimsurai](https://github.com/Koimsurai)

Подписываться будут только exe, собранные процессом выпуска этого репозитория на GitHub Actions из
коммита с тегом, и каждый выпуск перед подписью я утверждаю вручную.

## Конфиденциальность

Arke не собирает и не отправляет никаких данных о вас или ваших файлах. Он выходит в сеть только
для проверки новой версии на GitHub (можно отключить), для ее скачивания и для доступа к сетевым
расположениям, которые вы открываете сами
([подробности](docs/system-changes.md#network-access), на английском).

## Благодарности

Arke построен на [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui), UI-фреймворке
редактора Zed. Синтаксис поиска следует [Everything](https://www.voidtools.com/), внешний вид многим
обязан приложению [Files](https://files.community/), а боковая панель вкладок — поклон браузеру Arc.
Спасибо сообществу [LINUX DO](https://linux.do).

Arke стал приложением недели в [Windows Weekly 1013](https://twit.tv/shows/windows-weekly/episodes/1013).
О нем писали [Thurrott](https://www.thurrott.com/windows/windows-11/344630/tip-get-this-free-rust-based-file-explorer-replacement),
[Neowin](https://www.neowin.net/news/all-new-windows-11-file-explorer-shows-insane-speed-feats-vs-official-microsoft-app/),
[Wccftech](https://wccftech.com/this-free-rust-based-windows-11-file-explorer-alternative-sends-20000-files-to-the-recycle-bin-in-just-0-2-seconds-over-200x-faster-than-microsofts-own/),
[Mado no Mori](https://forest.watch.impress.co.jp/docs/review/2163895.html) (на японском),
[WinFuture](https://winfuture.de/news,163197.html) (на немецком),
[IT-Connect](https://www.it-connect.fr/arke-alternative-explorateur-fichiers-windows/) (на французском) и
[техническая рассылка Жуаня Ифэна №420](https://www.ruanyifeng.com/blog/2026/11/weekly-issue-420.html) (на
китайском). Arke включен в [awesome-rust](https://github.com/rust-unofficial/awesome-rust),
[awesome-gpui](https://github.com/zed-industries/awesome-gpui) и
[AlternativeTo](https://alternativeto.net/software/arke/about/).

## Название

В греческой мифологии Арка (Arke) — сестра-близнец Ириды, богини радуги и вестницы богов. Сначала я
хотел назвать программу Iris: быстрая, красивая и всегда переносит что-то с места на место. Но Ириду и
так все знают. У Арки тоже были сияющие крылья, пока она не встала на сторону титанов и Зевс не отнял
их. Говорят, что она — вторая, более бледная радуга рядом с радугой сестры: поищите ее, когда в
следующий раз увидите двойную. Название — еще и дань уважения браузеру Arc.

## История звезд

<a href="https://www.star-history.com/#Koimsurai/Arke&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=Koimsurai/Arke&type=Date&theme=dark">
    <img src="https://api.star-history.com/svg?repos=Koimsurai/Arke&type=Date" alt="Число звезд Arke на GitHub с течением времени">
  </picture>
</a>

## Лицензия

[AGPL-3.0](LICENSE). Уведомления о сторонних компонентах находятся в
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md), а тексты лицензий зависимостей — в
[THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).

Вы можете сделать форк Arke и изменить его. Если вы публикуете измененную версию, сохраните
уведомление об авторских правах, укажите, что она изменена, и дайте ей собственные название и логотип:
см. [NOTICE](NOTICE) и [TRADEMARK.md](TRADEMARK.md).

Copyright © 2026 Koimsurai ([NOTICE](NOTICE))
