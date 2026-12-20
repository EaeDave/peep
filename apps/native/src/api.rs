//! Cliente da room-api.

use std::sync::LazyLock;
use std::time::Duration;

use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::room::{Join, Still};

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Person {
    pub identity: String,
    pub name: String,
    pub mic: bool,
    pub camera: bool,
    pub screen: bool,
    /// Desligou o som (o atributo `ensurdecido` da sala).
    #[serde(default)]
    pub deafened: bool,
    /// O emoji que a pessoa escolheu (o atributo `emoji`); vazio sem emoji.
    #[serde(default)]
    pub emoji: String,
    /// De quem é a tela que ela assiste (o atributo `assistindo`); vazio quando não assiste.
    #[serde(default)]
    pub watching: String,
    /// Quando chegou a última miniatura da tela dela; `None` sem miniatura.
    #[serde(default)]
    pub preview: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Room {
    pub code: String,
    /// Vazio em sala temporária.
    pub name: String,
    pub fixed: bool,
    pub people: Vec<Person>,
}

impl Room {
    /// O nome dado (sala fixa) ou, na temporária, o de quem está nela. A privada não vem na lista.
    pub fn label(&self) -> String {
        if !self.name.is_empty() {
            return self.name.clone();
        }
        people_label(
            self.people
                .iter()
                .map(|person| (person.identity.as_str(), person.name.as_str())),
        )
    }
}

/// O nome da sala temporária pelas pessoas nela, `(identidade, nome)` por ordem de entrada: o
/// código não diz nada a ninguém. O Peep Music não conta.
pub fn people_label<'a>(people: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    let names: Vec<&str> = people
        .into_iter()
        .filter(|(identity, _)| *identity != crate::room::MUSIC_IDENTITY)
        .map(|(_, name)| name)
        .collect();
    match names.as_slice() {
        [] => "Sala vazia".to_owned(),
        [one] => (*one).to_owned(),
        [a, b] => format!("{a} e {b}"),
        [a, b, c] => format!("{a}, {b} e {c}"),
        [a, b, rest @ ..] => format!("{a}, {b} e mais {}", rest.len()),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Server {
    /// Nome que o dono deu ao servidor; vazio quando ele não deu.
    #[serde(default)]
    pub name: String,
    pub rooms: Vec<Room>,
    /// Onde o Peep Music responde; sem ele o servidor não tem música e nada dela aparece.
    #[serde(default)]
    pub music: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Error {
    /// O servidor respondeu que a chave não vale.
    Key,
    /// A sala não existe (código errado ou já expirado).
    Missing,
    /// Sem resposta, ou uma resposta que não é a da room-api.
    Offline,
}

/// O reqwest e o SDK do LiveKit rodam no tokio; a interface roda no executor do GPUI.
pub static RUNTIME: LazyLock<tokio::runtime::Runtime> =
    LazyLock::new(|| tokio::runtime::Runtime::new().expect("tokio não subiu"));

pub static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()
        .expect("cliente HTTP não subiu")
});

/// Manda a requisição no tokio e lê a resposta. Pode ser aguardado de fora do tokio.
/// `room` diz se a rota é de uma sala: só aí 404 quer dizer que a sala não existe.
async fn send<T: DeserializeOwned + Send + 'static>(
    request: reqwest::RequestBuilder,
    secret: String,
    room: bool,
) -> Result<T, Error> {
    let answer = async move {
        let offline = |error: reqwest::Error| {
            log::warn!("room-api: {error}");
            Error::Offline
        };
        // Sem chave salva, vai sem cabeçalho: a room-api responde 401.
        let request = if secret.is_empty() {
            request
        } else {
            request.bearer_auth(secret)
        };
        let response = request.send().await.map_err(offline)?;
        match response.status() {
            reqwest::StatusCode::UNAUTHORIZED => Err(Error::Key),
            reqwest::StatusCode::NOT_FOUND if room => Err(Error::Missing),
            _ => response
                .error_for_status()
                .map_err(offline)?
                .json()
                .await
                .map_err(offline),
        }
    };
    RUNTIME.spawn(answer).await.unwrap_or(Err(Error::Offline))
}

/// As salas do servidor e quem está em cada uma.
pub async fn rooms(base: String, secret: String) -> Result<Server, Error> {
    send(HTTP.get(format!("{base}/rooms")), secret, false).await
}

#[derive(Debug, Deserialize)]
pub struct Created {
    pub code: String,
    /// Só em sala privada.
    pub link: Option<String>,
}

/// Cria uma sala temporária, aberta ou privada.
pub async fn create(
    base: String,
    secret: String,
    name: String,
    private: bool,
) -> Result<Created, Error> {
    let request = HTTP
        .post(format!("{base}/rooms"))
        .json(&serde_json::json!({ "name": name, "private": private }));
    send(request, secret, false).await
}

