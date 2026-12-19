# Peep

Voz, chat e tela entre amigos, num app nativo para Windows e Linux, no seu
próprio servidor.

- **Voz:** cancelamento de eco, supressão de ruído (RNNoise) e volume de 0 a
  200% por pessoa.
- **Tela:** 720p, 1080p ou 1440p a 30 ou 60 fps, com o som do computador se você
  quiser. Quem está fora da sala vê uma miniatura na lateral.
- **Câmera e chat:** câmera na grade, chat com imagens e arquivos.
- **Salas:** fixas, criadas no painel, ou temporárias (`KJ7-29F`), que somem
  quando a última pessoa sai. Uma sala temporária pode ser aberta, visível para
  todo o servidor, ou privada: fora da lista, só entra quem recebe o link, e o
  link pode ser trocado a qualquer momento. Toda sala tem link no Convidar, e
  o link só abre a sala para quem tem a chave do servidor.
- **No dia a dia:** fica na bandeja, abre uma vez só, toca sons e avisa quando
  alguém entra ou começa a transmitir. Atualiza sozinho com um clique.

## Instalar

A página inicial do servidor mostra o comando para o seu sistema, já com o
endereço dele. Por exemplo:

```sh
curl -fsSL https://peep.eaedave.xyz/install.sh | bash -s -- --web-url 'https://peep.eaedave.xyz'   # Linux x86_64
irm https://peep.eaedave.xyz/install.ps1 | iex                                                    # Windows x64
```

O instalador confere o SHA-256 do binário e, se o `minisign` estiver
instalado, também a assinatura. A chave de acesso ao servidor é pedida no app e
vem de quem hospeda o Peep. Quem só recebeu o link de uma sala privada entra
sem ela.

## Como é feito

| Caminho | O quê |
|---|---|
| [`apps/native`](apps/native) | o app (Rust, GPUI e o SDK Rust do LiveKit) |
| [`apps/api`](apps/api) | room-api (Go): salas, tokens do LiveKit, chat e miniaturas |
| [`apps/web`](apps/web) | site de instalação e painel `/admin` (React, Tailwind, Bun) |
| [`infra`](infra) | docker compose para Coolify, com LiveKit (SFU e TURN). Ver [`infra/README.md`](infra/README.md) |

O servidor não tem banco: as salas fixas ficam num arquivo JSON, e o resto vem
do LiveKit na hora. Especificação: [`docs/PRD.md`](docs/PRD.md).

## Hospedar

Os segredos ficam nas variáveis de ambiente, nunca no repositório (veja
[`infra/.env.example`](infra/.env.example)). Cada push na `main` que mexe em
`apps/api`, `apps/web` ou `infra` faz o Coolify publicar de novo.

O painel `/admin` só existe com `ADMIN_USER` e `ADMIN_PASSWORD` definidos. Ele
cria, renomeia e apaga salas fixas, encerra salas e remove pessoas.

## Lançar uma versão

```sh
scripts/release.sh patch        # ou minor, major, X.Y.Z
```

O script sobe a versão em `apps/native/Cargo.toml` e cria a tag. O GitHub
Actions compila para Linux e Windows, assina cada binário com minisign e publica
a release. Os apps instalados olham a última release do GitHub e só trocam o
executável se a assinatura e a versão assinada conferirem.

> [!IMPORTANT]
> A chave privada minisign e a senha dela ficam nos secrets do repositório
> (`TAURI_SIGNING_PRIVATE_KEY` e `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`, nomes
> herdados do primeiro app). Guarde uma cópia fora do GitHub: sem ela, nenhum
> app instalado consegue se atualizar.

## Desenvolver

```sh
cd apps/native && cargo run                        # app
cd apps/native && cargo test && cargo run --bin peep-eco   # testes; peep-eco roda de ponta a ponta contra LiveKit e room-api locais
cd apps/api && go test ./...                       # room-api
cd apps/web && bun install && bun run check && bun test    # site
```

O `peep-eco` usa a room-api em `PEEP_API` (padrão `http://127.0.0.1:8097`) com
a chave em `PEEP_SECRET`. No Linux, o app precisa de um clang recente e dos
pacotes de desenvolvimento de ALSA, Wayland, X11 e xkbcommon. A lista exata fica em
[`.github/workflows/release.yml`](.github/workflows/release.yml).

Licença: [MIT](LICENSE).
