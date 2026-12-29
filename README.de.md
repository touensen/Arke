<p align="center"><img src="crates/app/assets/brand/arke.svg" width="96" alt="Arke-Logo"></p>

<h1 align="center">Arke</h1>

<p align="center"><b>Ein Dateimanager für Windows, der nie hängt.</b><br>
GPU-gerendert, in Rust geschrieben, eine kleine exe.</p>

<p align="center"><a href="https://arke.page/de"><b>arke.page</b></a> · <a href="https://arke.page/de/docs">Doku</a></p>

<p align="center">
  <a href="https://github.com/Koimsurai/Arke/releases"><img src="https://img.shields.io/github/v/release/Koimsurai/Arke?label=version&color=c2410c" alt="Neueste Version"></a>
  <a href="https://github.com/Koimsurai/Arke/stargazers"><img src="https://img.shields.io/github/stars/Koimsurai/Arke?style=flat&label=stars&color=c2410c" alt="GitHub-Sterne"></a>
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011-c2410c" alt="Windows 10 und 11">
  <a href="#linux-vorschau"><img src="https://img.shields.io/badge/Linux-beta-c2410c" alt="Linux (Beta)"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-c2410c" alt="AGPL-3.0"></a>
</p>

<p align="center">
  <a href="https://trendshift.io/repositories/358399"><picture><source media="(prefers-color-scheme: dark)" srcset="https://trendshift.io/api/badge/trendshift/repositories/358399/daily?language=Rust&theme=dark"><img src="https://trendshift.io/api/badge/trendshift/repositories/358399/daily?language=Rust" width="250" height="55" alt="Trendshift: Platz 1 der Rust-Repositorys des Tages"></picture></a>
  <a href="https://upstar.dev/r/Koimsurai/Arke"><picture><source media="(prefers-color-scheme: dark)" srcset="https://upstar.dev/badge/Koimsurai/Arke/award/windows-dark.svg"><img src="https://upstar.dev/badge/Koimsurai/Arke/award/windows.svg" width="250" height="55" alt="Upstar, Windows: Aufsteiger der Woche, Platz 1"></picture></a>
</p>

<p align="center"><a href="README.md">English</a> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.zh-TW.md">繁體中文</a> · <a href="README.ja.md">日本語</a> · <b>Deutsch</b> · <a href="README.es.md">Español</a> · <a href="README.pt-BR.md">Português (Brasil)</a> · <a href="README.ru.md">Русский</a> · <a href="README.fr.md">Français</a> · <a href="README.ko.md">한국어</a></p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/assets/hero-dark.webp">
  <img src=".github/assets/hero.webp" alt="Arke zeigt einen Ordner mit Vorschaubereich und Kontextmenü">
</picture>

<div align="center">

### Download

| | x64 | ARM64 |
| --- | --- | --- |
| **Installer** | [arke-setup.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-setup.exe) | [arke-arm64-setup.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-arm64-setup.exe) |
| **Portabel** | [arke.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke.exe) | [arke-arm64.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-arm64.exe) |

Nicht sicher, welche Version? Die meisten PCs sind x64. Erforderlich ist Windows 10 Version 1809, Windows Server 2019 oder neuer.

