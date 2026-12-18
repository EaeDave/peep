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
    /// Sala temporária não tem nome: mostra o código.
    pub fn label(&self) -> &str {
        if self.name.is_empty() {
            &self.code
        } else {
            &self.name
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Server {
    /// Nome que o dono deu ao servidor; vazio quando ele não deu.
    #[serde(default)]
    pub name: String,
    pub rooms: Vec<Room>,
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
        // O link é a chave da entrada por convite: ela vai sem cabeçalho.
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

/// O link novo de uma sala privada, e a chave de convidado que vale com ele.
#[derive(Debug, Deserialize)]
pub struct NewLink {
    pub link: String,
    pub guest: String,
}

/// Troca o link da sala privada `code`: o antigo para de valer na hora, e a chave de convidado
/// dele também.
pub async fn new_link(base: String, secret: String, code: String) -> Result<NewLink, Error> {
    let request = HTTP.post(format!("{base}/rooms/{code}/link"));
    send(request, secret, true).await
}

/// A entrada pelo link de uma sala privada.
pub struct Invited {
    pub join: Join,
    pub code: String,
    /// A chave de convidado: vale só nesta sala, e por um tempo.
    pub guest: String,
    pub server_name: String,
}

/// Entra na sala do `link`, sem a chave do servidor.
pub async fn invite(base: String, link: String, name: String) -> Result<Invited, Error> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Joined {
        token: String,
        url: String,
        room: String,
        guest: String,
        #[serde(default)]
        server_name: String,
    }
    let request = HTTP
        .post(format!("{base}/invites/{link}/join"))
        .json(&serde_json::json!({ "name": name }));
    let joined = send::<Joined>(request, String::new(), true).await?;
    Ok(Invited {
        join: Join {
            url: joined.url,
            token: joined.token,
            still: Some(Still {
                url: format!("{base}/rooms/{}/preview", joined.room),
                secret: joined.guest.clone(),
            }),
        },
        code: joined.room,
        guest: joined.guest,
        server_name: joined.server_name,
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
        url: format!("{base}/rooms/{code}/preview"),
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

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};

    use super::*;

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
        let body = r#"{"name":"Galera","rooms":[{"code":"ABC-DEF","name":"Jogatina","fixed":true,"people":[{"identity":"1","name":"Dudu","mic":true,"camera":false,"screen":true}]},{"code":"KJ7-29F","name":"","fixed":false,"people":[]}]}"#;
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
        assert_eq!(server.rooms[1].label(), "KJ7-29F");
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
    fn joining_by_link_sends_no_key_and_reads_the_guest_key() {
        let body = r#"{"token":"jwt","url":"ws://lk","room":"ABC-DEF","guest":"guest.ABC-DEF.1.x","serverName":"Galera","private":true}"#;
        let (base, received) = serve(format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        ));
        let invited =
            futures::executor::block_on(invite(base.clone(), "L1nk".into(), "Davi".into()))
                .unwrap();
        let received = received.join().unwrap();
        assert!(received.starts_with("POST /invites/L1nk/join "));
        assert!(!received.to_lowercase().contains("authorization"));
        assert_eq!(
            (invited.code.as_str(), invited.guest.as_str()),
            ("ABC-DEF", "guest.ABC-DEF.1.x")
        );
        assert_eq!(invited.server_name, "Galera");
        let still = invited.join.still.unwrap();
        assert_eq!(still.url, format!("{base}/rooms/ABC-DEF/preview"));
        assert_eq!(still.secret, "guest.ABC-DEF.1.x");

        let (base, _) = serve(
            "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_string(),
        );
        let revoked = futures::executor::block_on(invite(base, "x".into(), "D".into()));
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
