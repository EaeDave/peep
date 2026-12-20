//! Sessão de sala: conexão com o LiveKit, áudio e estado. Não conhece o GPUI: a janela só lê o
//! `Snapshot` e manda comandos.

// Com o caminho escrito, os dois módulos são achados também quando o `peep-eco` inclui este
// arquivo por `#[path]`.
#[path = "room/audio.rs"]
mod audio;
#[path = "room/camera.rs"]
mod camera;
#[path = "room/device.rs"]
mod device;
#[path = "room/mirror.rs"]
mod mirror;
// Só a janela usa: o peep-eco inclui este arquivo e não tem painel.
#[allow(dead_code)]
#[path = "room/picker.rs"]
mod picker;
#[path = "room/publish.rs"]
mod publish;
#[path = "room/share.rs"]
mod share;
#[path = "room/sound.rs"]
mod sound;
#[path = "room/video.rs"]
mod video;

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[allow(unused_imports)] // só a janela usa
pub use self::camera::{CameraPreview, cameras};
#[allow(unused_imports)] // só a janela usa
pub use self::device::Choice;

use futures::StreamExt as _;
use livekit::options::TrackPublishOptions;
use livekit::prelude::{
    LocalAudioTrack, LocalTrack, Participant, RemoteAudioTrack, RemoteTrack, Room, RoomError,
    RoomEvent, RoomOptions, TrackDimension, TrackSource,
};
use livekit::rtc_engine::EngineError;
use livekit::track::VideoQuality;
use livekit::webrtc::audio_source::RtcAudioSource;
use livekit::webrtc::audio_stream::native::NativeAudioStream;
use livekit::webrtc::stats::RtcStats;
use livekit::{DataPacket, DisconnectReason};
use livekit_signaling::SignalError;
use tokio::sync::{mpsc, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::MissedTickBehavior;

use self::audio::{Audio, FRAME, Meter, RATE, Tone};
use self::camera::Preview;
pub use self::mirror::Still;
use self::mirror::{Shown, Target};
#[allow(unused_imports)]
pub use self::picker::{Candidate, HEIGHTS, RATES, allowed, candidates, portal};
use self::publish::{Media, Published};
pub use self::share::{Quality, Source};
pub use self::sound::{clean_leftovers as clean_leftover_sound, release as release_sound};
use self::video::{Decoder, Slot};
pub use self::video::{Feed, Picture};
use crate::api::RUNTIME;

/// O que a room-api devolve em `POST /rooms/{code}/join`.
#[derive(Clone, Debug)]
pub struct Join {
    pub url: String,
    pub token: String,
    /// A rota da sala na room-api: miniaturas da tela e avisos de mudança; `None` não manda.
    pub still: Option<Still>,
}

/// Avisa a room-api que meu microfone, som ou câmera mudou: o LiveKit não manda webhook disso e
/// as outras salas só veriam na próxima consulta. Em segundo plano; erro só vai para o log.
fn announce(still: Option<&Still>, identity: &str) {
    let Some(still) = still else {
        return;
    };
    let request = crate::api::HTTP
        .post(format!("{}/changed", still.url))
        .query(&[("identity", identity)])
        .bearer_auth(&still.secret);
    RUNTIME.spawn(async move {
        if let Err(error) = request.send().await.and_then(|r| r.error_for_status()) {
            log::warn!("aviso de mudança na sala: {error}");
        }
    });
}

/// O atributo LiveKit em que cada um diz de quem é a tela que está assistindo.
const WATCHING: &str = "assistindo";
/// O atributo em que cada um diz que desligou o som ("1"): todos veem o fone cortado.
const DEAFENED: &str = "ensurdecido";
/// O atributo com o emoji que a pessoa escolheu: todo app desenha no avatar dela. A room-api lê
/// o mesmo nome para as listas de salas.
const EMOJI: &str = "emoji";
/// Cabe nas sequências mais longas de emoji (famílias, bandeiras); mais que isso não é um.
const EMOJI_MAX_CHARS: usize = 16;

/// O emoji como o atributo traz, ou vazio quando não cabe num avatar: cada participante escreve
/// os próprios atributos. A room-api usa a mesma regra.
fn clean_emoji(raw: &str) -> String {
    let emoji = raw.trim();
    if emoji.chars().count() > EMOJI_MAX_CHARS {
        return String::new();
    }
    emoji.to_owned()
}

/// A identidade do Peep Music. Aqui, e não em `music`: o peep-eco usa este arquivo sem ele.
pub const MUSIC_IDENTITY: &str = "peep-music";

#[derive(Clone, Debug, PartialEq)]
pub enum MicSource {
    /// Um microfone, pelo id que `devices` devolve; `None` é o padrão do sistema.
    Device(Option<String>),
    /// Um tom contínuo nesta frequência (Hz) no lugar do microfone: teste sem dispositivo.
    #[allow(dead_code)] // só o peep-eco usa
    Tone(f32),
}

#[derive(Clone, Debug)]
pub struct Options {
    pub muted: bool,
    pub deafened: bool,
    pub mic: MicSource,
    /// A saída de som, pelo id que `devices` devolve; `None` é a padrão do sistema.
    pub output: Option<String>,
    /// Supressão de ruído "Leve" no microfone.
    pub denoise: bool,
    /// A câmera, pelo id que `cameras` devolve; `None`, ou uma que sumiu, é a primeira da lista.
    pub camera: Option<String>,
    /// Volumes salvos, pelo nome da pessoa: valem desde o primeiro som de quem entra, antes de a
    /// janela ter a chance de mandar `set_volume`.
    pub volumes: HashMap<String, f32>,
    /// O mesmo para o som da tela que cada um transmite.
    pub stream_volumes: HashMap<String, f32>,
    /// O emoji que mostro aos outros; vazio sem emoji.
    pub emoji: String,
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
    /// O mesmo para o som da tela que ela transmite.
    pub stream_volume: f32,
    /// Largura e altura da tela transmitida, quando quem transmite informa.
    pub screen_size: Option<(u32, u32)>,
    /// De quem é a tela que esta pessoa está assistindo no palco.
    pub watching: Option<String>,
    /// Desligou o som: não ouve a sala.
    pub deafened: bool,
    /// O emoji que a pessoa escolheu; vazio sem emoji.
    pub emoji: String,
    /// Quando entrou na sala, em milissegundos desde 1970 (o `joined_at` do LiveKit).
    pub joined_at: i64,
}

/// Como está a conexão com o servidor de mídia agora.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ping {
    /// Ida e volta até o servidor.
    pub ms: u32,
    /// Pacotes recebidos que se perderam desde a última medida, de 0 a 1.
    pub loss: f32,
}

