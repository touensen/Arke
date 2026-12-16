<p align="center"><img src="crates/app/assets/brand/arke.svg" width="96" alt="Logotipo de Arke"></p>

<h1 align="center">Arke</h1>

<p align="center"><b>Un explorador de archivos para Windows que nunca se congela.</b><br>
Renderizado por GPU, escrito en Rust, un único exe pequeño.</p>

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

¿No sabe cuál elegir? La mayoría de los PC son x64.

[Todas las versiones](https://github.com/Koimsurai/Arke/releases) · [Scoop](#instalación) · [Versión preliminar para Linux](#versión-preliminar-para-linux)

</div>

> [!IMPORTANT]
> Arke solo se publica aquí, en [GitHub Releases](https://github.com/Koimsurai/Arke/releases), y en el [bucket de Scoop](https://github.com/Koimsurai/scoop-bucket), con una réplica en [SourceForge](https://sourceforge.net/projects/arke/). Los demás sitios de descarga no son míos y sus archivos no coinciden con las versiones oficiales; `arke-explorer.com` y `github.com/arke-file-explorer` [distribuyen malware](https://github.com/Koimsurai/Arke/issues/1034). Cada versión incluye sumas SHA-256 para comprobarlo, y Arke nunca pide permisos de administrador al abrirse por primera vez.

<table align="center">
  <tr>
    <td align="center" width="25%"><h3>0,2 s</h3>20 000 archivos a la Papelera de reciclaje<br><sub>Explorador de archivos: 47 s</sub></td>
    <td align="center" width="25%"><h3>0,7 s</h3>para abrir una carpeta de 100 000 archivos<br><sub>Explorador de archivos: 2–3 s</sub></td>
    <td align="center" width="25%"><h3>10 s</h3>para indexar un disco de 4 millones de archivos<br><sub>Everything: 21 s</sub></td>
    <td align="center" width="25%"><h3>0</h3>telemetría, cuentas<br>ni anuncios<br><sub>gratis y de código abierto</sub></td>
  </tr>
</table>

## Por qué Arke

- **Sigue respondiendo.** El listado, la ordenación, las miniaturas, la búsqueda y las operaciones
  con archivos se ejecutan fuera del hilo de la interfaz. Un recurso de red sin conexión o una
  carpeta con 100 000 archivos no le impiden desplazarse, escribir ni cambiar de pestaña.
- **Lo encuentra todo, al instante.** Arke mantiene un índice de nombres de archivo de sus unidades
  locales, al día en cuanto lo abre.
- **Está pensado para muchas carpetas a la vez.** Pestañas en una barra lateral vertical, espacios de
  trabajo y dos paneles que navegan sincronizados o comparan su contenido.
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
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/split-view-dark.webp"><img src=".github/assets/split-view.webp" alt="Una pestaña dividida en dos paneles, detalles a la izquierda e iconos a la derecha"></picture><br><b>Vista dividida</b><br>Dos paneles en una pestaña que navegan sincronizados o comparan su contenido.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/quick-look-dark.webp"><img src=".github/assets/quick-look.webp" alt="La vista rápida mostrando un archivo Markdown"></picture><br><b>Vista rápida</b><br>Con la barra espaciadora se ve una vista previa de imágenes, archivos raw de cámara, PDF, Office, Markdown, código, archivos comprimidos, vídeos y audio.</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/context-menu-dark.webp"><img src=".github/assets/context-menu.webp" alt="El menú contextual de Arke"></picture><br><b>Un menú contextual rápido</b><br>El propio de Arke, con el menú completo de Windows a un clic.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/themes-dark.webp"><img src=".github/assets/themes.webp" alt="Configuración del tema y del color de énfasis, claro y oscuro"></picture><br><b>Sus colores</b><br>Temas claro, oscuro y gris oscuro, colores de énfasis y un tinte o una imagen de fondo.</td>
  </tr>
</table>

- **Búsqueda**: mientras escribe, en una carpeta o en todo el equipo, con filtros por tipo, tamaño y
  fecha, y dentro de los archivos ([sintaxis de búsqueda](docs/search.md), en inglés).
- **Vistas**: Detalles, Lista, iconos, columnas y Fotos. Cada carpeta recuerda su vista, su orden, sus
  grupos y sus columnas.
- **Archivos**: tareas que se pueden pausar una por una, deshacer y rehacer, cambio de nombre por lotes
  y una bandeja para reunir archivos.
- **Lugares**: recursos de red que fallan rápido cuando están sin conexión y reciben muchos archivos
  pequeños a la vez, estado de OneDrive, teléfonos, SFTP y WebDAV (experimental), y archivos zip, 7z, tar y RAR.
- **Windows**: opcionalmente abre las carpetas en lugar del Explorador de archivos, y los scripts y
  lanzadores pueden comunicarse con él ([integración](docs/integration.md), en inglés).
- **Teclado y lectores de pantalla**: se puede llegar a todo con el teclado, todos los atajos se
  pueden cambiar ([guía de teclado](docs/keyboard.md), en inglés) y funciona con lectores de pantalla
  (comprobado con NVDA).

[Todas las características](docs/features.md) (en inglés) · [Registro de cambios](CHANGELOG.md)

## Rendimiento

<p align="center"><img src=".github/assets/responsive.gif" alt="Arke abriendo una carpeta con 100 000 archivos, desplazándola, reordenándola y filtrándola a la vez, y luego informando de un servidor sin conexión en menos de un segundo mientras la navegación continúa (tiempo real)"></p>

<table>
  <tr>
    <td width="50%" valign="top"><img src=".github/assets/search-compare.gif" alt="Búsqueda de un archivo en todo C: en el Explorador de archivos, Files y Arke (velocidad 3×; el cronómetro muestra segundos reales)"><br>Encontrar un archivo en C: con el Explorador de archivos, Files y Arke</td>
    <td width="50%" valign="top"><img src=".github/assets/delete-compare.gif" alt="Envío de la misma carpeta de 20 000 archivos (2,48 GB) a la Papelera de reciclaje: Arke en 0,2 s, el Explorador de archivos en 47,3 s, y luego su restauración desde la Papelera de reciclaje (velocidad 5×; los cronómetros muestran segundos reales)"><br>20 000 archivos a la Papelera de reciclaje con Arke y con el Explorador de archivos</td>
  </tr>
</table>

| | Arke | Para comparar |
| --- | --- | --- |
| Crear desde cero el índice de todo el disco (unos 4 millones de archivos) | unos 10 s, unos 130 MB de memoria después | Everything 1.4.1: 21 s, unos 400 MB |
| Encontrar un archivo en cualquier parte de C: | los resultados aparecen al escribir | Files 4.3: unos 26 s · Explorador de archivos: sin resultado tras 30 s* |
| Abrir una carpeta con 100 000 archivos | unos 0,7 s, 128 MB | File Pilot 0.8.5: 1,0–1,4 s, 563 MB · Explorador de archivos: 2–3 s |
| Enviar 20 000 archivos (2,48 GB) a la Papelera de reciclaje | 0,2 s | Explorador de archivos: 47,3 s |

\* Fuera de las carpetas que indexa la Búsqueda de Windows; dentro de ellas, el Explorador de
archivos es mucho más rápido.
[Cómo se midió](docs/benchmarks.md) (en inglés)

## Instalación

Ambas descargas son el mismo Arke, con las mismas funciones y actualizaciones:

- **Instalador**: agrega Arke al menú Inicio y a Configuración › Aplicaciones, para su cuenta sin
  aprobación de administrador o para todos los usuarios.
- **Portable**: un único exe que funciona desde cualquier carpeta. Configuración › Acerca de y
  actualizaciones › **Quitar Arke de este equipo** lo elimina.

Con [Scoop](https://scoop.sh), que además lo mantiene actualizado:

```bash
scoop bucket add arke https://github.com/Koimsurai/scoop-bucket
scoop install arke/arke
```

Arke consulta GitHub en busca de una versión nueva aproximadamente una vez por hora e instala solo
archivos firmados con su propia clave. Los exe no tienen firma de código para Windows, así que
SmartScreen puede pedir confirmación la primera vez.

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
archivo. Configuración › Acerca de y actualizaciones › **Quitar Arke de este equipo** lo elimina todo.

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

**Configuración › Acerca de y actualizaciones › Informar de un problema** rellena una incidencia con
sus versiones, los ajustes principales y las últimas líneas del registro, sin los nombres de su
cuenta, equipo, servidor ni archivos. También indica cómo está instalado Arke (con los nombres de
carpeta ocultos) y su uso de memoria, los antivirus que muestra Seguridad de Windows y si están
activos, los filtros antivirus del sistema de archivos y, de cada unidad, el tipo, el sistema de
archivos, si es Dev Drive, el bloqueo de BitLocker y el espacio libre (etiquetas ocultas). Verá el
texto exacto antes de enviar nada. Si Arke no inicia, el registro está en
`%LOCALAPPDATA%\Arke\arke.log`. Las ideas y las correcciones de redacción también son bienvenidas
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

## Política de firma de código

Free code signing provided by [SignPath.io](https://about.signpath.io/), certificate by
[SignPath Foundation](https://signpath.org/) (firma de código gratuita de SignPath.io, certificado
emitido por SignPath Foundation). Commits, revisión y aprobación:
[Koimsurai](https://github.com/Koimsurai). Solo se firman los exe que compila el flujo de publicación
de este repositorio en GitHub Actions a partir de un commit con etiqueta, y cada versión se aprueba a
mano antes de firmarla.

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

Copyright © 2026 Koimsurai ([NOTICE](NOTICE))
