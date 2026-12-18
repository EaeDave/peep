//! Cliente da room-api.

use std::sync::LazyLock;
use std::time::Duration;

use serde::Deserialize;

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Person {
    pub identity: String,
    pub name: String,
    pub mic: bool,
    pub camera: bool,
    pub screen: bool,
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

async fn request_rooms(base: &str, secret: &str) -> Result<Server, Error> {
    let offline = |error: reqwest::Error| {
        log::warn!("lista de salas: {error}");
        Error::Offline
    };
    let response = HTTP
        .get(format!("{base}/rooms"))
        .bearer_auth(secret)
        .send()
        .await
        .map_err(offline)?;
    if response.status() == reqwest::StatusCode::UNAUTHORIZED {
        return Err(Error::Key);
    }
    response
        .error_for_status()
        .map_err(offline)?
        .json()
        .await
        .map_err(offline)
}

/// As salas do servidor e quem está em cada uma. Pode ser aguardado de fora do tokio.
pub async fn rooms(base: String, secret: String) -> Result<Server, Error> {
    RUNTIME
        .spawn(async move { request_rooms(&base, &secret).await })
        .await
        .unwrap_or(Err(Error::Offline))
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
            let mut buffer = [0; 2048];
            let read = stream.read(&mut buffer).unwrap();
            stream.write_all(response.as_bytes()).unwrap();
            String::from_utf8_lossy(&buffer[..read]).into_owned()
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
            get("HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
        assert_eq!(result, Err(Error::Offline));

        let closed = futures::executor::block_on(rooms("http://127.0.0.1:1".into(), "x".into()));
        assert_eq!(closed, Err(Error::Offline));
    }
}