/// Pacotes perdidos e recebidos de cada trilha recebida (pelo ssrc): a perda é a diferença entre
/// duas medidas, só das trilhas presentes nas duas.
type Packets = HashMap<u32, (i64, u64)>;

/// O ping a partir das estatísticas do WebRTC: a ida e volta do par de candidatos que cada
/// transporte escolheu e a perda desde `before`. `None` enquanto o par ainda não mediu nada.
fn ping<'a>(
    stats: impl Iterator<Item = &'a RtcStats> + Clone,
    before: &Packets,
) -> (Option<Ping>, Packets) {
    let selected: Vec<&str> = stats
        .clone()
        .filter_map(|stat| match stat {
            RtcStats::Transport(transport) => {
                Some(transport.transport.selected_candidate_pair_id.as_str())
            }
            _ => None,
        })
        .collect();
    let mut rtt = None;
    let mut now = Packets::new();
    for stat in stats {
        match stat {
            RtcStats::CandidatePair(pair)
                if selected.contains(&pair.rtc.id.as_str())
                    && pair.candidate_pair.responses_received > 0 =>
            {
                rtt.get_or_insert(pair.candidate_pair.current_round_trip_time);
            }
            RtcStats::InboundRtp(inbound) => {
                now.insert(
                    inbound.stream.ssrc,
                    (
                        inbound.received.packets_lost.max(0),
                        inbound.received.packets_received,
                    ),
                );
            }
            _ => {}
        }
    }
    let (mut lost, mut received) = (0.0, 0.0);
    for (ssrc, (now_lost, now_received)) in &now {
        if let Some((was_lost, was_received)) = before.get(ssrc) {
            lost += (now_lost - was_lost).max(0) as f64;
            received += now_received.saturating_sub(*was_received) as f64;
        }
    }
    let loss = if lost + received > 0.0 {
        (lost / (lost + received)) as f32
    } else {
        0.0
    };
    let ping = rtt.map(|rtt| Ping {
        ms: (rtt * 1000.0).round() as u32,
        loss,
    });
    (ping, now)
}

/// O host do endereço do LiveKit, para a dica da conexão.
fn host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split('/').next().unwrap_or(rest).to_owned()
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
    /// A tela que estou transmitindo, desde o pedido (a publicação leva um instante).
    pub sharing: Option<Sharing>,
    /// Câmera ligada, desde o pedido.
    pub camera: bool,
    /// O último problema com tela, som da tela ou câmera, numerado para a janela avisar cada um
    /// uma vez só.
    pub media_error: Option<(u64, String)>,
    /// `None` até a primeira medida com a sala conectada.
    pub ping: Option<Ping>,
    /// O host do servidor de mídia.
    pub server: String,
}

/// O que transmitir da tela.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Share {
    pub source: Source,
    pub quality: Quality,
    pub sound: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sharing {
    pub share: Share,
    /// Largura e altura da fonte, depois do primeiro quadro.
    pub size: Option<(u32, u32)>,
}

/// Uma mensagem de dados da sala (o chat usa).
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
    StreamVolume(String, f32),
    Watch(String, Feed, Arc<Slot>),
    /// Leva junto o `Slot` de quem soltou: um `Watch` novo da mesma pessoa pode ter chegado antes.
    Unwatch(String, Feed, Arc<Slot>),
    Size(String, Feed, (u32, u32)),
    /// Quantos quadros por segundo a prévia da minha tela precisa.
    Rate(String, Feed, u32),
    /// Começa a transmitir a tela, ou troca o que está indo.
    Share(Share),
    /// Abre o seletor do sistema de novo para trocar o que vai na transmissão.
    Repick,
    StopShare,
    Camera(bool),
    ChooseCamera(Option<String>),
    Publish(Vec<u8>, Option<String>),
    Mic(Option<String>),
    Output(Option<String>),
    Denoise(bool),
    Emoji(String),
}

/// O que digo à sala nos atributos.
#[derive(Clone, Debug, Default, PartialEq)]
struct Told {
    /// De quem é a tela no palco (`assistindo`).
    watching: String,
    /// Desliguei o som (`ensurdecido`).
    deafened: bool,
    emoji: String,
}

/// De onde a saída de som puxa a mistura: enche o bloco (múltiplo de 10 ms, mono, 48 kHz) que
/// vai tocar daqui ao tempo dado.
pub(crate) type Render = Box<dyn FnMut(&mut [i16], Duration) + Send>;
/// Como um dispositivo avisa que parou de vez.
pub(crate) type Lost = Box<dyn FnMut() + Send>;
/// Abre a saída de som pelo id (`None` é a padrão), que passa a puxar a mistura de `Render`. O
/// que volta fica vivo enquanto a saída tocar.
type Play = Box<dyn FnMut(Option<&str>, Render, Lost) -> Result<Box<dyn Send>, String> + Send>;

