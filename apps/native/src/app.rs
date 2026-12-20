//! A janela: lateral com as salas, e no centro o Início ou a sala aberta.

mod card;
mod column;
mod home;
mod settings;
mod share;
mod sidebar;
mod stage;
mod update_ready;
mod video;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::base::motion::{Presence, transition};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::slider::{SliderEvent, SliderState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, StyledExt as _, WindowExt as _, h_flex,
};
use gpui_kit::{
    Animation, AnimationExt as _, AppContext as _, BoxShadow, ClipboardItem, Context, Div,
    ElementId, Entity, FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _,
    Pixels, Render, Rgba, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    Task, Window, actions, div, prelude::FluentBuilder as _, px, rgb,
};

use crate::api::{self, Person, Server};
use crate::chat::{Chat, ChatEvent, ChatServer, WIDTH as CHAT_WIDTH};
use crate::config::{self, Config, sends_key_in_clear};
use crate::connect::{Connect, ConnectEvent};
use crate::link::{self, RoomLink};
use crate::music::{self, Music, MusicEvent};
use crate::notice;
use crate::platform::{self, sounds::Sound};
use crate::room::{Feed, Link, Member, MicSource, Options, Session, Snapshot};
use crate::theme::{self, avatar};
use settings::{Section, Settings};
use sidebar::Thumb;
use video::Video;

/// O que mudou na sala entre duas notícias do motor e merece som (e aviso com a janela fechada).
#[derive(Debug, PartialEq)]
enum Event {
    /// Acabei de conectar.
    Entered,
    Joined(String),
    Left(String),
    Shared(String),
}

/// Compara a sala antes e depois. Antes de conectar não há "antes": quem já estava não conta
/// como entrando.
fn events(before: Option<&Snapshot>, after: &Snapshot) -> Vec<Event> {
    // Numa reconexão a lista pode esvaziar e voltar: ninguém entra nem sai de verdade.
    if before.is_some_and(|before| before.link == Link::Reconnecting)
        || after.link == Link::Reconnecting
    {
        return Vec::new();
    }
    let connected = |snapshot: &Snapshot| snapshot.link != Link::Connecting;
    let Some(before) = before.filter(|before| connected(before)) else {
        return if connected(after) {
            vec![Event::Entered]
        } else {
            Vec::new()
        };
    };
    let find = |snapshot: &Snapshot, identity: &str| {
        snapshot
            .members
            .iter()
            .find(|member| member.identity == identity)
            .cloned()
    };
    // O Peep Music não é pessoa: entra e sai sem som nem aviso.
    let person = |member: &&Member| !member.me && member.identity != music::BOT;
    let mut found = Vec::new();
    for member in after.members.iter().filter(person) {
        match find(before, &member.identity) {
            None => found.push(Event::Joined(member.name.clone())),
            Some(old) if member.screen && !old.screen => {
                found.push(Event::Shared(member.name.clone()))
            }
            Some(_) => {}
        }
    }
    for member in before.members.iter().filter(person) {
        if find(after, &member.identity).is_none() {
            found.push(Event::Left(member.name.clone()));
        }
    }
    found
}

actions!(
    peep,
    [
        ToggleSidebar,
        ToggleFullscreen,
        Back,
        ToggleScreen,
        ToggleCamera,
        ToggleCameras,
        ToggleMuted,
        CloseSettings
    ]
);

/// O tópico em que a room-api avisa a sala do link novo.
const LINK_TOPIC: &str = "peep.link";

/// Em tela cheia, os controles somem depois disto sem mexer o mouse.
const CONTROLS: Duration = Duration::from_secs(2);

/// Onde vale o Esc que fecha as Configurações.
pub const SETTINGS_CONTEXT: &str = "Configuracoes";

const SIDEBAR: Pixels = px(264.);
const RAIL: Pixels = theme::BAR;

/// A lateral vira trilho quando a pessoa recolhe ou quando a janela fica estreita (meia tela).
fn is_rail(collapsed: bool, window_width: Pixels) -> bool {
    collapsed || window_width < px(900.)
}

/// Uma consulta que falha sozinha (rede piscando) não apaga a lista que está na tela: só a segunda
/// seguida vira aviso.
fn is_blip(
    shown: &Option<Result<Server, api::Error>>,
    answer: &Result<Server, api::Error>,
    missed: bool,
) -> bool {
    !missed && matches!(shown, Some(Ok(_))) && matches!(answer, Err(api::Error::Offline))
}

/// Uma cor da paleta com esta opacidade.
fn tint(color: u32, alpha: f32) -> Rgba {
    Rgba {
        a: alpha,
        ..rgb(color)
    }
}

/// Uma pessoa como a lateral e a grade mostram, venha da consulta de salas ou da sala aberta.
#[derive(Clone)]
struct Face {
    identity: SharedString,
    name: SharedString,
    /// Vazio sem emoji.
    emoji: SharedString,
    me: bool,
    mic: bool,
    /// Desligou o som: não ouve a sala.
    deafened: bool,
    camera: bool,
    screen: bool,
    speaking: bool,
    /// Quem assiste a tela dela, pelos nomes. Só a sala aberta sabe.
    viewers: Vec<SharedString>,
    /// Quando entrou, em milissegundos desde 1970; 0 quando não se sabe (fora da sala aberta).
    joined_at: i64,
}

/// As pessoas da sala aberta, cada uma com quem assiste a tela dela.
fn faces(members: &[Member]) -> Vec<Face> {
    members
        .iter()
        .map(|member| Face {
            viewers: members
                .iter()
                .filter(|other| other.watching.as_ref() == Some(&member.identity))
                .map(|other| SharedString::from(&other.name))
                .collect(),
            ..Face::from(member)
        })
        .collect()
}

/// Quantas pessoas: o Peep Music aparece na lista, mas não conta.
fn people(faces: &[Face]) -> usize {
    faces
        .iter()
        .filter(|face| face.identity != music::BOT)
        .count()
}

impl From<&Person> for Face {
    fn from(person: &Person) -> Self {
        Self {
            identity: SharedString::from(&person.identity),
            name: SharedString::from(&person.name),
            emoji: SharedString::from(&person.emoji),
            me: false,
            mic: person.mic,
            deafened: person.deafened,
            camera: person.camera,
            screen: person.screen,
            speaking: false,
            viewers: Vec::new(),
            joined_at: 0,
        }
    }
}

impl From<&Member> for Face {
    fn from(member: &Member) -> Self {
        Self {
            identity: SharedString::from(&member.identity),
            name: SharedString::from(&member.name),
            emoji: SharedString::from(&member.emoji),
            me: member.me,
            mic: member.mic,
            deafened: member.deafened,
            camera: member.camera,
            screen: member.screen,
            speaking: member.speaking,
            viewers: Vec::new(),
            joined_at: member.joined_at,
        }
    }
}

/// O selo de quem transmite a tela, com um olho e quantos assistem (os nomes ao passar o mouse).
/// `over_video` põe um fundo escuro atrás do olho, para ele aparecer sobre a imagem.
fn live_badge(id: SharedString, over_video: bool, viewers: &[SharedString]) -> Div {
    let names = SharedString::from(viewers.join(", "));
    h_flex()
        .gap_2()
        .child(live_dot(id.clone()))
        .when(!viewers.is_empty(), |badge| {
            badge.child(
                h_flex()
                    .id(SharedString::from(format!("{id}-olho")))
                    .gap(theme::SPACE_XS)
                    .when(over_video, |eye| {
                        eye.px_1().rounded_full().bg(tint(theme::BLACK, 0.45))
                    })
                    .when(!over_video, |eye| eye.text_color(rgb(theme::MUTED)))
                    .text_size(theme::TEXT_LABEL)
                    .font_semibold()
                    .child(Icon::new(IconName::Eye).xsmall())
                    .child(viewers.len().to_string())
                    .tooltip(move |window, cx| Tooltip::new(names.clone()).build(window, cx)),
            )
        })
}

fn live_dot(id: impl Into<ElementId>) -> Div {
    let white = rgb(theme::WHITE);
    h_flex()
        .h(px(18.))
        .gap(theme::SPACE_XS)
        .px(px(6.))
        .rounded_full()
        .bg(rgb(theme::LIVE))
        .text_color(white)
        .text_size(theme::TEXT_BADGE)
        .font_bold()
        .child(
            // Pulsa a cada 1,6 s enquanto o selo está na tela. Com "reduzir movimento", aceso.
            div().size(px(6.)).rounded_full().bg(white).with_animation(
                id,
                Animation::new(theme::LIVE_PULSE)
                    .repeat()
                    .with_easing(|delta| {
                        0.35 + 0.65 * (0.5 + 0.5 * (delta * std::f32::consts::TAU).cos())
                    }),
                |dot, delta| dot.opacity(delta),
            ),
        )
        .child("AO VIVO")
}

/// Um halo de `color` com `width` em volta do elemento, de borda nítida; `alpha` 0 apaga.
fn halo(color: u32, alpha: f32, width: Pixels) -> Vec<BoxShadow> {
    if alpha <= 0. {
        return Vec::new();
    }
    vec![BoxShadow {
        color: tint(color, alpha).into(),
        offset: gpui_kit::point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: width,
        inset: false,
    }]
}

