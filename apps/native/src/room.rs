//! Sessão de sala: conexão com o LiveKit, áudio e estado. Não conhece o GPUI: a janela só lê o
//! `Snapshot` e manda comandos.

// Com o caminho escrito, os dois módulos são achados também quando o `peep-eco` inclui este
// arquivo por `#[path]`.
#[path = "room/audio.rs"]
mod audio;
#[path = "room/device.rs"]
mod device;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt as _;
use livekit::options::TrackPublishOptions;
use livekit::prelude::{
    LocalAudioTrack, LocalTrack, Participant, RemoteAudioTrack, RemoteTrack, Room, RoomError,
    RoomEvent, RoomOptions, TrackSource,
};
use livekit::rtc_engine::EngineError;
use livekit::webrtc::audio_source::RtcAudioSource;
use livekit::webrtc::audio_stream::native::NativeAudioStream;
use livekit::{DataPacket, DisconnectReason};
use livekit_signaling::SignalError;
use tokio::sync::{mpsc, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::MissedTickBehavior;

use self::audio::{Audio, FRAME, RATE, Tone};
use crate::api::RUNTIME;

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
    #[allow(dead_code)] // só o peep-eco usa
    Tone(f32),
}

#[derive(Clone, Debug)]
pub struct Options {
    pub muted: bool,
    pub deafened: bool,
    pub mic: MicSource,
    /// Volumes salvos, pelo nome da pessoa: valem desde o primeiro som de quem entra, antes de a
    /// janela ter a chance de mandar `set_volume`.
    pub volumes: HashMap<String, f32>,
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
    /// O que a pessoa escolheu. Com o som desligado o microfone fecha sem mexer nisto, e é para
    /// este estado que ele volta quando o som religa.
    pub muted: bool,
    /// Som desligado: nada toca e o microfone fica fechado junto.
    pub deafened: bool,
    /// Por que ninguém me ouve, quando não foi escolha minha: sem microfone, ou ele parou.
    pub mic_error: Option<String>,
    /// Por que não ouço ninguém, quando não foi escolha minha: sem saída de som, ou ela parou.
    pub output_error: Option<String>,
}

/// Uma mensagem de dados da sala (o chat usa).
#[allow(dead_code)] // shortcut: o chat entra no PEEP-25 e tira este allow
#[derive(Clone, Debug)]
pub struct Data {
    pub from: Option<String>,
    pub topic: Option<String>,
    pub payload: Vec<u8>,
}

enum Command {
    Muted(bool),
    Deafened(bool),
    Volume(String, f32),
    #[allow(dead_code)] // shortcut: o chat entra no PEEP-25 e tira este allow
    Publish(Vec<u8>, Option<String>),
}

/// De onde a saída de som puxa a mistura: enche o bloco (múltiplo de 10 ms, mono, 48 kHz) que
/// vai tocar daqui ao tempo dado.
pub(crate) type Render = Box<dyn FnMut(&mut [i16], Duration) + Send>;
/// Como um dispositivo avisa que parou de vez.
pub(crate) type Lost = Box<dyn FnMut() + Send>;

/// Uma sala aberta. Soltar a `Session` sai da sala e fecha o áudio.
pub struct Session {
    snapshot: watch::Receiver<Snapshot>,
    commands: mpsc::UnboundedSender<Command>,
    data: Mutex<Option<mpsc::UnboundedReceiver<Data>>>,
}

impl Session {
    /// Entra na sala sem bloquear: o andamento chega pelo `snapshot`, começando em
    /// `Link::Connecting`. Roda em `api::RUNTIME`.
    pub fn join(join: Join, options: Options) -> Self {
        Self::start(join, options, device::play)
    }

    /// Como `join`, mas quem toca a mistura é `play`, no lugar da saída de som: o `peep-eco` mede
    /// assim o que chegaria ao alto-falante, sem fazer barulho. O que `play` devolve fica vivo
    /// até a sessão acabar.
    pub(crate) fn start(
        join: Join,
        options: Options,
        play: impl FnOnce(Render, Lost) -> Result<Box<dyn Send>, String> + Send + 'static,
    ) -> Self {
        let (commands, inbox) = mpsc::unbounded_channel();
        let (outbox, data) = mpsc::unbounded_channel();
        let (state, snapshot) = watch::channel(Snapshot {
            link: Link::Connecting,
            members: Vec::new(),
            muted: options.muted,
            deafened: options.deafened,
            mic_error: None,
            output_error: None,
        });
        RUNTIME.spawn(async move {
            let mut engine = Engine::new(state, &options);
            engine.saved = options.volumes;
            let reason = engine.run(join, options.mic, play, inbox, outbox).await;
            engine.state.send_modify(|snapshot| {
                snapshot.link = Link::Closed(reason);
                snapshot.members.clear();
            });
        });
        Self {
            snapshot,
            commands,
            data: Mutex::new(Some(data)),
        }
    }

