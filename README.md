# Peep

Salas temporárias para compartilhar tela e câmera entre amigos, self-hosted.
Entra por um código curto (`KJ7-29F`), compartilha em até 1080p60, e a sala
some sozinha quando todo mundo sai. A voz continua no Discord.

Stack: [LiveKit](https://livekit.io) (SFU + TURN) · room-api em Go ·
frontend SvelteKit · app nativo de Windows e Linux em Rust (GPUI + SDK Rust
do LiveKit).
Especificação completa: [`docs/PRD.md`](docs/PRD.md).

| Caminho | O quê |
|---|---|
| [`apps/api`](apps/api) | room-api (Go): códigos de sala e tokens LiveKit |
| [`apps/web`](apps/web) | frontend SvelteKit (site, admin e salas no navegador) |
| [`apps/native`](apps/native) | app nativo de Windows e Linux (Rust) |
| [`infra`](infra) | docker-compose para Coolify, LiveKit, Traefik — ver [`infra/README.md`](infra/README.md) |

## Segredos

Nada sensível fica no repositório. Servidor: variáveis de ambiente
(`infra/.env.example`). A **chave de acesso ao servidor** é fornecida por quem
hospeda o Peep; não é o código de uma sala. A engrenagem permite alterar a chave
e a URL da API no app e no site, sem reinstalar.
Somente **Salvar** aplica as alterações; **Cancelar** preserva a configuração.
Os nomes técnicos `INVITE_SECRET`, `peep.secret` e `inviteSecret` continuam
compatíveis com instalações existentes.

## Deploy e releases

- **Servidor:** push na `main` → Coolify builda `infra/docker-compose.yml`
  (só quando muda `apps/api`, `apps/web` ou `infra`).
- **App:** a versão é a de `apps/native/Cargo.toml`.
  `scripts/release.sh patch|minor|major|X.Y.Z` sobe essa versão, faz o commit e
  cria a tag `vX.Y.Z`; o GitHub Actions compila `peep` para Linux x86_64
  (`ubuntu-24.04`) e Windows x64 (`windows-latest`), assina e publica a release.
  Commits comuns não geram build. Arquivos da release:
  - `peep-linux-x86_64`, `peep-windows-x86_64.exe` e as assinaturas `.minisig`;
  - `SHA256SUMS`, `peep.desktop`, `peep.png`, `install.sh` e `install.ps1`;
  - `latest.json` e `Peep_X.Y.Z_x64-setup.exe`: a ponte para o app Windows
    antigo (Tauri), cujo updater lê `latest.json`. O setup instala o app novo,
    desinstala o antigo e abre o Peep.

## Instalação dos clientes

A página inicial apresenta o projeto e mostra o comando para o seu sistema.
`/join` abre a tela de criar/entrar em uma sala; links `/r/{code}` continuam diretos.

Na sala, o cabeçalho reúne código, conexão e configurações. Sem tela
compartilhada, o palco mostra uma grade com todos os participantes (câmera ou
iniciais), com borda verde em quem está falando, como no Discord; quando alguém
compartilha, a tela ocupa o palco e a fileira embaixo mostra todos (câmera ou
iniciais, com o mesmo verde de fala). O volume de cada pessoa abre com clique
direito no bloco/miniatura ou no ícone de volume que aparece ao passar o mouse.
Alterar o servidor durante uma sessão só afeta a próxima entrada; não derruba a
conexão atual.

O ícone de balão no cabeçalho abre o chat da sala: texto (até 2000 caracteres)
e imagens (PNG, JPEG, GIF, WebP) ou vídeos (MP4, WebM, MOV) de até 100 MB, pelo
clipe, colando ou arrastando para o painel; até 1 GB por sala. Quem entra depois
vê o histórico. Como a sala, o chat é efêmero: mensagens e arquivos ficam só na
memória e no disco temporário da room-api e somem quando o código da sala expira
(ou quando o admin a encerra, ou a room-api reinicia).

- **Linux (x86_64):** o comando `curl` instala o app em `~/.local/bin/peep`, com
  `peep.desktop` e o ícone em `~/.local/share`, então ele aparece no menu de
  apps. Confere o SHA-256 (e a assinatura, se o `minisign` estiver instalado).
  Remove o plugin antigo da barra do Omarchy
  (`~/.config/omarchy/plugins/peep`), e só ele. A URL do servidor vem da página;
  a chave de acesso é informada no app.
- **Windows (x64):** o comando PowerShell instala o app em
  `%LOCALAPPDATA%\Programs\Peep\peep.exe` com atalho no menu Iniciar, confere o
  SHA-256 e desinstala o app Tauri antigo, se houver. Releases sem assinatura
  digital exigem confirmação explícita; nenhuma política de segurança do Windows
  é desativada.
- Prefere inspecionar antes? `install.sh` e `install.ps1` estão disponíveis no
  site e como anexos da release. A instalação não apaga a configuração
  (`~/.config/peep/config.json` ou `%APPDATA%\peep\config.json`), a mesma dos
  clientes antigos. Os instaladores resolvem a release pela API do GitHub e
  usam o endereço versionado do artefato, evitando redirecionamentos
  `latest/download` em cache.

### Áudio da tela

Navegadores não capturam áudio de janela, e o Chromium no Linux não captura o
áudio do sistema:

- **Navegador comum:** o que o navegador oferece (áudio de aba; tela inteira com
  "Compartilhar áudio do sistema" no Chrome/Windows).

### Supressão de ruído

O menu do microfone (seta ao lado do botão) escolhe o microfone e a supressão
de ruído, salva no dispositivo:

- **Forte (IA)** (padrão): [GTCRN](https://github.com/Xiaobin-Rong/gtcrn), que
  supera o RNNoise e se aproxima do DeepFilterNet com ~10× menos CPU. O modelo
  trabalha a 16 kHz (voz com banda de até 8 kHz).
- **Leve**: RNNoise, banda cheia (48 kHz), mais natural com ruído leve.
- **Desligada**: só a supressão do navegador.

O filtro roda no navegador depois do cancelamento de eco (`setProcessor` do
LiveKit), via [`@sapphi-red/web-noise-suppressor`](https://github.com/sapphi-red/web-noise-suppressor);
os arquivos WASM são servidos pelo próprio site. Com o filtro ativo, a supressão
do navegador é desligada para evitar voz metálica. Se o modelo falhar, cai para
o Leve e depois para a supressão do navegador, com aviso na tela.

### Avisos e volume por pessoa

- **Avisos:** quem já está na sala é avisado quando alguém entra, sai ou começa a
  compartilhar a tela: aviso na tela + som, e notificação do sistema quando
  a janela da sala não está em foco (no navegador, pela notificação do
  Chromium, autorizada no primeiro clique). Desliga na engrenagem, seção "Sala".
- **Sons da sala:** entrada própria, entrada de alguém, compartilhamento e saída
  própria usam sons do [Kenney](https://kenney.nl) (CC0, `static/sounds/`,
  normalizados a -20 dB); a saída de alguém é sintetizada. Volume padrão de 15%.
  O som de saída toca antes de a janela fechar.
- **Volume da voz:** cada participante tem um controle de 0 a 200% (clique
  direito no bloco da pessoa ou ícone de volume), salvo pelo nome. O áudio
  recebido toca pelo Web Audio (`webAudioMix` do
  LiveKit) para permitir amplificar acima de 100%.

### Painel administrativo

`/admin` no site (sem link em nenhuma página) mostra as salas ativas agora:
código, há quanto tempo existe e quem está nela (nome, tempo, microfone, câmera,
tela). Atualiza a cada 5 s. Ações, com confirmação: **Encerrar sala** (desconecta
todos e invalida o código) e **Remover** uma pessoa (ela pode voltar enquanto o
código valer).

- Ligado só com `ADMIN_USER` e `ADMIN_PASSWORD` no servidor; sem eles, as rotas
  `/admin/*` da API não existem.
- Sem banco: tudo vem do LiveKit na hora. O login gera um token assinado
  (HMAC) de 8 h, guardado só na aba; trocar a senha invalida as sessões.
  Login limitado a 5 tentativas por minuto por IP.

### Atualizações

O app procura uma release nova ao abrir e a cada 5 horas (API do GitHub,
`releases/latest`). Quando há versão nova, o painel com o seu nome na lateral
mostra **Atualizar**; nada é instalado sem esse clique, e com uma sala aberta o
app pede para sair dela antes. O app baixa o binário do sistema, confere a
assinatura minisign com a chave embutida (e que ela é da versão anunciada),
troca o próprio executável e reabre com os mesmos argumentos. No terminal,
`peep --atualizar` faz o mesmo sem abrir a janela.

- A atualização fica desligada quando a pasta do executável não é gravável pela
  pessoa (instalação por gerenciador de pacotes) e em builds de desenvolvimento.
- Quem ainda tem os clientes antigos recebe o app pelo updater deles: no
  Windows, o `latest.json` aponta para o setup-ponte; no Omarchy, o botão do
  plugin roda o `install.sh` da release, que instala o app e remove o plugin
  (depois disso, o Peep abre pelo menu de apps).
- Assinatura: a mesma chave do updater do Tauri (secret
  `TAURI_SIGNING_PRIVATE_KEY`, com `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`). A
  chave pública fica em `apps/native/src/update.rs`, e o workflow recusa
  publicar uma release que não confira com ela. Guarde a chave privada fora do
  repositório: sem ela, nenhum app instalado consegue se atualizar.

## Desenvolvimento

```sh
cd apps/api && go test ./...                 # API
cd apps/web && npm ci && npm run check       # frontend
cd apps/web && VITE_API_URL=http://localhost:8080 npm run dev
```

### Skills de interface

As skills ficam versionadas no próprio repositório em `.agents/skills/`:

- [`frontend-design`](.agents/skills/frontend-design/SKILL.md), da Anthropic:
  direção visual, tipografia e hierarquia.
- [`web-design-guidelines`](.agents/skills/web-design-guidelines/SKILL.md), da Vercel:
  revisão de acessibilidade, foco, formulários e interação.

`skills-lock.json` registra as origens e os hashes instalados. O frontend
continua em Svelte, com CSS escopado e ícones SVG compartilhados.

Licença: [MIT](LICENSE).