/// Os microfones (`input`) ou as saídas de som para escolher, sem o padrão do sistema. Só
/// lista: nenhum dispositivo é aberto.
#[allow(dead_code)] // só a janela usa
pub fn devices(input: bool) -> Vec<Choice> {
    device::devices(input)
}

/// O microfone aberto só para mostrar o nível, fora da sala. Solto, fecha.
#[allow(dead_code)] // só a janela usa
pub struct MicTest {
    meter: Arc<Mutex<Meter>>,
    _stream: cpal::Stream,
}

#[allow(dead_code)] // só a janela usa
impl MicTest {
    /// Abre o microfone `id` (`None` é o padrão). `Err` traz o motivo em palavras de quem usa.
    pub fn open(id: Option<&str>) -> Result<Self, String> {
        struct Sink(Arc<Mutex<Meter>>);
        impl device::Sink for Sink {
            fn open(&self) -> bool {
                true
            }
            fn frame(&mut self, frame: &mut [i16], _: Duration) {
                self.0.lock().unwrap().push(frame);
            }
        }
        let meter = Arc::new(Mutex::new(Meter::default()));
        // Se ele parar, o nível só fica parado: não há sala para avisar.
        let stream = device::listen(id, Sink(meter.clone()), Box::new(|| {}))?;
        Ok(Self {
            meter,
            _stream: stream,
        })
    }

