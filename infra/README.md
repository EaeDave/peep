# Deploy — Peep

Dois recursos **Docker Compose** no Coolify, com auto-deploy a cada push na `main`:
`room-api` + `web` (`/infra`) e `livekit` em host network (`/infra/livekit`).
Separados para que deploys da API/site nunca reiniciem o servidor de mídia.
Um terceiro, opcional, é o Peep Music (`/infra/music`, também em host network):
pelo mesmo motivo, deploy da API não para a música.
Os hostnames abaixo são exemplos; use os seus (são configurados por env).

| Host | Destino |
|---|---|
| `call.DOMINIO` | web (serviço `web`, porta 8080) |
| `api.DOMINIO` | room-api (serviço `room-api`, porta 8080) |
| `lk.DOMINIO` | LiveKit 7880 (Traefik dynamic config) |
| `turn.DOMINIO` | TURN/TLS via Traefik :443 → 5349 · TURN/UDP 3478 direto |
| `api.DOMINIO/music` | Peep Music 8090, opcional (Traefik dynamic config) |

## 1. DNS

Registros A para o IP da VPS. Com Cloudflare, `call`, `api` e `lk` podem ficar
atrás do proxy, mas **`turn` precisa ser DNS-only (nuvem cinza)**: TURN (UDP
3478 e TLS com SNI) não passa pelo proxy da Cloudflare.

## 2. Firewall (dois lugares — causa nº 1 de "conecta mas não chega vídeo")

### 2a. Oracle VCN (Security List / NSG), ingress `0.0.0.0/0`

| Porta | Proto | Uso |
|---|---|---|
| 7881 | TCP | ICE/TCP fallback |
| 3478 | UDP | TURN/UDP |
| 50000-60000 | UDP | mídia WebRTC |

80/443 já estão abertos. 5349 **não** precisa ser público: o Traefik termina
TLS em :443 (SNI `turn.DOMINIO`) e encaminha para 5349 local.

### 2b. iptables do host (a imagem Ubuntu da Oracle rejeita tudo por padrão)

O LiveKit roda em `network_mode: host`, então o tráfego cai na chain `INPUT`.
Regras inseridas **antes** do `REJECT` e persistidas:

```sh
sudo iptables -I INPUT 1 -p tcp --dport 7881 -m comment --comment peep -j ACCEPT
sudo iptables -I INPUT 1 -p udp --dport 3478 -m comment --comment peep -j ACCEPT
sudo iptables -I INPUT 1 -p udp --dport 50000:60000 -m comment --comment peep -j ACCEPT
# containers (Traefik, room-api) → LiveKit e Peep Music no host: sinalização, TURN/TLS e /music
sudo iptables -I INPUT 1 -i br-+ -p tcp -m multiport --dports 7880,5349,8090 -m comment --comment peep -j ACCEPT
sudo iptables -I INPUT 1 -i docker0 -p tcp -m multiport --dports 7880,5349,8090 -m comment --comment peep -j ACCEPT
sudo netfilter-persistent save
```

7880, 5349 e 8090 ficam acessíveis só pelas bridges do Docker, nunca pela internet.

### 2c. Buffers UDP do kernel

O padrão do Linux (212 KB) descarta pacotes de vídeo em rajadas
(`RcvbufErrors` em `/proc/net/snmp`). O LiveKit usa até `rmem_max`/`wmem_max`:

```sh
printf '%s\n' 'net.core.rmem_max = 8388608' 'net.core.wmem_max = 8388608' \
  'net.core.rmem_default = 1048576' 'net.core.wmem_default = 1048576' \
  'net.core.netdev_max_backlog = 5000' | sudo tee /etc/sysctl.d/99-peep-udp.conf
sudo sysctl --system   # depois, reinicie o LiveKit (redeploy) para aplicar
```

`livekit.yaml` limita os candidatos ICE à interface `enp0s6`; troque pelo nome
da placa de rede do seu servidor (`ip -br a`).

## 3. Traefik (rotas para o LiveKit em host network)

Copie `traefik-peep.yml` (trocando `DOMINIO`) para
`/data/coolify/proxy/dynamic/peep.yaml` (ou Coolify → Servers → Proxy →
Dynamic Configurations). O Traefik recarrega sozinho.

## 4. Coolify

- Recursos: **GitHub App / Public Repository** → este repo, branch `main`, build
  pack **Docker Compose**, Docker Compose Location `/docker-compose.yml`:
  - **API + site:** Base Directory `/infra`. Domínios: `room-api` →
    `https://api.DOMINIO:8080`; `web` → `https://call.DOMINIO:8080`. Watch paths:
    `apps/api/**`, `apps/web/**`, `infra/docker-compose.yml`.
  - **LiveKit:** Base Directory `/infra/livekit`, sem domínio (Traefik dynamic
    config). Watch paths: `infra/livekit/**`. Variáveis: `LIVEKIT_API_KEY`,
    `LIVEKIT_API_SECRET`, `TURN_DOMAIN`. Mexer nele derruba chamadas em andamento:
    só faça deploy com as salas vazias (o painel `/admin` mostra).
  - **Peep Music (opcional):** ver "Peep Music" abaixo.
- Variáveis: ver `.env.example`. Gere as chaves com
  `docker run --rm livekit/livekit-server generate-keys`.
- Se a API reiniciar, salas ainda vivas no LiveKit são reconhecidas na próxima
  entrada (o código é recuperado consultando o LiveKit); sem banco de dados.

