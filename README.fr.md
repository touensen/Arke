<p align="center"><img src="crates/app/assets/brand/arke.svg" width="96" alt="Logo d'Arke"></p>

<h1 align="center">Arke</h1>

<p align="center"><b>Un explorateur de fichiers pour Windows qui ne se fige jamais.</b><br>
Rendu par GPU, écrit en Rust, un seul petit exe.</p>

<p align="center"><a href="https://arke.page/fr"><b>arke.page</b></a> · <a href="https://arke.page/fr/docs">Aide</a></p>

<p align="center">
  <a href="https://github.com/Koimsurai/Arke/releases"><img src="https://img.shields.io/github/v/release/Koimsurai/Arke?label=version&color=c2410c" alt="Dernière version"></a>
  <a href="https://github.com/Koimsurai/Arke/stargazers"><img src="https://img.shields.io/github/stars/Koimsurai/Arke?style=flat&label=stars&color=c2410c" alt="Étoiles GitHub"></a>
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011-c2410c" alt="Windows 10 et 11">
  <a href="#préversion-pour-linux"><img src="https://img.shields.io/badge/Linux-beta-c2410c" alt="Linux (bêta)"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-c2410c" alt="AGPL-3.0"></a>
</p>

<p align="center">
  <a href="https://trendshift.io/repositories/358399"><picture><source media="(prefers-color-scheme: dark)" srcset="https://trendshift.io/api/badge/trendshift/repositories/358399/daily?language=Rust&theme=dark"><img src="https://trendshift.io/api/badge/trendshift/repositories/358399/daily?language=Rust" width="250" height="55" alt="Trendshift : dépôt Rust n° 1 du jour"></picture></a>
  <a href="https://upstar.dev/r/Koimsurai/Arke"><picture><source media="(prefers-color-scheme: dark)" srcset="https://upstar.dev/badge/Koimsurai/Arke/award/windows-dark.svg"><img src="https://upstar.dev/badge/Koimsurai/Arke/award/windows.svg" width="250" height="55" alt="Upstar, Windows : n° 1 des progressions de la semaine"></picture></a>
</p>

<p align="center"><a href="README.md">English</a> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.zh-TW.md">繁體中文</a> · <a href="README.ja.md">日本語</a> · <a href="README.de.md">Deutsch</a> · <a href="README.es.md">Español</a> · <a href="README.pt-BR.md">Português (Brasil)</a> · <a href="README.ru.md">Русский</a> · <b>Français</b> · <a href="README.ko.md">한국어</a></p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/assets/hero-dark.webp">
  <img src=".github/assets/hero.webp" alt="Arke affichant un dossier avec le volet d'aperçu et son menu contextuel">
</picture>

<div align="center">

### Télécharger

| | x64 | ARM64 |
| --- | --- | --- |
| **Installateur** | [arke-setup.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-setup.exe) | [arke-arm64-setup.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-arm64-setup.exe) |
| **Portable** | [arke.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke.exe) | [arke-arm64.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-arm64.exe) |

Vous hésitez ? La plupart des PC sont en x64. Il faut Windows 10 version 1809, Windows Server 2019 ou une version ultérieure.