[Alle Releases](https://github.com/Koimsurai/Arke/releases) · [Scoop](#installation) · [Linux-Vorschau](#linux-vorschau)

</div>

> [!IMPORTANT]
> Arke wird nur hier auf [GitHub Releases](https://github.com/Koimsurai/Arke/releases) und über den [Scoop-Bucket](https://github.com/Koimsurai/scoop-bucket) veröffentlicht, mit einem Spiegel auf [SourceForge](https://sourceforge.net/projects/arke/). [arke.page](https://arke.page/de) ist die offizielle Website, und ihre Download-Schaltflächen führen zu denselben GitHub-Releases. Andere Websites werden nicht von mir betrieben, und ihre Dateien stimmen nicht mit den offiziellen Releases überein; `arke-explorer.com` und `github.com/arke-file-explorer` [verbreiten Schadsoftware](https://github.com/Koimsurai/Arke/issues/1034). Zu jedem Release gibt es SHA-256-Prüfsummen zum Abgleichen, und Arke verlangt beim ersten Start nie Administratorrechte.

<table align="center">
  <tr>
    <td align="center" width="25%"><h3>22 s</h3>um 20.000 kleine Dateien zu kopieren<br><sub>Datei-Explorer: 3½ Min.</sub></td>
    <td align="center" width="25%"><h3>0,2 s</h3>ein Ordner mit 20.000 Dateien in den Papierkorb<br><sub>Datei-Explorer: 22 s</sub></td>
    <td align="center" width="25%"><h3>3 s</h3>um eine Datei irgendwo auf C: zu finden<br><sub>Datei-Explorer: nach 90 s nichts</sub></td>
    <td align="center" width="25%"><h3>0</h3>Telemetrie, Konten<br>oder Werbung<br><sub>kostenlos und Open Source</sub></td>
  </tr>
</table>

## Warum Arke

- **Es bleibt reaktionsfähig.** Auflisten, Sortieren, Vorschaubilder, Suche und Dateivorgänge laufen
  alle außerhalb des UI-Threads. Eine nicht erreichbare Netzwerkfreigabe oder ein Ordner mit 100.000
  Dateien hindert Sie nicht daran, zu scrollen, zu tippen oder zwischen Registerkarten zu wechseln.
- **Es ist auch bei Dateien schnell.** Beim Kopieren arbeitet es mehrere Dateien gleichzeitig ab, und
  ein ganzer Ordner landet in einem Schritt im Papierkorb, egal wie viele Dateien er enthält.
- **Es findet alles, sofort.** Arke führt einen Dateinamen-Index Ihrer lokalen Laufwerke, der beim
  Öffnen schon aktuell ist.
- **Es ist für die Arbeit in vielen Ordnern gleichzeitig gebaut.** Registerkarten in einer vertikalen
  Seitenleiste, Arbeitsbereiche, die nur einen Klick entfernt sind, und zwei Ordner nebeneinander.
- **Es geht sorgsam mit Ihrem System um.** Unter Windows ändert sich nichts, solange Sie es nicht
  verlangen ([was sich ändern kann und wie es rückgängig gemacht wird](docs/system-changes.md), auf
  Englisch). Shell-Erweiterungen anderer Programme laufen in einem separaten Prozess, sodass eine
  fehlerhafte Erweiterung Arke nicht zum Absturz bringen kann.

Wenn Arke Ihnen nützt, hilft ein ⭐ auf GitHub anderen, es zu finden.

## Funktionen

<table>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/layout-editor-dark.webp"><img src=".github/assets/layout-editor.webp" alt="Die Schaltfläche „Löschen“ wird aus der Symbolleiste in den Papierkorb des Layout-Editors gezogen"></picture><br><b>Layout-Editor</b><br>Ziehen Sie die Schaltflächen der Symbolleiste und die Bereiche der Seitenleiste direkt im Fenster an ihren Platz und blenden Sie aus, was Sie nicht brauchen.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/photos-dark.webp"><img src=".github/assets/photos.webp" alt="Scrollen durch die Ansicht „Fotos“, daneben die Monate und Jahre"></picture><br><b>Ansicht „Fotos“</b><br>Bilder in ihrem eigenen Seitenverhältnis, keines beschnitten, mit den Monaten und Jahren daneben.</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/split-view-dark.webp"><img src=".github/assets/split-view.webp" alt="Zwei Ordner nebeneinander, links Details, rechts Symbole"></picture><br><b>Geteilte Ansicht</b><br>Zwei Ordner nebeneinander, zum synchronen Navigieren oder zum Vergleichen. Sind die Registerkarten oben, hat jede Seite ihre eigenen.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/quick-look-dark.webp"><img src=".github/assets/quick-look.webp" alt="Die Schnellansicht zeigt eine Markdown-Datei"></picture><br><b>Schnellansicht</b><br>Die Leertaste zeigt eine Vorschau von Bildern, Kamera-Rohdateien, PDF, Office, Markdown, Code, Archiven, Videos und Audio.</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/tags-dark.webp"><img src=".github/assets/tags.webp" alt="Der Mauszeiger auf einem Tag hebt die Dateien hervor, die es tragen"></picture><br><b>Tags</b><br>Beliebig viele an einer Datei oder einem Ordner, durch Ziehen oder über das Menü. Zeigen Sie auf ein Tag, um zu sehen, was es trägt, oder suchen Sie danach.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/search-dark.webp"><img src=".github/assets/search.webp" alt="Ergebnisse vom ganzen Computer während der Eingabe eines Namens"></picture><br><b>Suche</b><br>Schon während der Eingabe, in einem Ordner oder auf dem ganzen Computer, mit Filtern für Typ, Größe und Datum und auch in Dateien (<a href="docs/search.md">Suchsyntax</a>, auf Englisch).</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/shelf-dark.webp"><img src=".github/assets/shelf.webp" alt="Zwei Dateien werden aus der Ablage in den geöffneten Ordner kopiert"></picture><br><b>Ablage</b><br>Sammeln Sie Dateien aus verschiedenen Ordnern und legen Sie sie am Ziel auf einmal ab.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/workspaces-dark.webp"><img src=".github/assets/workspaces.webp" alt="Wechseln zwischen Arbeitsbereichen unten in der Seitenleiste"></picture><br><b>Arbeitsbereiche</b><br>Mehrere Registerkarten als ein Symbol. Ein Klick wechselt zur nächsten Gruppe.</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/context-menu-dark.webp"><img src=".github/assets/context-menu.webp" alt="Das Kontextmenü von Arke"></picture><br><b>Ein schnelles Kontextmenü</b><br>In Ihrer Reihenfolge und mit Ihren eigenen Programmen und Skripten. Das vollständige Windows-Menü ist einen Klick entfernt.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/themes-dark.webp"><img src=".github/assets/themes.webp" alt="Einstellungen für Design und Akzentfarbe, hell und dunkel"></picture><br><b>Ihre Farben</b><br>Helles, dunkles, dunkelgraues und schwarzes Design, Akzentfarben sowie eine Hintergrundtönung oder ein Hintergrundbild.</td>
  </tr>
</table>

- **Seitenleiste**: Favoriten in Gruppen und Ihre Registerkarten, dort oder am oberen Rand.
- **Ansichten**: Details, Liste, Symbole, Spalten und Fotos. Jeder Ordner merkt sich Ansicht,
  Sortierung, Gruppierung und Spalten.
- **Dateien**: Vorgänge, die sich einzeln anhalten lassen, Rückgängig und Wiederholen
  und Stapelumbenennung.
- **Orte**: Netzwerkfreigaben, die schnell fehlschlagen, wenn sie offline sind, und viele kleine
  Dateien gleichzeitig annehmen, OneDrive-Status, Smartphones, SFTP, WebDAV und FTP (experimentell) sowie zip-, 7z-, tar- und RAR-Archive.
- **Windows**: öffnet auf Wunsch Ordner statt des Datei-Explorers, und Skripte und Launcher können mit
  Arke zusammenarbeiten ([Integration](docs/integration.md), auf Englisch).
- **Tastatur und Screenreader**: alles ist per Tastatur erreichbar, jede Tastenkombination lässt sich
  ändern ([Tastaturanleitung](docs/keyboard.md), auf Englisch), und es funktioniert mit Screenreadern
  (mit NVDA geprüft).

[Alle Funktionen](docs/features.md) (auf Englisch) · [Änderungsprotokoll](CHANGELOG.md)

## Leistung

<p align="center"><img src=".github/assets/responsive.gif" alt="Arke in einem Ordner mit 100.000 Dateien: Scrollen, Umkehren der Sortierung und Öffnen der Suche, während der Ordner noch aufgelistet wird, dann die Meldung über einen nicht erreichbaren Server, während das Navigieren weitergeht (Echtzeit)"></p>

Nebeneinander auf demselben PC und mit denselben Dateien, jeweils ab dem Tastendruck gemessen (die
Timer zeigen echte Sekunden):

<p align="center"><img src=".github/assets/copy-compare.gif" alt="Kopieren eines Ordners mit 20.011 Dateien (154 MB) in einen anderen Ordner: Arke in 22,2 s, der Datei-Explorer in 208,1 s (8-fache Geschwindigkeit; die Timer zeigen echte Sekunden)"><br><sub>20.011 Dateien (154 MB) in einen anderen Ordner kopieren · 8-fache Geschwindigkeit</sub></p>

<p align="center"><img src=".github/assets/delete-compare.gif" alt="Ein Ordner mit 20.011 Dateien wird in den Papierkorb verschoben: Arke in 0,2 s, der Datei-Explorer in 22,0 s (2-fache Geschwindigkeit; die Timer zeigen echte Sekunden)"><br><sub>Diesen Ordner in den Papierkorb verschieben · 2-fache Geschwindigkeit</sub></p>

<p align="center"><img src=".github/assets/search-compare.gif" alt="Suche nach mintty.exe auf dem gesamten Laufwerk C:, außerhalb der Ordner, die die Windows-Suche indiziert: Arke findet die Datei in 3,4 s, der Datei-Explorer hat nach 90 s kein Ergebnis (6-fache Geschwindigkeit; die Timer zeigen echte Sekunden)"><br><sub>Eine Datei irgendwo auf C: finden · 6-fache Geschwindigkeit</sub></p>

| | Arke 0.14 | Zum Vergleich |
| --- | --- | --- |
| 20.011 Dateien (154 MB) in einen anderen Ordner kopieren | 22,2 s | Datei-Explorer: 208,1 s |
| Einen Ordner mit 20.011 Dateien in den Papierkorb verschieben | 0,2 s | Datei-Explorer: 22,0 s |
| Einen Ordner mit 20.011 Dateien endgültig löschen (Shift+Delete) | 9,1 s | Datei-Explorer: 35,3 s |
| 20.000 Dateien in einen anderen Ordner auf demselben Laufwerk verschieben | 33,6 s | Datei-Explorer: 82,1 s |
| 10.019 Dateien aus einer ZIP-Datei entpacken | 7,7 s | Datei-Explorer: 120,2 s |
| 2.050 kleine Dateien auf eine Netzwerkfreigabe kopieren‡ | 21,8 s | Datei-Explorer: 85,5 s |
| Ein 1 GB großes Textprotokoll auf eine Netzwerkfreigabe kopieren‡ | 15,8 s | Datei-Explorer: 46,0 s |
| Eine Datei irgendwo auf C: finden\* | 3,4 s | Datei-Explorer: kein Ergebnis nach 90 s |
| Einen Ordner mit 1.000.000 Dateien öffnen† | 2,5 s, 319 MB | File Pilot 0.8.5: 3,1 s, 667 MB · Datei-Explorer: 5,7 s |
| Ein ReFS-Laufwerk (1,3 Millionen Einträge) von Grund auf indizieren | 10,2 s | Everything 1.4.1: 118 s |

Alles auf einem PC mit vom Unternehmen verwaltetem Virenschutz, der jedes Programm ausbremst. Nur mit
Microsoft Defender sind die Abstände kleiner: [Werte von einem anderen PC](docs/benchmarks.md#with-microsoft-defender-alone) (auf Englisch).<br>
\* Außerhalb der Ordner, die die Windows-Suche indiziert; innerhalb davon ist der Datei-Explorer
deutlich schneller.<br>
† Das Fenster von Arke brauchte bei jedem Start 2 bis 4 s, um zu erscheinen, während der Virenschutz
es prüfte. Vom Erscheinen des Fensters bis zur vollständigen Liste: Arke 0,3 s, File Pilot 2,7 s,
Datei-Explorer 5,3 s.<br>
‡ Eine Windows-Freigabe an einem Laptop über WLAN (etwa 20 MB/s). Arke kopiert mehrere Dateien
gleichzeitig und fordert SMB-Komprimierung an, die bei Text am meisten bringt; bereits komprimierte
Dateien profitieren weniger.<br>
[So wurde gemessen](docs/benchmarks.md) (auf Englisch)

## Installation

Beide Downloads sind dasselbe Arke, mit denselben Funktionen und Updates:

- **Installer**: fügt Arke dem Startmenü und Einstellungen › Apps hinzu, für Ihr Konto ohne
  Administratorgenehmigung oder für alle Benutzer.
- **Portabel**: eine einzelne exe, die aus jedem Ordner läuft. Einstellungen › Info und Updates ›
  **Arke von diesem PC entfernen** entfernt sie.

Mit [Scoop](https://scoop.sh), das es danach auch aktuell hält:

```bash
scoop bucket add arke https://github.com/Koimsurai/scoop-bucket
scoop install arke/arke
```

Arke prüft etwa einmal pro Stunde auf GitHub, ob es eine neue Version gibt, und installiert nur
Dateien, die mit seinem eigenen Schlüssel signiert sind. Die exe-Dateien sind für Windows nicht
codesigniert, daher fragt SmartScreen beim ersten Mal möglicherweise nach einer Bestätigung
([Schritt für Schritt](https://arke.page/de/docs)).

### Linux-Vorschau

Arke läuft auch unter Linux, vorerst als Vorschau, die mit den Release Candidates erscheint: X11 und
Wayland, x86_64 und ARM64. Dieser Befehl installiert es ohne root in Ihrem Home-Verzeichnis:

```bash
curl -fsSL https://github.com/Koimsurai/Arke/releases/latest/download/install.sh | sh
```

[Pakete, Distributionen und was schon funktioniert](https://github.com/Koimsurai/Arke/issues/65) (auf
Englisch)

## FAQ

<details>
<summary><b>Betrifft mich die AGPL, wenn ich es nur verwende, privat oder bei der Arbeit?</b></summary>

Nein. Die Lizenz begründet nur dann Pflichten, wenn Sie ein verändertes Arke weitergeben (oder über
ein Netzwerk anbieten); die Nutzung, auch in einem Unternehmen, bringt keine mit sich.

</details>

<details>
<summary><b>Was ändert es an meinem System, und wie entferne ich es?</b></summary>

Nichts, solange Sie es nicht verlangen. Der Installer, der optionale Suchdienst und die optionale
Einstellung „Ordner in Arke öffnen“ schreiben in die Registrierung, und jedes davon wird rückgängig
gemacht, wenn Sie es entfernen oder ausschalten.
[What Arke changes on your system](docs/system-changes.md) (auf Englisch) listet jeden Schlüssel und
jede Datei auf. Einstellungen › Info und Updates › **Arke von diesem PC entfernen** entfernt alles.

</details>

<details>
<summary><b>Warum warnen SmartScreen oder mein Virenscanner davor?</b></summary>

Die exe-Dateien sind nicht codesigniert, und eine neue unsignierte exe hat bei SmartScreen keinen Ruf.
Jede Version bringt SHA-256-Prüfsummen und einen VirusTotal-Scan mit, `gh attestation verify
arke-<version>.exe -R Koimsurai/Arke` bestätigt, dass eine exe vom Release-Workflow dieses
Repositorys gebaut wurde, und Sie können sie auch selbst aus dem Quellcode bauen.

Manche Virenscanner blockieren jede neue Version, bis Sie sie erlauben. Wenn einer die neue Version
nach einem Update stoppt, stellt Arke die zuvor genutzte Version wieder her und sagt es Ihnen;
erlauben Sie `arke.exe` und aktualisieren Sie erneut.

</details>

<details>
<summary><b>Wird es eine Linux- oder macOS-Version geben?</b></summary>

Für Linux gibt es eine [Vorschau](#linux-vorschau). macOS kommt später: Eine erste Untersuchung zeigt,
dass Arke dort laufen kann, einen Termin gibt es aber noch nicht
([aktueller Stand](https://github.com/Koimsurai/Arke/discussions/1314)).

</details>

## Was Arke nicht macht

Diese Wünsche kommen oft und sind entschieden; [die Gründe und was Sie stattdessen nutzen
können](docs/what-arke-wont-do.md) (auf Englisch).

- **Plugins, die in Arke laufen.** Andere Programme arbeiten über die
  [Integrations-API](docs/integration.md) mit ihm zusammen.
- **Standardmäßig Code in andere Programme einschleusen.** Ihre Öffnen- und Speichern-Dialoge zu
  ersetzen würde das erfordern; [aktueller Stand](https://github.com/Koimsurai/Arke/discussions/1288).
- **Sich selbst als Administrator ausführen.** Nur der Vorgang, der es braucht, fragt danach.
- **Sonderunterstützung für ein einzelnes Programm.**
- **Das Windows-eigene Kontextmenü** anstelle des Arke-Menüs. Die Einträge anderer Programme stehen auch
  im Arke-Menü, auf Wunsch alle in der ersten Ebene.
- **Netzwerkzugriffe, um die Sie nicht gebeten haben**, oder Telemetrie.
- **Ein Webbrowser** in Arke.
- **Eine Einstellung für jede Vorliebe** oder **alles, was Arke langsamer macht**.
- **Pull Requests**, bis etwa 1.0.

## Rückmeldung

**Einstellungen › Info und Updates › Problem melden** füllt ein Issue mit Ihren Versionen, den
wichtigsten Einstellungen und den letzten Protokollzeilen aus, wobei Ihr Konto sowie Computer-,
Server- und Dateinamen entfernt werden. Außerdem enthält es, wie Arke installiert ist (Ordnernamen
verborgen), seinen Speicherverbrauch, die Virenschutzprodukte aus Windows-Sicherheit und ob sie
aktiv sind, die Virenschutz-Dateisystemfilter sowie für jedes Laufwerk Typ, Dateisystem, Dev Drive,
BitLocker-Sperre und freien Speicher (Bezeichnungen verborgen). Sie sehen den genauen Text, bevor
etwas gesendet wird. Wenn Arke nicht startet, liegt das Protokoll unter
`%LOCALAPPDATA%\Arke\arke.log` (unter Linux `~/.local/state/arke/arke.log`). Ideen und Korrekturen am Wortlaut sind ebenfalls als
[Issues](https://github.com/Koimsurai/Arke/issues) willkommen.

## Arke unterstützen

Arke ist kostenlos und Open Source, es gibt keine Bezahlversion, und alle Funktionen sind für alle da. Wer
sich bedanken möchte, kann das über [Ko-fi](https://ko-fi.com/koimsurai) oder
[爱发电 (Afdian)](https://afdian.com/a/koimsurai) (WeChat Pay und Alipay) tun.
Das Geld fließt nur in die KI-Werkzeuge, mit denen Arke entwickelt wird, und in Testgeräte. Es schaltet
nichts frei, und nichts zu geben ist völlig in Ordnung.

## Aus dem Quellcode bauen

Sie brauchen Windows 10 oder 11, die MSVC-Buildtools und rustup.

```bash
cargo arke                     # run
cargo nextest run --workspace  # tests
```

[CONTRIBUTING.md](CONTRIBUTING.md) enthält die Konventionen und den Release-Prozess,
[docs/architecture.md](docs/architecture.md) den Aufbau des Codes (beide auf Englisch).

## Code-Signing-Richtlinie (Code signing policy)

Arke beantragt derzeit die Code-Signierung bei der SignPath Foundation. Die Releases sind noch nicht
signiert.

Nach der Zusage: Free code signing provided by [SignPath.io](https://about.signpath.io/), certificate by
[SignPath Foundation](https://signpath.org/) (kostenlose Code-Signierung von SignPath.io, Zertifikat
ausgestellt von der SignPath Foundation).

- Commits und Review: [Koimsurai](https://github.com/Koimsurai)
- Freigabe: [Koimsurai](https://github.com/Koimsurai)

Signiert werden dann nur exe-Dateien, die der Release-Workflow dieses Repositorys auf GitHub Actions
aus einem getaggten Commit baut, und ich gebe jede Version vor dem Signieren von Hand frei.

## Datenschutz

Arke erhebt oder sendet keine Daten über Sie oder Ihre Dateien. Es geht nur online, um auf GitHub
nach einer neuen Version zu suchen (abschaltbar), um eine herunterzuladen und um die
Netzwerkorte zu erreichen, die Sie selbst öffnen
([Details](docs/system-changes.md#network-access), auf Englisch).

## Danksagung

Arke baut auf [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui) auf, dem
UI-Framework des Zed-Editors. Die Suchsyntax folgt [Everything](https://www.voidtools.com/), das
Aussehen verdankt der App [Files](https://files.community/) sehr viel, und die
Registerkarten-Seitenleiste ist eine Verbeugung vor dem Arc-Browser. Danke an die
[LINUX DO](https://linux.do)-Community.

Arke war der App-Tipp in [Windows Weekly 1013](https://twit.tv/shows/windows-weekly/episodes/1013) und wurde
vorgestellt von [Thurrott](https://www.thurrott.com/windows/windows-11/344630/tip-get-this-free-rust-based-file-explorer-replacement),
[WinFuture](https://winfuture.de/news,163197.html),
[Neowin](https://www.neowin.net/news/all-new-windows-11-file-explorer-shows-insane-speed-feats-vs-official-microsoft-app/),
[Wccftech](https://wccftech.com/this-free-rust-based-windows-11-file-explorer-alternative-sends-20000-files-to-the-recycle-bin-in-just-0-2-seconds-over-200x-faster-than-microsofts-own/),
[Mado no Mori](https://forest.watch.impress.co.jp/docs/review/2163895.html) (Japanisch),
[IT-Connect](https://www.it-connect.fr/arke-alternative-explorateur-fichiers-windows/) (Französisch) und
[Ruan Yifengs Tech-Wochenrückblick #420](https://www.ruanyifeng.com/blog/2026/11/weekly-issue-420.html)
(Chinesisch). Es ist in [awesome-rust](https://github.com/rust-unofficial/awesome-rust),
[awesome-gpui](https://github.com/zed-industries/awesome-gpui) und bei
[AlternativeTo](https://alternativeto.net/software/arke/about/) gelistet.

## Der Name

Arke ist in der griechischen Mythologie die Zwillingsschwester der Iris, der Göttin des Regenbogens und
Götterbotin. Zuerst wollte ich das Programm Iris nennen: schnell, schön und immer dabei, etwas von
einem Ort zum anderen zu bringen. Aber Iris kennt schon jeder. Auch Arke hatte schimmernde Flügel, bis
sie sich auf die Seite der Titanen stellte und Zeus sie ihr wegnahm. Manche sagen, sie sei der zweite,
blassere Regenbogen neben dem ihrer Schwester; halten Sie beim nächsten doppelten Regenbogen nach ihr
Ausschau. Der Name ist auch eine Verbeugung vor dem Browser Arc.

## Sterne im Zeitverlauf

<a href="https://www.star-history.com/#Koimsurai/Arke&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=Koimsurai/Arke&type=Date&theme=dark">
    <img src="https://api.star-history.com/svg?repos=Koimsurai/Arke&type=Date" alt="Arkes GitHub-Sterne im Zeitverlauf">
  </picture>
</a>

## Lizenz

[AGPL-3.0](LICENSE). Hinweise zu Drittanbietern stehen in
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md), die Lizenztexte der Abhängigkeiten in
[THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).

Sie können Arke forken und ändern. Wenn Sie eine geänderte Version veröffentlichen, behalten Sie den
Copyright-Hinweis bei, kennzeichnen Sie sie als geändert und geben Sie ihr einen eigenen Namen und ein
eigenes Logo: siehe [NOTICE](NOTICE) und [TRADEMARK.md](TRADEMARK.md).

Copyright © 2026 Koimsurai ([NOTICE](NOTICE))
