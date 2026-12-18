//! As chamadas do chat à room-api. Os erros já saem como o texto que a pessoa lê.

use std::io::Read as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures::channel::mpsc::UnboundedSender;
use reqwest::{RequestBuilder, StatusCode, header};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::ChatServer;
use super::model::{File, Message};
use crate::api::{HTTP, RUNTIME};

const OFFLINE: &str = "Servidor não respondeu";

/// De onde saem os bytes de um envio: o arquivo escolhido ou a imagem colada.
#[derive(Clone)]
pub enum Source {
    Path(PathBuf),
    Bytes(Arc<[u8]>),
}

/// Roda no tokio (o reqwest precisa dele) e morre junto com quem espera: cancelar um envio
/// derruba a requisição.
pub fn on_runtime<T: Send + 'static>(
    request: impl Future<Output = Result<T, &'static str>> + Send + 'static,
) -> impl Future<Output = Result<T, &'static str>> {
    struct Abort(tokio::task::AbortHandle);
    impl Drop for Abort {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let running = RUNTIME.spawn(request);
    let abort = Abort(running.abort_handle());
    async move {
        let _abort = abort;
        running.await.unwrap_or(Err(OFFLINE))
    }
}

pub fn file_url(api_url: &str, id: &str) -> String {
    format!("{api_url}/files/{id}")
}

fn refusal(status: StatusCode) -> &'static str {
    match status {
        StatusCode::UNAUTHORIZED => "Chave recusada",
        StatusCode::NOT_FOUND => "A sala acabou",
        StatusCode::PAYLOAD_TOO_LARGE => "Sala sem espaço para o arquivo",
        StatusCode::UNSUPPORTED_MEDIA_TYPE => "Tipo de arquivo recusado",
        StatusCode::TOO_MANY_REQUESTS => "Muitos envios seguidos",
        _ => "Servidor recusou",
    }
}

async fn answer<T: DeserializeOwned>(request: RequestBuilder) -> Result<T, &'static str> {
    let offline = |error: reqwest::Error| {
        log::warn!("chat: {error}");
        OFFLINE
    };
    let response = request.send().await.map_err(offline)?;
    if !response.status().is_success() {
        return Err(refusal(response.status()));
    }
    response.json().await.map_err(offline)
}

pub async fn history(server: Arc<ChatServer>) -> Result<Vec<Message>, &'static str> {
    #[derive(Deserialize)]
    struct History {
        messages: Vec<Message>,
    }
    let request = HTTP
        .get(format!("{}/rooms/{}/messages", server.api_url, server.code))
        .bearer_auth(&server.invite_secret);
    answer::<History>(request)
        .await
        .map(|history| history.messages)
}

/// Publica texto, arquivo já enviado, ou os dois. O servidor devolve a mensagem e a espalha
/// pela sala.
pub async fn post(
    server: Arc<ChatServer>,
    text: String,
    file: Option<String>,
) -> Result<Message, &'static str> {
    let body = serde_json::json!({
        "name": server.name,
        "identity": server.identity,
        "text": text,
        "file": file.unwrap_or_default(),
    });
    let request = HTTP
        .post(format!("{}/rooms/{}/messages", server.api_url, server.code))
        .bearer_auth(&server.invite_secret)
        .json(&body);
    answer(request).await
}

/// Envia o corpo cru do arquivo e avisa em `progress` quantos bytes já saíram.
pub async fn upload(
    server: Arc<ChatServer>,
    name: String,
    mime: &'static str,
    source: Source,
    size: u64,
    progress: UnboundedSender<u64>,
) -> Result<File, &'static str> {
    let reader: Box<dyn std::io::Read + Send> = match source {
        Source::Path(path) => Box::new(std::fs::File::open(path).map_err(|error| {
            log::warn!("chat: {error}");
            "Arquivo não abriu"
        })?),
        Source::Bytes(bytes) => Box::new(std::io::Cursor::new(bytes)),
    };
    // shortcut: a leitura do disco bloqueia uma thread do tokio por pedaço de 64 KiB; passar
    // para `tokio::fs` se um disco lento travar o áudio.
    let chunks = futures::stream::try_unfold((reader, 0u64), move |(mut reader, sent)| {
        let progress = progress.clone();
        async move {
            let mut chunk = vec![0; 64 << 10];
            let read = reader.read(&mut chunk)?;
            chunk.truncate(read);
            let sent = sent + read as u64;
            progress.unbounded_send(sent).ok();
            std::io::Result::Ok((read > 0).then_some((chunk, (reader, sent))))
        }
    });
    let request = HTTP
        .post(format!("{}/rooms/{}/files", server.api_url, server.code))
        .query(&[("name", &name)])
        .bearer_auth(&server.invite_secret)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_LENGTH, size)
        // O limite de 8 s do cliente é para consultas; 100 MB numa rede lenta levam minutos.
        .timeout(Duration::from_secs(30 * 60))
        .body(reqwest::Body::wrap_stream(chunks));
    answer(request).await
}

/// Os bytes de uma imagem do chat. O `img` do GPUI só baixa URL com um cliente HTTP instalado
/// no app, e o app não instala nenhum.
pub async fn image(server: Arc<ChatServer>, id: String) -> Result<Vec<u8>, &'static str> {
    let offline = |error: reqwest::Error| {
        log::warn!("chat: {error}");
        OFFLINE
    };
    let response = HTTP
        .get(file_url(&server.api_url, &id))
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .map_err(offline)?
        .error_for_status()
        .map_err(offline)?;
    Ok(response.bytes().await.map_err(offline)?.into())
}