/// O link novo de uma sala privada, e o passe da sala que vale com ele.
#[derive(Debug, Deserialize)]
pub struct NewLink {
    pub link: String,
    pub pass: String,
}

/// Troca o link da sala privada `code`: o antigo para de valer na hora, e o passe dele também.
pub async fn new_link(base: String, pass: String, code: String) -> Result<NewLink, Error> {
    let request = HTTP.post(format!("{base}/rooms/{code}/link"));
    send(request, pass, true).await
}

/// O link atual da sala `code`, de qualquer tipo, para o Convidar.
pub async fn room_link(base: String, secret: String, code: String) -> Result<String, Error> {
    #[derive(Deserialize)]
    struct Link {
        link: String,
    }
    let request = HTTP.get(format!("{base}/rooms/{code}/link"));
    send::<Link>(request, secret, true)
        .await
        .map(|got| got.link)
}

/// A entrada pelo link de uma sala.
pub struct Invited {
    pub join: Join,
    pub code: String,
    /// Só na sala privada: o passe que as requisições dela pedem, por um tempo.
    pub pass: Option<String>,
}

/// Entra na sala do `link`, com a chave do servidor: o link só leva quem já tem a chave.
pub async fn invite(
    base: String,
    secret: String,
    link: String,
    name: String,
) -> Result<Invited, Error> {
    #[derive(Deserialize)]
    struct Joined {
        token: String,
        url: String,
        room: String,
        #[serde(default)]
        pass: Option<String>,
    }
    let request = HTTP
        .post(format!("{base}/invites/{link}/join"))
        .json(&serde_json::json!({ "name": name }));
    let joined = send::<Joined>(request, secret.clone(), true).await?;
    Ok(Invited {
        join: Join {
            url: joined.url,
            token: joined.token,
            still: Some(Still {
                url: format!("{base}/rooms/{}", joined.room),
                secret: joined.pass.clone().unwrap_or(secret),
            }),
        },
        code: joined.room,
        pass: joined.pass,
    })
}

/// Pede a entrada na sala `code`.
pub async fn join(base: String, secret: String, code: String, name: String) -> Result<Join, Error> {
    #[derive(Deserialize)]
    struct Joined {
        token: String,
        url: String,
    }
    let request = HTTP
        .post(format!("{base}/rooms/{code}/join"))
        .json(&serde_json::json!({ "name": name }));
    let still = Still {
        url: format!("{base}/rooms/{code}"),
        secret: secret.clone(),
    };
    send::<Joined>(request, secret, true)
        .await
        .map(|joined| Join {
            url: joined.url,
            token: joined.token,
            still: Some(still),
        })
}

/// A última miniatura da tela de `identity` na sala `code`, em JPEG.
pub async fn still(
    base: String,
    secret: String,
    code: String,
    identity: String,
) -> Result<Vec<u8>, Error> {
    let answer = async move {
        let response = HTTP
            .get(format!("{base}/rooms/{code}/preview/{identity}"))
            .bearer_auth(secret)
            .send()
            .await
            .and_then(|response| response.error_for_status())
            .map_err(|_| Error::Offline)?;
        let bytes = response.bytes().await.map_err(|_| Error::Offline)?;
        Ok(bytes.to_vec())
    };
    RUNTIME.spawn(answer).await.unwrap_or(Err(Error::Offline))
}

/// Avisos de que a lista de salas mudou (`GET /rooms/events`): cada `()` pede um `rooms` na
/// hora. O stream reconecta sozinho (1 s dobrando até 30 s) e acaba quando o receptor cai.
pub fn room_events(base: String, secret: String) -> tokio::sync::mpsc::Receiver<()> {
    let (changed, receiver) = tokio::sync::mpsc::channel(1);
    let closed = changed.clone();
    let stream = async move {
        use futures::StreamExt as _;
        // Sem o timeout total do HTTP, que cortaria o stream; o ping de 25 s mostra se ele vive.
        let Ok(client) = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .build()
        else {
            return;
        };
        let mut wait = Duration::from_secs(1);
        loop {
            let request = client
                .get(format!("{base}/rooms/events"))
                .bearer_auth(&secret)
                .send();
            // Servidor que aceita e não responde cai na espera crescente, como os outros erros.
            let response = tokio::time::timeout(Duration::from_secs(15), request).await;
            if let Ok(Ok(response)) = response.map(|sent| sent.and_then(|r| r.error_for_status())) {
                // Um aviso perdido enquanto desconectado: a lista confere na volta.
                let _ = changed.try_send(());
                let mut body = response.bytes_stream();
                let mut lines = Lines::default();
                while let Ok(Some(Ok(chunk))) =
                    tokio::time::timeout(Duration::from_secs(60), body.next()).await
                {
                    // Só um stream que já mandou algo (até o ping) volta a esperar 1 s.
                    wait = Duration::from_secs(1);
                    if lines.changed(&chunk) {
                        let _ = changed.try_send(()); // cheio: um aviso já espera
                    }
                }
            }
            // Até 1 s a mais, ao acaso (chaves aleatórias do RandomState): depois de um deploy
            // os apps não voltam todos juntos.
            let jitter = std::hash::BuildHasher::build_hasher(&std::hash::RandomState::new());
            let jitter = std::hash::Hasher::finish(&jitter) % 1000;
            tokio::time::sleep(wait + Duration::from_millis(jitter)).await;
            wait = (wait * 2).min(Duration::from_secs(30));
        }
    };
    RUNTIME.spawn(async move {
        tokio::select! {
            () = closed.closed() => {}
            () = stream => {}
        }
    });
    receiver
}

