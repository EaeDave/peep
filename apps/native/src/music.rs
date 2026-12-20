//! Peep Music: o bot que toca música na sala. A busca e o download rodam neste PC (o IP de casa
//! passa onde o da VPS é bloqueado pelo YouTube), e o arquivo vai para o serviço de música, que
//! toca na sala como mais um participante. O estado chega pelo tópico `peep.music` e por
//! `GET /rooms/{code}`; o progresso da música é calculado aqui.
//!
//! O contrato com o serviço está no card PEEP-46 (servidor) e no PEEP-47 (este app).

mod panel;
mod search;
pub mod tools;

use std::sync::Arc;
use std::time::Duration;

use reqwest::{RequestBuilder, StatusCode, header};
use serde::Deserialize;

pub use self::panel::{Choose, Music, MusicEvent, bot_label, card, pill, popup};
pub use self::search::stop_all;
use crate::api::{HTTP, RUNTIME};

/// O nome do Peep Music na sala.
pub const MUSIC_NAME: &str = "Peep Music";
/// A identidade do bot na sala.
pub const BOT: &str = crate::room::MUSIC_IDENTITY;
/// O tópico de dados em que o bot manda o estado.
pub const TOPIC: &str = "peep.music";
/// Música mais longa que isto não entra.
pub const LONGEST_MS: u64 = 15 * 60_000;
/// Quanto o serviço espera o arquivo de uma música pedida, contado do pedido.
pub const PATIENCE: Duration = Duration::from_secs(30);

/// Os comandos do campo do chat, com a dica de cada um.
pub const COMMANDS: [(&str, &str); 4] = [
    ("/play", "Tocar pelo nome ou link; sozinho, retoma"),
    ("/pause", "Pausar a música"),
    ("/skip", "Pular para a próxima"),
    ("/stop", "Parar a música"),
];

#[derive(Debug, PartialEq)]
pub enum Command {
    /// `/play` sozinho retoma a pausa, ou toca de novo a última depois de um `/stop`.
    Play(Option<String>),
    Pause,
    Skip,
    Stop,
}

/// O comando que o texto do campo pede; `None` é mensagem comum.
pub fn command(text: &str) -> Option<Command> {
    let text = text.trim();
    let (word, rest) = text
        .split_once(char::is_whitespace)
        .map_or((text, ""), |(word, rest)| (word, rest.trim()));
    Some(match word.to_lowercase().as_str() {
        "/play" if rest.is_empty() => Command::Play(None),
        "/play" => Command::Play(Some(rest.to_owned())),
        "/pause" => Command::Pause,
        "/skip" => Command::Skip,
        "/stop" => Command::Stop,
        _ => return None,
    })
}

/// A lista aberta para `query` ainda é a do texto no campo; mudou a busca, a lista é de outra.
pub fn same_search(typed: &str, query: &str) -> bool {
    matches!(command(typed), Some(Command::Play(Some(text))) if text == query)
}

/// O id de um vídeo do YouTube: vira caminho de URL e argumento do yt-dlp, então só este formato.
pub fn valid_id(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// O vídeo de um link colado do YouTube; `None` quando o texto não é um.
pub fn video_id(text: &str) -> Option<String> {
    let text = text.trim();
    let rest = text
        .strip_prefix("https://")
        .or_else(|| text.strip_prefix("http://"))?;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host
        .strip_prefix("www.")
        .or_else(|| host.strip_prefix("m."))
        .unwrap_or(host);
    let id = match host {
        "youtu.be" => path.split(['?', '&', '#', '/']).next()?,
        "youtube.com" | "music.youtube.com" => match path.strip_prefix("watch?") {
            Some(query) => query
                .split(['&', '#'])
                .find_map(|pair| pair.strip_prefix("v="))?,
            None => {
                let mut parts = path.split(['/', '?', '#']);
                match parts.next()? {
                    "shorts" | "embed" | "live" => parts.next()?,
                    _ => return None,
                }
            }
        },
        _ => return None,
    };
    valid_id(id).then(|| id.to_owned())
}

/// Uma música do YouTube, como a busca e o pedido levam.
#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub id: String,
    pub title: String,
    pub channel: String,
    pub duration_ms: u64,
}

impl Track {
    pub fn too_long(&self) -> bool {
        self.duration_ms > LONGEST_MS
    }
}

/// A capa de um vídeo, pelo id já conferido.
pub fn thumbnail(id: &str) -> String {
    format!("https://i.ytimg.com/vi/{id}/mqdefault.jpg")
}

