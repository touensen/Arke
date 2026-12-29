<p align="center"><img src="crates/app/assets/brand/arke.svg" width="96" alt="Logotipo de Arke"></p>

<h1 align="center">Arke</h1>

<p align="center"><b>Un explorador de archivos para Windows que nunca se congela.</b><br>
Renderizado por GPU, escrito en Rust, un único exe pequeño.</p>

<p align="center"><a href="https://arke.page/es"><b>arke.page</b></a> · <a href="https://arke.page/es/docs">Ayuda</a></p>

<p align="center">
  <a href="https://github.com/Koimsurai/Arke/releases"><img src="https://img.shields.io/github/v/release/Koimsurai/Arke?label=version&color=c2410c" alt="Última versión"></a>
  <a href="https://github.com/Koimsurai/Arke/stargazers"><img src="https://img.shields.io/github/stars/Koimsurai/Arke?style=flat&label=stars&color=c2410c" alt="Estrellas en GitHub"></a>
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011-c2410c" alt="Windows 10 y 11">
  <a href="#versión-preliminar-para-linux"><img src="https://img.shields.io/badge/Linux-beta-c2410c" alt="Linux (beta)"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-c2410c" alt="AGPL-3.0"></a>
</p>

<p align="center">
  <a href="https://trendshift.io/repositories/358399"><picture><source media="(prefers-color-scheme: dark)" srcset="https://trendshift.io/api/badge/trendshift/repositories/358399/daily?language=Rust&theme=dark"><img src="https://trendshift.io/api/badge/trendshift/repositories/358399/daily?language=Rust" width="250" height="55" alt="Trendshift: n.º 1 del día entre los repositorios de Rust"></picture></a>
  <a href="https://upstar.dev/r/Koimsurai/Arke"><picture><source media="(prefers-color-scheme: dark)" srcset="https://upstar.dev/badge/Koimsurai/Arke/award/windows-dark.svg"><img src="https://upstar.dev/badge/Koimsurai/Arke/award/windows.svg" width="250" height="55" alt="Upstar, Windows: n.º 1 en ascenso de la semana"></picture></a>
</p>

<p align="center"><a href="README.md">English</a> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.zh-TW.md">繁體中文</a> · <a href="README.ja.md">日本語</a> · <a href="README.de.md">Deutsch</a> · <b>Español</b> · <a href="README.pt-BR.md">Português (Brasil)</a> · <a href="README.ru.md">Русский</a> · <a href="README.fr.md">Français</a> · <a href="README.ko.md">한국어</a></p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/assets/hero-dark.webp">
  <img src=".github/assets/hero.webp" alt="Arke mostrando una carpeta con el panel de vista previa y su menú contextual">
</picture>

<div align="center">

### Descarga

| | x64 | ARM64 |
| --- | --- | --- |
| **Instalador** | [arke-setup.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-setup.exe) | [arke-arm64-setup.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-arm64-setup.exe) |
| **Portable** | [arke.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke.exe) | [arke-arm64.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-arm64.exe) |

¿No sabe cuál elegir? La mayoría de los PC son x64. Se necesita Windows 10 versión 1809, Windows Server 2019 o posterior.