/// A sala em que a pessoa está.
struct Active {
    code: String,
    /// O nome da sala; em sala temporária, o código.
    label: SharedString,
    /// `None` enquanto a room-api não devolveu a entrada.
    session: Option<Session>,
    /// `None` até o motor dar a primeira notícia.
    snapshot: Option<Snapshot>,
    /// Os controles de volume de cada pessoa da sala, pela identidade: o da voz e, com `true`, o
    /// do som da tela.
    sliders: HashMap<(String, bool), (Entity<SliderState>, Subscription)>,
    /// O vídeo grande do palco. `None` mostra a grade.
    watching: Option<(String, Feed)>,
    /// Os vídeos na tela agora: a câmera de quem está com ela ligada e o vídeo do palco.
    videos: HashMap<(String, Feed), Video>,
    /// Quem está na coluna de câmeras da tela cheia, de cima para baixo.
    column: Vec<String>,
    /// Quando cada pessoa falou pela última vez: quem fala entra na coluna.
    spoke: HashMap<String, Instant>,
    /// Nasce quando a sala conecta: o chat precisa saber quem sou eu nela.
    chat: Option<Entity<Chat>>,
    _chat: Vec<Subscription>,
    /// O Peep Music da sala; `None` quando o servidor não tem música.
    music: Option<Entity<Music>>,
    _music: Vec<Subscription>,
    /// Leva as mensagens de dados da sala ao chat.
    _data: Option<Task<()>>,
    /// O nome da janela ou tela que estou transmitindo; o seletor do Wayland não diz.
    share_title: Option<SharedString>,
    /// Quando entrei: a linha da sala na lateral acende e apaga.
    entered: Instant,
    _run: Task<()>,
}

impl Active {
    /// Refaz a coluna de câmeras da tela cheia com a sala e o palco de agora.
    fn refresh_column(&mut self) {
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        let now = Instant::now();
        // Quem saiu da sala não precisa mais da hora em que falou.
        self.spoke.retain(|identity, _| {
            snapshot
                .members
                .iter()
                .any(|member| &member.identity == identity)
        });
        for member in snapshot.members.iter().filter(|member| member.speaking) {
            match self.spoke.get_mut(&member.identity) {
                Some(at) => *at = now,
                None => {
                    self.spoke.insert(member.identity.clone(), now);
                }
            }
        }
        let cameras: Vec<&str> = column_cameras(snapshot, self.watching.as_ref()).collect();
        self.column = column::slots(&self.column, &cameras, &self.spoke);
    }
}

/// As câmeras que podem ir para a coluna da tela cheia, na ordem da sala: as ligadas das outras
/// pessoas, menos a que já está no palco. Assistindo a tela de alguém, a câmera dele entra.
fn column_cameras<'a>(
    snapshot: &'a Snapshot,
    watching: Option<&'a (String, Feed)>,
) -> impl Iterator<Item = &'a str> {
    let stage = watching
        .filter(|(_, feed)| *feed == Feed::Camera)
        .map(|(identity, _)| identity.as_str());
    snapshot
        .members
        .iter()
        .filter(move |member| {
            member.camera && !member.me && stage != Some(member.identity.as_str())
        })
        .map(|member| member.identity.as_str())
}

/// A minha câmera ligada, que fica por último na coluna da tela cheia sem ocupar uma das vagas.
/// Fora quando ela mesma está no palco.
fn my_column_camera<'a>(
    snapshot: &'a Snapshot,
    watching: Option<&(String, Feed)>,
) -> Option<&'a Member> {
    snapshot.members.iter().find(|member| {
        member.me
            && member.camera
            && !watching.is_some_and(|(identity, feed)| {
                *feed == Feed::Camera && *identity == member.identity
            })
    })
}

/// A sala privada em que entrei, pelo link ou criando. As requisições dela vão todas com o passe
/// da sala (a chave sozinha não a abre), e voltar a ela entra pelo link de novo.
struct Private {
    code: String,
    link: String,
    /// A room-api dela.
    api_url: String,
    /// Onde o link abre: `{site}/s/{link}`.
    site: String,
    /// O passe da última entrada.
    // shortcut: ele vence em 24 h; numa sala que dure mais que isso o chat para até a próxima
    // entrada, que traz outro.
    bearer: String,
}

pub struct Peep {
    /// Se há alguma câmera: sem nenhuma, o botão Câmera fica apagado em vez de falhar no clique.
    /// Relida ao entrar numa sala e quando a janela volta ao foco (alguém pode ter ligado uma).
    has_camera: bool,
    path: PathBuf,
    config: Config,
    /// `None` até a primeira resposta do servidor.
    server: Option<Result<Server, api::Error>>,
    /// O nome que o dono deu ao servidor; sem ele, o endereço. Fica o último conhecido quando o
    /// servidor para de responder.
    server_name: SharedString,
    /// A última consulta falhou e a lista ficou na tela mesmo assim.
    missed: bool,
    collapsed: bool,
    /// O chat da sala está aberto. Vale para as próximas salas também.
    chat_open: bool,
    connect: Option<Entity<Connect>>,
    settings: Option<Settings>,
    room: Option<Active>,
    /// As minhas identidades nas salas que deixei (cada entrada ganha uma nova): o servidor
    /// ainda me lista na sala antiga por alguns segundos, e aqui eu já saí.
    former: Vec<String>,
    private: Option<Private>,
    /// O link que chegou antes de a pessoa dizer o nome.
    pending: Option<RoomLink>,
    /// O campo de Entrar com link.
    code: Entity<InputState>,
    code_error: Option<&'static str>,
    /// O botão de copiar link mostra o ✓ enquanto isto vive.
    copied: Option<Task<()>>,
    focus: FocusHandle,
    /// O último movimento do mouse em tela cheia.
    moved: Instant,
    /// A coluna de câmeras da tela cheia sendo arrastada.
    column_drag: Option<stage::ColumnDrag>,
    /// Esconde os controles da tela cheia quando o mouse para.
    _hide: Option<Task<()>>,
    _poll: Option<Task<()>>,
    _creating: Option<Task<()>>,
    /// Trocando o link da sala privada.
    _linking: Option<Task<()>>,
    /// Pegando a chave nova depois que alguém trocou o link. À parte do `_linking`: o aviso da
    /// sala pode chegar antes da resposta do meu próprio Trocar link.
    _refreshing: Option<Task<()>>,
    _saving: Option<Task<()>>,
    _connect_events: Option<Subscription>,
    _code_events: Subscription,
    /// O painel de compartilhar aberto.
    _share: Option<Subscription>,
    _updates: Task<()>,
    /// A janela ganhou ou perdeu o foco: a prévia da minha tela pausa sem ele.
    _activation: Subscription,
    /// As miniaturas das telas ao vivo nas salas em que não estou, por sala e pessoa.
    thumbs: HashMap<(String, String), Thumb>,
}

impl Peep {
    pub fn new(path: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (code, code_events) = Self::code_input(window, cx);
        let config = Config::load(&path);
        platform::sounds::set_enabled(config.sounds);
        platform::set_notify(config.notifications);
        // O ícone do topo e as Configurações mostram a atualização: redesenha quando ela muda.
        let mut updates = crate::update::state();
        let updates = cx.spawn(async move |this, cx| {
            while updates.changed().await.is_ok() && this.update(cx, |_, cx| cx.notify()).is_ok() {}
        });
        let mut this = Self {
            config,
            path,
            server: None,
            server_name: SharedString::default(),
            missed: false,
            collapsed: false,
            chat_open: false,
            connect: None,
            settings: None,
            room: None,
            former: Vec::new(),
            private: None,
            pending: None,
            code,
            code_error: None,
            copied: None,
            focus: cx.focus_handle(),
            moved: Instant::now(),
            column_drag: None,
            _hide: None,
            _poll: None,
            _creating: None,
            _linking: None,
            _refreshing: None,
            _saving: None,
            _connect_events: None,
            _code_events: code_events,
            _share: None,
            _updates: updates,
            // Relida ao entrar numa sala: até lá o botão nem aparece.
            has_camera: true,
            _activation: cx.observe_window_activation(window, Self::on_activation),
            thumbs: HashMap::new(),
        };
        if this.config.ready() {
            this.poll(cx);
        }
        if this.config.ready() && !this.config.name.is_empty() {
            window.focus(&this.focus, cx);
            this.rejoin(window, cx);
        } else {
            this.open_connect(window, cx);
        }
        this
    }