    pub fn snapshot(&self) -> watch::Receiver<Snapshot> {
        self.snapshot.clone()
    }

    /// As mensagens de dados que chegam. Só o primeiro que chamar recebe.
    #[allow(dead_code)] // shortcut: o chat entra no PEEP-25 e tira este allow
    pub fn data(&self) -> Option<mpsc::UnboundedReceiver<Data>> {
        self.data.lock().unwrap().take()
    }

    pub fn set_muted(&self, muted: bool) {
        self.commands.send(Command::Muted(muted)).ok();
    }

    pub fn set_deafened(&self, deafened: bool) {
        self.commands.send(Command::Deafened(deafened)).ok();
    }

    /// Volume com que `identity` toca aqui, de 0 a 2.
    pub fn set_volume(&self, identity: &str, volume: f32) {
        let volume = volume.clamp(0.0, 2.0);
        self.commands
            .send(Command::Volume(identity.to_owned(), volume))
            .ok();
    }

    /// Manda `payload` para a sala inteira, com entrega garantida. Não espera o envio: uma falha
    /// só vai para o log.
    #[allow(dead_code)] // shortcut: o chat entra no PEEP-25 e tira este allow
    pub fn publish(&self, payload: Vec<u8>, topic: Option<String>) {
        self.commands.send(Command::Publish(payload, topic)).ok();
    }
}

/// De quanto em quanto tempo o `Snapshot` pode mudar: 20 vezes por segundo.
const TICK: Duration = Duration::from_millis(50);
const LOST: &str = "A conexão com a sala caiu.";
const REFUSED: &str = "O servidor recusou a entrada na sala.";

#[derive(Clone, Copy)]
enum Fault {
    Mic,
    Output,
}

/// Lê o áudio de uma trilha e põe na mistura, até ser solto.
struct Listener(JoinHandle<()>);

