<p align="center"><img src="crates/app/assets/brand/arke.svg" width="96" alt="Logotipo do Arke"></p>

<h1 align="center">Arke</h1>

<p align="center"><b>Um explorador de arquivos para Windows que nunca trava.</b><br>
Renderizado pela GPU, escrito em Rust, um único exe pequeno.</p>

<p align="center">
  <a href="https://github.com/Koimsurai/Arke/releases"><img src="https://img.shields.io/github/v/release/Koimsurai/Arke?label=version&color=c2410c" alt="Última versão"></a>
  <a href="https://github.com/Koimsurai/Arke/stargazers"><img src="https://img.shields.io/github/stars/Koimsurai/Arke?style=flat&label=stars&color=c2410c" alt="Estrelas no GitHub"></a>
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011-c2410c" alt="Windows 10 e 11">
  <a href="#prévia-para-linux"><img src="https://img.shields.io/badge/Linux-beta-c2410c" alt="Linux (beta)"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-c2410c" alt="AGPL-3.0"></a>
</p>

<p align="center">
  <a href="https://trendshift.io/repositories/358399"><picture><source media="(prefers-color-scheme: dark)" srcset="https://trendshift.io/api/badge/trendshift/repositories/358399/daily?language=Rust&theme=dark"><img src="https://trendshift.io/api/badge/trendshift/repositories/358399/daily?language=Rust" width="250" height="55" alt="Trendshift: nº 1 do dia entre os repositórios em Rust"></picture></a>
  <a href="https://upstar.dev/r/Koimsurai/Arke"><picture><source media="(prefers-color-scheme: dark)" srcset="https://upstar.dev/badge/Koimsurai/Arke/award/windows-dark.svg"><img src="https://upstar.dev/badge/Koimsurai/Arke/award/windows.svg" width="250" height="55" alt="Upstar, Windows: nº 1 em ascensão da semana"></picture></a>
</p>

<p align="center"><a href="README.md">English</a> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.zh-TW.md">繁體中文</a> · <a href="README.ja.md">日本語</a> · <a href="README.de.md">Deutsch</a> · <a href="README.es.md">Español</a> · <b>Português (Brasil)</b> · <a href="README.ru.md">Русский</a> · <a href="README.fr.md">Français</a> · <a href="README.ko.md">한국어</a></p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/assets/hero-dark.webp">
  <img src=".github/assets/hero.webp" alt="Arke exibindo uma pasta com o painel de visualização e o menu de contexto">
</picture>

<div align="center">

### Download

| | x64 | ARM64 |
| --- | --- | --- |
| **Instalador** | [arke-setup.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-setup.exe) | [arke-arm64-setup.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-arm64-setup.exe) |
| **Portátil** | [arke.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke.exe) | [arke-arm64.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-arm64.exe) |

Não sabe qual escolher? A maioria dos PCs é x64.