[Toutes les versions](https://github.com/Koimsurai/Arke/releases) · [Scoop](#installation) · [Préversion pour Linux](#préversion-pour-linux)

</div>

> [!IMPORTANT]
> Arke n'est publié qu'ici, sur [GitHub Releases](https://github.com/Koimsurai/Arke/releases), et dans le [bucket Scoop](https://github.com/Koimsurai/scoop-bucket), avec un miroir sur [SourceForge](https://sourceforge.net/projects/arke/). [arke.page](https://arke.page/fr) est le site officiel, et ses boutons de téléchargement mènent à ces mêmes versions sur GitHub. Les autres sites ne sont pas gérés par moi et leurs fichiers ne correspondent pas aux versions officielles ; `arke-explorer.com` et `github.com/arke-file-explorer` [diffusent des logiciels malveillants](https://github.com/Koimsurai/Arke/issues/1034). Chaque version est accompagnée de sommes de contrôle SHA-256 pour vérifier, et Arke ne demande jamais les droits d'administrateur au premier lancement.

<table align="center">
  <tr>
    <td align="center" width="25%"><h3>22 s</h3>pour copier 20 000 petits fichiers<br><sub>Explorateur de fichiers : 3½ min</sub></td>
    <td align="center" width="25%"><h3>0,2 s</h3>un dossier de 20 000 fichiers vers la Corbeille<br><sub>Explorateur de fichiers : 22 s</sub></td>
    <td align="center" width="25%"><h3>3 s</h3>pour trouver un fichier n'importe où sur C:<br><sub>Explorateur de fichiers : rien après 90 s</sub></td>
    <td align="center" width="25%"><h3>0</h3>télémétrie, compte<br>ou publicité<br><sub>gratuit et open source</sub></td>
  </tr>
</table>

## Pourquoi Arke

- **Il reste réactif.** L'affichage des listes, le tri, les miniatures, la recherche et les opérations
  sur les fichiers s'exécutent tous hors du thread de l'interface. Un partage réseau hors ligne ou un
  dossier de 100 000 fichiers ne vous empêche ni de faire défiler, ni de saisir du texte, ni de changer
  d'onglet.
- **Il est rapide avec les fichiers aussi.** Les copies traitent plusieurs fichiers à la fois, et un
  dossier entier part dans la Corbeille en une seule étape, quel que soit le nombre de fichiers.
- **Il trouve tout, instantanément.** Arke tient à jour un index des noms de fichiers de vos lecteurs
  locaux, à jour dès que vous l'ouvrez.
- **Il est conçu pour travailler dans de nombreux dossiers à la fois.** Des onglets dans une barre
  latérale verticale, des espaces de travail à un clic, et deux dossiers côte à côte.
- **Il respecte votre système.** Rien ne change dans Windows tant que vous ne le demandez pas
  ([ce qui peut changer et comment l'annuler](docs/system-changes.md), en anglais). Les extensions de
  shell d'autres programmes s'exécutent dans un processus séparé : une extension défectueuse ne peut
  donc pas faire tomber Arke.

Si Arke vous est utile, une ⭐ sur GitHub aide d'autres personnes à le trouver.

## Fonctionnalités

<table>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/layout-editor-dark.webp"><img src=".github/assets/layout-editor.webp" alt="Le bouton Supprimer de la barre d'outils est glissé dans la corbeille de l'éditeur de disposition"></picture><br><b>Éditeur de disposition</b><br>Faites glisser les boutons de la barre d'outils et les sections de la barre latérale directement dans la fenêtre, et masquez ce que vous n'utilisez pas.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/photos-dark.webp"><img src=".github/assets/photos.webp" alt="Défilement dans l'affichage Photos, avec les mois et les années à côté"></picture><br><b>Affichage Photos</b><br>Les images gardent leur propre format, aucune n'est recadrée, avec les mois et les années à côté.</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/split-view-dark.webp"><img src=".github/assets/split-view.webp" alt="Deux dossiers côte à côte, détails à gauche et icônes à droite"></picture><br><b>Affichage divisé</b><br>Deux dossiers côte à côte, à parcourir de façon synchronisée ou à comparer. Avec les onglets en haut, chaque côté a les siens.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/quick-look-dark.webp"><img src=".github/assets/quick-look.webp" alt="L'aperçu rapide affichant un fichier Markdown"></picture><br><b>Aperçu rapide</b><br>La barre d'espace affiche un aperçu des images, des fichiers raw d'appareils photo, des PDF, des fichiers Office, du Markdown, du code, des archives, des vidéos et de l'audio.</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/tags-dark.webp"><img src=".github/assets/tags.webp" alt="Le pointeur sur une étiquette fait ressortir les fichiers qui la portent"></picture><br><b>Étiquettes</b><br>Autant que vous voulez sur un fichier ou un dossier, par glisser-déposer ou depuis le menu. Pointez une étiquette pour voir ce qui la porte, ou faites une recherche avec elle.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/search-dark.webp"><img src=".github/assets/search.webp" alt="Résultats de tout l'ordinateur pendant la saisie d'un nom"></picture><br><b>Recherche</b><br>Pendant la saisie, dans un dossier ou sur tout l'ordinateur, avec des filtres de type, de taille et de date, et aussi dans les fichiers (<a href="docs/search.md">syntaxe de recherche</a>, en anglais).</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/shelf-dark.webp"><img src=".github/assets/shelf.webp" alt="Copie de deux fichiers de l'étagère dans le dossier ouvert"></picture><br><b>Étagère</b><br>Réunissez des fichiers de plusieurs dossiers, puis déposez-les tous d'un coup à destination.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/workspaces-dark.webp"><img src=".github/assets/workspaces.webp" alt="Passage d'un espace de travail à l'autre en bas de la barre latérale"></picture><br><b>Espaces de travail</b><br>Un groupe d'onglets sous une seule icône. Un clic passe à un autre groupe.</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/context-menu-dark.webp"><img src=".github/assets/context-menu.webp" alt="Le menu contextuel d'Arke"></picture><br><b>Un menu contextuel rapide</b><br>Dans l'ordre de votre choix, avec vos propres programmes et scripts. Le menu Windows complet est à un clic.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/themes-dark.webp"><img src=".github/assets/themes.webp" alt="Paramètres du thème et de la couleur d'accentuation, clair et sombre"></picture><br><b>Vos couleurs</b><br>Thèmes clair, sombre, gris foncé et noir, couleurs d'accentuation, et une teinte ou une image d'arrière-plan.</td>
  </tr>
</table>

- **Barre latérale** : des favoris en groupes, et vos onglets, là ou en haut de la fenêtre.
- **Affichages** : Détails, Liste, icônes, colonnes et Photos. Chaque dossier retient son affichage, son
  tri, ses groupes et ses colonnes.
- **Fichiers** : des opérations que vous pouvez suspendre une par une, annuler et rétablir, et le
  renommage par lots.
- **Emplacements** : des partages réseau qui échouent vite quand ils sont hors ligne et reçoivent
  beaucoup de petits fichiers à la fois, l'état de
  OneDrive, les téléphones, SFTP, WebDAV et FTP (expérimental), et les archives zip, 7z, tar et RAR.
- **Windows** : ouvre si vous le voulez les dossiers à la place de l'Explorateur de fichiers, et les
  scripts et lanceurs peuvent dialoguer avec Arke ([intégration](docs/integration.md), en anglais).
- **Clavier et lecteurs d'écran** : tout est accessible au clavier, chaque raccourci peut être modifié
  ([guide du clavier](docs/keyboard.md), en anglais), et Arke fonctionne avec les lecteurs d'écran
  (vérifié avec NVDA).

[Toutes les fonctionnalités](docs/features.md) (en anglais) · [Journal des modifications](CHANGELOG.md)

## Performances

<p align="center"><img src=".github/assets/responsive.gif" alt="Arke sur un dossier de 100 000 fichiers : défilement, inversion du tri et ouverture de la recherche pendant que la liste se charge, puis signalement d'un serveur hors ligne pendant que la navigation continue (temps réel)"></p>

Côte à côte sur le même PC et avec les mêmes fichiers, chaque mesure démarrant à l'appui sur la touche
(les chronomètres affichent des secondes réelles) :

<p align="center"><img src=".github/assets/copy-compare.gif" alt="Copie d'un dossier de 20 011 fichiers (154 Mo) vers un autre dossier : Arke en 22,2 s, l'Explorateur de fichiers en 208,1 s (vitesse 8× ; les chronomètres affichent des secondes réelles)"><br><sub>Copie de 20 011 fichiers (154 Mo) vers un autre dossier · vitesse 8×</sub></p>

<p align="center"><img src=".github/assets/delete-compare.gif" alt="Envoi d'un dossier de 20 011 fichiers dans la Corbeille : Arke en 0,2 s, l'Explorateur de fichiers en 22,0 s (vitesse 2× ; les chronomètres affichent des secondes réelles)"><br><sub>Envoi de ce dossier dans la Corbeille · vitesse 2×</sub></p>

<p align="center"><img src=".github/assets/search-compare.gif" alt="Recherche de mintty.exe sur tout C:, en dehors des dossiers indexés par la Recherche Windows : Arke le trouve en 3,4 s, l'Explorateur de fichiers n'a aucun résultat après 90 s (vitesse 6× ; les chronomètres affichent des secondes réelles)"><br><sub>Trouver un fichier n'importe où sur C: · vitesse 6×</sub></p>

| | Arke 0.14 | Pour comparaison |
| --- | --- | --- |
| Copier 20 011 fichiers (154 Mo) vers un autre dossier | 22,2 s | Explorateur de fichiers : 208,1 s |
| Envoyer un dossier de 20 011 fichiers dans la Corbeille | 0,2 s | Explorateur de fichiers : 22,0 s |
| Supprimer définitivement un dossier de 20 011 fichiers (Shift+Delete) | 9,1 s | Explorateur de fichiers : 35,3 s |
| Déplacer 20 000 fichiers vers un autre dossier du même lecteur | 33,6 s | Explorateur de fichiers : 82,1 s |
| Extraire 10 019 fichiers d'un ZIP | 7,7 s | Explorateur de fichiers : 120,2 s |
| Copier 2 050 petits fichiers vers un partage réseau‡ | 21,8 s | Explorateur de fichiers : 85,5 s |
| Copier un journal texte de 1 Go vers un partage réseau‡ | 15,8 s | Explorateur de fichiers : 46,0 s |
| Trouver un fichier n'importe où sur C:\* | 3,4 s | Explorateur de fichiers : aucun résultat après 90 s |
| Ouvrir un dossier de 1 000 000 fichiers† | 2,5 s, 319 Mo | File Pilot 0.8.5 : 3,1 s, 667 Mo · Explorateur de fichiers : 5,7 s |
| Indexer un lecteur ReFS (1,3 million d'éléments) à partir de zéro | 10,2 s | Everything 1.4.1 : 118 s |

Le tout sur un seul PC doté d'un antivirus géré par l'entreprise, qui ralentit tous les programmes. Avec
Microsoft Defender seul, les écarts sont plus faibles : [chiffres d'un autre PC](docs/benchmarks.md#with-microsoft-defender-alone) (en anglais).<br>
\* En dehors des dossiers indexés par la Recherche Windows ; dans ceux-ci, l'Explorateur de fichiers
est bien plus rapide.<br>
† La fenêtre d'Arke mettait de 2 à 4 s à apparaître à chaque démarrage, le temps que l'antivirus la
vérifie. De l'apparition de la fenêtre à la liste complète : Arke 0,3 s, File Pilot 2,7 s,
Explorateur de fichiers 5,3 s.<br>
‡ Un partage Windows sur un ordinateur portable en Wi-Fi (environ 20 Mo/s). Arke copie plusieurs
fichiers à la fois et demande la compression SMB, qui aide surtout pour le texte ; les fichiers déjà
compressés y gagnent moins.<br>
[Comment cela a été mesuré](docs/benchmarks.md) (en anglais)

## Installation

Les deux téléchargements sont le même Arke, avec les mêmes fonctionnalités et mises à jour :

- **Installateur** : ajoute Arke au menu Démarrer et à Paramètres › Applications, pour votre compte
  sans approbation d'administrateur, ou pour tous les utilisateurs.
- **Portable** : un seul exe qui s'exécute depuis n'importe quel dossier. Paramètres › À propos et
  mises à jour › **Supprimer Arke de ce PC** le supprime.

Avec [Scoop](https://scoop.sh), qui le tient ensuite à jour :

```bash
scoop bucket add arke https://github.com/Koimsurai/scoop-bucket
scoop install arke/arke
```

Arke consulte GitHub environ une fois par heure pour savoir s'il existe une nouvelle version et
n'installe que des fichiers signés avec sa propre clé. Les exe n'ont pas de signature de code pour
Windows : SmartScreen peut donc demander une confirmation la première fois
([pas à pas](https://arke.page/fr/docs)).

### Préversion pour Linux

Arke fonctionne aussi sous Linux, pour l'instant comme préversion publiée avec les versions candidates
(RC) : X11 et Wayland, x86_64 et ARM64. Cette commande l'installe dans votre dossier personnel, sans
root :

```bash
curl -fsSL https://github.com/Koimsurai/Arke/releases/latest/download/install.sh | sh
```

[Paquets, distributions et ce qui fonctionne déjà](https://github.com/Koimsurai/Arke/issues/65) (en
anglais)

## FAQ

<details>
<summary><b>L'AGPL me concerne-t-elle si je l'utilise simplement, à la maison ou au travail ?</b></summary>

Non. La licence n'ajoute des obligations que si vous distribuez un Arke modifié (ou le proposez via un
réseau) ; l'utiliser, y compris dans une entreprise, n'en entraîne aucune.

</details>

<details>
<summary><b>Qu'est-ce que cela change sur mon système, et comment le supprimer ?</b></summary>

Rien, sauf si vous le demandez. Le programme d'installation, le service de recherche optionnel et le
paramètre facultatif « Ouvrir les dossiers dans Arke » écrivent dans le registre, et chacun est annulé
quand vous le supprimez ou le désactivez.
[What Arke changes on your system](docs/system-changes.md) (en anglais) liste chaque clé et chaque
fichier. Paramètres › À propos et mises à jour › **Supprimer Arke de ce PC** supprime tout.

</details>

<details>
<summary><b>Pourquoi SmartScreen ou mon antivirus m'avertit-il ?</b></summary>

Les exe n'ont pas de signature de code, et un nouvel exe non signé n'a aucune réputation auprès de
SmartScreen. Chaque version est accompagnée de sommes de contrôle SHA-256 et d'une analyse VirusTotal,
`gh attestation verify arke-<version>.exe -R Koimsurai/Arke` confirme qu'un exe a été compilé par le
workflow de publication de ce dépôt, et vous pouvez aussi le compiler vous-même depuis les sources.

Certains antivirus bloquent chaque nouvelle version jusqu'à ce que vous l'autorisiez. S'il bloque la
nouvelle version après une mise à jour, Arke remet en place la version que vous aviez et vous le
signale ; autorisez `arke.exe` et relancez la mise à jour.

</details>

<details>
<summary><b>Y aura-t-il une version pour Linux ou macOS ?</b></summary>

Pour Linux, il existe une [préversion](#préversion-pour-linux). macOS viendra plus tard : une première
étude montre qu'Arke peut y fonctionner, mais il n'y a pas encore de date
([où en est le projet](https://github.com/Koimsurai/Arke/discussions/1314)).

</details>

## Ce qu'Arke ne fera pas

Ces demandes reviennent souvent et sont tranchées ; [les raisons et ce qu'il faut utiliser à la
place](docs/what-arke-wont-do.md) (en anglais).

- **Des plugins qui s'exécutent dans Arke.** Les autres programmes travaillent avec lui via l'
  [API d'intégration](docs/integration.md).
- **Injecter par défaut du code dans d'autres programmes.** Remplacer leurs boîtes de dialogue Ouvrir et
  Enregistrer l'exigerait ; [où en est le sujet](https://github.com/Koimsurai/Arke/discussions/1288).
- **S'exécuter seul en tant qu'administrateur.** Seule l'opération qui en a besoin le demande.
- **Une prise en charge spéciale pour un seul programme.**
- **Le menu contextuel de Windows** à la place de celui d'Arke. Les éléments des autres programmes sont
  aussi dans le menu d'Arke, tous au premier niveau si vous le souhaitez.
- **Un accès réseau que vous n'avez pas demandé**, ou de la télémétrie.
- **Un navigateur web** dans Arke.
- **Un paramètre pour chaque préférence**, ou **tout ce qui ralentit Arke**.
- **Les pull requests**, jusque vers la 1.0.

## Retours

**Paramètres › À propos et mises à jour › Signaler un problème** renseigne un ticket avec vos
versions, les principaux paramètres et les dernières lignes du journal, sans vos noms de compte,
d'ordinateur, de serveur et de fichiers. Il indique aussi comment Arke est installé (noms de
dossiers masqués) et sa mémoire, les antivirus que liste Sécurité Windows et s'ils sont actifs, les
filtres antivirus du système de fichiers, et pour chaque lecteur son type, son système de fichiers,
Dev Drive, le verrouillage BitLocker et l'espace libre (noms de volume masqués). Vous voyez le texte
exact avant tout envoi. Si Arke ne démarre pas, le journal se trouve dans
`%LOCALAPPDATA%\Arke\arke.log` (sous Linux, `~/.local/state/arke/arke.log`). Les idées et les corrections de formulation sont aussi les bienvenues
sous forme de [tickets](https://github.com/Koimsurai/Arke/issues).

## Soutenir Arke

Arke est gratuit et open source, sans version payante, et toutes les fonctionnalités sont pour tout le
monde. Pour dire merci, vous pouvez passer par [Ko-fi](https://ko-fi.com/koimsurai) ou par
[爱发电 (Afdian)](https://afdian.com/a/koimsurai), qui accepte WeChat Pay et Alipay. L'argent sert uniquement aux outils d'IA utilisés pour développer Arke et aux
machines de test. Il ne débloque rien, et ne rien donner ne pose aucun problème.

## Compiler depuis les sources

Il vous faut Windows 10 ou 11, les outils de build MSVC et rustup.

```bash
cargo arke                     # run
cargo nextest run --workspace  # tests
```

[CONTRIBUTING.md](CONTRIBUTING.md) décrit les conventions et le processus de publication,
[docs/architecture.md](docs/architecture.md) l'organisation du code (tous deux en anglais).

## Politique de signature du code (Code signing policy)

Une demande de signature de code pour Arke est en cours auprès de la SignPath Foundation. Les versions
publiées ne sont pas encore signées.

Une fois la demande acceptée : Free code signing provided by
[SignPath.io](https://about.signpath.io/), certificate by
[SignPath Foundation](https://signpath.org/) (signature de code gratuite fournie par SignPath.io,
certificat délivré par la SignPath Foundation).

- Commits et relecture : [Koimsurai](https://github.com/Koimsurai)
- Approbation : [Koimsurai](https://github.com/Koimsurai)

Seuls les exe compilés par le workflow de publication de ce dépôt sur GitHub Actions à partir d'un
commit étiqueté seront signés, et j'approuve chaque version à la main avant sa signature.

## Confidentialité

Arke ne collecte ni n'envoie aucune donnée vous concernant ou concernant vos fichiers. Il ne se
connecte à Internet que pour consulter GitHub à la recherche d'une nouvelle version (désactivable),
pour en télécharger une, et pour atteindre les emplacements réseau que vous ouvrez vous-même
([détails](docs/system-changes.md#network-access), en anglais).

## Remerciements

Arke est construit sur [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui), le
framework d'interface de l'éditeur Zed. La syntaxe de recherche suit
[Everything](https://www.voidtools.com/), l'apparence doit beaucoup à l'application
[Files](https://files.community/), et la barre latérale d'onglets est un clin d'œil au navigateur Arc.
Merci à la communauté [LINUX DO](https://linux.do).

Arke a été l'application recommandée de [Windows Weekly 1013](https://twit.tv/shows/windows-weekly/episodes/1013)
et a été présenté par [IT-Connect](https://www.it-connect.fr/arke-alternative-explorateur-fichiers-windows/),
[Thurrott](https://www.thurrott.com/windows/windows-11/344630/tip-get-this-free-rust-based-file-explorer-replacement)
(en anglais), [Neowin](https://www.neowin.net/news/all-new-windows-11-file-explorer-shows-insane-speed-feats-vs-official-microsoft-app/)
(en anglais), [Wccftech](https://wccftech.com/this-free-rust-based-windows-11-file-explorer-alternative-sends-20000-files-to-the-recycle-bin-in-just-0-2-seconds-over-200x-faster-than-microsofts-own/)
(en anglais), [WinFuture](https://winfuture.de/news,163197.html) (en allemand),
[Mado no Mori](https://forest.watch.impress.co.jp/docs/review/2163895.html) (en japonais) et la
[lettre technique hebdomadaire n° 420 de Ruan Yifeng](https://www.ruanyifeng.com/blog/2026/11/weekly-issue-420.html)
(en chinois). Il figure dans [awesome-rust](https://github.com/rust-unofficial/awesome-rust),
[awesome-gpui](https://github.com/zed-industries/awesome-gpui) et sur
[AlternativeTo](https://alternativeto.net/software/arke/about/).

## Le nom

Dans la mythologie grecque, Arke est la sœur jumelle d'Iris, déesse de l'arc-en-ciel et messagère des
dieux. Au départ, je voulais l'appeler Iris : rapide, belle, et toujours en train de porter quelque chose
d'un endroit à un autre. Mais Iris, tout le monde la connaît déjà. Arke avait elle aussi des ailes
chatoyantes, jusqu'à ce qu'elle rejoigne le camp des Titans et que Zeus les lui retire. On dit parfois
qu'elle est le second arc-en-ciel, plus pâle, à côté de celui de sa sœur : cherchez-la la prochaine fois
que vous en verrez un double. Le nom est aussi un clin d'œil au navigateur Arc.

## Évolution des étoiles

<a href="https://www.star-history.com/#Koimsurai/Arke&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=Koimsurai/Arke&type=Date&theme=dark">
    <img src="https://api.star-history.com/svg?repos=Koimsurai/Arke&type=Date" alt="Étoiles GitHub d'Arke au fil du temps">
  </picture>
</a>

## Licence

[AGPL-3.0](LICENSE). Les mentions relatives aux tiers sont dans
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md), les textes des licences des dépendances dans
[THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).

Vous pouvez forker et modifier Arke. Si vous publiez une version modifiée, conservez la mention de
copyright, indiquez qu'elle est modifiée et donnez-lui un nom et un logo qui lui sont propres : voir
[NOTICE](NOTICE) et [TRADEMARK.md](TRADEMARK.md).

Copyright © 2026 Koimsurai ([NOTICE](NOTICE))