    /// O nível da voz agora, de 0 a 1.
    pub fn level(&self) -> f32 {
        self.meter.lock().unwrap().level
    }
}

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
    /// até a saída trocar ou a sessão acabar.
    pub(crate) fn start(
        join: Join,
        options: Options,
        play: impl FnMut(Option<&str>, Render, Lost) -> Result<Box<dyn Send>, String> + Send + 'static,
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
            sharing: None,
            camera: false,
            media_error: None,
            ping: None,
            server: host(&join.url),
        });
        RUNTIME.spawn(async move {
            let (faults, lost) = mpsc::unbounded_channel();
            let mut engine = Engine::new(state, options, Box::new(play), faults);
            let reason = engine.run(join, inbox, outbox, lost).await;
            engine.state.send_modify(|snapshot| {
                snapshot.link = Link::Closed(reason);
                snapshot.members.clear();
                snapshot.sharing = None;
                snapshot.camera = false;
                snapshot.ping = None;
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
    pub fn data(&self) -> Option<mpsc::UnboundedReceiver<Data>> {
        self.data.lock().unwrap().take()
    }

    pub fn set_muted(&self, muted: bool) {
        self.commands.send(Command::Muted(muted)).ok();
    }

    pub fn set_deafened(&self, deafened: bool) {
        self.commands.send(Command::Deafened(deafened)).ok();
    }

    /// Troca o emoji que os outros veem (vazio tira).
    pub fn set_emoji(&self, emoji: &str) {
        self.commands.send(Command::Emoji(emoji.to_owned())).ok();
    }

    /// Troca o microfone (`None` é o padrão) sem sair da sala. Com o tom de teste não faz nada.
    #[allow(dead_code)] // o peep-eco só usa o tom
    pub fn set_mic(&self, id: Option<String>) {
        self.commands.send(Command::Mic(id)).ok();
    }

    /// Troca a saída de som (`None` é a padrão) sem sair da sala.
    pub fn set_output(&self, id: Option<String>) {
        self.commands.send(Command::Output(id)).ok();
    }

    /// Liga ou desliga a supressão de ruído "Leve" sem sair da sala.
    pub fn set_denoise(&self, on: bool) {
        self.commands.send(Command::Denoise(on)).ok();
    }

    /// Volume com que `identity` toca aqui, de 0 a 2.
    pub fn set_volume(&self, identity: &str, volume: f32) {
        let volume = volume.clamp(0.0, 2.0);
        self.commands
            .send(Command::Volume(identity.to_owned(), volume))
            .ok();
    }

    /// Volume com que o som da tela de `identity` toca aqui, de 0 a 2.
    pub fn set_stream_volume(&self, identity: &str, volume: f32) {
        let volume = volume.clamp(0.0, 2.0);
        self.commands
            .send(Command::StreamVolume(identity.to_owned(), volume))
            .ok();
    }

    /// Transmite a tela, ou troca a fonte, a qualidade ou o som da que já está indo.
    pub fn share(&self, share: Share) {
        self.commands.send(Command::Share(share)).ok();
    }

    pub fn repick(&self) {
        self.commands.send(Command::Repick).ok();
    }

    pub fn stop_share(&self) {
        self.commands.send(Command::StopShare).ok();
    }

    pub fn set_camera(&self, on: bool) {
        self.commands.send(Command::Camera(on)).ok();
    }

    /// Troca a câmera (`None` é a primeira do sistema). Ligada, segue ligada com a nova.
    pub fn choose_camera(&self, id: Option<String>) {
        self.commands.send(Command::ChooseCamera(id)).ok();
    }

    /// Começa a baixar a tela (com o som dela) ou a câmera de `identity`. Só o que alguém assiste
    /// é baixado: soltar o `Watch` cancela.
    pub fn watch(&self, identity: &str, feed: Feed) -> Watch {
        let slot = Arc::new(Slot::default());
        self.commands
            .send(Command::Watch(identity.to_owned(), feed, slot.clone()))
            .ok();
        Watch {
            identity: identity.to_owned(),
            feed,
            slot,
            size: Cell::default(),
            rate: Cell::default(),
            commands: self.commands.clone(),
        }
    }

    /// Manda `payload` para a sala inteira, com entrega garantida. Não espera o envio: uma falha
    /// só vai para o log.
    pub fn publish(&self, payload: Vec<u8>, topic: Option<String>) {
        self.commands.send(Command::Publish(payload, topic)).ok();
    }
}

/// Um vídeo que a janela mostra. Soltar cancela a assinatura.
pub struct Watch {
    identity: String,
    feed: Feed,
    slot: Arc<Slot>,
    size: Cell<(u32, u32)>,
    rate: Cell<u32>,
    commands: mpsc::UnboundedSender<Command>,
}

impl Watch {
    /// Em quantos pixels da tela o vídeo aparece: escolhe a camada do simulcast.
    pub fn set_size(&self, width: u32, height: u32) {
        if self.size.replace((width, height)) != (width, height) {
            let command = Command::Size(self.identity.clone(), self.feed, (width, height));
            self.commands.send(command).ok();
        }
    }

    /// Quantos quadros por segundo bastam. Só vale para a prévia da minha tela.
    pub fn set_rate(&self, fps: u32) {
        if self.rate.replace(fps) != fps {
            let command = Command::Rate(self.identity.clone(), self.feed, fps);
            self.commands.send(command).ok();
        }
    }

    /// O quadro mais novo, assim que houver um que ainda não foi pego.
    #[allow(dead_code)] // só o peep-eco usa
    pub async fn next(&self) -> Picture {
        self.slot.take().await
    }

    /// O quadro que espera ser pego, se houver. Quadro que fica sem ser pego faz a prévia da
    /// minha tela parar até ser pego.
    pub fn latest(&self) -> Option<Picture> {
        self.slot.latest()
    }

    /// Volta quando chega um quadro novo.
    #[allow(dead_code)] // só a janela usa
    pub async fn arrived(&self) {
        self.slot.arrived().await
    }

    /// Quadros convertidos até agora, inclusive os que ninguém pegou.
    pub fn decoded(&self) -> u64 {
        self.slot.decoded.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let command = Command::Unwatch(
            std::mem::take(&mut self.identity),
            self.feed,
            self.slot.clone(),
        );
        self.commands.send(command).ok();
    }
}

/// O lado do motor de um `Watch`.
struct Watching {
    slot: Arc<Slot>,
    /// `(0, 0)` até a janela dizer.
    size: (u32, u32),
    /// A última camada pedida ao servidor.
    quality: Option<VideoQuality>,
    /// Enquanto a trilha está assinada.
    decoder: Option<Decoder>,
    /// Quadros por segundo da prévia da minha tela.
    fps: u32,
}

/// De quanto em quanto tempo o `Snapshot` pode mudar: 20 vezes por segundo.
const TICK: Duration = Duration::from_millis(50);
/// De quanto em quanto tempo o ping é medido.
const PING_EVERY: Duration = Duration::from_secs(2);
const LOST: &str = "Conexão com a sala caiu";
const REFUSED: &str = "Entrada recusada";

#[derive(Clone, Copy)]
/// Qual dispositivo parou, com a geração dele: o aviso atrasado de um que já foi trocado não
/// fecha o novo.
enum Fault {
    Mic(u64),
    Output(u64),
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
    /// Os dois de cima, para o som das telas.
    stream_volumes: HashMap<String, f32>,
    saved_streams: HashMap<String, f32>,
    /// O que a janela está mostrando, por pessoa e vídeo.
    watching: HashMap<(String, Feed), Watching>,
    /// A tela e a câmera que eu transmito.
    published: Published,
    /// Onde a câmera põe a minha própria imagem, quando a janela mostra.
    preview: Preview,
    /// O mesmo para a minha tela.
    mirror: Shown,
    /// Para onde vai a miniatura da tela (da `Join`).
    still: Option<Still>,
    /// O que digo à sala nos atributos.
    told: watch::Sender<Told>,
    mic: MicSource,
    output: Option<String>,
    play: Play,
    /// Por onde os dispositivos avisam que pararam.
    faults: mpsc::UnboundedSender<Fault>,
    /// Os dispositivos abrem quando a sala conecta. Soltos, fecham.
    live: bool,
    microphone: Option<cpal::Stream>,
    speaker: Option<Box<dyn Send>>,
    /// Quantas vezes o microfone e a saída abriram: cada um avisa com o número dele.
    generations: (u64, u64),
    /// O microfone não foi publicado nesta sala.
    unpublished: bool,
    /// A câmera escolhida, aberta quando a pessoa liga.
    camera: Option<String>,
}

impl Engine {
    fn new(
        state: watch::Sender<Snapshot>,
        options: Options,
        play: Play,
        faults: mpsc::UnboundedSender<Fault>,
    ) -> Self {
        let audio = Arc::new(Audio::new(matches!(options.mic, MicSource::Device(_))));
        audio.mixer.lock().unwrap().set_deafened(options.deafened);
        audio.set_denoise(options.denoise);
        let track = LocalAudioTrack::create_audio_track(
            "microfone",
            RtcAudioSource::Native(audio.source()),
        );
        let engine = Self {
            state,
            audio,
            track,
            volumes: HashMap::new(),
            saved: options.volumes,
            stream_volumes: HashMap::new(),
            saved_streams: options.stream_volumes,
            watching: HashMap::new(),
            published: Published::default(),
            preview: Preview::default(),
            mirror: Shown::default(),
            still: None,
            told: watch::channel(Told {
                watching: String::new(),
                deafened: options.deafened,
                emoji: options.emoji,
            })
            .0,
            mic: options.mic,
            output: options.output,
            camera: options.camera,
            play,
            faults,
            live: false,
            microphone: None,
            speaker: None,
            generations: (0, 0),
            unpublished: false,
        };
        engine.sync_mic();
        engine
    }

    fn alarm(&self, fault: Fault) -> Lost {
        let faults = self.faults.clone();
        Box::new(move || {
            faults.send(fault).ok();
        })
    }

    /// Abre o microfone escolhido, fechando antes o que estava aberto. O tom não abre nada.
    fn open_mic(&mut self) {
        self.microphone = None;
        // Sem a trilha na sala, um microfone novo não muda nada: a falha segue na tela.
        if self.unpublished {
            return;
        }
        let MicSource::Device(id) = &self.mic else {
            return;
        };
        self.generations.0 += 1;
        let lost = self.alarm(Fault::Mic(self.generations.0));
        match device::capture(id.as_deref(), self.audio.clone(), lost) {
            Ok(stream) => {
                self.microphone = Some(stream);
                self.state.send_modify(|snapshot| snapshot.mic_error = None);
                self.sync_mic();
            }
            Err(why) => self.mic_failed(&why),
        }
    }

    /// Abre a saída de som escolhida, fechando antes a que estava aberta.
    fn open_output(&mut self) {
        self.speaker = None;
        let audio = self.audio.clone();
        let render: Render = Box::new(move |out, delay| audio.render(out, delay));
        self.generations.1 += 1;
        let lost = self.alarm(Fault::Output(self.generations.1));
        let opened = (self.play)(self.output.as_deref(), render, lost);
        self.state
            .send_modify(|snapshot| snapshot.output_error = opened.as_ref().err().cloned());
        self.speaker = opened.ok();
    }

    /// O volume da voz (ou do som da tela, com `stream`) de uma pessoa: o que a janela pediu,
    /// senão o salvo pelo nome, senão o normal.
    fn volume_of(&self, identity: &str, name: &str, stream: bool) -> f32 {
        let (asked, saved) = if stream {
            (&self.stream_volumes, &self.saved_streams)
        } else {
            (&self.volumes, &self.saved)
        };
        asked
            .get(identity)
            .or_else(|| saved.get(name))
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
                self.told.send_if_modified(|told| {
                    let changed = told.deafened != deafened;
                    told.deafened = deafened;
                    changed
                });
                self.state
                    .send_modify(|snapshot| snapshot.deafened = deafened);
            }
            Command::Emoji(emoji) => {
                self.told.send_if_modified(|told| {
                    let changed = told.emoji != emoji;
                    told.emoji = emoji;
                    changed
                });
                return;
            }
            Command::Volume(identity, volume) => {
                self.audio
                    .mixer
                    .lock()
                    .unwrap()
                    .set_volume(&identity, false, volume);
                self.volumes.insert(identity, volume);
                return;
            }
            Command::StreamVolume(identity, volume) => {
                self.audio
                    .mixer
                    .lock()
                    .unwrap()
                    .set_volume(&identity, true, volume);
                self.stream_volumes.insert(identity, volume);
                return;
            }
            Command::Watch(identity, feed, slot) => {
                let watching = Watching {
                    slot,
                    size: (0, 0),
                    quality: None,
                    decoder: None,
                    fps: 15,
                };
                self.watching.insert((identity, feed), watching);
                return;
            }
            Command::Unwatch(identity, feed, slot) => {
                let key = (identity, feed);
                if self
                    .watching
                    .get(&key)
                    .is_some_and(|watching| Arc::ptr_eq(&watching.slot, &slot))
                {
                    self.watching.remove(&key);
                }
                return;
            }
            Command::Size(identity, feed, size) => {
                if let Some(watching) = self.watching.get_mut(&(identity, feed)) {
                    watching.size = size;
                }
                return;
            }
            Command::Rate(identity, feed, fps) => {
                if let Some(watching) = self.watching.get_mut(&(identity, feed)) {
                    watching.fps = fps;
                }
                return;
            }
            // O tom de teste segue no lugar de qualquer microfone.
            Command::Mic(_) if !matches!(self.mic, MicSource::Device(_)) => return,
            Command::Mic(id) => {
                self.mic = MicSource::Device(id);
                if self.live {
                    self.open_mic();
                }
                return;
            }
            Command::Output(id) => {
                self.output = id;
                if self.live {
                    self.open_output();
                }
                return;
            }
            Command::Denoise(on) => {
                self.audio.set_denoise(on);
                return;
            }
            // Antes de conectar não há câmera ligada: vale quando ligar.
            Command::ChooseCamera(id) => {
                self.camera = id;
                return;
            }
            // Na sala, `live` manda antes de chegar aqui.
            Command::Publish(..) => {
                log::warn!("mensagem de dados descartada: a sala ainda não conectou");
                return;
            }
            // A janela só oferece tela e câmera com a sala conectada.
            Command::Share(_) | Command::Repick | Command::StopShare | Command::Camera(_) => {
                log::warn!("tela ou câmera pedida antes de a sala conectar");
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
        mut commands: mpsc::UnboundedReceiver<Command>,
        data: mpsc::UnboundedSender<Data>,
        lost: mpsc::UnboundedReceiver<Fault>,
    ) -> Option<String> {
        let mut options = RoomOptions::default();
        // Vídeo só de quem a janela mostra: `reconcile` assina o resto à mão.
        options.auto_subscribe = false;
        options.dynacast = true;
        self.still = join.still.clone();
        let connect = Room::connect(&join.url, &join.token, options);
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
        let reason = self.live(&room, events, &mut commands, data, lost).await;
        // Os dispositivos fecham antes da sala.
        self.live = false;
        self.microphone = None;
        self.speaker = None;
        // Quando foi o servidor que derrubou, a sala já fechou e isto não faz nada.
        room.close().await.ok();
        reason
    }

    /// Da conexão pronta até a sessão acabar. Os dispositivos abrem aqui.
    async fn live(
        &mut self,
        room: &Room,
        mut events: mpsc::UnboundedReceiver<RoomEvent>,
        commands: &mut mpsc::UnboundedReceiver<Command>,
        data: mpsc::UnboundedSender<Data>,
        mut lost: mpsc::UnboundedReceiver<Fault>,
    ) -> Option<String> {
        // A lista antes do "conectado": a janela não pode ver a sala conectada e vazia, senão
        // quem já estava toca o som de quem entra.
        let mut levels = HashMap::new();
        self.reconcile(room);
        self.refresh(room, &mut levels);
        self.state
            .send_modify(|snapshot| snapshot.link = Link::Connected);

        let mut tone = match self.mic {
            MicSource::Tone(hz) => Some(Tone::new(hz)),
            MicSource::Device(_) => None,
        };
        self.live = true;
        self.open_mic();
        self.open_output();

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
        // Tela, câmera e dados pedidos nesse meio tempo esperam a publicação acabar.
        let mut waiting = Vec::new();
        let published = loop {
            tokio::select! {
                published = &mut publish => break published,
                command = commands.recv() => match command? {
                    command @ (Command::Share(_)
                    | Command::Repick
                    | Command::StopShare
                    | Command::Camera(_)
                    | Command::Publish(..)) => waiting.push(command),
                    command => {
                        self.apply(command);
                        self.reconcile(room);
                    }
                },
            }
        };
        if let Err(error) = published {
            log::warn!("publicação do microfone: {error}");
            self.unpublished = true;
            self.microphone = None;
            self.mic_failed("Não deu para publicar o microfone nesta sala.");
        }

        let (media, mut stopped) = mpsc::unbounded_channel::<(Media, String)>();
        let mut voices = HashMap::new();
        // Os envios de dados em andamento: soltos aqui, os que faltam são cancelados.
        let mut sending = JoinSet::new();
        // Diz à sala de quem é a tela que assisto, se desliguei o som e o meu emoji, um pedido
        // por vez e sempre o mais novo.
        let mut told = self.told.subscribe();
        if *told.borrow() != Told::default() {
            told.mark_changed();
        }
        let mut background = JoinSet::new();
        let me = room.local_participant();
        let still = self.still.clone();
        // Starts empty: what changed during the publish wait is announced by the first attribute
        // set (mute during the wait rides the track_published webhook). Who watches whom counts
        // in the other rooms' lists too (Início: "2 assistindo").
        let mut was = Told::default();
        background.spawn(async move {
            while told.changed().await.is_ok() {
                let now = told.borrow_and_update().clone();
                let attributes = HashMap::from([
                    (WATCHING.to_owned(), now.watching.clone()),
                    (
                        DEAFENED.to_owned(),
                        if now.deafened { "1" } else { "" }.to_owned(),
                    ),
                    (EMOJI.to_owned(), now.emoji.clone()),
                ]);
                if let Err(error) = me.set_attributes(attributes).await {
                    log::warn!("atributos da sala: {error}");
                } else if now != was {
                    was = now;
                    announce(still.as_ref(), &me.identity().to_string());
                }
            }
        });
        for command in waiting {
            self.act(room, command, &media, &mut sending).await;
        }
        let mut dirty = true;
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        // Um quadro do tom a cada 10 ms. Atrasou, manda os que faltam em seguida: o ritmo médio
        // é o que importa para quem recebe.
        let mut beat = tokio::time::interval(Duration::from_millis(10));
        let mut measure = tokio::time::interval(PING_EVERY);
        measure.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut packets = Packets::new();
        loop {
            tokio::select! {
                command = commands.recv() => {
                    let command = command?;
                    let data = matches!(command, Command::Publish(..));
                    self.act(room, command, &media, &mut sending).await;
                    if data {
                        continue;
                    }
                }
                Some((what, why)) = stopped.recv() => self.media_stopped(room, what, why).await,
                Some(_) = sending.join_next(), if !sending.is_empty() => continue,
                event = events.recv() => match event {
                    None => return Some(LOST.to_owned()),
                    Some(RoomEvent::Disconnected { reason }) => return farewell(reason),
                    Some(RoomEvent::Reconnecting) => self
                        .state
                        .send_modify(|snapshot| snapshot.link = Link::Reconnecting),
                    Some(RoomEvent::Reconnected) => {
                        self.state
                            .send_modify(|snapshot| snapshot.link = Link::Connected);
                        // Uma reconexão completa entra como sessão nova, sem os atributos: manda
                        // todos de novo.
                        self.told.send_modify(|_| ());
                    }
                    Some(RoomEvent::TrackPublished { .. }) => self.reconcile(room),
                    // Voz ou som de tela: só esses dois são assinados.
                    Some(RoomEvent::TrackSubscribed {
                        track: RemoteTrack::Audio(track),
                        publication,
                        participant,
                    }) => {
                        let stream = publication.source() == TrackSource::ScreenshareAudio;
                        let identity = participant.identity().to_string();
                        let volume = self.volume_of(&identity, &participant.name(), stream);
                        let key = track.sid().to_string();
                        self.audio.mixer.lock().unwrap().add(key, identity, stream, volume);
                        voices.insert(track.sid(), Listener::new(self.audio.clone(), &track));
                    }
                    Some(RoomEvent::TrackSubscribed { track: RemoteTrack::Video(_), .. }) => {
                        self.reconcile(room)
                    }
                    Some(RoomEvent::TrackUnsubscribed { track, publication, participant }) => {
                        voices.remove(&track.sid());
                        self.audio.mixer.lock().unwrap().remove(track.sid().as_str());
                        let feed = Feed::of(publication.source());
                        let key = feed.map(|feed| (participant.identity().to_string(), feed));
                        if let Some(watching) = key.and_then(|key| self.watching.get_mut(&key)) {
                            watching.decoder = None;
                            // A próxima publicação é outra: o servidor esquece a camada pedida.
                            watching.quality = None;
                        }
                        // Um aviso atrasado de uma assinatura anterior: a trilha que já voltou
                        // ganha decodificador de novo.
                        self.reconcile(room);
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
                    Fault::Mic(generation) if generation == self.generations.0 => {
                        self.microphone = None;
                        self.mic_failed("O microfone parou de responder.");
                    }
                    Fault::Output(generation) if generation == self.generations.1 => {
                        self.speaker = None;
                        self.state.send_modify(|snapshot| {
                            snapshot.output_error = Some("A saída de som parou de responder.".to_owned())
                        });
                    }
                    // De um dispositivo que já foi trocado.
                    Fault::Mic(_) | Fault::Output(_) => {}
                },
                _ = tick.tick() => {
                    // Parado, não refaz a lista à toa: só depois de um evento, ou enquanto algum
                    // nível de voz (o meu ou o dos outros) ainda se mexe.
                    if dirty || self.audio.voice().0 > 0.0 {
                        dirty = self.refresh(room, &mut levels);
                    }
                    self.sync_source_size();
                    continue;
                }
                _ = measure.tick() => {
                    if let Ok(stats) = room.get_stats().await {
                        let all = stats.subscriber_stats.iter().chain(&stats.publisher_stats);
                        let (now, counted) = ping(all, &packets);
                        packets = counted;
                        self.state.send_if_modified(|snapshot| {
                            let changed = snapshot.ping != now;
                            if changed {
                                snapshot.ping = now;
                            }
                            changed
                        });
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

    /// Um comando com a sala pronta. A publicação de tela e câmera leva um instante: os outros
    /// comandos esperam na fila, e o som segue nas threads dele.
    async fn act(
        &mut self,
        room: &Room,
        command: Command,
        media: &publish::Stopped,
        sending: &mut JoinSet<()>,
    ) {
        match command {
            Command::Publish(payload, topic) => {
                let local = room.local_participant();
                let packet = DataPacket {
                    payload,
                    topic,
                    reliable: true,
                    ..Default::default()
                };
                sending.spawn(async move {
                    if let Err(error) = local.publish_data(packet).await {
                        log::warn!("envio de dados: {error}");
                    }
                });
            }
            Command::Share(share) => self.share(room, share, media).await,
            Command::Repick => self.repick(media),
            Command::StopShare => self.stop_share(room).await,
            Command::Camera(on) => {
                self.set_camera(room, on, media).await;
                announce(
                    self.still.as_ref(),
                    &room.local_participant().identity().to_string(),
                );
            }
            Command::ChooseCamera(id) => self.choose_camera(id, media),
            command => {
                let muting = matches!(command, Command::Muted(_));
                self.apply(command);
                self.reconcile(room);
                if muting {
                    announce(
                        self.still.as_ref(),
                        &room.local_participant().identity().to_string(),
                    );
                }
            }
        }
    }

    /// Assina a voz de todos, e a tela, o som dela e a câmera só de quem a janela mostra. Começa a
    /// decodificar o que acabou de ser assinado e pede a camada do tamanho em que aparece.
    fn reconcile(&mut self, room: &Room) {
        let me = room.local_participant().identity().to_string();
        *self.preview.lock().unwrap() = self
            .watching
            .get(&(me.clone(), Feed::Camera))
            .map(|watching| watching.slot.clone());
        *self.mirror.lock().unwrap() =
            self.watching
                .get(&(me.clone(), Feed::Screen))
                .map(|watching| Target {
                    slot: watching.slot.clone(),
                    size: watching.size,
                    fps: watching.fps,
                });
        // A minha própria tela não conta: ninguém assiste a si mesmo.
        let watched = self
            .watching
            .keys()
            .find(|(identity, feed)| *feed == Feed::Screen && *identity != me)
            .map_or_else(String::new, |(identity, _)| identity.clone());
        self.told.send_if_modified(|told| {
            let changed = told.watching != watched;
            told.watching = watched;
            changed
        });
        for participant in room.remote_participants().into_values() {
            let identity = participant.identity().to_string();
            for publication in participant.track_publications().into_values() {
                let source = publication.source();
                let feed = Feed::of(source);
                let shown = |feed| self.watching.contains_key(&(identity.clone(), feed));
                let wanted = match source {
                    TrackSource::Microphone => true,
                    TrackSource::ScreenshareAudio => shown(Feed::Screen),
                    _ => feed.is_some_and(shown),
                };
                if publication.is_desired() != wanted {
                    publication.set_subscribed(wanted);
                }
                let Some(watching) =
                    feed.and_then(|feed| self.watching.get_mut(&(identity.clone(), feed)))
                else {
                    continue;
                };
                if watching.decoder.is_none()
                    && let Some(RemoteTrack::Video(track)) = publication.track()
                {
                    watching.decoder = Some(Decoder::new(&track, watching.slot.clone()));
                }
                if watching.size != (0, 0) && publication.simulcasted() {
                    let TrackDimension(width, height) = publication.dimension();
                    let quality = video::quality(watching.size, (width, height));
                    if watching.quality != Some(quality) {
                        publication.set_video_quality(quality);
                        watching.quality = Some(quality);
                    }
                }
            }
        }
    }

    /// Refaz a lista de pessoas. Devolve se algum nível de voz ainda está se mexendo.
    fn refresh(&self, room: &Room, levels: &mut HashMap<String, f32>) -> bool {
        let local = room.local_participant();
        let mut members = vec![(
            local.joined_at(),
            member(
                &Participant::Local(local),
                true,
                self.audio.voice(),
                (1.0, 1.0),
            ),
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
            let name = participant.name();
            let volumes = (
                self.volume_of(&identity, &name, false),
                self.volume_of(&identity, &name, true),
            );
            members.push((
                participant.joined_at(),
                member(
                    &Participant::Remote(participant),
                    false,
                    (level, speaking),
                    volumes,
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

/// `volumes` são o da voz e o do som da tela.
fn member(participant: &Participant, me: bool, voice: (f32, bool), volumes: (f32, f32)) -> Member {
    let publications = participant.track_publications();
    let live = |source| {
        publications
            .values()
            .any(|publication| publication.source() == source && !publication.is_muted())
    };
    let screen = publications
        .values()
        .find(|publication| publication.source() == TrackSource::Screenshare);
    let identity = participant.identity().to_string();
    let name = participant.name();
    let mut attributes = participant.attributes();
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
        screen: screen.is_some(),
        screen_size: screen
            .map(|screen| screen.dimension())
            .filter(|TrackDimension(width, _)| *width > 0)
            .map(|TrackDimension(width, height)| (width, height)),
        watching: attributes
            .remove(WATCHING)
            .filter(|identity| !identity.is_empty()),
        deafened: attributes.get(DEAFENED).is_some_and(|value| value == "1"),
        emoji: attributes
            .get(EMOJI)
            .map_or_else(String::new, |emoji| clean_emoji(emoji)),
        joined_at: participant.joined_at(),
        speaking: voice.1,
        // Em centésimos: diferença menor que isso não vale redesenhar.
        level: (voice.0 * 100.0).round() / 100.0,
        volume: volumes.0,
        stream_volume: volumes.1,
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
        _ => "Sala não conectou",
    }
}

/// Por que o servidor desconectou. `None` quando quem saiu foi a própria pessoa.
fn farewell(reason: DisconnectReason) -> Option<String> {
    let why = match reason {
        DisconnectReason::ClientInitiated => return None,
        DisconnectReason::ParticipantRemoved => "Removido da sala",
        DisconnectReason::RoomDeleted | DisconnectReason::RoomClosed => "Sala fechada",
        DisconnectReason::DuplicateIdentity => "Aberta em outro lugar",
        DisconnectReason::ServerShutdown => "Servidor desligado",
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
            stream_volume: 1.0,
            screen_size: None,
            watching: None,
            deafened: false,
            emoji: String::new(),
            joined_at: 0,
        }
    }

    #[test]
    fn ping_is_the_chosen_pair_round_trip_and_the_loss_since_the_last_measure() {
        use livekit::webrtc::stats::{CandidatePairStats, InboundRtpStats, TransportStats};
        let pair = |id: &str, rtt, responses| {
            let mut pair = CandidatePairStats::default();
            pair.rtc.id = id.to_owned();
            pair.candidate_pair.current_round_trip_time = rtt;
            pair.candidate_pair.responses_received = responses;
            RtcStats::CandidatePair(pair)
        };
        let mut transport = TransportStats::default();
        transport.transport.selected_candidate_pair_id = "escolhido".to_owned();
        let transport = RtcStats::Transport(transport);
        let inbound = |ssrc, lost, received| {
            let mut stats = InboundRtpStats::default();
            stats.stream.ssrc = ssrc;
            stats.received.packets_lost = lost;
            stats.received.packets_received = received;
            RtcStats::InboundRtp(stats)
        };
        // Um par de reserva, não escolhido, não conta; sem medida anterior, a perda é 0.
        let first = [
            transport.clone(),
            pair("reserva", 0.5, 9),
            pair("escolhido", 0.0384, 3),
            inbound(1, 10, 990),
            inbound(2, 0, 500),
        ];
        let (now, counted) = ping(first.iter(), &Packets::new());
        assert_eq!(now, Some(Ping { ms: 38, loss: 0.0 }));
        // Na medida seguinte só conta o que mudou: 10 perdidos em mais 1000. A trilha 2 saiu e
        // não vira perda.
        let second = [
            transport.clone(),
            pair("escolhido", 0.0384, 4),
            inbound(1, 20, 1980),
        ];
        assert_eq!(
            ping(second.iter(), &counted).0,
            Some(Ping { ms: 38, loss: 0.01 })
        );
        // Antes de o par medir, nada.
        let unmeasured = [transport.clone(), pair("escolhido", 0.0, 0)];
        assert_eq!(ping(unmeasured.iter(), &Packets::new()).0, None);
        // No mesmo computador a ida e volta arredonda para 0 e ainda é medida.
        let local = [transport, pair("escolhido", 0.0, 1)];
        assert_eq!(
            ping(local.iter(), &Packets::new()).0,
            Some(Ping { ms: 0, loss: 0.0 })
        );
    }

    #[test]
    fn the_server_tip_shows_only_the_host() {
        assert_eq!(host("wss://lk.galera.com/rtc"), "lk.galera.com");
        assert_eq!(host("ws://127.0.0.1:7880"), "127.0.0.1:7880");
    }

    #[test]
    fn an_emoji_attribute_too_long_to_be_one_is_dropped() {
        assert_eq!(clean_emoji("🦊"), "🦊");
        assert_eq!(clean_emoji("👨‍👩‍👧‍👦"), "👨‍👩‍👧‍👦");
        assert_eq!(clean_emoji(&"x".repeat(17)), "");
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