[Todas as versões](https://github.com/Koimsurai/Arke/releases) · [Scoop](#instalação) · [Prévia para Linux](#prévia-para-linux)

</div>

> [!IMPORTANT]
> O Arke só é publicado aqui, no [GitHub Releases](https://github.com/Koimsurai/Arke/releases), e no [bucket do Scoop](https://github.com/Koimsurai/scoop-bucket), com um espelho no [SourceForge](https://sourceforge.net/projects/arke/). Outros sites de download não são meus, e os arquivos deles não correspondem às versões oficiais; `arke-explorer.com` e `github.com/arke-file-explorer` [distribuem malware](https://github.com/Koimsurai/Arke/issues/1034). Cada versão traz somas SHA-256 para conferir, e o Arke nunca pede permissão de administrador na primeira vez que é aberto.

<table align="center">
  <tr>
    <td align="center" width="25%"><h3>0,2 s</h3>20.000 arquivos para a Lixeira<br><sub>Explorador de Arquivos: 47 s</sub></td>
    <td align="center" width="25%"><h3>0,7 s</h3>para abrir uma pasta com 100.000 arquivos<br><sub>Explorador de Arquivos: 2–3 s</sub></td>
    <td align="center" width="25%"><h3>10 s</h3>para indexar um disco com 4 milhões de arquivos<br><sub>Everything: 21 s</sub></td>
    <td align="center" width="25%"><h3>0</h3>telemetria, contas<br>ou anúncios<br><sub>gratuito e de código aberto</sub></td>
  </tr>
</table>

## Por que o Arke

- **Ele continua respondendo.** Listagem, ordenação, miniaturas, pesquisa e operações com arquivos
  rodam fora da thread da interface. Um compartilhamento de rede offline ou uma pasta com 100.000
  arquivos não impede você de rolar, digitar ou trocar de guia.
- **Ele encontra qualquer coisa, na hora.** O Arke mantém um índice de nomes de arquivo dos seus
  discos locais, atualizado assim que você o abre.
- **Foi feito para várias pastas ao mesmo tempo.** Guias em uma barra lateral vertical, espaços de
  trabalho e dois painéis que navegam em sincronia ou comparam seus conteúdos.
- **É seguro para o seu sistema.** Nada muda no Windows a menos que você peça ([o que pode mudar e
  como é desfeito](docs/system-changes.md), em inglês). As extensões de shell de outros programas
  rodam em um processo separado, então uma extensão com defeito não derruba o Arke.

Se o Arke é útil para você, uma ⭐ no GitHub ajuda outras pessoas a encontrá-lo.

## Recursos

<table>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/layout-editor-dark.webp"><img src=".github/assets/layout-editor.webp" alt="Arrastando o botão Excluir da barra de ferramentas para a lixeira do editor de layout"></picture><br><b>Editor de layout</b><br>Arraste os botões da barra de ferramentas e as seções da barra lateral direto na janela, e oculte o que você não usa.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/photos-dark.webp"><img src=".github/assets/photos.webp" alt="Rolando pela exibição de fotos, com os meses e os anos ao lado"></picture><br><b>Exibição de fotos</b><br>Imagens no formato original, sem cortes, com os meses e os anos ao lado.</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/split-view-dark.webp"><img src=".github/assets/split-view.webp" alt="Uma guia dividida em dois painéis, detalhes à esquerda e ícones à direita"></picture><br><b>Exibição dividida</b><br>Dois painéis em uma guia que navegam em sincronia ou comparam seus conteúdos.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/quick-look-dark.webp"><img src=".github/assets/quick-look.webp" alt="Visualização rápida exibindo um arquivo Markdown"></picture><br><b>Visualização rápida</b><br>O Espaço mostra uma prévia de imagens, arquivos raw de câmera, PDF, Office, Markdown, código, arquivos compactados, vídeos e áudio.</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/context-menu-dark.webp"><img src=".github/assets/context-menu.webp" alt="Menu de contexto do Arke"></picture><br><b>Um menu de contexto rápido</b><br>O do próprio Arke, com o menu completo do Windows a um clique de distância.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/themes-dark.webp"><img src=".github/assets/themes.webp" alt="Configurações de tema e cor de destaque, claro e escuro"></picture><br><b>Suas cores</b><br>Temas claro, escuro e cinza escuro, cores de destaque e um matiz ou imagem de fundo.</td>
  </tr>
</table>

- **Pesquisa**: enquanto você digita, em uma pasta ou em todo o computador, com filtros de tipo,
  tamanho e data, e dentro de arquivos ([sintaxe de pesquisa](docs/search.md), em inglês).
- **Exibições**: Detalhes, Lista, ícones, colunas e Fotos. Cada pasta lembra a própria exibição,
  classificação, agrupamento e colunas.
- **Arquivos**: tarefas que você pode pausar uma a uma, desfazer e refazer, renomeação em lote e uma
  prateleira para reunir arquivos.
- **Locais**: compartilhamentos de rede que falham rápido quando estão offline e recebem muitos
  arquivos pequenos ao mesmo tempo, status do OneDrive, celulares, SFTP e WebDAV (experimental), e arquivos zip, 7z, tar e RAR.
- **Windows**: opcionalmente abre as pastas no lugar do Explorador de Arquivos, e scripts e
  lançadores podem se comunicar com ele ([integração](docs/integration.md), em inglês).
- **Teclado e leitores de tela**: tudo pode ser alcançado pelo teclado, todos os atalhos podem ser
  alterados ([guia de teclado](docs/keyboard.md), em inglês) e funciona com leitores de tela
  (verificado com o NVDA).

[Todos os recursos](docs/features.md) (em inglês) · [Changelog](CHANGELOG.md)

## Desempenho

<p align="center"><img src=".github/assets/responsive.gif" alt="Arke abrindo uma pasta com 100.000 arquivos, rolando, reordenando e filtrando ao mesmo tempo, e depois informando um servidor offline em menos de um segundo enquanto a navegação continua (tempo real)"></p>

<table>
  <tr>
    <td width="50%" valign="top"><img src=".github/assets/search-compare.gif" alt="Pesquisando um arquivo em todo o C: no Explorador de Arquivos, no Files e no Arke (velocidade 3×; o cronômetro mostra segundos reais)"><br>Encontrando um arquivo no C: com o Explorador de Arquivos, o Files e o Arke</td>
    <td width="50%" valign="top"><img src=".github/assets/delete-compare.gif" alt="Enviando a mesma pasta de 20.000 arquivos (2,48 GB) para a Lixeira: Arke em 0,2 s, Explorador de Arquivos em 47,3 s, e depois restaurando-a da Lixeira (velocidade 5×; os cronômetros mostram segundos reais)"><br>20.000 arquivos para a Lixeira no Arke e no Explorador de Arquivos</td>
  </tr>
</table>

| | Arke | Para comparação |
| --- | --- | --- |
| Montar do zero o índice do disco inteiro (cerca de 4 milhões de arquivos) | cerca de 10 s, cerca de 130 MB de memória depois | Everything 1.4.1: 21 s, cerca de 400 MB |
| Encontrar um arquivo em qualquer lugar do C: | os resultados aparecem enquanto você digita | Files 4.3: cerca de 26 s · Explorador de Arquivos: nenhum resultado após 30 s* |
| Abrir uma pasta com 100.000 arquivos | cerca de 0,7 s, 128 MB | File Pilot 0.8.5: 1,0–1,4 s, 563 MB · Explorador de Arquivos: 2–3 s |
| Enviar 20.000 arquivos (2,48 GB) para a Lixeira | 0,2 s | Explorador de Arquivos: 47,3 s |

\* Fora das pastas que o Windows Search indexa; dentro delas, o Explorador de Arquivos é muito mais
rápido.
[Como isso foi medido](docs/benchmarks.md) (em inglês)

## Instalação

Os dois downloads são o mesmo Arke, com os mesmos recursos e atualizações:

- **Instalador**: adiciona o Arke ao menu Iniciar e a Configurações › Aplicativos, para a sua conta
  sem aprovação de administrador ou para todos os usuários.
- **Portátil**: um único exe que roda de qualquer pasta. Configurações › Sobre e atualizações ›
  **Remover o Arke deste computador** o remove.

Com o [Scoop](https://scoop.sh), que também o mantém atualizado:

```bash
scoop bucket add arke https://github.com/Koimsurai/scoop-bucket
scoop install arke/arke
```

O Arke consulta o GitHub por uma nova versão cerca de uma vez por hora e só instala arquivos
assinados com a própria chave. Os exes não têm assinatura de código para o Windows, então o
SmartScreen pode pedir confirmação na primeira vez.

### Prévia para Linux

O Arke também roda no Linux, por enquanto como uma prévia que sai com as versões candidatas (RC): X11 e
Wayland, x86_64 e ARM64. Este comando o instala na sua pasta pessoal, sem root:

```bash
curl -fsSL https://github.com/Koimsurai/Arke/releases/latest/download/install.sh | sh
```

[Pacotes, distribuições e o que já funciona](https://github.com/Koimsurai/Arke/issues/65) (em inglês)

## Perguntas frequentes

<details>
<summary><b>A AGPL me afeta se eu apenas usar o Arke, em casa ou no trabalho?</b></summary>

Não. A licença só acrescenta obrigações quando você distribui um Arke modificado (ou o oferece por
uma rede); usá-lo, inclusive dentro de uma empresa, não traz nenhuma.

</details>

<details>
<summary><b>O que ele altera no meu sistema e como removo?</b></summary>

Nada, a menos que você peça. O instalador, o serviço de pesquisa opcional e a configuração opcional
"Abrir pastas no Arke" gravam no registro, e cada um é desfeito quando você o remove ou desativa.
[What Arke changes on your system](docs/system-changes.md) (em inglês) lista cada chave e cada
arquivo. Configurações › Sobre e atualizações › **Remover o Arke deste computador** remove tudo.

</details>

<details>
<summary><b>Por que o SmartScreen ou meu antivírus emite um aviso?</b></summary>

Os exes não têm assinatura de código, e um exe novo sem assinatura não tem reputação no SmartScreen.
Cada versão vem com somas de verificação SHA-256 e uma análise do VirusTotal,
`gh attestation verify arke-<version>.exe -R Koimsurai/Arke` confirma que um exe foi compilado pelo
fluxo de trabalho de versões deste repositório, e você também pode compilá-lo a partir do
código-fonte por conta própria.

Alguns antivírus bloqueiam cada nova versão até que você a permita. Se ele impedir a nova versão
depois de uma atualização, o Arke restaura a versão que você tinha e avisa; permita o `arke.exe` e
atualize de novo.

</details>

<details>
<summary><b>Haverá uma versão para Linux ou macOS?</b></summary>

Para Linux há uma [prévia](#prévia-para-linux). A de macOS vem depois: uma primeira pesquisa mostra que o
Arke pode rodar lá, mas ainda não há data
([situação atual](https://github.com/Koimsurai/Arke/discussions/1314)).

</details>

## O que o Arke não vai fazer

Esses pedidos aparecem com frequência e a resposta já está definida; [os motivos e o que usar no
lugar](docs/what-arke-wont-do.md) (em inglês).

- **Plugins que rodam dentro do Arke.** Outros programas trabalham com ele pela
  [API de integração](docs/integration.md) (em inglês).
- **Colocar código em outros programas por padrão.** Substituir as caixas de diálogo Abrir e Salvar
  deles exigiria isso; [situação atual](https://github.com/Koimsurai/Arke/discussions/1288).
- **Rodar como administrador por conta própria.** Só a operação que precisa disso pede.
- **Suporte especial para um único programa.**
- **O menu de contexto do próprio Windows** no lugar do menu do Arke. Os itens de outros programas também
  estão no menu do Arke, todos no primeiro nível se você preferir.
- **Acesso à rede que você não pediu**, nem telemetria.
- **Um navegador web** dentro do Arke.
- **Uma configuração para cada preferência**, nem **qualquer coisa que deixe o Arke mais lento**.
- **Pull requests**, até mais ou menos a versão 1.0.

## Feedback

**Configurações › Sobre e atualizações › Relatar um problema** preenche uma issue com as suas
versões, as principais configurações e as últimas linhas do log, sem os nomes de conta, computador,
servidor e arquivos. Também informa como o Arke está instalado (com os nomes de pastas ocultos) e
o uso de memória, os antivírus que a Segurança do Windows lista e se estão ativos, os filtros
antivírus do sistema de arquivos e, de cada unidade, o tipo, o sistema de arquivos, se é Dev Drive,
o bloqueio do BitLocker e o espaço livre (rótulos ocultos). Você vê o texto exato antes de enviar.
Se o Arke não iniciar, o log está em `%LOCALAPPDATA%\Arke\arke.log`. Ideias e
correções de texto também são bem-vindas como [issues](https://github.com/Koimsurai/Arke/issues).

## Apoiar o Arke

O Arke é gratuito e de código aberto, não tem versão paga, e todos os recursos são para todos. Se quiser
agradecer, você pode fazer isso pelo [Ko-fi](https://ko-fi.com/koimsurai) ou pelo
[爱发电 (Afdian)](https://afdian.com/a/koimsurai), que aceita WeChat Pay e Alipay. O dinheiro vai apenas para as ferramentas de IA usadas no desenvolvimento do Arke e para máquinas
de teste. Ele não desbloqueia nada, e não contribuir não é problema nenhum.

## Compilar a partir do código-fonte

Você precisa do Windows 10 ou 11, das ferramentas de build do MSVC e do rustup.

```bash
cargo arke                     # run
cargo nextest run --workspace  # tests
```

O [CONTRIBUTING.md](CONTRIBUTING.md) (em inglês) traz as convenções e o processo de lançamento, e o
[docs/architecture.md](docs/architecture.md) (em inglês) como o código está organizado.

## Política de assinatura de código

Free code signing provided by [SignPath.io](https://about.signpath.io/), certificate by
[SignPath Foundation](https://signpath.org/) (assinatura de código gratuita da SignPath.io,
certificado emitido pela SignPath Foundation). Commits, revisão e aprovação:
[Koimsurai](https://github.com/Koimsurai). Só são assinados os exe que o fluxo de publicação deste
repositório no GitHub Actions compila a partir de um commit com tag, e cada versão é aprovada
manualmente antes de ser assinada.

## Privacidade

O Arke não coleta nem envia nenhum dado sobre você ou seus arquivos. Ele só se conecta à internet
para consultar o GitHub por uma nova versão (pode ser desativado), para baixá-la e para acessar os
locais de rede que você mesmo abre ([detalhes](docs/system-changes.md#network-access), em inglês).

## Agradecimentos

O Arke é construído sobre o [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui), o
framework de interface do editor Zed. A sintaxe de pesquisa segue o
[Everything](https://www.voidtools.com/), o visual deve muito ao aplicativo
[Files](https://files.community/), e a barra lateral de guias é uma homenagem ao navegador Arc.
Obrigado à comunidade [LINUX DO](https://linux.do).

O Arke foi o aplicativo indicado no [Windows Weekly 1013](https://twit.tv/shows/windows-weekly/episodes/1013)
e apareceu no [Thurrott](https://www.thurrott.com/windows/windows-11/344630/tip-get-this-free-rust-based-file-explorer-replacement),
no [Neowin](https://www.neowin.net/news/all-new-windows-11-file-explorer-shows-insane-speed-feats-vs-official-microsoft-app/),
no [Wccftech](https://wccftech.com/this-free-rust-based-windows-11-file-explorer-alternative-sends-20000-files-to-the-recycle-bin-in-just-0-2-seconds-over-200x-faster-than-microsofts-own/),
no [Mado no Mori](https://forest.watch.impress.co.jp/docs/review/2163895.html) (em japonês), no
[WinFuture](https://winfuture.de/news,163197.html) (em alemão), no
[IT-Connect](https://www.it-connect.fr/arke-alternative-explorateur-fichiers-windows/) (em francês) e no
[boletim semanal de tecnologia de Ruan Yifeng, edição 420](https://www.ruanyifeng.com/blog/2026/11/weekly-issue-420.html)
(em chinês). Está listado no [awesome-rust](https://github.com/rust-unofficial/awesome-rust), no
[awesome-gpui](https://github.com/zed-industries/awesome-gpui) e no
[AlternativeTo](https://alternativeto.net/software/arke/about/).

## O nome

Na mitologia grega, Arke é a irmã gêmea de Íris, deusa do arco-íris e mensageira dos deuses. No começo eu
queria chamá-lo de Iris: rápida, bonita e sempre levando coisas de um lugar para outro. Mas a Íris todo
mundo já conhece. Arke também tinha asas cintilantes, até ficar do lado dos titãs e Zeus tirá-las dela.
Há quem diga que ela é o segundo arco-íris, mais fraco, ao lado do da irmã; procure por ela na próxima
vez que vir um duplo. O nome também é uma homenagem ao navegador Arc.

## Evolução das estrelas

<a href="https://www.star-history.com/#Koimsurai/Arke&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=Koimsurai/Arke&type=Date&theme=dark">
    <img src="https://api.star-history.com/svg?repos=Koimsurai/Arke&type=Date" alt="Estrelas do Arke no GitHub ao longo do tempo">
  </picture>
</a>

## Licença

[AGPL-3.0](LICENSE). Os avisos de terceiros estão em [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md),
e os textos de licença das dependências em [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).

Copyright © 2026 Koimsurai ([NOTICE](NOTICE))