[Todas las versiones](https://github.com/Koimsurai/Arke/releases) · [Scoop](#instalación) · [Versión preliminar para Linux](#versión-preliminar-para-linux)

</div>

> [!IMPORTANT]
> Arke solo se publica aquí, en [GitHub Releases](https://github.com/Koimsurai/Arke/releases), y en el [bucket de Scoop](https://github.com/Koimsurai/scoop-bucket), con una réplica en [SourceForge](https://sourceforge.net/projects/arke/). [arke.page](https://arke.page/es) es el sitio web oficial, y sus botones de descarga llevan a esas mismas versiones de GitHub. Los demás sitios no son míos y sus archivos no coinciden con las versiones oficiales; `arke-explorer.com` y `github.com/arke-file-explorer` [distribuyen malware](https://github.com/Koimsurai/Arke/issues/1034). Cada versión incluye sumas SHA-256 para comprobarlo, y Arke nunca pide permisos de administrador al abrirse por primera vez.

<table align="center">
  <tr>
    <td align="center" width="25%"><h3>22 s</h3>para copiar 20 000 archivos pequeños<br><sub>Explorador de archivos: 3½ min</sub></td>
    <td align="center" width="25%"><h3>0,2 s</h3>una carpeta de 20 000 archivos a la Papelera de reciclaje<br><sub>Explorador de archivos: 22 s</sub></td>
    <td align="center" width="25%"><h3>3 s</h3>para encontrar un archivo en cualquier parte de C:<br><sub>Explorador de archivos: nada tras 90 s</sub></td>
    <td align="center" width="25%"><h3>0</h3>telemetría, cuentas<br>ni anuncios<br><sub>gratis y de código abierto</sub></td>
  </tr>
</table>

## Por qué Arke

- **Sigue respondiendo.** El listado, la ordenación, las miniaturas, la búsqueda y las operaciones
  con archivos se ejecutan fuera del hilo de la interfaz. Un recurso de red sin conexión o una
  carpeta con 100 000 archivos no le impiden desplazarse, escribir ni cambiar de pestaña.
- **También es rápido con los archivos.** Las copias manejan varios archivos a la vez, y una carpeta
  entera va a la Papelera de reciclaje de una sola vez, sin importar cuántos archivos tenga.
- **Lo encuentra todo, al instante.** Arke mantiene un índice de nombres de archivo de sus unidades
  locales, al día en cuanto lo abre.
- **Está pensado para muchas carpetas a la vez.** Pestañas en una barra lateral vertical, espacios de
  trabajo a un clic y dos carpetas en paralelo.
- **Es seguro para su sistema.** Nada cambia en Windows a menos que usted lo pida ([qué puede
  cambiar y cómo se deshace](docs/system-changes.md), en inglés). Las extensiones de shell de otros
  programas se ejecutan en un proceso aparte, así que una con errores no puede derribar a Arke.

Si Arke le resulta útil, una ⭐ en GitHub ayuda a que otras personas lo encuentren.

## Características

<table>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/layout-editor-dark.webp"><img src=".github/assets/layout-editor.webp" alt="Arrastrando el botón Eliminar de la barra de herramientas a la papelera del editor de diseño"></picture><br><b>Editor de diseño</b><br>Arrastre los botones de la barra de herramientas y las secciones de la barra lateral directamente en la ventana, y oculte lo que no use.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/photos-dark.webp"><img src=".github/assets/photos.webp" alt="Desplazándose por la vista Fotos, con los meses y los años al lado"></picture><br><b>Vista Fotos</b><br>Las imágenes con su propia forma, sin recortar, y con los meses y los años al lado.</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/split-view-dark.webp"><img src=".github/assets/split-view.webp" alt="Dos carpetas en paralelo, detalles a la izquierda e iconos a la derecha"></picture><br><b>Vista dividida</b><br>Dos carpetas en paralelo, para explorarlas sincronizadas o compararlas. Con las pestañas arriba, cada lado tiene las suyas.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/quick-look-dark.webp"><img src=".github/assets/quick-look.webp" alt="La vista rápida mostrando un archivo Markdown"></picture><br><b>Vista rápida</b><br>Con la barra espaciadora se ve una vista previa de imágenes, archivos raw de cámara, PDF, Office, Markdown, código, archivos comprimidos, vídeos y audio.</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/tags-dark.webp"><img src=".github/assets/tags.webp" alt="Al apuntar a una etiqueta, destacan los archivos que la tienen"></picture><br><b>Etiquetas</b><br>Tantas como quiera en un archivo o una carpeta, arrastrándolas o desde el menú. Apunte a una etiqueta para ver qué elementos la tienen, o búsquelos por ella.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/search-dark.webp"><img src=".github/assets/search.webp" alt="Resultados de todo el equipo mientras se escribe un nombre"></picture><br><b>Búsqueda</b><br>Mientras escribe, en una carpeta o en todo el equipo, con filtros por tipo, tamaño y fecha, y dentro de los archivos (<a href="docs/search.md">sintaxis de búsqueda</a>, en inglés).</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/shelf-dark.webp"><img src=".github/assets/shelf.webp" alt="Copiando dos archivos de la bandeja a la carpeta abierta"></picture><br><b>Bandeja</b><br>Reúna archivos de varias carpetas y suéltelos todos juntos en su destino.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/workspaces-dark.webp"><img src=".github/assets/workspaces.webp" alt="Cambiando de espacio de trabajo en la parte inferior de la barra lateral"></picture><br><b>Espacios de trabajo</b><br>Un grupo de pestañas guardado como un icono. Un clic cambia a otro grupo.</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/context-menu-dark.webp"><img src=".github/assets/context-menu.webp" alt="El menú contextual de Arke"></picture><br><b>Un menú contextual rápido</b><br>En el orden que usted elija y con sus propios programas y scripts. El menú completo de Windows está a un clic.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/themes-dark.webp"><img src=".github/assets/themes.webp" alt="Configuración del tema y del color de énfasis, claro y oscuro"></picture><br><b>Sus colores</b><br>Temas claro, oscuro, gris oscuro y negro, colores de énfasis y un tinte o una imagen de fondo.</td>
  </tr>
</table>

- **Barra lateral**: favoritos en grupos y sus pestañas, ahí o en la parte superior.
- **Vistas**: Detalles, Lista, iconos, columnas y Fotos. Cada carpeta recuerda su vista, su orden, sus
  grupos y sus columnas.
- **Archivos**: tareas que se pueden pausar una por una, deshacer y rehacer, y cambio de nombre por
  lotes.
- **Lugares**: recursos de red que fallan rápido cuando están sin conexión y reciben muchos archivos
  pequeños a la vez, estado de OneDrive, teléfonos, SFTP, WebDAV y FTP (experimental), y archivos zip, 7z, tar y RAR.
- **Windows**: opcionalmente abre las carpetas en lugar del Explorador de archivos, y los scripts y
  lanzadores pueden comunicarse con él ([integración](docs/integration.md), en inglés).
- **Teclado y lectores de pantalla**: se puede llegar a todo con el teclado, todos los atajos se
  pueden cambiar ([guía de teclado](docs/keyboard.md), en inglés) y funciona con lectores de pantalla
  (comprobado con NVDA).

[Todas las características](docs/features.md) (en inglés) · [Registro de cambios](CHANGELOG.md)

## Rendimiento

<p align="center"><img src=".github/assets/responsive.gif" alt="Arke en una carpeta de 100 000 archivos: se desplaza, invierte el orden y abre la búsqueda mientras la lista, y luego informa de un servidor sin conexión mientras la navegación continúa (tiempo real)"></p>

Lado a lado, en el mismo PC y con los mismos archivos, cronometrado desde que se pulsa la tecla (los
cronómetros muestran segundos reales):

<p align="center"><img src=".github/assets/copy-compare.gif" alt="Copia de una carpeta de 20 011 archivos (154 MB) a otra carpeta: Arke en 22,2 s, el Explorador de archivos en 208,1 s (velocidad 8×; los cronómetros muestran segundos reales)"><br><sub>Copiar 20 011 archivos (154 MB) a otra carpeta · velocidad 8×</sub></p>

<p align="center"><img src=".github/assets/delete-compare.gif" alt="Envío de una carpeta de 20 011 archivos a la Papelera de reciclaje: Arke en 0,2 s, el Explorador de archivos en 22,0 s (velocidad 2×; los cronómetros muestran segundos reales)"><br><sub>Enviar esa carpeta a la Papelera de reciclaje · velocidad 2×</sub></p>

<p align="center"><img src=".github/assets/search-compare.gif" alt="Búsqueda de mintty.exe en todo C:, fuera de las carpetas que indexa la Búsqueda de Windows: Arke lo encuentra en 3,4 s, el Explorador de archivos no da resultado tras 90 s (velocidad 6×; los cronómetros muestran segundos reales)"><br><sub>Encontrar un archivo en cualquier parte de C: · velocidad 6×</sub></p>

| | Arke 0.14 | Para comparar |
| --- | --- | --- |
| Copiar 20 011 archivos (154 MB) a otra carpeta | 22,2 s | Explorador de archivos: 208,1 s |
| Enviar una carpeta de 20 011 archivos a la Papelera de reciclaje | 0,2 s | Explorador de archivos: 22,0 s |
| Eliminar definitivamente una carpeta de 20 011 archivos (Shift+Delete) | 9,1 s | Explorador de archivos: 35,3 s |
| Mover 20 000 archivos a otra carpeta de la misma unidad | 33,6 s | Explorador de archivos: 82,1 s |
| Extraer 10 019 archivos de un ZIP | 7,7 s | Explorador de archivos: 120,2 s |
| Copiar 2050 archivos pequeños a un recurso compartido de red‡ | 21,8 s | Explorador de archivos: 85,5 s |
| Copiar un registro de texto de 1 GB a un recurso compartido de red‡ | 15,8 s | Explorador de archivos: 46,0 s |
| Encontrar un archivo en cualquier parte de C:\* | 3,4 s | Explorador de archivos: sin resultado tras 90 s |
| Abrir una carpeta con 1 000 000 de archivos† | 2,5 s, 319 MB | File Pilot 0.8.5: 3,1 s, 667 MB · Explorador de archivos: 5,7 s |
| Indexar desde cero una unidad ReFS (1,3 millones de elementos) | 10,2 s | Everything 1.4.1: 118 s |

Todo en un mismo PC con antivirus gestionado por la empresa, que ralentiza todos los programas. Solo con
Microsoft Defender las diferencias son menores: [cifras de otro PC](docs/benchmarks.md#with-microsoft-defender-alone) (en inglés).<br>
\* Fuera de las carpetas que indexa la Búsqueda de Windows; dentro de ellas, el Explorador de
archivos es mucho más rápido.<br>
† La ventana de Arke tardó de 2 a 4 s en aparecer en cada inicio mientras el antivirus la revisaba.
Desde que aparece la ventana hasta la lista completa: Arke 0,3 s, File Pilot 2,7 s, Explorador de
archivos 5,3 s.<br>
‡ Un recurso compartido de Windows en un portátil por Wi-Fi (unos 20 MB/s). Arke copia varios archivos
a la vez y pide compresión SMB, que ayuda sobre todo con el texto; los archivos ya comprimidos
ganan menos.<br>
[Cómo se midió](docs/benchmarks.md) (en inglés)

## Instalación

Ambas descargas son el mismo Arke, con las mismas funciones y actualizaciones:

- **Instalador**: agrega Arke al menú Inicio y a Configuración › Aplicaciones, para su cuenta sin
  aprobación de administrador o para todos los usuarios.
- **Portable**: un único exe que funciona desde cualquier carpeta. Configuración › Acerca de Arke
  y actualizaciones › **Quitar Arke de este equipo** lo elimina.

Con [Scoop](https://scoop.sh), que además lo mantiene actualizado:

```bash
scoop bucket add arke https://github.com/Koimsurai/scoop-bucket
scoop install arke/arke
```

Arke consulta GitHub en busca de una versión nueva aproximadamente una vez por hora e instala solo
archivos firmados con su propia clave. Los exe no tienen firma de código para Windows, así que
SmartScreen puede pedir confirmación la primera vez ([paso a paso](https://arke.page/es/docs)).

### Versión preliminar para Linux

Arke también funciona en Linux, por ahora como versión preliminar que sale con las versiones candidatas
(RC): X11 y Wayland, x86_64 y ARM64. Este comando lo instala en su carpeta personal, sin root:

```bash
curl -fsSL https://github.com/Koimsurai/Arke/releases/latest/download/install.sh | sh
```

[Paquetes, distribuciones y lo que ya funciona](https://github.com/Koimsurai/Arke/issues/65) (en inglés)

## Preguntas frecuentes

<details>
<summary><b>¿Me afecta la AGPL si solo lo uso, en casa o en el trabajo?</b></summary>

No. La licencia solo añade obligaciones cuando distribuye un Arke modificado (o lo ofrece a través de
una red); usarlo, incluso dentro de una empresa, no conlleva ninguna.

</details>

<details>
<summary><b>¿Qué cambia en mi sistema y cómo lo elimino?</b></summary>

Nada, a menos que usted lo pida. El instalador, el servicio de búsqueda opcional y el ajuste opcional
«Abrir carpetas en Arke» escriben en el registro, y cada uno se deshace al quitarlo o desactivarlo.
[What Arke changes on your system](docs/system-changes.md) (en inglés) enumera cada clave y cada
archivo. Configuración › Acerca de Arke y actualizaciones › **Quitar Arke de este equipo** lo elimina todo.

</details>

<details>
<summary><b>¿Por qué me avisa SmartScreen o mi antivirus?</b></summary>

Los exe no tienen firma de código, y un exe nuevo sin firmar no tiene reputación en SmartScreen. Cada
versión incluye sumas de comprobación SHA-256 y un análisis de VirusTotal,
`gh attestation verify arke-<version>.exe -R Koimsurai/Arke` confirma que un exe fue compilado por el
flujo de trabajo de publicación de este repositorio, y también puede compilarlo usted mismo desde el
código fuente.

Algunos antivirus bloquean cada versión nueva hasta que la permite. Si detiene la versión nueva tras
una actualización, Arke restituye la versión que tenía y se lo indica; permita `arke.exe` y actualice
de nuevo.

</details>

<details>
<summary><b>¿Habrá una versión para Linux o macOS?</b></summary>

Para Linux hay una [versión preliminar](#versión-preliminar-para-linux). La de macOS vendrá después: una
primera investigación muestra que Arke puede funcionar allí, pero todavía no hay fecha
([estado actual](https://github.com/Koimsurai/Arke/discussions/1314)).

</details>

## Lo que Arke no hará

Estas peticiones se repiten y la respuesta ya está decidida; [los motivos y qué usar en su
lugar](docs/what-arke-wont-do.md) (en inglés).

- **Complementos que se ejecuten dentro de Arke.** Otros programas trabajan con él mediante la
  [API de integración](docs/integration.md) (en inglés).
- **Meter código en otros programas de forma predeterminada.** Reemplazar sus cuadros de diálogo Abrir y
  Guardar lo exigiría; [estado actual](https://github.com/Koimsurai/Arke/discussions/1288).
- **Ejecutarse como administrador por su cuenta.** Solo la operación que lo necesita lo pide.
- **Soporte especial para un solo programa.**
- **El menú contextual propio de Windows** en lugar del de Arke. Los elementos de otros programas también
  están en el menú de Arke, todos en el primer nivel si lo prefiere.
- **Acceso a la red que usted no pidió**, ni telemetría.
- **Un navegador web** dentro de Arke.
- **Un ajuste para cada preferencia**, ni **nada que haga Arke más lento**.
- **Pull requests**, hasta más o menos la versión 1.0.

## Comentarios

**Configuración › Acerca de Arke y actualizaciones › Informar de un problema** rellena una incidencia con
sus versiones, los ajustes principales y las últimas líneas del registro, sin los nombres de su
cuenta, equipo, servidor ni archivos. También indica cómo está instalado Arke (con los nombres de
carpeta ocultos) y su uso de memoria, los antivirus que muestra Seguridad de Windows y si están
activos, los filtros antivirus del sistema de archivos y, de cada unidad, el tipo, el sistema de
archivos, si es Dev Drive, el bloqueo de BitLocker y el espacio libre (etiquetas ocultas). Verá el
texto exacto antes de enviar nada. Si Arke no inicia, el registro está en
`%LOCALAPPDATA%\Arke\arke.log` (en Linux, `~/.local/state/arke/arke.log`). Las ideas y las correcciones de redacción también son bienvenidas
como [incidencias](https://github.com/Koimsurai/Arke/issues).

## Apoyar a Arke

Arke es gratuito y de código abierto, no tiene versión de pago y todas las funciones son para todos. Si
quieres dar las gracias, puedes hacerlo en [Ko-fi](https://ko-fi.com/koimsurai) o en
[爱发电 (Afdian)](https://afdian.com/a/koimsurai), que acepta WeChat Pay y Alipay. El dinero se destina solo a las herramientas de IA con las que se desarrolla Arke y a equipos
para probarlo. No desbloquea nada, y no aportar está perfectamente bien.

## Compilar desde el código fuente

Necesita Windows 10 u 11, las herramientas de compilación de MSVC y rustup.

```bash
cargo arke                     # run
cargo nextest run --workspace  # tests
```

[CONTRIBUTING.md](CONTRIBUTING.md) (en inglés) recoge las convenciones y el proceso de publicación, y
[docs/architecture.md](docs/architecture.md) (en inglés) cómo está organizado el código.

## Política de firma de código (Code signing policy)

Arke está solicitando la firma de código a SignPath Foundation. Las versiones publicadas todavía no
están firmadas.

Cuando se apruebe: Free code signing provided by [SignPath.io](https://about.signpath.io/), certificate by
[SignPath Foundation](https://signpath.org/) (firma de código gratuita de SignPath.io, certificado
emitido por SignPath Foundation).

- Commits y revisión: [Koimsurai](https://github.com/Koimsurai)
- Aprobación: [Koimsurai](https://github.com/Koimsurai)

Solo se firmarán los exe que compile el flujo de publicación de este repositorio en GitHub Actions a
partir de un commit con etiqueta, y yo apruebo a mano cada versión antes de firmarla.

## Privacidad

Arke no recopila ni envía ningún dato sobre usted ni sobre sus archivos. Solo se conecta a internet
para consultar GitHub en busca de una versión nueva (se puede desactivar), para descargarla y para
acceder a las ubicaciones de red que usted mismo abre
([detalles](docs/system-changes.md#network-access), en inglés).

## Agradecimientos

Arke está construido sobre [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui), el
framework de interfaz del editor Zed. La sintaxis de búsqueda sigue a
[Everything](https://www.voidtools.com/), el aspecto debe mucho a la aplicación
[Files](https://files.community/), y la barra lateral de pestañas es un guiño al navegador Arc.
Gracias a la comunidad de [LINUX DO](https://linux.do).

Arke fue la aplicación recomendada en [Windows Weekly 1013](https://twit.tv/shows/windows-weekly/episodes/1013)
y han hablado de él [Thurrott](https://www.thurrott.com/windows/windows-11/344630/tip-get-this-free-rust-based-file-explorer-replacement),
[Neowin](https://www.neowin.net/news/all-new-windows-11-file-explorer-shows-insane-speed-feats-vs-official-microsoft-app/),
[Wccftech](https://wccftech.com/this-free-rust-based-windows-11-file-explorer-alternative-sends-20000-files-to-the-recycle-bin-in-just-0-2-seconds-over-200x-faster-than-microsofts-own/),
[Mado no Mori](https://forest.watch.impress.co.jp/docs/review/2163895.html) (en japonés),
[WinFuture](https://winfuture.de/news,163197.html) (en alemán),
[IT-Connect](https://www.it-connect.fr/arke-alternative-explorateur-fichiers-windows/) (en francés) y el
[boletín tecnológico n.º 420 de Ruan Yifeng](https://www.ruanyifeng.com/blog/2026/11/weekly-issue-420.html)
(en chino). Figura en [awesome-rust](https://github.com/rust-unofficial/awesome-rust),
[awesome-gpui](https://github.com/zed-industries/awesome-gpui) y en
[AlternativeTo](https://alternativeto.net/software/arke/about/).

## El nombre

En la mitología griega, Arke es la hermana gemela de Iris, diosa del arcoíris y mensajera de los dioses.
Al principio quería llamarlo Iris: rápida, hermosa y siempre llevando cosas de un lugar a otro. Pero a
Iris ya la conoce todo el mundo. Arke también tenía alas relucientes, hasta que se puso del lado de los
titanes y Zeus se las quitó. Hay quien dice que es el segundo arcoíris, más tenue, junto al de su
hermana; búsquela la próxima vez que vea uno doble. El nombre es también un guiño al navegador Arc.

## Evolución de las estrellas

<a href="https://www.star-history.com/#Koimsurai/Arke&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=Koimsurai/Arke&type=Date&theme=dark">
    <img src="https://api.star-history.com/svg?repos=Koimsurai/Arke&type=Date" alt="Estrellas de Arke en GitHub a lo largo del tiempo">
  </picture>
</a>

## Licencia

[AGPL-3.0](LICENSE). Los avisos de terceros están en [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md),
y los textos de licencia de las dependencias en [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).

Puede hacer un fork de Arke y modificarlo. Si publica una versión modificada, conserve el aviso de
copyright, indique que está modificada y dele un nombre y un logotipo propios: consulte
[NOTICE](NOTICE) y [TRADEMARK.md](TRADEMARK.md).

Copyright © 2026 Koimsurai ([NOTICE](NOTICE))