/// Junta os pedaços do stream em linhas e acha os `event: changed`.
#[derive(Default)]
struct Lines(Vec<u8>);

impl Lines {
    /// Se este pedaço completou algum `event: changed`.
    fn changed(&mut self, chunk: &[u8]) -> bool {
        self.0.extend_from_slice(chunk);
        let mut changed = false;
        while let Some(end) = self.0.iter().position(|&byte| byte == b'\n') {
            let line = &self.0[..end];
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            changed |= line
                .strip_prefix(b"event:")
                .map(|value| value.strip_prefix(b" ").unwrap_or(value))
                == Some(&b"changed"[..]);
            self.0.drain(..=end);
        }
        // Linha sem fim não é da room-api: não cresce sem limite.
        if self.0.len() > 4096 {
            self.0.clear();
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};

    use super::*;

    fn named(names: &[&'static str]) -> String {
        people_label(names.iter().map(|name| (*name, *name)))
    }

    #[test]
    fn a_temporary_room_is_named_by_its_people() {
        assert_eq!(named(&[]), "Sala vazia");
        assert_eq!(named(&["Charlie"]), "Charlie");
        assert_eq!(named(&["Bia", "Léo"]), "Bia e Léo");
        assert_eq!(named(&["Bia", "Léo", "Caio"]), "Bia, Léo e Caio");
        assert_eq!(named(&["Bia", "Léo", "Caio", "Ana"]), "Bia, Léo e mais 2");
        assert_eq!(
            named(&["Bia", "Léo", "Caio", "Ana", "Davi"]),
            "Bia, Léo e mais 3"
        );
    }

    #[test]
    fn peep_music_never_names_a_room() {
        let music = (crate::room::MUSIC_IDENTITY, "Peep Music");
        assert_eq!(people_label([music]), "Sala vazia");
        assert_eq!(
            people_label([("b", "Bia"), music, ("l", "Léo")]),
            "Bia e Léo"
        );
    }

    #[test]
    fn a_fixed_room_keeps_its_name() {
        let person = |name: &str| Person {
            identity: name.to_lowercase(),
            name: name.into(),
            mic: false,
            camera: false,
            screen: false,
            deafened: false,
            emoji: String::new(),
            watching: String::new(),
            preview: None,
        };
        let mut room = Room {
            code: "ABC-DEF".into(),
            name: "Jogatina".into(),
            fixed: true,
            people: vec![person("Bia")],
        };
        assert_eq!(room.label(), "Jogatina");
        room.name.clear();
        assert_eq!(room.label(), "Bia");
    }

    #[test]
    fn event_lines_split_across_chunks() {
        let mut lines = Lines::default();
        assert!(!lines.changed(b": ping\n\nevent: cha"));
        assert!(lines.changed(b"nged\r\ndata:\n\n"));
        assert!(!lines.changed(b"event: changedx\n\n: ping\n\n"));
        assert!(!lines.changed(b"event:"));
        assert!(lines.changed(b"changed\n"));
        assert!(!lines.changed(b"data: event: changed\n"));
    }

    /// Sobe um servidor que responde `response` a uma requisição e devolve o endereço dele e o
    /// que recebeu.
    fn serve(response: String) -> (String, std::thread::JoinHandle<String>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let received = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = String::new();
            let mut buffer = [0; 2048];
            // O corpo pode chegar depois do cabeçalho: lê até fechar o tamanho anunciado.
            loop {
                let read = stream.read(&mut buffer).unwrap();
                request.push_str(&String::from_utf8_lossy(&buffer[..read]));
                let Some((head, body)) = request.split_once("\r\n\r\n") else {
                    continue;
                };
                let announced = head
                    .to_lowercase()
                    .split_once("content-length: ")
                    .and_then(|(_, rest)| rest.lines().next()?.parse().ok())
                    .unwrap_or(0);
                if body.len() >= announced || read == 0 {
                    break;
                }
            }
            stream.write_all(response.as_bytes()).unwrap();
            request
        });
        (base, received)
    }