### Lista de salas e salas fixas

`GET /rooms` (com a chave de convite) lista as salas e quem está em cada uma; o
cliente consulta na hora em que `GET /rooms/events` (mesma chave, stream
`text/event-stream`) manda `event: changed`, e a cada 5 s como reserva. O stream
manda `: ping` a cada 25 s para proxies não cortarem a conexão parada; até 8
streams por IP e 500 no total. Salas fixas têm nome, nunca expiram e aparecem
mesmo vazias; o chat delas é apagado quando a sala esvazia. São criadas,
renomeadas e removidas pelo administrador no painel `/admin` (`POST /admin/rooms`
e `PATCH /admin/rooms/{code}` com `{"name"}`, `DELETE /admin/rooms/{code}`).

- `DATA_DIR` (padrão `data`; `/data` no compose): pasta onde a API grava
  `fixed-rooms.json`. O compose monta nela o volume `room-api-data`, que mantém
  as salas fixas entre deploys. Sem o volume, elas somem a cada deploy.
- `SERVER_NAME` (opcional): nome do servidor mostrado pelos clientes na lista de
  salas. Vazio, o cliente mostra o host.

### Notificações do Discord

Na aplicação API/site, configure `DISCORD_WEBHOOK_URL` no Coolify. A URL é secreta
e não vai para o cliente. As mensagens incluem nome e código na criação, entrada
e saída de participantes, e encerramento da sala (inclusive pelo administrador).
Criação e expiração de códigos nunca usados são notificações de melhor esforço.
Entradas/saídas vêm de conexões reais, não da emissão de tokens.

O LiveKit envia eventos assinados para `POST /webhooks/livekit`; ajuste a URL em
`livekit/livekit.yaml` se mudar o domínio da API. `LIVEKIT_WEBHOOK_API_KEY` usa a
mesma chave do servidor. Publique primeiro a API e só depois o LiveKit, com salas
vazias. O endpoint verifica assinatura e checksum, ignora eventos irrelevantes
e suprime IDs repetidos por 24 horas em memória. Sem fila durável: reiniciar a API
pode repetir uma mensagem reenviada; eventos durante indisponibilidade do Discord
são tentados novamente pelo LiveKit dentro dos limites de sua fila.

### Peep Music

Bot que toca música nas salas (`/play` no chat do app). Opcional: sem ele, o
`GET /rooms` não traz o campo `music` e o app esconde tudo de música. Quem baixa
do YouTube é o app de quem pediu (o YouTube bloqueia servidores); o serviço só
guarda o arquivo e toca. Um bot por sala, identidade `peep-music`: ele ocupa uma
vaga do `max_participants` da sala.

Recurso no Coolify (não é criado sozinho):

- **GitHub App / Public Repository** → este repo, branch `main`, build pack
  **Docker Compose**, Base Directory `/infra/music`, Docker Compose Location
  `/docker-compose.yml`, **sem domínio** (a rota é a do Traefik, seção 3).
- **Watch paths:** `infra/music/**`, `apps/api/cmd/music/**`,
  `apps/api/internal/music/**`. Assim ele só reinicia quando o código dele muda.
  Mudança em código que ele também usa (`apps/api/internal/token`,
  `apps/api/internal/rooms`, `apps/api/go.mod`, `apps/api/go.sum`, `apps/api/Dockerfile`) não o
  redeploya sozinha: faça um redeploy manual dele depois.
- **Variáveis:** `LIVEKIT_API_KEY`, `LIVEKIT_API_SECRET`, `INVITE_SECRET` (os
  mesmos da API), `MUSIC_SECRET` (novo, `openssl rand -base64 24`),
  `ROOM_API_URL` (`https://api.DOMINIO`) e, opcional, `MUSIC_CACHE_GB` (teto do
  cache, padrão 10).
- **Na aplicação API + site:** `MUSIC_URL=https://api.DOMINIO/music` e o mesmo
  `MUSIC_SECRET`. Sem `MUSIC_URL`, o app não mostra música; sem `MUSIC_SECRET`, as
  linhas do Peep Music no chat são recusadas.
- **Traefik:** o router `peep-music` de `traefik-peep.yml` manda
  `api.DOMINIO/music/...` para `host.docker.internal:8090` (regra mais longa, ganha
  da API). A porta 8090 precisa da regra de iptables da seção 2b.
- O volume `music-data` (montado em `/data`) guarda o cache (`/data/music/cache`,
  sai o que tocou há mais tempo quando passa do teto), a fila e o segundo de cada
  sala (gravados a cada 1 s) e as escolhas de busca. Num redeploy do Peep Music,
  as salas que tocavam voltam do mesmo ponto em poucos segundos.

Conferir depois de configurar: `curl https://api.DOMINIO/music/healthz` (ok) e
`GET /rooms` com a chave trazendo `"music"`.

## 5. Smoke test

```sh
curl https://api.DOMINIO/healthz                     # ok
curl -XPOST -H "Authorization: Bearer $INVITE_SECRET" \
  -d '{"name":"teste"}' https://api.DOMINIO/rooms     # {"code":"…"}
```

Depois, LiveKit Meet (`meet.livekit.io` → custom server `wss://lk.DOMINIO`
com um token de `POST /rooms/{code}/join`) em duas redes diferentes (uma no 4G).
Para validar TURN, force relay (`iceTransportPolicy: 'relay'`).