impl Listener {
    fn new(audio: Arc<Audio>, track: &RemoteAudioTrack) -> Self {
        let key = track.sid().to_string();
        // A fila deste fluxo é curta e descarta o mais velho: uma leitura atrasada não acumula.
        let mut stream = NativeAudioStream::new(track.rtc_track(), RATE as i32, 1);
        Self(tokio::spawn(async move {
            while let Some(frame) = stream.next().await {
                audio.mixer.lock().unwrap().push(&key, &frame.data);
            }
        }))
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// O lado de dentro de uma `Session`: vive numa tarefa do tokio até a sessão acabar.
struct Engine {
    state: watch::Sender<Snapshot>,
    audio: Arc<Audio>,
    track: LocalAudioTrack,
    /// O que a janela pediu por `set_volume`, pela identidade.
    volumes: HashMap<String, f32>,
    /// Os volumes salvos, pelo nome, para quem a janela ainda não ajustou.
    saved: HashMap<String, f32>,
}

impl Engine {
    fn new(state: watch::Sender<Snapshot>, options: &Options) -> Self {
        let audio = Arc::new(Audio::new(options.mic == MicSource::Default));
        audio.mixer.lock().unwrap().set_deafened(options.deafened);
        let track = LocalAudioTrack::create_audio_track(
            "microfone",
            RtcAudioSource::Native(audio.source()),
        );
        let engine = Self {
            state,
            audio,
            track,
            volumes: HashMap::new(),
            saved: HashMap::new(),
        };
        engine.sync_mic();
        engine
    }

    /// O volume de uma pessoa: o que a janela pediu, senão o salvo pelo nome, senão o normal.
    fn volume_of(&self, identity: &str, name: &str) -> f32 {
        self.volumes
            .get(identity)
            .or_else(|| self.saved.get(name))
            .copied()
            .unwrap_or(1.0)
    }

    /// Abre ou fecha o microfone conforme o estado. Fechado, a trilha fica muda para os outros.
    fn sync_mic(&self) {
        let open = {
            let snapshot = self.state.borrow();
            !snapshot.muted && !snapshot.deafened && snapshot.mic_error.is_none()
        };
        self.audio.set_open(open);
        if open {
            self.track.unmute();
        } else {
            self.track.mute();
        }
    }

    fn mic_failed(&self, why: &str) {
        self.state
            .send_modify(|snapshot| snapshot.mic_error = Some(why.to_owned()));
        self.sync_mic();
    }

    fn apply(&mut self, command: Command) {
        match command {
            Command::Muted(muted) => self.state.send_modify(|snapshot| snapshot.muted = muted),
            Command::Deafened(deafened) => {
                self.audio.mixer.lock().unwrap().set_deafened(deafened);
                self.state
                    .send_modify(|snapshot| snapshot.deafened = deafened);
            }
            Command::Volume(identity, volume) => {
                self.audio
                    .mixer
                    .lock()
                    .unwrap()
                    .set_volume(&identity, volume);
                self.volumes.insert(identity, volume);
                return;
            }
            // Na sala, `live` manda antes de chegar aqui.
            Command::Publish(..) => {
                log::warn!("mensagem de dados descartada: a sala ainda não conectou");
                return;
            }
        }
        self.sync_mic();
    }

    /// A sessão do começo ao fim. Devolve por que acabou: `None` quando a `Session` foi solta
    /// (o canal de comandos fecha).
    async fn run(
        &mut self,
        join: Join,
        mic: MicSource,
        play: impl FnOnce(Render, Lost) -> Result<Box<dyn Send>, String>,
        mut commands: mpsc::UnboundedReceiver<Command>,
        data: mpsc::UnboundedSender<Data>,
    ) -> Option<String> {
        let connect = Room::connect(&join.url, &join.token, RoomOptions::default());
        tokio::pin!(connect);
        let (room, events) = loop {
            tokio::select! {
                connected = &mut connect => match connected {
                    Ok(connected) => break connected,
                    Err(error) => {
                        log::warn!("entrada na sala: {error}");
                        return Some(refusal(&error).to_owned());
                    }
                },
                command = commands.recv() => self.apply(command?),
            }
        };
        let reason = self
            .live(&room, events, mic, play, &mut commands, data)
            .await;
        // Quando foi o servidor que derrubou, a sala já fechou e isto não faz nada.
        room.close().await.ok();
        reason
    }

    /// Da conexão pronta até a sessão acabar. O áudio aberto aqui fecha na saída.
    async fn live(
        &mut self,
        room: &Room,
        mut events: mpsc::UnboundedReceiver<RoomEvent>,
        mic: MicSource,
        play: impl FnOnce(Render, Lost) -> Result<Box<dyn Send>, String>,
        commands: &mut mpsc::UnboundedReceiver<Command>,
        data: mpsc::UnboundedSender<Data>,
    ) -> Option<String> {
        self.state
            .send_modify(|snapshot| snapshot.link = Link::Connected);
        let mut levels = HashMap::new();
        self.refresh(room, &mut levels);

        let (faults, mut lost) = mpsc::unbounded_channel();
        let alarm = |fault: Fault| -> Lost {
            let faults = faults.clone();
            Box::new(move || {
                faults.send(fault).ok();
            })
        };
        let mut tone = None;
        let mut microphone = None;
        match mic {
            MicSource::Tone(hz) => tone = Some(Tone::new(hz)),
            MicSource::Default => match device::capture(self.audio.clone(), alarm(Fault::Mic)) {
                Ok(stream) => microphone = Some(stream),
                Err(why) => self.mic_failed(&why),
            },
        }
        let audio = self.audio.clone();
        let render: Render = Box::new(move |out, delay| audio.render(out, delay));
        let mut output = match play(render, alarm(Fault::Output)) {
            Ok(output) => Some(output),
            Err(why) => {
                self.state
                    .send_modify(|snapshot| snapshot.output_error = Some(why));
                None
            }
        };

        let options = TrackPublishOptions {
            source: TrackSource::Microphone,
            ..Default::default()
        };
        let track = LocalTrack::Audio(self.track.clone());
        // A publicação pode levar até 10 s: quem sai nesse meio tempo sai na hora, e o microfone
        // fecha junto (os locais caem com o retorno).
        let local = room.local_participant();
        let publish = local.publish_track(track, options);
        tokio::pin!(publish);
        let published = loop {
            tokio::select! {
                published = &mut publish => break published,
                command = commands.recv() => self.apply(command?),
            }
        };
        if let Err(error) = published {
            log::warn!("publicação do microfone: {error}");
            drop(microphone.take());
            self.mic_failed("Não deu para publicar o microfone nesta sala.");
        }

        let mut voices = HashMap::new();
        // Os envios de dados em andamento: soltos aqui, os que faltam são cancelados.
        let mut sending = JoinSet::new();
        let mut dirty = true;
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        // Um quadro do tom a cada 10 ms. Atrasou, manda os que faltam em seguida: o ritmo médio
        // é o que importa para quem recebe.
        let mut beat = tokio::time::interval(Duration::from_millis(10));
        loop {
            tokio::select! {
                command = commands.recv() => match command? {
                    Command::Publish(payload, topic) => {
                        let local = room.local_participant();
                        let packet = DataPacket { payload, topic, reliable: true, ..Default::default() };
                        sending.spawn(async move {
                            if let Err(error) = local.publish_data(packet).await {
                                log::warn!("envio de dados: {error}");
                            }
                        });
                        continue;
                    }
                    command => self.apply(command),
                },
                Some(_) = sending.join_next(), if !sending.is_empty() => continue,
                event = events.recv() => match event {
                    None => return Some(LOST.to_owned()),
                    Some(RoomEvent::Disconnected { reason }) => return farewell(reason),
                    Some(RoomEvent::Reconnecting) => self
                        .state
                        .send_modify(|snapshot| snapshot.link = Link::Reconnecting),
                    Some(RoomEvent::Reconnected) => self
                        .state
                        .send_modify(|snapshot| snapshot.link = Link::Connected),
                    // Só a voz. O áudio de tela compartilhada ainda não toca.
                    Some(RoomEvent::TrackSubscribed {
                        track: RemoteTrack::Audio(track),
                        publication,
                        participant,
                    }) if publication.source() == TrackSource::Microphone => {
                        let identity = participant.identity().to_string();
                        let volume = self.volume_of(&identity, &participant.name());
                        let key = track.sid().to_string();
                        self.audio.mixer.lock().unwrap().add(key, identity, volume);
                        voices.insert(track.sid(), Listener::new(self.audio.clone(), &track));
                    }
                    Some(RoomEvent::TrackUnsubscribed { track, .. }) => {
                        voices.remove(&track.sid());
                        self.audio.mixer.lock().unwrap().remove(track.sid().as_str());
                    }
                    Some(RoomEvent::DataReceived { payload, topic, participant, .. }) => {
                        let from = participant.map(|participant| participant.identity().to_string());
                        let payload = Arc::unwrap_or_clone(payload);
                        data.send(Data { from, topic, payload }).ok();
                    }
                    // O resto (gente entrando e saindo, trilhas, quem fala) só muda a lista.
                    Some(_) => {}
                },
                Some(fault) = lost.recv() => match fault {
                    Fault::Mic => {
                        drop(microphone.take());
                        self.mic_failed("O microfone parou de responder.");
                    }
                    Fault::Output => {
                        drop(output.take());
                        self.state.send_modify(|snapshot| {
                            snapshot.output_error = Some("A saída de som parou de responder.".to_owned())
                        });
                    }
                },
                _ = tick.tick() => {
                    // Parado, não refaz a lista à toa: só depois de um evento, ou enquanto algum
                    // nível de voz (o meu ou o dos outros) ainda se mexe.
                    if dirty || self.audio.voice().0 > 0.0 {
                        dirty = self.refresh(room, &mut levels);
                    }
                    continue;
                }
                _ = beat.tick(), if tone.is_some() => {
                    if let Some(tone) = &mut tone {
                        let mut frame = [0; FRAME];
                        tone.fill(&mut frame);
                        self.audio.capture(&mut frame, Duration::ZERO);
                    }
                    continue;
                }
            }
            dirty = true;
        }
    }

    /// Refaz a lista de pessoas. Devolve se algum nível de voz ainda está se mexendo.
    fn refresh(&self, room: &Room, levels: &mut HashMap<String, f32>) -> bool {
        let local = room.local_participant();
        let mut members = vec![(
            local.joined_at(),
            member(&Participant::Local(local), true, self.audio.voice(), 1.0),
        )];
        let before = std::mem::take(levels);
        for (identity, participant) in room.remote_participants() {
            let identity = identity.to_string();
            let speaking = participant.is_speaking();
            // O servidor manda o nível de quem fala em saltos, uns por segundo.
            let target = if speaking {
                audio::scale(participant.audio_level())
            } else {
                0.0
            };
            let level = before.get(&identity).copied().unwrap_or(0.0);
            let level = audio::smooth(level, target, TICK.as_secs_f32());
            let volume = self.volume_of(&identity, &participant.name());
            members.push((
                participant.joined_at(),
                member(
                    &Participant::Remote(participant),
                    false,
                    (level, speaking),
                    volume,
                ),
            ));
            if level > 0.0 {
                levels.insert(identity, level);
            }
        }
        let members = ordered(members);
        let moving = members[0].level > 0.0 || !levels.is_empty();
        self.state.send_if_modified(|snapshot| {
            let changed = snapshot.members != members;
            if changed {
                snapshot.members = members;
            }
            changed
        });
        moving
    }
}

fn member(participant: &Participant, me: bool, voice: (f32, bool), volume: f32) -> Member {
    let publications = participant.track_publications();
    let live = |source| {
        publications
            .values()
            .any(|publication| publication.source() == source && !publication.is_muted())
    };
    let identity = participant.identity().to_string();
    let name = participant.name();
    Member {
        name: if name.is_empty() {
            identity.clone()
        } else {
            name
        },
        identity,
        me,
        mic: live(TrackSource::Microphone),
        camera: live(TrackSource::Camera),
        screen: publications
            .values()
            .any(|publication| publication.source() == TrackSource::Screenshare),
        speaking: voice.1,
        // Em centésimos: diferença menor que isso não vale redesenhar.
        level: (voice.0 * 100.0).round() / 100.0,
        volume,
    }
}

/// Eu primeiro, depois os outros por ordem de entrada (cada um com o instante em que entrou). A
/// identidade desempata, para a lista não trocar de ordem de uma hora para outra.
fn ordered(mut members: Vec<(i64, Member)>) -> Vec<Member> {
    members.sort_by(|(a_joined, a), (b_joined, b)| {
        (!a.me, a_joined, &a.identity).cmp(&(!b.me, b_joined, &b.identity))
    });
    members.into_iter().map(|(_, member)| member).collect()
}

/// Por que a entrada na sala não deu certo.
fn refusal(error: &RoomError) -> &'static str {
    match error {
        RoomError::Engine(EngineError::Signal(SignalError::Client(status, _)))
            if matches!(status.as_u16(), 401 | 403) =>
        {
            REFUSED
        }
        _ => "Não deu para conectar à sala.",
    }
}

/// Por que o servidor desconectou. `None` quando quem saiu foi a própria pessoa.
fn farewell(reason: DisconnectReason) -> Option<String> {
    let why = match reason {
        DisconnectReason::ClientInitiated => return None,
        DisconnectReason::ParticipantRemoved => "Você foi removido da sala.",
        DisconnectReason::RoomDeleted | DisconnectReason::RoomClosed => "A sala foi fechada.",
        DisconnectReason::DuplicateIdentity => "Você entrou nesta sala por outro lugar.",
        DisconnectReason::ServerShutdown => "O servidor foi desligado.",
        DisconnectReason::JoinFailure => REFUSED,
        _ => LOST,
    };
    Some(why.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(identity: &str, me: bool) -> Member {
        Member {
            identity: identity.to_owned(),
            name: identity.to_owned(),
            me,
            mic: false,
            camera: false,
            screen: false,
            speaking: false,
            level: 0.0,
            volume: 1.0,
        }
    }

    #[test]
    fn lists_me_first_then_the_others_by_join_time() {
        let members = ordered(vec![
            (300, person("carol", false)),
            (100, person("zeca", false)),
            (900, person("eu", true)),
            (300, person("bia", false)),
            (200, person("ana", false)),
        ]);
        let order: Vec<_> = members.iter().map(|member| &member.identity).collect();
        assert_eq!(order, ["eu", "zeca", "ana", "bia", "carol"]);
    }

    #[test]
    fn tells_why_the_session_ended() {
        assert_eq!(farewell(DisconnectReason::ClientInitiated), None);
        for reason in [
            DisconnectReason::ParticipantRemoved,
            DisconnectReason::RoomDeleted,
            DisconnectReason::ConnectionTimeout,
            DisconnectReason::UnknownReason,
        ] {
            assert!(farewell(reason).is_some_and(|why| !why.is_empty()));
        }
    }
}
