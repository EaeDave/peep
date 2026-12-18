//! Sessão de sala: conexão com o LiveKit, áudio e estado. Não conhece o GPUI: a janela só lê o
//! `Snapshot` e manda comandos.

use tokio::sync::{mpsc, watch};

/// O que a room-api devolve em `POST /rooms/{code}/join`.
#[derive(Clone, Debug)]
pub struct Join {
    pub url: String,
    pub token: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MicSource {
    /// O microfone padrão do sistema.
    Default,
    /// Um tom contínuo nesta frequência (Hz) no lugar do microfone: teste sem dispositivo.
    Tone(f32),
}

#[derive(Clone, Debug)]
pub struct Options {
    pub muted: bool,
    pub deafened: bool,
    pub mic: MicSource,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Link {
    Connecting,
    Connected,
    /// A conexão caiu e o SDK está tentando voltar.
    Reconnecting,
    /// A sessão acabou. `Some` traz o motivo quando não foi a própria pessoa que saiu.
    Closed(Option<String>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Member {
    pub identity: String,
    pub name: String,
    pub me: bool,
    /// Tem microfone publicado e aberto.
    pub mic: bool,
    pub camera: bool,
    pub screen: bool,
    pub speaking: bool,
    /// Volume da voz agora, de 0 a 1, já suavizado para desenhar.
    pub level: f32,
    /// Volume com que esta pessoa toca aqui, de 0 a 2 (1 é o normal). Não vale para `me`.
    pub volume: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub link: Link,
    /// Eu primeiro, depois os outros por ordem de entrada.
    pub members: Vec<Member>,
    pub muted: bool,
    /// Som desligado: nada toca e o microfone fica fechado junto.
    pub deafened: bool,
}

/// Uma mensagem de dados da sala (o chat usa).
#[derive(Clone, Debug)]
pub struct Data {
    pub from: Option<String>,
    pub topic: Option<String>,
    pub payload: Vec<u8>,
}

/// Uma sala aberta. Soltar a `Session` sai da sala e fecha o áudio.
pub struct Session {
    snapshot: watch::Receiver<Snapshot>,
}

impl Session {
    /// Entra na sala sem bloquear: o andamento chega pelo `snapshot`, começando em
    /// `Link::Connecting`. Roda em `api::RUNTIME`.
    pub fn join(join: Join, options: Options) -> Self {
        let _ = (join, options);
        todo!("motor da sala")
    }

    pub fn snapshot(&self) -> watch::Receiver<Snapshot> {
        self.snapshot.clone()
    }

    /// As mensagens de dados que chegam. Só o primeiro que chamar recebe.
    pub fn data(&self) -> Option<mpsc::UnboundedReceiver<Data>> {
        todo!("motor da sala")
    }

    pub fn set_muted(&self, muted: bool) {
        let _ = muted;
        todo!("motor da sala")
    }

    pub fn set_deafened(&self, deafened: bool) {
        let _ = deafened;
        todo!("motor da sala")
    }

    /// Volume com que `identity` toca aqui, de 0 a 2.
    pub fn set_volume(&self, identity: &str, volume: f32) {
        let _ = (identity, volume);
        todo!("motor da sala")
    }
}