    fn get(response: &str) -> (Result<Server, Error>, String) {
        let (base, received) = serve(response.to_string());
        let result = futures::executor::block_on(rooms(base, "chave".into()));
        (result, received.join().unwrap())
    }

    #[test]
    fn lists_rooms_with_the_key_in_the_header() {
        let body = r#"{"name":"Galera","rooms":[{"code":"ABC-DEF","name":"Jogatina","fixed":true,"people":[{"identity":"1","name":"Dudu","mic":true,"camera":false,"screen":true,"emoji":"🦊","watching":"2"}]},{"code":"KJ7-29F","name":"","fixed":false,"people":[]}]}"#;
        let (result, received) = get(&format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        ));
        let server = result.unwrap();
        assert!(received.starts_with("GET /rooms "));
        assert!(
            received
                .to_lowercase()
                .contains("authorization: bearer chave")
        );
        assert_eq!(server.name, "Galera");
        assert_eq!(server.rooms[0].label(), "Jogatina");
        assert!(server.rooms[0].people[0].screen);
        assert_eq!(server.rooms[0].people[0].emoji, "🦊");
        assert_eq!(server.rooms[0].people[0].watching, "2");
        // A temporária sem ninguém não mostra o código.
        assert_eq!(server.rooms[1].label(), "Sala vazia");
    }

    #[test]
    fn refused_key_is_told_apart_from_a_server_that_does_not_answer() {
        let (result, _) =
            get("HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
        assert_eq!(result, Err(Error::Key));

        let (result, _) =
            get("HTTP/1.1 502 Bad Gateway\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
        assert_eq!(result, Err(Error::Offline));

        let closed = futures::executor::block_on(rooms("http://127.0.0.1:1".into(), "x".into()));
        assert_eq!(closed, Err(Error::Offline));
    }

    #[test]
    fn joining_sends_the_name_and_reads_the_token() {
        let body = r#"{"token":"jwt","url":"ws://lk","room":"ABC-DEF"}"#;
        let (base, received) = serve(format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        ));
        let joined = futures::executor::block_on(join(
            base,
            "chave".into(),
            "ABC-DEF".into(),
            "Davi".into(),
        ))
        .unwrap();
        let received = received.join().unwrap();
        assert!(received.starts_with("POST /rooms/ABC-DEF/join "));
        assert!(received.ends_with(r#"{"name":"Davi"}"#));
        assert_eq!(
            (joined.url.as_str(), joined.token.as_str()),
            ("ws://lk", "jwt")
        );
    }

    #[test]
    fn joining_by_link_sends_the_key_and_reads_the_pass_of_a_private_room() {
        let ok = |body: &str| {
            format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
        };
        let (base, received) = serve(ok(
            r#"{"token":"jwt","url":"ws://lk","room":"ABC-DEF","pass":"pass.ABC-DEF.1.x","serverName":"Galera","private":true}"#,
        ));
        let invited = futures::executor::block_on(invite(
            base.clone(),
            "chave".into(),
            "L1nk".into(),
            "Davi".into(),
        ))
        .unwrap();
        let received = received.join().unwrap();
        assert!(received.starts_with("POST /invites/L1nk/join "));
        assert!(
            received
                .to_lowercase()
                .contains("authorization: bearer chave")
        );
        assert_eq!(invited.code, "ABC-DEF");
        assert_eq!(invited.pass.as_deref(), Some("pass.ABC-DEF.1.x"));
        let still = invited.join.still.unwrap();
        assert_eq!(still.url, format!("{base}/rooms/ABC-DEF"));
        assert_eq!(still.secret, "pass.ABC-DEF.1.x");

        // Sala aberta ou fixa: sem passe, as requisições dela vão com a chave.
        let (base, _) = serve(ok(
            r#"{"token":"jwt","url":"ws://lk","room":"KJ7-29F","serverName":"Galera","private":false}"#,
        ));
        let open =
            futures::executor::block_on(invite(base, "chave".into(), "L2nk".into(), "Davi".into()))
                .unwrap();
        assert_eq!(open.pass, None);
        assert_eq!(open.join.still.unwrap().secret, "chave");

        let (base, _) = serve(
            "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_string(),
        );
        let revoked =
            futures::executor::block_on(invite(base, "chave".into(), "x".into(), "D".into()));
        assert!(matches!(revoked, Err(Error::Missing)));
    }

    #[test]
    fn a_code_that_does_not_exist_is_told_apart() {
        let (base, _) = serve(
            "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_string(),
        );
        let missing =
            futures::executor::block_on(join(base, "x".into(), "ABC-DEF".into(), "D".into()));
        assert!(matches!(missing, Err(Error::Missing)));
    }
}