    /// O campo de Entrar com link. Ele é da janela em que nasce.
    fn code_input(
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<InputState>, Subscription) {
        let code = cx.new(|cx| InputState::new(window, cx).placeholder("https://…/s/…"));
        let events =
            cx.subscribe_in(
                &code,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.enter_typed(window, cx),
                    InputEvent::Change if this.code_error.take().is_some() => cx.notify(),
                    _ => {}
                },
            );
        (code, events)
    }

    /// A janela foi fechada para a bandeja e abriu de novo: o que era da anterior (campos e o
    /// foco) é refeito nesta. A sala não depende da janela e segue igual.
    pub fn attach(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A caixa de texto do chat também é da janela antiga.
        match self.room.as_ref().and_then(|room| room.chat.clone()) {
            Some(chat) => chat.update(cx, |chat, cx| chat.attach(window, cx)),
            None => {
                if let Some(chat) = self.chat_for(window, cx) {
                    self.wire_chat(chat, cx);
                }
            }
        }
        // Os campos das Configurações eram da janela antiga, e as texturas da prévia e das
        // miniaturas também.
        self.settings = None;
        self.thumbs.clear();
        if let Some(Ok(server)) = self.server.clone() {
            self.sync_thumbs(&server, cx);
        }
        self._activation = cx.observe_window_activation(window, Self::on_activation);
        let typed = self.code.read(cx).value();
        (self.code, self._code_events) = Self::code_input(window, cx);
        self.code
            .update(cx, |input, cx| input.set_value(typed, window, cx));
        if self.connect.is_some() {
            self.open_connect(window, cx);
        } else {
            window.focus(&self.focus, cx);
        }
    }

    fn on_activation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Só numa sala, onde o botão aparece: listar abre cada dispositivo de vídeo.
        if window.is_window_active() && self.room.is_some() {
            self.has_camera = !crate::room::cameras().is_empty();
        }
        cx.notify();
    }

    /// Fechar o app numa sala é sair dela.
    pub fn in_room(&self) -> bool {
        self.room
            .as_ref()
            .and_then(|room| room.snapshot.as_ref())
            .is_some_and(|snapshot| snapshot.link != Link::Connecting)
    }

    /// Consulta as salas quando o servidor avisa que mudaram, e a cada 5 s como reserva. Trocar
    /// de servidor troca a consulta (e o stream de avisos, que cai com ela), e a sala privada
    /// (do servidor anterior) sai da lateral.
    pub(super) fn poll(&mut self, cx: &mut Context<Self>) {
        let (base, secret) = (
            self.config.api_url.clone(),
            self.config.invite_secret.clone(),
        );
        self.private = None;
        self.server = None;
        self.server_name = self.config.host().to_string().into();
        self._poll = Some(cx.spawn(async move |this, cx| {
            let mut changed = api::room_events(base.clone(), secret.clone());
            loop {
                let mut answer = api::rooms(base.clone(), secret.clone()).await;
                let failed = answer.is_err();
                let alive = this.update(cx, |this, cx| {
                    if let Ok(server) = &mut answer {
                        // A que o servidor já não lista não precisa mais ser escondida.
                        this.former.retain(|identity| {
                            server.rooms.iter().any(|room| {
                                room.people
                                    .iter()
                                    .any(|person| &person.identity == identity)
                            })
                        });
                        for room in &mut server.rooms {
                            room.people
                                .retain(|person| !this.former.contains(&person.identity));
                        }
                    }
                    this.missed = is_blip(&this.server, &answer, this.missed);
                    if this.missed || this.server.as_ref() == Some(&answer) {
                        return;
                    }
                    if let Ok(server) = &answer {
                        this.sync_thumbs(server, cx);
                    }
                    if let Ok(Server { name, .. }) = &answer
                        && !name.is_empty()
                    {
                        this.server_name = name.clone().into();
                        // A lista de servidores mostra o nome sem perguntar a cada um.
                        if this.config.name_current(name) {
                            this.save_soon(cx);
                        }
                    }
                    this.server = Some(answer);
                    // A sala aberta antes da lista chegar (link de outro servidor) ganha o nome.
                    // Lista com erro não tem o nome: fica o que a sala já mostrava.
                    if let Some(code) = this
                        .room
                        .as_ref()
                        .filter(|_| matches!(this.server, Some(Ok(_))))
                        .map(|room| room.code.clone())
                    {
                        let label = this.label_of(&code);
                        if let Some(room) = &mut this.room {
                            room.label = label;
                        }
                    }
                    this.sync_music(cx);
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
                let timer = cx.background_executor().timer(Duration::from_secs(5));
                if failed {
                    // Depois de uma falha, só o timer: um aviso logo em seguida gastaria a
                    // tolerância do is_blip. Os avisos da espera a próxima consulta já cobre.
                    timer.await;
                    while changed.try_recv().is_ok() {}
                    continue;
                }
                let woken = async {
                    // Stream encerrado: só o timer acorda, sem girar em falso.
                    if changed.recv().await.is_none() {
                        std::future::pending::<()>().await;
                    }
                };
                futures::future::select(std::pin::pin!(timer), std::pin::pin!(woken)).await;
            }
        }));
    }

    /// Conectar a um servidor; com servidor salvo e sem nome, só o perfil.
    fn open_connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let config = self.config.clone();
        let needs_server = !config.ready() || !config.name.is_empty();
        self.open_form(config, needs_server, None, window, cx);
    }

    /// O perfil (sem nome salvo) e, com `needs_server`, o servidor. `shown` é o que o
    /// formulário mostra preenchido.
    fn open_form(
        &mut self,
        shown: Config,
        needs_server: bool,
        notice: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Sem servidor ou sem nome não há para onde voltar: o app não entra em sala sem os dois.
        let back = self.config.ready() && !self.config.name.is_empty();
        let connect = cx.new(|cx| Connect::new(&shown, needs_server, notice, back, window, cx));
        self._connect_events = Some(cx.subscribe_in(
            &connect,
            window,
            |this, _, event: &ConnectEvent, window, cx| {
                this.connect = None;
                match event {
                    ConnectEvent::Connected(config) => {
                        // Outro servidor, outra chave: a sala aberta era do anterior.
                        this.leave(None, cx);
                        this.config = (**config).clone();
                        this.config.remember_current();
                        this.save_soon(cx);
                        this.poll(cx);
                        // O link que pediu a chave, se a pessoa conectou ao servidor dele.
                        if let Some(link) = this.pending.take()
                            && this
                                .resolve(&link)
                                .is_ok_and(|(api, _)| this.config.is_current(&api))
                        {
                            this.follow_link(link, window, cx);
                        }
                    }
                    ConnectEvent::Named { name, emoji } => {
                        this.config.name = name.clone();
                        this.config.emoji = emoji.clone();
                        this.save_soon(cx);
                        if let Some(link) = this.pending.take() {
                            this.follow_link(link, window, cx);
                        }
                    }
                    ConnectEvent::Cancelled => {
                        this.pending = None;
                        if !this.config.ready() || this.config.name.is_empty() {
                            return this.open_connect(window, cx);
                        }
                    }
                }
                window.focus(&this.focus, cx);
                cx.notify();
            },
        ));
        self.connect = Some(connect);
        cx.notify();
    }

    /// Segue o link de uma sala: entra nela com a chave do servidor salvo que é o dela. O link
    /// sozinho não abre nada: de um servidor ainda não salvo, antes pede o endereço (já
    /// preenchido) e a chave; sem nome salvo, pede o nome.
    pub fn follow_link(&mut self, link: RoomLink, window: &mut Window, cx: &mut Context<Self>) {
        let (api, saved) = match self.resolve(&link) {
            Ok(found) => found,
            Err(why) => return notice::failed(why, cx),
        };
        if !saved {
            // O endereço vem do link: o aviso diz qual é, para ninguém dar a chave a outro.
            let notice = format!(
                "Conecte com a chave de {} para abrir este link",
                config::host(&api)
            );
            let mut shown = self.config.clone();
            shown.api_url = api;
            shown.invite_secret = String::new();
            self.pending = Some(link);
            return self.open_form(shown, true, Some(notice), window, cx);
        }
        if self.config.name.is_empty() {
            self.pending = Some(link);
            let config = self.config.clone();
            return self.open_form(config, false, None, window, cx);
        }
        self.join_link(link, api, window, cx);
    }

    /// A room-api do link e se ela é de um servidor salvo; o aviso quando não dá para seguir.
    fn resolve(&self, link: &RoomLink) -> Result<(String, bool), &'static str> {
        // O link do site não diz a room-api: só serve o de um servidor salvo.
        let api = link
            .api
            .clone()
            .or_else(|| self.config.api_of_site(link.web.as_deref()?))
            .map(|api| api.trim_end_matches('/').to_owned())
            .ok_or("Abra este link no navegador")?;
        let saved = self
            .config
            .servers
            .iter()
            .any(|server| config::same(&server.api_url, &api));
        if !saved && sends_key_in_clear(&api) {
            return Err("Sem https, só servidor nesta máquina");
        }
        Ok((api, saved))
    }

    /// Entra pelo link na room-api `api`, que é de um servidor salvo: vai com a chave dele.
    fn join_link(
        &mut self,
        link: RoomLink,
        api: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // O site do servidor salvo: um link com outro `web` faria cada link copiado ir para um
        // site de terceiros.
        let site = self.config.site_of(&api);
        let secret = self
            .config
            .servers
            .iter()
            .find(|saved| config::same(&saved.api_url, &api))
            .map(|saved| saved.invite_secret.clone())
            .unwrap_or_default();
        let asked = api::invite(
            api.clone(),
            secret,
            link.link.clone(),
            self.config.name.clone(),
        );
        self._creating = Some(cx.spawn_in(window, async move |this, cx| {
            let invited = asked.await;
            this.update_in(cx, |this, _, cx| match invited {
                Ok(invited) => match invited.pass.clone() {
                    Some(pass) => {
                        let private = Private {
                            code: invited.code.clone(),
                            link: link.link,
                            api_url: api,
                            site,
                            bearer: pass,
                        };
                        this.enter_private(private, invited, cx);
                    }
                    // Fixa ou temporária: vai para o servidor dela e entra como pela lista.
                    None => {
                        this.switch_server(&api, cx);
                        let (code, join) = (invited.code, invited.join);
                        this.start(code, false, async move { Ok((join, None)) }, cx);
                    }
                },
                Err(error) => notice::failed(
                    match error {
                        api::Error::Missing => "Link inválido",
                        api::Error::Key => "Chave recusada",
                        api::Error::Offline => "Servidor não respondeu",
                    },
                    cx,
                ),
            })
            .ok();
        }));
    }

    /// Acabou de entrar pelo link de uma sala privada: vai para o servidor dela e abre a sala.
    fn enter_private(&mut self, private: Private, invited: api::Invited, cx: &mut Context<Self>) {
        self.connect = None;
        // O link da sala em que já estou: só o link e a chave mudam, a chamada segue.
        let here = self
            .room
            .as_ref()
            .is_some_and(|room| room.code == private.code)
            && self.private.as_ref().is_some_and(|old| {
                old.code == private.code && config::same(&old.api_url, &private.api_url)
            });
        if here {
            let (code, bearer) = (private.code.clone(), private.bearer.clone());
            self.private = Some(private);
            return self.set_bearer(&code, bearer, cx);
        }
        self.switch_server(&private.api_url, cx);
        let (code, join) = (private.code.clone(), invited.join);
        self.private = Some(private);
        self.start(code, true, async move { Ok((join, None)) }, cx);
    }

    /// A sala privada `code`, se for ela.
    fn private_of(&self, code: &str) -> Option<&Private> {
        self.private.as_ref().filter(|private| private.code == code)
    }

    /// A room-api e a chave das requisições da sala `code`: o passe na sala privada.
    fn access(&self, code: &str) -> (String, String) {
        match self.private_of(code) {
            Some(private) => (private.api_url.clone(), private.bearer.clone()),
            None => (
                self.config.api_url.clone(),
                self.config.invite_secret.clone(),
            ),
        }
    }

    /// Grava a configuração agora, desfazendo uma gravação marcada.
    fn save_now(&mut self) {
        self._saving = None;
        if let Err(error) = self.config.save(&self.path) {
            log::error!("configuração não foi salva: {error}");
        }
    }

    /// Grava a configuração daqui a pouco: arrastar um volume muda o valor dezenas de vezes.
    /// Fechar a janela antes disso grava na hora (`Drop`).
    fn save_soon(&mut self, cx: &mut Context<Self>) {
        self._saving = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            this.update(cx, |this, _| this.save_now()).ok();
        }));
    }

    fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.collapsed = !self.collapsed;
        cx.notify();
    }

    /// O nome da sala `code` na tela: a fixa pelo nome; a temporária pelo de quem está nela, na
    /// ordem da lista para todo app dar o mesmo nome (o motor só serve antes de ela listar a sala);
    /// a privada e a que ninguém conhece, o código.
    fn label_of(&self, code: &str) -> SharedString {
        let live = self
            .room
            .as_ref()
            .filter(|room| room.code == code)
            .and_then(|room| room.snapshot.as_ref());
        self.label_with(code, live)
    }

    /// [`Self::label_of`] com `live` no lugar do que o motor mostrava da sala aberta.
    fn label_with(&self, code: &str, live: Option<&Snapshot>) -> SharedString {
        if self.private_of(code).is_some() {
            return code.to_owned().into();
        }
        if let Some(Ok(server)) = &self.server
            && let Some(room) = server.rooms.iter().find(|room| room.code == code)
        {
            return room.label().into();
        }
        match live {
            Some(snapshot) if snapshot.link == Link::Connected => {
                let people = snapshot.members.iter();
                api::people_label(people.map(|m| (m.identity.as_str(), m.name.as_str()))).into()
            }
            // Conectando ou reconectando a lista do motor pode estar vazia: fica o nome que havia.
            Some(_) => self
                .room
                .as_ref()
                .filter(|room| room.code == code)
                .map_or_else(|| code.to_owned().into(), |room| room.label.clone()),
            None => code.to_owned().into(),
        }
    }

    /// Se dá para entrar na sala `code`: não é a aberta.
    fn can_enter(&self, code: &str) -> bool {
        self.room.as_ref().is_none_or(|room| room.code != code)
    }

    /// Entra na sala `code`, saindo da que estiver aberta.
    fn enter(&mut self, code: String, cx: &mut Context<Self>) {
        if !self.can_enter(&code) {
            return;
        }
        // Quem escolheu outra sala enquanto uma era criada não é levado para a criada.
        self._creating = None;
        let name = self.config.name.clone();
        // A sala privada se entra sempre pelo link, com a chave: ele é o que vale, e traz o passe.
        let by_link = self
            .private_of(&code)
            .map(|private| (private.api_url.clone(), private.link.clone()));
        let private = by_link.is_some();
        let (base, secret) = self.access(&code);
        let key = self.config.invite_secret.clone();
        let asked_code = code.clone();
        let asked = async move {
            match by_link {
                Some((api, link)) => api::invite(api, key, link, name)
                    .await
                    .map(|invited| (invited.join, invited.pass)),
                None => api::join(base, secret, asked_code, name)
                    .await
                    .map(|join| (join, None)),
            }
        };
        self.start(code, private, asked, cx);
    }

    /// Abre a sala `code` com a entrada que `asked` traz: o que a room-api devolveu e, pelo
    /// link da sala privada, o passe novo.
    fn start(
        &mut self,
        code: String,
        by_link: bool,
        asked: impl Future<Output = Result<(crate::room::Join, Option<String>), api::Error>> + 'static,
        cx: &mut Context<Self>,
    ) {
        if !self.can_enter(&code) {
            return;
        }
        self.has_camera = !crate::room::cameras().is_empty();
        let entered = code.clone();
        // Fora da janela: com ela fechada na bandeja a sala continua e segue mandando notícias.
        let run = cx.spawn(async move |this, cx| {
            let session = match asked.await {
                // Lido só agora: microfone e som podem ter mudado durante a espera.
                Ok((join, bearer)) => match this.update(cx, |this, _| {
                    if let (Some(bearer), Some(private)) = (bearer, &mut this.private)
                        && private.code == entered
                    {
                        private.bearer = bearer;
                    }
                    this.options()
                }) {
                    Ok(options) => Session::join(join, options),
                    Err(_) => return,
                },
                Err(error) => {
                    let reason = match error {
                        api::Error::Missing if by_link => "Link inválido",
                        api::Error::Missing => "Sala não existe mais",
                        api::Error::Key => "Chave recusada",
                        api::Error::Offline => "Servidor não respondeu",
                    };
                    this.update(cx, |this, cx| {
                        // A sala privada que não existe mais sai: volta às salas do servidor.
                        if matches!(error, api::Error::Missing) {
                            this.private.take_if(|private| private.code == entered);
                        }
                        this.leave(Some(reason.into()), cx)
                    })
                    .ok();
                    return;
                }
            };
            let mut snapshots = session.snapshot();
            let kept = this.update(cx, |this, _| {
                if let Some(room) = &mut this.room {
                    room.session = Some(session);
                }
            });
            if kept.is_err() {
                return;
            }
            loop {
                let snapshot = snapshots.borrow_and_update().clone();
                let applied = this.update(cx, |this, cx| this.apply(snapshot, cx));
                if applied.is_err() || snapshots.changed().await.is_err() {
                    return;
                }
            }
        });
        self.forget_me();
        self.room = Some(Active {
            label: self.label_of(&code),
            code,
            session: None,
            snapshot: None,
            sliders: HashMap::new(),
            chat: None,
            _chat: Vec::new(),
            music: None,
            _music: Vec::new(),
            _data: None,
            watching: None,
            videos: HashMap::new(),
            column: Vec::new(),
            spoke: HashMap::new(),
            share_title: None,
            entered: Instant::now(),
            _run: run,
        });
        cx.notify();
    }

    /// Põe `key` no palco; `None` volta para a grade.
    fn watch(&mut self, key: Option<(String, Feed)>, cx: &mut Context<Self>) {
        if let Some(room) = &mut self.room {
            room.watching = key;
            room.refresh_column();
            cx.notify();
        }
    }

    fn video(&self, identity: &str, feed: Feed) -> Option<&Video> {
        self.room.as_ref()?.videos.get(&(identity.to_owned(), feed))
    }

    /// Abre e solta vídeos conforme o que a sala mostra, e passa a cada um o quadro mais novo.
    fn sync_videos(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A prévia das Configurações mostra a minha câmera ligada.
        let preview = self
            .settings
            .as_ref()
            .is_some_and(|settings| settings.section == Section::Voice);
        // Com as Configurações (ou a tela de conectar) no lugar da sala, a minha tela não aparece.
        let hidden = self.settings.is_some() || self.connect.is_some();
        let cameras = self.config.fullscreen_cameras;
        let Some(room) = &mut self.room else {
            return;
        };
        let (Some(session), Some(snapshot)) = (&room.session, &room.snapshot) else {
            return;
        };
        // A grade mostra as 25 primeiras pessoas; a faixa do palco, as mesmas câmeras. Em tela
        // cheia assistindo, a faixa some: contam o palco e, ligada, a coluna de câmeras.
        let strip = !(window.is_fullscreen() && room.watching.is_some());
        let column = room
            .column
            .iter()
            .filter(|_| !strip && cameras)
            .map(|identity| (identity.clone(), Feed::Camera))
            .chain(
                my_column_camera(snapshot, room.watching.as_ref())
                    .filter(|_| !strip && cameras)
                    .map(|me| (me.identity.clone(), Feed::Camera)),
            );
        let wanted: HashSet<(String, Feed)> = snapshot
            .members
            .iter()
            .take(25)
            .filter(|member| strip && member.camera)
            .map(|member| (member.identity.clone(), Feed::Camera))
            .chain(column)
            .chain(room.watching.clone())
            .chain(
                snapshot
                    .members
                    .iter()
                    .find(|member| preview && member.me && member.camera)
                    .map(|me| (me.identity.clone(), Feed::Camera)),
            )
            // O bloco Tua tela, na grade ou na faixa (no palco já veio acima).
            .chain(
                snapshot
                    .members
                    .iter()
                    .find(|member| strip && member.me && member.screen)
                    .map(|me| (me.identity.clone(), Feed::Screen)),
            )
            .filter(|(identity, feed)| {
                !(hidden
                    && *feed == Feed::Screen
                    && snapshot
                        .members
                        .first()
                        .is_some_and(|me| &me.identity == identity))
            })
            .collect();
        for (_, video) in room.videos.extract_if(|key, _| !wanted.contains(key)) {
            video.release(window);
        }
        for key in wanted {
            if let std::collections::hash_map::Entry::Vacant(entry) = room.videos.entry(key) {
                let video = Video::new(session, entry.key().clone(), cx);
                entry.insert(video);
            }
        }
        for video in room.videos.values_mut() {
            video.present(window);
        }
    }

    fn toggle_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Sair no meio de um arrasto não deixa a coluna presa ao mouse na volta.
        self.column_drag = None;
        window.toggle_fullscreen();
        self.poke(cx);
    }

    pub fn camera_off(&mut self) {
        let Some(room) = &self.room else {
            return;
        };
        // Sempre: um pedido de ligar ainda na fila do motor não aparece no `Snapshot`.
        if let Some(session) = &room.session {
            session.set_camera(false);
        }
    }

    pub fn drop_videos(&mut self) {
        if let Some(room) = &mut self.room {
            room.videos.clear();
        }
    }

    /// Esc: sai da tela cheia; fora dela, volta do palco para a grade.
    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.is_fullscreen() {
            window.toggle_fullscreen();
            cx.notify();
        } else {
            self.watch(None, cx);
        }
    }

    /// O mouse mexeu: os controles da tela cheia aparecem e somem `CONTROLS` depois do último
    /// movimento.
    fn poke(&mut self, cx: &mut Context<Self>) {
        if !self.controls_shown() {
            cx.notify();
        }
        self.moved = Instant::now();
        if self._hide.is_some() {
            return;
        }
        self._hide = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok(left) =
                    this.update(cx, |this, _| CONTROLS.saturating_sub(this.moved.elapsed()))
                else {
                    return;
                };
                if left.is_zero() {
                    break;
                }
                cx.background_executor().timer(left).await;
            }
            this.update(cx, |this, cx| {
                this._hide = None;
                cx.notify();
            })
            .ok();
        }));
    }

    /// C: liga ou desliga a coluna de câmeras, só em tela cheia assistindo.
    fn toggle_cameras(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !window.is_fullscreen()
            || self
                .room
                .as_ref()
                .is_none_or(|room| room.watching.is_none())
        {
            return;
        }
        self.config.fullscreen_cameras = !self.config.fullscreen_cameras;
        self.save_soon(cx);
        cx.notify();
    }

    fn controls_shown(&self) -> bool {
        self.moved.elapsed() < CONTROLS
    }

    fn options(&self) -> Options {
        Options {
            muted: self.config.muted || self.config.deafened,
            deafened: self.config.deafened,
            mic: MicSource::Device(self.config.mic.clone()),
            output: self.config.output.clone(),
            denoise: self.config.noise == config::Noise::Light,
            camera: self.config.camera.clone(),
            volumes: self.saved_volumes(false),
            stream_volumes: self.saved_volumes(true),
            emoji: self.config.emoji.clone(),
        }
    }

    fn saved_volumes(&self, stream: bool) -> HashMap<String, f32> {
        let volumes = if stream {
            &self.config.stream_volumes
        } else {
            &self.config.volumes
        };
        volumes
            .keys()
            .chain(&self.config.silenced)
            .map(|name| (name.clone(), self.config.volume_of(name, stream)))
            .collect()
    }

    /// Guarda a minha identidade na sala aberta e me tira dela na lista, sem esperar o servidor.
    fn forget_me(&mut self) {
        let Some(me) = self
            .room
            .as_ref()
            .and_then(|room| room.snapshot.as_ref())
            .and_then(|snapshot| snapshot.members.iter().find(|member| member.me))
            .map(|member| member.identity.clone())
        else {
            return;
        };
        if let Some(Ok(server)) = &mut self.server {
            for room in &mut server.rooms {
                room.people.retain(|person| person.identity != me);
            }
        }
        self.former.push(me);
    }

    /// Sai da sala. `reason` vem quando não foi a pessoa que pediu, e vira aviso.
    fn leave(&mut self, reason: Option<SharedString>, cx: &mut Context<Self>) {
        self.forget_me();
        let was_in = self
            .room
            .take()
            .and_then(|room| {
                // A janela pode estar fechada (bandeja): as texturas somem com ela.
                cx.with_window(cx.entity_id(), |window, _| {
                    for video in room.videos.into_values() {
                        video.release(window);
                    }
                    if window.is_fullscreen() {
                        window.toggle_fullscreen();
                    }
                });
                room.snapshot
            })
            .is_some_and(|snapshot| snapshot.link != Link::Connecting);
        if was_in {
            platform::sounds::play(Sound::SelfLeave);
        }
        if let Some(reason) = reason {
            notice::failed(reason, cx);
        }
        cx.notify();
    }

    /// Uma notícia do motor da sala.
    fn apply(&mut self, snapshot: Snapshot, cx: &mut Context<Self>) {
        if let Link::Closed(reason) = &snapshot.link {
            let reason = reason.clone().map(SharedString::from);
            return self.leave(reason, cx);
        }
        // A sala aberta que a lista ainda não tem leva o nome de quem o motor vê agora.
        // Reconectando, a lista pode esvaziar: fica o nome que havia.
        if let Some(code) = self.room.as_ref().map(|room| room.code.clone())
            && snapshot.link == Link::Connected
        {
            let label = self.label_with(&code, Some(&snapshot));
            if let Some(room) = &mut self.room {
                room.label = label;
            }
        }
        let Some(room) = &mut self.room else {
            return;
        };
        let title = format!("Peep · {}", room.label);
        // O aviso de mídia anterior, antes de `room.snapshot` virar o novo.
        let before = room.snapshot.as_ref().and_then(|s| s.media_error.clone());
        for event in events(room.snapshot.as_ref(), &snapshot) {
            let (sound, body) = match event {
                Event::Entered => (Sound::SelfJoin, None),
                Event::Joined(name) => (Sound::Join, Some(format!("{name} entrou na sala"))),
                Event::Left(name) => (Sound::Leave, Some(format!("{name} saiu da sala"))),
                Event::Shared(name) => (
                    Sound::Share,
                    Some(format!("{name} começou a compartilhar a tela")),
                ),
            };
            platform::sounds::play(sound);
            if let Some(body) = body {
                platform::notify(cx, title.clone(), body);
            }
        }
        let reconnected = snapshot.link == Link::Connected
            && room
                .snapshot
                .as_ref()
                .is_some_and(|old| old.link == Link::Reconnecting);
        if let (Some(chat), true) = (&room.chat, reconnected) {
            // O que a sala espalhou com a conexão caída só está no histórico.
            chat.update(cx, |chat, cx| chat.load(cx));
        }
        if let (Some(music), true) = (&room.music, reconnected) {
            music.update(cx, |music, cx| music.load(cx));
        }
        // Os dados da sala chegam por aqui, e não direto no chat: o chat é refeito quando a
        // janela volta da bandeja, e o receptor só é entregue uma vez.
        if let (None, Some(session)) = (&room._data, &room.session)
            && let Some(mut data) = session.data()
        {
            room._data = Some(cx.spawn(async move |this, cx| {
                while let Some(packet) = data.recv().await {
                    // Só o servidor (sem remetente) troca o link.
                    if packet.topic.as_deref() == Some(LINK_TOPIC) && packet.from.is_none() {
                        let changed =
                            this.update(cx, |this, cx| this.link_changed(&packet.payload, cx));
                        if changed.is_err() {
                            break;
                        }
                        continue;
                    }
                    // O estado do Peep Music só vale vindo dele.
                    if packet.topic.as_deref() == Some(music::TOPIC) {
                        if packet.from.as_deref() != Some(music::BOT) {
                            continue;
                        }
                        let delivered = this.update(cx, |this, cx| {
                            if let Some(music) =
                                this.room.as_ref().and_then(|room| room.music.clone())
                            {
                                music.update(cx, |music, cx| music.on_data(&packet.payload, cx));
                            }
                        });
                        if delivered.is_err() {
                            break;
                        }
                        continue;
                    }
                    // Os tópicos que a room-api e o chat usam; outros recursos usarão outros.
                    if !matches!(packet.topic.as_deref(), Some("chat" | "typing")) {
                        continue;
                    }
                    let delivered = this.update(cx, |this, cx| {
                        if let Some(chat) = this.room.as_ref().and_then(|room| room.chat.clone()) {
                            chat.update(cx, |chat, cx| {
                                chat.on_data(&packet.payload, packet.from.as_deref(), cx)
                            });
                        }
                    });
                    if delivered.is_err() {
                        break;
                    }
                }
            }));
        }
        room.snapshot = Some(snapshot.clone());
        // O chat precisa de uma janela: com ela fechada na bandeja, nasce quando ela voltar.
        if self.room.as_ref().is_some_and(|room| room.chat.is_none())
            && let Some(chat) = cx
                .with_window(cx.entity_id(), |window, cx| self.chat_for(window, cx))
                .flatten()
        {
            self.wire_chat(chat, cx);
        }
        let Some(room) = &mut self.room else {
            return;
        };
        if let Some((_, why)) = snapshot
            .media_error
            .clone()
            .filter(|now| Some(now) != before.as_ref())
        {
            notice::failed(why, cx);
        }
        room.sliders
            .retain(|(identity, _), _| snapshot.members.iter().any(|m| &m.identity == identity));
        // Quem parou de transmitir, desligou a câmera ou saiu deixa o palco. Antes de conectar a
        // pessoa ainda pode não estar na lista: quem veio do Assistir do Início espera.
        if let Some((identity, feed)) = &room.watching {
            let member = snapshot.members.iter().find(|m| &m.identity == identity);
            let gone = match member {
                Some(member) => match feed {
                    Feed::Screen => !member.screen,
                    Feed::Camera => !member.camera,
                },
                None => snapshot.link == Link::Connected,
            };
            if gone {
                room.watching = None;
            }
        }
        for member in snapshot.members.iter().filter(|member| !member.me) {
            for stream in [false, true] {
                // O volume salvo é por nome: quem entra de novo volta com o volume que tinha.
                let wanted = self.config.volume_of(&member.name, stream);
                let current = if stream {
                    member.stream_volume
                } else {
                    member.volume
                };
                if let Some(session) = &room.session
                    && (current - wanted).abs() > 0.005
                {
                    if stream {
                        session.set_stream_volume(&member.identity, wanted);
                    } else {
                        session.set_volume(&member.identity, wanted);
                    }
                }
                let percent = self.config.chosen_volume(&member.name, stream) * 100.;
                room.sliders
                    .entry((member.identity.clone(), stream))
                    .or_insert_with(|| {
                        let slider = cx.new(|_| {
                            SliderState::new()
                                .min(0.)
                                .max(200.)
                                .step(1.)
                                .default_value(percent)
                        });
                        let (identity, name) = (member.identity.clone(), member.name.clone());
                        let events =
                            cx.subscribe(&slider, move |this, _, event: &SliderEvent, cx| {
                                let (SliderEvent::Change(value) | SliderEvent::Release(value)) =
                                    event;
                                let volumes = if stream {
                                    &mut this.config.stream_volumes
                                } else {
                                    &mut this.config.volumes
                                };
                                volumes.insert(name.clone(), value.start() / 100.);
                                this.push_volume(&identity, &name, cx);
                            });
                        (slider, events)
                    });
            }
        }
        let bot_here = snapshot
            .members
            .iter()
            .any(|member| member.identity == music::BOT);
        room.snapshot = Some(snapshot);
        room.refresh_column();
        self.sync_music(cx);
        if let Some(music) = self.room.as_ref().and_then(|room| room.music.clone()) {
            music.update(cx, |music, cx| music.set_bot_here(bot_here, cx));
        }
        cx.notify();
    }

    /// Liga o Peep Music da sala aberta quando o servidor tem um e eu já estou na sala, e
    /// desliga quando o servidor deixa de ter. Uma consulta que falhou não muda nada.
    fn sync_music(&mut self, cx: &mut Context<Self>) {
        let url = match &self.server {
            // A chave vai em toda chamada: sem https, só servidor nesta máquina.
            Some(Ok(server)) => server
                .music
                .as_deref()
                .map(|url| url.trim_end_matches('/').to_owned())
                .filter(|url| !url.is_empty() && !config::sends_key_in_clear(url)),
            _ => return,
        };
        let secret = self.config.invite_secret.clone();
        let Some(room) = &mut self.room else {
            return;
        };
        let me = room
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.members.iter().find(|member| member.me))
            .map(|me| me.identity.clone());
        let music = match (url, me) {
            (None, _) if room.music.is_some() => None,
            (Some(url), Some(identity)) if room.music.is_none() => {
                let server = music::Server {
                    url,
                    secret,
                    code: room.code.clone(),
                    identity,
                };
                let collapsed = self.config.music_collapsed;
                let music = cx.new(|cx| Music::new(server, collapsed, cx));
                room._music = vec![
                    cx.observe(&music, |_, _, cx| cx.notify()),
                    cx.subscribe(&music, |this, _, event: &MusicEvent, cx| match *event {
                        MusicEvent::Volume(percent) => {
                            let name = this.bot_name().to_owned();
                            this.config.volumes.insert(name.clone(), percent / 100.);
                            this.push_volume(music::BOT, &name, cx);
                        }
                        MusicEvent::Collapsed(collapsed) => {
                            this.config.music_collapsed = collapsed;
                            this.save_soon(cx);
                        }
                    }),
                ];
                Some(music)
            }
            _ => return,
        };
        if music.is_none() {
            room._music.clear();
        }
        room.music = music.clone();
        if let Some(chat) = &room.chat {
            chat.update(cx, |chat, cx| chat.set_music(music, cx));
        }
    }

    /// Um chat novo para a sala aberta, nesta janela. `None` antes de eu aparecer na sala.
    fn chat_for(&self, window: &mut Window, cx: &mut gpui_kit::App) -> Option<Entity<Chat>> {
        let room = self.room.as_ref()?;
        let me = room
            .snapshot
            .as_ref()?
            .members
            .iter()
            .find(|member| member.me)?;
        let (api_url, invite_secret) = self.access(&room.code);
        let server = ChatServer {
            api_url,
            invite_secret,
            code: room.code.clone(),
            name: self.config.name.clone(),
            identity: me.identity.clone(),
        };
        let visible = self.chat_open;
        let chat = cx.new(|cx| Chat::new(server, window, cx));
        chat.update(cx, |chat, cx| chat.set_visible(visible, cx));
        Some(chat)
    }

    fn wire_chat(&mut self, chat: Entity<Chat>, cx: &mut Context<Self>) {
        let Some(room) = &mut self.room else {
            return;
        };
        room._chat = vec![
            cx.observe(&chat, |_, _, cx| cx.notify()),
            cx.subscribe(&chat, |this, _, event: &ChatEvent, _| {
                let ChatEvent::Publish { payload, topic } = event;
                if let Some(session) = this.room.as_ref().and_then(|room| room.session.as_ref()) {
                    session.publish(payload.clone(), topic.clone());
                }
            }),
        ];
        if let Some(music) = room.music.clone() {
            chat.update(cx, |chat, cx| chat.set_music(Some(music), cx));
        }
        room.chat = Some(chat);
    }

    /// O nome do Peep Music na sala: os volumes salvos são pelo nome.
    fn bot_name(&self) -> &str {
        self.room
            .as_ref()
            .and_then(|room| room.snapshot.as_ref())
            .and_then(|snapshot| {
                let mut members = snapshot.members.iter();
                members.find(|member| member.identity == music::BOT)
            })
            .map_or(music::MUSIC_NAME, |bot| bot.name.as_str())
    }

    /// O volume do bot aparece no cartão da música e no clique no nome dele: os dois controles
    /// seguem a configuração, então mexer num move o outro.
    fn sync_bot_volume(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(room) = &self.room else {
            return;
        };
        let name = self.bot_name();
        let percent = self.config.chosen_volume(name, false) * 100.;
        let silenced = self.config.silenced.iter().any(|other| other == name);
        let card = room.music.as_ref().map(|music| {
            music.update(cx, |music, cx| {
                if music.silenced != silenced {
                    music.silenced = silenced;
                    cx.notify();
                }
                music.volume.clone()
            })
        });
        let member = room
            .sliders
            .iter()
            .find(|((identity, stream), _)| identity == music::BOT && !stream)
            .map(|(_, (slider, _))| slider.clone());
        for slider in card.into_iter().chain(member) {
            slider.update(cx, |slider, cx| {
                if (slider.value().start() - percent).abs() >= 0.5 {
                    slider.set_value(percent, window, cx);
                }
            });
        }
    }

    /// Manda ao motor os volumes de `name` como estão na configuração, e guarda.
    fn push_volume(&mut self, identity: &str, name: &str, cx: &mut Context<Self>) {
        if let Some(session) = self.room.as_ref().and_then(|room| room.session.as_ref()) {
            session.set_volume(identity, self.config.volume_of(name, false));
            session.set_stream_volume(identity, self.config.volume_of(name, true));
        }
        self.save_soon(cx);
        cx.notify();
    }

    fn set_silenced(&mut self, identity: &str, name: &str, silenced: bool, cx: &mut Context<Self>) {
        self.config.silenced.retain(|other| other != name);
        if silenced {
            self.config.silenced.push(name.to_string());
        }
        self.push_volume(identity, name, cx);
    }

    /// Cria uma sala e entra nela. A privada já sai com o link copiado.
    fn create(&mut self, private: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (api_url, secret) = (
            self.config.api_url.clone(),
            self.config.invite_secret.clone(),
        );
        let asked = api::create(api_url.clone(), secret, self.config.name.clone(), private);
        self._creating = Some(cx.spawn_in(window, async move |this, cx| {
            let created = asked.await;
            this.update_in(cx, |this, _, cx| match created {
                // Um servidor antigo ignora o `private` e devolve sala aberta, sem link.
                Ok(api::Created {
                    code,
                    link: Some(link),
                }) if private => {
                    this.private = Some(Private {
                        code: code.clone(),
                        link,
                        site: this.config.site_of(&api_url),
                        api_url,
                        bearer: String::new(),
                    });
                    this.copy_link(cx);
                    this.enter(code, cx);
                }
                Ok(created) => this.enter(created.code, cx),
                Err(_) => notice::failed("Sala não criada", cx),
            })
            .ok();
        }));
    }

    /// O menu de Criar sala: aberta (na lista de quem tem a chave) ou privada (só pelo link).
    fn create_menu(
        &self,
        cx: &mut Context<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        let peep = cx.entity().downgrade();
        move |menu, _, _| {
            let item = |label: &'static str, private: bool| {
                let peep = peep.clone();
                PopupMenuItem::new(label).on_click(move |_, window, cx| {
                    peep.update(cx, |this, cx| this.create(private, window, cx))
                        .ok();
                })
            };
            menu.item(item("Aberta", false)).item(item("Privada", true))
        }
    }

    /// Entra pelo link colado no Início. Código não vale: a sala se abre pela lista ou pelo link.
    fn enter_typed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(link) = link::parse(&self.code.read(cx).value()) else {
            self.code_error = Some("Link inválido");
            return cx.notify();
        };
        self.code
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.follow_link(link, window, cx);
    }

    /// Convidar: copia o link da sala, de qualquer tipo. O da privada já está aqui; o das
    /// outras vem do servidor.
    fn copy_invite(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(room) = &self.room else {
            return;
        };
        if self.private_of(&room.code).is_some() {
            return self.copy_link(cx);
        }
        let (base, secret) = self.access(&room.code);
        let site = self.config.site_of(&base);
        let asked = api::room_link(base, secret, room.code.clone());
        self._linking = Some(cx.spawn_in(window, async move |this, cx| {
            let answer = asked.await;
            this.update_in(cx, |this, _, cx| {
                this._linking = None;
                match answer {
                    Ok(link) => {
                        let shared = link::web(&site, &link);
                        cx.write_to_clipboard(ClipboardItem::new_string(shared));
                        this.link_copied(cx);
                    }
                    Err(_) => notice::failed("Link não copiado", cx),
                }
            })
            .ok();
        }));
    }

    fn copy_link(&mut self, cx: &mut Context<Self>) {
        if let Some(private) = &self.private {
            let shared = link::web(&private.site, &private.link);
            cx.write_to_clipboard(ClipboardItem::new_string(shared));
            self.link_copied(cx);
        }
    }

    /// O link foi para a área de transferência: aviso e ✓ no botão de copiar.
    fn link_copied(&mut self, cx: &mut Context<Self>) {
        notice::done("Link copiado", cx);
        self.copied = Some(cx.spawn(async |this, cx| {
            cx.background_executor().timer(theme::COPIED_TIME).await;
            this.update(cx, |this, cx| {
                this.copied = None;
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Alguém trocou o link da sala privada: o passe do link antigo parou de valer. Entrar pelo
    /// link novo traz o novo; a entrada no LiveKit que vem junto fica sem uso.
    fn link_changed(&mut self, payload: &[u8], cx: &mut Context<Self>) {
        #[derive(serde::Deserialize)]
        struct Changed {
            link: String,
        }
        let (Ok(Changed { link }), Some(open)) = (
            serde_json::from_slice::<Changed>(payload),
            self.room.as_ref(),
        ) else {
            return;
        };
        let Some(private) = self
            .private
            .as_mut()
            .filter(|private| private.code == open.code && private.link != link)
        else {
            // O meu próprio Trocar link já guardou os dois.
            return;
        };
        private.link = link.clone();
        let (code, asked) = (
            private.code.clone(),
            api::invite(
                private.api_url.clone(),
                self.config.invite_secret.clone(),
                link,
                self.config.name.clone(),
            ),
        );
        self._refreshing = Some(cx.spawn(async move |this, cx| {
            let invited = asked.await;
            this.update(cx, |this, cx| {
                if let Some(pass) = invited.ok().and_then(|invited| invited.pass) {
                    this.set_bearer(&code, pass, cx);
                }
                this._refreshing = None;
            })
            .ok();
        }));
    }

    /// Guarda o passe novo da sala privada `code`, e o chat aberto passa a usá-lo.
    // shortcut: a miniatura da tela segue com o passe da entrada e para depois de uma troca de
    // link; ninguém a vê numa sala que não está na lista. Levar o passe ao motor se isso mudar.
    fn set_bearer(&mut self, code: &str, bearer: String, cx: &mut Context<Self>) {
        let Some(private) = self.private.as_mut().filter(|private| private.code == code) else {
            return;
        };
        private.bearer = bearer.clone();
        if let Some(chat) = self
            .room
            .as_ref()
            .filter(|room| room.code == code)
            .and_then(|room| room.chat.clone())
        {
            chat.update(cx, |chat, _| chat.set_secret(bearer));
        }
    }

    /// Trocar link: o antigo para de valer na hora, quem está dentro fica, e o novo é copiado.
    fn new_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(private) = &self.private else {
            return;
        };
        let (code, site) = (private.code.clone(), private.site.clone());
        let asked = api::new_link(
            private.api_url.clone(),
            private.bearer.clone(),
            code.clone(),
        );
        self._linking = Some(cx.spawn_in(window, async move |this, cx| {
            let answer = asked.await;
            this.update_in(cx, |this, _, cx| {
                this._linking = None;
                let Ok(answer) = answer else {
                    return notice::failed("Link não trocado", cx);
                };
                if let Some(private) = this.private.as_mut().filter(|p| p.code == code) {
                    private.link = answer.link.clone();
                    this.set_bearer(&code, answer.pass, cx);
                }
                // Copiado mesmo se a pessoa já saiu da sala: o antigo não vale mais, e o novo
                // só existe aqui.
                let shared = link::web(&site, &answer.link);
                cx.write_to_clipboard(ClipboardItem::new_string(shared));
                this.link_copied(cx);
            })
            .ok();
        }));
    }

    fn toggle_chat(&mut self, cx: &mut Context<Self>) {
        self.chat_open = !self.chat_open;
        if let Some(chat) = self.room.as_ref().and_then(|room| room.chat.as_ref()) {
            chat.update(cx, |chat, cx| chat.set_visible(self.chat_open, cx));
        }
        cx.notify();
    }

    fn toggle_muted(&mut self, cx: &mut Context<Self>) {
        // Abrir o microfone com o som desligado religa o som junto.
        if self.config.deafened {
            self.config.deafened = false;
            self.config.muted = false;
        } else {
            self.config.muted = !self.config.muted;
        }
        self.push_audio(cx);
    }

    fn toggle_deafened(&mut self, cx: &mut Context<Self>) {
        self.config.deafened = !self.config.deafened;
        self.push_audio(cx);
    }

    fn push_audio(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = self.room.as_ref().and_then(|room| room.session.as_ref()) {
            session.set_deafened(self.config.deafened);
            session.set_muted(self.config.muted || self.config.deafened);
        }
        self.save_soon(cx);
        cx.notify();
    }
}

impl Drop for Peep {
    /// Um volume ou o mudo mexidos logo antes de fechar ainda vão para o arquivo.
    fn drop(&mut self) {
        if self._saving.is_some() {
            self.save_now();
        }
    }
}

impl Render for Peep {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_videos(window, cx);
        self.sync_bot_volume(window, cx);
        // O campo do Início e o botão Assistir somem ao entrar na sala e levam o foco junto: sem
        // foco, F e Esc não chegam à sala. As Configurações têm o foco delas.
        if self.room.is_some()
            && self.connect.is_none()
            && self.settings.is_none()
            && !window.has_active_dialog(cx)
            && !self.focus.contains_focused(window, cx)
        {
            window.focus(&self.focus, cx);
        }
        let motion = || theme::motion(theme::MOTION);
        let panel_motion = || theme::motion(theme::MOTION_PANEL);
        let viewport = window.viewport_size();
        let full = window.is_fullscreen() && self.room.is_some() && self.connect.is_none();
        let rail = is_rail(self.collapsed, viewport.width);
        let width = transition(
            "lateral",
            if rail { RAIL } else { SIDEBAR },
            panel_motion(),
            window,
            cx,
        );
        // O conteúdo troca no meio do caminho, cortado pela largura que ainda está andando.
        let rail_content = width < (RAIL + SIDEBAR) / 2.;
        let loaded = matches!(self.server, Some(Ok(_)));
        let appear = Presence::new("salas", loaded)
            .transition(motion())
            .sample(window, cx);
        let connecting = Presence::new("conectar", self.connect.is_some())
            .transition(motion())
            .sample(window, cx);
        let staged = Presence::new("palco", self.room.is_some())
            .transition(motion())
            .sample(window, cx);
        let chat = self.room.as_ref().and_then(|room| room.chat.clone());
        // Janela estreita: o chat cobre o palco em vez de espremer.
        let overlay = viewport.width < px(700.);
        let chat_width = transition(
            "chat",
            if chat.is_some() && self.chat_open {
                CHAT_WIDTH
            } else {
                px(0.)
            },
            panel_motion(),
            window,
            cx,
        );
        // Fechando, o painel fica até a largura chegar a zero.
        let chat = chat.filter(|_| chat_width > px(0.5));
        let theme = cx.theme();
        let (background, border) = (theme.background, theme.border);
        let root = div()
            .id("peep")
            .track_focus(&self.focus)
            // F e Esc só valem com a sala aberta, onde não há campo de texto.
            .when(self.room.is_some() && self.connect.is_none(), |root| {
                root.key_context("Sala")
            })
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| this.toggle_sidebar(cx)))
            .on_action(cx.listener(|this, _: &ToggleFullscreen, window, cx| {
                this.toggle_fullscreen(window, cx)
            }))
            .on_action(cx.listener(|this, _: &Back, window, cx| this.back(window, cx)))
            .on_action(
                cx.listener(|this, _: &ToggleScreen, window, cx| this.toggle_screen(window, cx)),
            )
            .on_action(cx.listener(|this, _: &ToggleCamera, window, _| this.toggle_camera(window)))
            .on_action(cx.listener(|this, _: &ToggleMuted, _, cx| this.toggle_muted(cx)))
            .on_action(
                cx.listener(|this, _: &ToggleCameras, window, cx| this.toggle_cameras(window, cx)),
            )
            .size_full()
            .flex()
            .bg(background)
            .text_color(theme.foreground)
            .text_size(theme::TEXT);
        if let Some(connect) = &self.connect {
            return root
                .items_center()
                .justify_center()
                .child(
                    div()
                        .relative()
                        .top(theme::SPACE_MD * (1. - connecting.progress))
                        .opacity(connecting.progress)
                        .child(connect.clone()),
                )
                .children(notice::layer(px(0.), px(0.), window, cx));
        }
        if self.settings.is_some() {
            self.present_preview(window);
        }
        if let Some(settings) = &self.settings {
            let open = Presence::new("configuracoes", true)
                .transition(motion())
                .sample(window, cx)
                .progress;
            return root
                .child(
                    div()
                        .relative()
                        .size_full()
                        .top(theme::SPACE_MD * (1. - open))
                        .opacity(open)
                        .child(self.settings_page(settings, cx)),
                )
                .children(notice::layer(px(0.), px(0.), window, cx));
        }
        if full {
            return root
                .child(self.stage(viewport, true, window, cx).size_full())
                .children(notice::layer(px(0.), px(0.), window, cx));
        }
        let beside = if overlay { px(0.) } else { chat_width };
        let center = gpui_kit::size(
            viewport.width - width - beside,
            viewport.height - theme::BAR,
        );
        let notice_layer = notice::layer(width, beside, window, cx);
        let main = if self.room.is_some() {
            self.stage(center, false, window, cx)
                .opacity(staged.progress)
        } else {
            self.home(cx)
                .opacity(appear.progress * (1. - staged.progress))
        };
        root.child(
            div()
                .w(width)
                .h_full()
                .flex_shrink_0()
                .overflow_hidden()
                .border_r_1()
                .border_color(border)
                .child(self.sidebar(rail_content, appear.progress, window, cx)),
        )
        .child(main.flex_1().min_w_0().h_full())
        .when_some(chat, |root, chat| {
            // A borda da esquerda é do próprio chat.
            let panel = div()
                .w(chat_width)
                .h_full()
                .flex_shrink_0()
                .overflow_hidden()
                .child(div().w(CHAT_WIDTH).h_full().child(chat));
            if overlay {
                // Abaixo da barra do topo: o balão que fecha o chat continua à mão.
                root.relative().child(
                    panel
                        .absolute()
                        .top(theme::BAR)
                        .bottom_0()
                        .right_0()
                        .h_auto()
                        .shadow_lg(),
                )
            } else {
                root.child(panel)
            }
        })
        .children(notice_layer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(link: Link, people: &[(&str, bool)]) -> Snapshot {
        let member = |(name, screen): &(&str, bool)| Member {
            identity: name.to_string(),
            name: name.to_string(),
            me: *name == "Davi",
            mic: true,
            camera: false,
            screen: *screen,
            speaking: false,
            level: 0.,
            volume: 1.,
            stream_volume: 1.,
            screen_size: None,
            watching: None,
            deafened: false,
            emoji: String::new(),
            joined_at: 0,
        };
        Snapshot {
            link,
            members: people.iter().map(member).collect(),
            muted: false,
            deafened: false,
            mic_error: None,
            output_error: None,
            sharing: None,
            camera: false,
            media_error: None,
            ping: None,
            server: String::new(),
        }
    }

    #[test]
    fn room_events_come_from_comparing_two_snapshots() {
        let connecting = snapshot(Link::Connecting, &[]);
        let arrived = snapshot(Link::Connected, &[("Davi", false), ("Ana", false)]);
        // Quem já estava na sala quando entrei não "entra": só eu entro.
        assert_eq!(events(None, &connecting), []);
        assert_eq!(events(Some(&connecting), &arrived), [Event::Entered]);
        let later = snapshot(
            Link::Connected,
            &[("Davi", false), ("Ana", true), ("Léo", false)],
        );
        assert_eq!(
            events(Some(&arrived), &later),
            [Event::Shared("Ana".into()), Event::Joined("Léo".into())]
        );
        let after = snapshot(Link::Connected, &[("Davi", false), ("Léo", false)]);
        assert_eq!(events(Some(&later), &after), [Event::Left("Ana".into())]);
        // Reconectando, a lista some e volta: nada toca.
        assert_eq!(events(Some(&after), &snapshot(Link::Reconnecting, &[])), []);
        let back = snapshot(Link::Connected, &[("Davi", false), ("Léo", false)]);
        assert_eq!(events(Some(&snapshot(Link::Reconnecting, &[])), &back), []);
    }

    #[test]
    fn the_music_bot_is_not_a_person() {
        let mut room = snapshot(Link::Connected, &[("Davi", false), ("Ana", false)]);
        let before = room.clone();
        let mut bot = room.members[1].clone();
        bot.identity = music::BOT.into();
        bot.name = crate::music::MUSIC_NAME.into();
        room.members.push(bot);
        // Entra sem som nem aviso, e não conta.
        assert_eq!(events(Some(&before), &room), []);
        assert_eq!(events(Some(&room), &before), []);
        assert_eq!(people(&faces(&room.members)), 2);
    }

    #[test]
    fn sidebar_is_a_rail_when_collapsed_or_in_a_narrow_window() {
        assert!(!is_rail(false, px(1280.)));
        assert!(is_rail(true, px(1280.)));
        assert!(is_rail(false, px(899.)));
        assert!(!is_rail(false, px(900.)));
    }

    #[test]
    fn one_failed_poll_keeps_the_list_and_the_second_shows_the_error() {
        let list = Some(Ok(Server::default()));
        let offline = Err(api::Error::Offline);
        assert!(is_blip(&list, &offline, false));
        assert!(!is_blip(&list, &offline, true));
        assert!(!is_blip(&list, &Err(api::Error::Key), false));
        assert!(!is_blip(&None, &offline, false));
        assert!(!is_blip(&list, &Ok(Server::default()), false));
    }
}
