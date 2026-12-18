# Peep

Salas temporárias para compartilhar tela e câmera entre amigos, self-hosted.
Entra por um código curto (`KJ7-29F`), compartilha em até 1080p60, e a sala
some sozinha quando todo mundo sai. A voz continua no Discord.

Stack: [LiveKit](https://livekit.io) (SFU + TURN) · room-api em Go ·
site em React + Tailwind (build com Bun) · app nativo de Windows e Linux em Rust (GPUI + SDK Rust
do LiveKit).
Especificação completa: [`docs/PRD.md`](docs/PRD.md).

| Caminho | O quê |
|---|---|
| [`apps/api`](apps/api) | room-api (Go): códigos de sala e tokens LiveKit |
| [`apps/web`](apps/web) | site: página de instalação e painel administrativo (React + Tailwind, Bun) |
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

A página inicial do site mostra o comando de instalação para o seu sistema.
A sala fica no app; o site não tem sala. Links antigos (`/join`, `/r/{code}`)
abrem a página inicial.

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

"Incluir som" no painel de compartilhar manda o som do computador junto com a tela,
sem a voz da sala:

- **Linux:** uma fonte virtual do PipeWire ("Peep: som da tela") recebe a saída de
  todos os programas menos o Peep, enquanto a tela está ao vivo.
- **Windows:** captura de áudio por processo do WASAPI (Windows 10 2004+); tudo
  menos o Peep.

Se o som falhar, a tela segue sem som e o app avisa.

### Supressão de ruído

Configurações → Voz e vídeo:

- **Leve** (padrão): RNNoise, banda cheia (48 kHz), aplicado antes do
  processamento do WebRTC (cancelamento de eco e ganho).
- **Forte:** desligada por enquanto; entra quando houver modelo em Rust que rode
  bem ao vivo.
- **Desligada:** só a supressão do próprio WebRTC.

### Avisos e volume por pessoa

- **Avisos:** quando alguém entra, sai ou começa a compartilhar a tela, toca um
  som e, com a janela fora de foco ou na bandeja, vem uma notificação do sistema.
  Sons e notificações desligam em Configurações → Notificações.
- **Sons da sala:** sons do [Kenney](https://kenney.nl) (CC0), embutidos no app.
- **Volume da voz:** cada pessoa tem um controle de 0 a 200% (clique no nome na
  lateral), salvo pelo nome; o som da tela de cada pessoa tem o seu.

### Painel administrativo

`/admin` no site (sem link em nenhuma página) mostra as salas fixas e as
temporárias, com quantas pessoas há em cada uma, e, na sala escolhida, quem está
nela (nome, há quanto tempo entrou, microfone, câmera, tela). Atualiza a cada 5 s.
Ações: criar, **Renomear** e **Apagar sala** fixa; **Encerrar sala** (desconecta
todos e invalida o código; a sala fixa mantém o código) e **Remover** uma pessoa
(ela pode voltar enquanto o código valer). Apagar, encerrar e remover pedem um
segundo clique.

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
cd apps/web && bun install && bun run fmt && bun run lint && bun run check && bun test   # site
cd apps/web && PEEP_API_URL=http://localhost:8080 bun run build   # build estático em build/
```

### Skills de interface

As skills ficam versionadas no próprio repositório em `.agents/skills/`:

- [`frontend-design`](.agents/skills/frontend-design/SKILL.md), da Anthropic:
  direção visual, tipografia e hierarquia.
- [`web-design-guidelines`](.agents/skills/web-design-guidelines/SKILL.md), da Vercel:
  revisão de acessibilidade, foco, formulários e interação.

`skills-lock.json` registra as origens e os hashes instalados. O site usa as
cores e fontes do app nativo, definidas uma vez como tokens do tema do Tailwind
(`apps/web/src/styles.css`).

Licença: [MIT](LICENSE).