/// Os resultados na ordem que a galera escolheu para a busca (`ranked`), e os outros depois, na
/// ordem do YouTube.
pub fn rank(mut found: Vec<Track>, ranked: &[String]) -> Vec<Track> {
    found.sort_by_key(|track| {
        ranked
            .iter()
            .position(|id| *id == track.id)
            .unwrap_or(usize::MAX)
    });
    found
}

/// Por que o download ou o envio de uma música não deu certo.
#[derive(Clone, Debug, PartialEq)]
pub enum Failure {
    /// Sem internet, ou o servidor não respondeu: tentar de novo resolve.
    Offline,
    /// O vídeo não sai deste PC (privado, removido, bloqueado no país): o motivo para a pessoa.
    Restricted(&'static str),
    /// O yt-dlp falhou de um jeito que costuma ser ele desatualizado.
    Broken,
    /// O serviço recusou o arquivo (400).
    Refused,
}

/// O que fazer depois de uma falha.
#[derive(Debug, PartialEq)]
pub enum Step {
    Retry,
    /// Atualizar o yt-dlp e tentar mais uma vez.
    Update,
    GiveUp(&'static str),
    /// O envio já tinha começado: o serviço já conta com a música e cuida do prazo dele. Para sem
    /// avisar falha.
    Stop,
}

/// Quantas tentativas, contadas do primeiro envio, antes de parar.
const UPLOADS: u32 = 3;

/// A decisão depois de uma falha, `elapsed` depois do pedido. `updated`: o yt-dlp já foi
/// atualizado nesta música; `redownloaded`: o arquivo recusado já foi baixado de novo;
/// `uploads`: tentativas desde o primeiro envio. Os 30 s só valem até o envio começar.
pub fn next_step(
    failure: &Failure,
    elapsed: Duration,
    updated: bool,
    redownloaded: bool,
    uploads: u32,
) -> Step {
    match failure {
        Failure::Restricted(why) => Step::GiveUp(why),
        _ if uploads >= UPLOADS => Step::Stop,
        Failure::Refused if uploads > 0 && redownloaded => Step::Stop,
        _ if uploads > 0 => Step::Retry,
        // O serviço já tirou a música da fila: não adianta continuar.
        _ if elapsed >= PATIENCE => Step::GiveUp(match failure {
            Failure::Offline => "Sem conexão por 30 segundos",
            _ => "Não chegou ao servidor a tempo",
        }),
        Failure::Offline => Step::Retry,
        Failure::Broken if !updated => Step::Update,
        Failure::Broken => Step::GiveUp("O yt-dlp não conseguiu baixar"),
        Failure::Refused if !redownloaded => Step::Retry,
        Failure::Refused => Step::GiveUp("O servidor recusou o arquivo"),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Waiting,
    Failed,
    // serde(other) só vale na última variante: qualquer outro texto conta como pronta.
    #[default]
    #[serde(other)]
    Ready,
}

/// A música tocando agora.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Playing {
    pub video_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub requested_by: String,
    #[serde(default)]
    pub position_ms: u64,
    #[serde(default)]
    pub paused: bool,
    /// Até onde o arquivo já chegou: o seek para aqui.
    #[serde(default)]
    pub received_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Queued {
    pub video_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub requested_by: String,
    #[serde(default)]
    pub status: Status,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct State {
    #[serde(default)]
    pub current: Option<Playing>,
    #[serde(default)]
    pub queue: Vec<Queued>,
    #[serde(default)]
    pub stopped: bool,
    /// O bot está voltando (o serviço reiniciou).
    #[serde(default)]
    pub reconnecting: bool,
}

/// Lê o estado que o bot mandou. Os ids viram caminho de URL: um que não é de vídeo descarta o
/// pacote inteiro.
pub fn parse_state(payload: &[u8]) -> Option<State> {
    let state: State = serde_json::from_slice(payload).ok()?;
    let valid = state
        .current
        .iter()
        .map(|playing| &playing.video_id)
        .chain(state.queue.iter().map(|queued| &queued.video_id))
        .all(|id| valid_id(id));
    valid.then_some(state)
}

/// `m:ss`, ou `h:mm:ss` passando de uma hora.
pub fn clock(ms: u64) -> String {
    let seconds = ms / 1000;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// Onde o Peep Music responde, e quem pede nesta sala.
pub struct Server {
    /// O `music` do `GET /rooms`, sem a barra do fim.
    pub url: String,
    /// A chave do servidor.
    pub secret: String,
    pub code: String,
    pub identity: String,
}

/// O que o serviço respondeu a uma chamada que não deu certo.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Refusal {
    Offline,
    Status(StatusCode),
}

impl Refusal {
    /// O aviso para quem pediu.
    pub fn notice(self) -> &'static str {
        match self {
            Refusal::Offline => "O Peep Music não respondeu",
            Refusal::Status(StatusCode::UNPROCESSABLE_ENTITY) => {
                "Transmissão ao vivo ou música com mais de 15 minutos não entra"
            }
            Refusal::Status(StatusCode::FORBIDDEN) => "Só quem está na sala pede música",
            Refusal::Status(StatusCode::UNAUTHORIZED) => "Chave recusada pelo Peep Music",
            Refusal::Status(StatusCode::TOO_MANY_REQUESTS) => "Muitos pedidos, espere um pouco",
            // O upload trata o 409 como sucesso; nas outras rotas é a fila cheia.
            Refusal::Status(StatusCode::CONFLICT) => "A fila está cheia (50 músicas)",
            Refusal::Status(_) => "O Peep Music recusou",
        }
    }
}

/// Roda no tokio (o reqwest precisa dele) e cai junto com quem espera.
pub fn on_runtime<T: Send + 'static>(
    work: impl Future<Output = T> + Send + 'static,
) -> impl Future<Output = Option<T>> {
    struct Abort(tokio::task::AbortHandle);
    impl Drop for Abort {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let running = RUNTIME.spawn(work);
    let abort = Abort(running.abort_handle());
    async move {
        let _abort = abort;
        running.await.ok()
    }
}

async fn send(request: RequestBuilder) -> Result<reqwest::Response, Refusal> {
    let response = request.send().await.map_err(|error| {
        log::warn!("peep music: {error}");
        Refusal::Offline
    })?;
    if response.status().is_success() {
        Ok(response)
    } else {
        Err(Refusal::Status(response.status()))
    }
}

/// O que `GET /search` diz dos resultados de uma busca.
#[derive(Debug, Default, Deserialize)]
pub struct Ranking {
    #[serde(default)]
    pub cached: Vec<String>,
    #[serde(default)]
    pub ranked: Vec<String>,
}

impl Server {
    fn room_post(&self, path: &str, body: serde_json::Value) -> RequestBuilder {
        HTTP.post(format!("{}/rooms/{}/{path}", self.url, self.code))
            .bearer_auth(&self.secret)
            .json(&body)
    }

    /// `pause`, `resume`, `skip` ou `stop`.
    pub async fn control(self: Arc<Self>, action: &'static str) -> Result<(), Refusal> {
        let body = serde_json::json!({ "identity": self.identity });
        send(self.room_post(action, body)).await.map(drop)
    }

    /// Continua a pausa, como o `/play` sozinho: pode pedir o arquivo daqui.
    pub async fn resume(self: Arc<Self>) -> Result<Option<String>, Refusal> {
        let body = serde_json::json!({ "identity": self.identity });
        needed(send(self.room_post("resume", body)).await?, None).await
    }

    pub async fn seek(self: Arc<Self>, position_ms: u64) -> Result<(), Refusal> {
        let body = serde_json::json!({ "identity": self.identity, "positionMs": position_ms });
        send(self.room_post("seek", body)).await.map(drop)
    }

    /// Tira da fila a música `index` (0 é a próxima).
    pub async fn remove(self: Arc<Self>, index: usize) -> Result<(), Refusal> {
        let body = serde_json::json!({ "identity": self.identity, "index": index });
        send(self.room_post("remove", body)).await.map(drop)
    }

    /// Apaga a música do cache do servidor. Devolve a música se o serviço quer o arquivo daqui.
    pub async fn redownload(self: Arc<Self>, id: String) -> Result<Option<String>, Refusal> {
        let body = serde_json::json!({ "identity": self.identity, "videoId": id });
        needed(send(self.room_post("redownload", body)).await?, Some(id)).await
    }

    /// Desiste da música `id`: o serviço tira da fila e avisa no chat.
    pub async fn failed(self: Arc<Self>, id: String, reason: String) -> Result<(), Refusal> {
        let body =
            serde_json::json!({ "identity": self.identity, "videoId": id, "reason": reason });
        send(self.room_post("failed", body)).await.map(drop)
    }

    /// Pede a música, ou só `/play` sem ela. Devolve a música que o serviço quer daqui: a pedida,
    /// ou a que o `/play` sozinho pôs de volta (o `videoId` da resposta).
    pub async fn play(
        self: Arc<Self>,
        track: Option<Track>,
        query: Option<String>,
    ) -> Result<Option<String>, Refusal> {
        let asked = track.as_ref().map(|track| track.id.clone());
        let mut body = serde_json::json!({ "identity": self.identity });
        if let Some(track) = track {
            body["videoId"] = track.id.as_str().into();
            body["title"] = track.title.into();
            body["channel"] = track.channel.into();
            body["durationMs"] = track.duration_ms.into();
            body["thumbnail"] = thumbnail(&track.id).into();
        }
        if let Some(query) = query {
            body["query"] = query.into();
        }
        needed(send(self.room_post("play", body)).await?, asked).await
    }

    pub async fn state(self: Arc<Self>) -> Result<State, Refusal> {
        let request = HTTP
            .get(format!("{}/rooms/{}", self.url, self.code))
            .query(&[("identity", &self.identity)])
            .bearer_auth(&self.secret);
        let bytes = send(request)
            .await?
            .bytes()
            .await
            .map_err(|_| Refusal::Offline)?;
        parse_state(&bytes).ok_or(Refusal::Offline)
    }

    /// Quais resultados já estão no servidor e a ordem que a galera escolheu para `query`.
    pub async fn search(self: Arc<Self>, query: String, ids: String) -> Result<Ranking, Refusal> {
        let request = HTTP
            .get(format!("{}/search", self.url))
            .query(&[("q", query), ("ids", ids)])
            .bearer_auth(&self.secret);
        send(request)
            .await?
            .json()
            .await
            .map_err(|_| Refusal::Offline)
    }

    /// Envia o arquivo como o yt-dlp baixou. 409 (outro envio chegou antes) também serve: um
    /// envio meu que caiu o serviço troca pelo novo.
    pub async fn upload(self: Arc<Self>, id: String, file: Vec<u8>) -> Result<(), Refusal> {
        let request = UPLOAD
            .put(format!("{}/files/{id}", self.url))
            .query(&[("room", &self.code), ("identity", &self.identity)])
            .bearer_auth(&self.secret)
            .header(header::CONTENT_TYPE, "audio/webm")
            .body(file);
        match send(request).await {
            Err(Refusal::Status(StatusCode::CONFLICT)) => Ok(()),
            other => other.map(drop),
        }
    }
}

/// O cliente do envio: sem limite total nem de leitura (o hyper lê enquanto o corpo sobe, e o
/// serviço fica calado até o fim). Envio parado, o serviço corta em 30 s e a escrita falha.
static UPLOAD: std::sync::LazyLock<reqwest::Client> = std::sync::LazyLock::new(|| {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .build()
        .expect("cliente HTTP não subiu")
});

/// A música que a resposta de `/play` ou `/redownload` pede: `need` e o `videoId` dela, ou
/// `asked` quando o serviço não diz qual.
async fn needed(
    response: reqwest::Response,
    asked: Option<String>,
) -> Result<Option<String>, Refusal> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Answer {
        #[serde(default)]
        need: bool,
        #[serde(default)]
        video_id: Option<String>,
    }
    // Corpo vazio ou outro: sem pedido de arquivo.
    Ok(response
        .json::<Answer>()
        .await
        .ok()
        .filter(|answer| answer.need)
        .and_then(|answer| answer.video_id.filter(|id| valid_id(id)).or(asked)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: &str) -> Track {
        Track {
            id: id.into(),
            title: id.into(),
            channel: String::new(),
            duration_ms: 1,
        }
    }

    #[test]
    fn what_the_group_picked_comes_first_then_the_youtube_order() {
        let found = vec![track("a"), track("b"), track("c"), track("d")];
        let ids = |tracks: Vec<Track>| tracks.into_iter().map(|t| t.id).collect::<Vec<_>>();
        assert_eq!(
            ids(rank(found.clone(), &["c".into(), "x".into(), "a".into()])),
            ["c", "a", "b", "d"]
        );
        assert_eq!(ids(rank(found, &[])), ["a", "b", "c", "d"]);
    }

    #[test]
    fn play_alone_resumes_and_play_with_text_searches() {
        assert_eq!(command("/play"), Some(Command::Play(None)));
        assert_eq!(command("  /PLAY  "), Some(Command::Play(None)));
        assert_eq!(
            command("/play  ana castela lua "),
            Some(Command::Play(Some("ana castela lua".into())))
        );
        assert_eq!(command("/pause"), Some(Command::Pause));
        assert_eq!(command("/skip"), Some(Command::Skip));
        assert_eq!(command("/stop"), Some(Command::Stop));
        assert_eq!(command("/playlist boa"), None);
        assert_eq!(command("bora /play"), None);
        assert_eq!(command("oi"), None);
    }

    #[test]
    fn pasted_youtube_links_skip_the_list() {
        let id = Some("dQw4w9WgXcQ".to_string());
        assert_eq!(video_id("https://www.youtube.com/watch?v=dQw4w9WgXcQ"), id);
        assert_eq!(
            video_id("https://youtube.com/watch?list=x&v=dQw4w9WgXcQ&t=3"),
            id
        );
        assert_eq!(video_id("https://youtu.be/dQw4w9WgXcQ?si=abc"), id);
        assert_eq!(
            video_id("https://music.youtube.com/watch?v=dQw4w9WgXcQ"),
            id
        );
        assert_eq!(video_id("https://m.youtube.com/shorts/dQw4w9WgXcQ"), id);
        assert_eq!(video_id("ana castela lua"), None);
        assert_eq!(video_id("https://evil.com/watch?v=dQw4w9WgXcQ"), None);
        assert_eq!(video_id("https://youtu.be/../../etc"), None);
    }

    #[test]
    fn enter_takes_the_result_only_for_the_text_it_was_searched_for() {
        assert!(same_search("/play lua", "lua"));
        assert!(same_search("/play lua ", "lua"));
        assert!(!same_search("/play evidencias", "lua"));
        assert!(!same_search("/play lu", "lua"));
        assert!(!same_search("/play", "lua"));
        assert!(!same_search("lua", "lua"));
    }

    #[test]
    fn the_30_seconds_end_once_the_upload_starts() {
        let late = PATIENCE + Duration::from_secs(60);
        // Antes de enviar, passou de 30 s: desiste e avisa.
        assert!(matches!(
            next_step(&Failure::Offline, late, false, false, 0),
            Step::GiveUp(_)
        ));
        // O envio já começou: manda de novo, sem prazo, e para sem avisar falha.
        assert_eq!(
            next_step(&Failure::Offline, late, false, false, 1),
            Step::Retry
        );
        assert_eq!(
            next_step(&Failure::Refused, late, false, false, 1),
            Step::Retry
        );
        assert_eq!(
            next_step(&Failure::Refused, late, false, true, 1),
            Step::Stop
        );
        assert_eq!(
            next_step(&Failure::Offline, late, false, false, UPLOADS),
            Step::Stop
        );
    }

    #[test]
    fn retry_until_30_seconds_then_give_up() {
        let second = Duration::from_secs(1);
        assert_eq!(
            next_step(&Failure::Offline, second, false, false, 0),
            Step::Retry
        );
        assert_eq!(
            next_step(&Failure::Offline, 29 * second, false, false, 0),
            Step::Retry
        );
        assert!(matches!(
            next_step(&Failure::Offline, PATIENCE, false, false, 0),
            Step::GiveUp(_)
        ));
        // Vídeo restrito falha na hora, com o motivo.
        assert_eq!(
            next_step(
                &Failure::Restricted("Vídeo privado"),
                second,
                false,
                false,
                0
            ),
            Step::GiveUp("Vídeo privado")
        );
        // yt-dlp quebrado: atualiza e tenta mais uma vez só.
        assert_eq!(
            next_step(&Failure::Broken, second, false, false, 0),
            Step::Update
        );
        assert!(matches!(
            next_step(&Failure::Broken, second, true, false, 0),
            Step::GiveUp(_)
        ));
        // Arquivo recusado: baixa de novo uma vez.
        assert_eq!(
            next_step(&Failure::Refused, second, false, false, 0),
            Step::Retry
        );
        assert!(matches!(
            next_step(&Failure::Refused, second, false, true, 0),
            Step::GiveUp(_)
        ));
    }

    #[test]
    fn state_from_the_bot_is_read_and_bad_ids_are_dropped() {
        let payload = br#"{"current":{"videoId":"dQw4w9WgXcQ","title":"Lua","channel":"Ana","durationMs":180000,"thumbnail":"x","requestedBy":"Davi","positionMs":5000,"atMs":1,"paused":false,"receivedMs":180000},"queue":[{"videoId":"aaaaaaaaaaa","title":"B","channel":"C","durationMs":1,"thumbnail":"","requestedBy":"Ana","status":"waiting"}],"stopped":false,"reconnecting":false}"#;
        let state = parse_state(payload).unwrap();
        assert_eq!(state.current.unwrap().requested_by, "Davi");
        assert_eq!(state.queue[0].status, Status::Waiting);
        assert_eq!(
            parse_state(br#"{"current":null,"queue":[]}"#),
            Some(State::default())
        );
        assert_eq!(
            parse_state(br#"{"current":{"videoId":"../files/x"},"queue":[]}"#),
            None
        );
        assert_eq!(clock(65_000), "1:05");
        assert_eq!(clock(3_725_000), "1:02:05");
    }
}
