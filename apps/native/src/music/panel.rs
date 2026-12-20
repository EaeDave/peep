//! O Peep Music na sala: o estado, os pedidos, os downloads em segundo plano, e o que aparece no
//! chat (o cartão fixo, a lista do `/play` e as músicas que não chegaram) e na barra do topo.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::{
    Anchor, AnyElement, App, AppContext as _, ClickEvent, Context, Div, Entity, EventEmitter,
    Image, ImageFormat, InteractiveElement as _, IntoElement, ObjectFit, ParentElement as _,
    Pixels, RenderImage, SharedString, StatefulInteractiveElement as _, Styled as _,
    StyledImage as _, Subscription, Task, WeakEntity, Window, div, img,
    prelude::FluentBuilder as _, px, relative, rgb,
};
use reqwest::StatusCode;

use super::search;
use super::tools::{self, Tools};
use super::{
    Command, Failure, PATIENCE, Playing, Refusal, Server, State, Status, Step, Track, clock,
    next_step, on_runtime, parse_state, rank, same_search, thumbnail, video_id,
};
use crate::api::HTTP;
use crate::music::MUSIC_NAME;
use crate::theme;

enum Thumb {
    Loading,
    Ready(Arc<RenderImage>),
    Failed,
}

enum Results {
    Loading,
    /// Cada resultado e se ele já está no servidor.
    Ready(Vec<(Track, bool)>),
    Failed(SharedString),
}

struct Search {
    query: String,
    results: Results,
    selected: usize,
}

/// Uma música minha que não chegou ao servidor: só quem pediu vê Tentar de novo.
struct Missed {
    track: Track,
    reason: SharedString,
}

/// O que o cartão muda na configuração, que é da janela.
pub enum MusicEvent {
    /// O volume do bot, de 0 a 200%.
    Volume(f32),
    Collapsed(bool),
}

pub struct Music {
    server: Arc<Server>,
    state: State,
    /// Quando o estado chegou: a música anda a partir daqui.
    received: Instant,
    search: Option<Search>,
    /// Os downloads em curso, pela música. Soltar cancela e mata o yt-dlp.
    jobs: HashMap<String, Task<()>>,
    missed: Vec<Missed>,
    /// Um pedido recusado; some no próximo comando ou na próxima tecla.
    notice: Option<SharedString>,
    /// As capas, pelo vídeo. shortcut: ficam até a sala fechar; limitar se uma sala longa com
    /// muitas buscas pesar na memória.
    thumbs: HashMap<String, Thumb>,
    timeline: Entity<SliderState>,
    /// A pessoa está arrastando a linha do tempo: o estado que chega não a puxa de volta.
    seeking: bool,
    /// O mesmo volume do clique no nome do bot; a janela mantém os dois iguais.
    pub volume: Entity<SliderState>,
    /// O bot está silenciado para mim: o volume fica guardado e o controle, parado.
    pub silenced: bool,
    /// O cartão numa linha só.
    collapsed: bool,
    /// O bot estava na sala na última foto dela.
    bot_here: bool,
    _timeline: Subscription,
    _volume: Subscription,
    _tick: Task<()>,
    _load: Task<()>,
    _search: Task<()>,
}

impl EventEmitter<MusicEvent> for Music {}

impl Music {
    pub fn new(server: Server, collapsed: bool, cx: &mut Context<Self>) -> Self {
        let timeline = cx.new(|_| {
            SliderState::new()
                .min(0.)
                .max(1000.)
                .step(1.)
                .default_value(0.)
        });
        let subscription = cx.subscribe(&timeline, |this, _, event: &SliderEvent, cx| {
            match event {
                SliderEvent::Change(_) => this.seeking = true,
                SliderEvent::Release(value) => {
                    this.seeking = false;
                    this.seek(value.start(), cx);
                }
            }
            cx.notify();
        });
        let volume = cx.new(|_| SliderState::new().min(0.).max(200.).step(1.));
        let volume_events = cx.subscribe(&volume, |_, _, event: &SliderEvent, cx| {
            let (SliderEvent::Change(value) | SliderEvent::Release(value)) = event;
            cx.emit(MusicEvent::Volume(value.start()));
        });
        // O tempo da música anda na tela; parada, nada redesenha.
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let alive = this.update(cx, |this, cx| {
                    if this.playing() {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        // As texturas das capas são daqui: sem isto ficariam na GPU depois da sala.
        cx.on_release(|this, cx| {
            for thumb in this.thumbs.values() {
                if let Thumb::Ready(image) = thumb {
                    cx.drop_image(image.clone(), None);
                }
            }
        })
        .detach();
        let mut this = Self {
            server: Arc::new(server),
            state: State::default(),
            received: Instant::now(),
            search: None,
            jobs: HashMap::new(),
            missed: Vec::new(),
            notice: None,
            thumbs: HashMap::new(),
            timeline,
            seeking: false,
            volume,
            silenced: false,
            collapsed,
            bot_here: false,
            _timeline: subscription,
            _volume: volume_events,
            _tick: tick,
            _load: Task::ready(()),
            _search: Task::ready(()),
        };
        this.load(cx);
        this
    }

    /// Busca o estado. Ao abrir e quando a sala reconecta: o tópico só traz o que muda.
    pub fn load(&mut self, cx: &mut Context<Self>) {
        let server = self.server.clone();
        self._load = cx.spawn(async move |this, cx| {
            if let Some(Ok(state)) = on_runtime(server.state()).await {
                this.update(cx, |this, cx| this.set_state(state, cx)).ok();
            }
        });
    }

    /// A sala mudou. O bot que saiu leva a música junto: o último estado dele pode não ter
    /// chegado, porque ele o manda e desconecta logo em seguida. Só na saída: o estado lido
    /// por HTTP antes de o bot entrar fica.
    pub fn set_bot_here(&mut self, here: bool, cx: &mut Context<Self>) {
        if self.bot_here && !here {
            self.set_state(State::default(), cx);
        }
        self.bot_here = here;
    }
    /// Um pacote do tópico `peep.music`, já conferido que veio do bot.
    pub fn on_data(&mut self, payload: &[u8], cx: &mut Context<Self>) {
        if let Some(state) = parse_state(payload) {
            self.set_state(state, cx);
        }
    }

    fn set_state(&mut self, state: State, cx: &mut Context<Self>) {
        let ids = state
            .current
            .iter()
            .map(|playing| playing.video_id.clone())
            .chain(state.queue.iter().map(|queued| queued.video_id.clone()))
            .collect();
        self.state = state;
        self.received = Instant::now();
        self.fetch_thumbs(ids, cx);
        cx.notify();
    }

    fn current(&self) -> Option<&Playing> {
        self.state.current.as_ref().filter(|_| !self.state.stopped)
    }

    fn playing(&self) -> bool {
        self.current().is_some_and(|playing| !playing.paused)
    }

    /// Onde a música está agora: a posição do bot mais o tempo desde que o estado chegou.
    fn position(&self) -> u64 {
        self.current().map_or(0, |playing| {
            let walked = if playing.paused {
                0
            } else {
                self.received.elapsed().as_millis() as u64
            };
            (playing.position_ms + walked).min(playing.duration_ms)
        })
    }

    /// O que a lateral mostra no lugar do nome do bot.
    pub fn label(&self) -> SharedString {
        match self.current() {
            Some(playing) => format!("Tocando: {}", playing.title).into(),
            None => MUSIC_NAME.into(),
        }
    }

    /// A lista do `/play` está aberta: as setas, o Enter e o Esc são dela.
    pub fn searching(&self) -> bool {
        self.search.is_some()
    }

    /// A lista aberta é a do texto `typed` do campo.
    pub fn searching_for(&self, typed: &str) -> bool {
        self.search
            .as_ref()
            .is_some_and(|search| same_search(typed, &search.query))
    }

    /// A busca não deu certo: o Enter busca de novo.
    pub fn search_failed(&self) -> bool {
        self.search
            .as_ref()
            .is_some_and(|search| matches!(search.results, Results::Failed(_)))
    }

    pub fn has_notice(&self) -> bool {
        self.notice.is_some()
    }

    pub fn clear_notice(&mut self, cx: &mut Context<Self>) {
        if self.notice.take().is_some() {
            cx.notify();
        }
    }

    fn tell(&mut self, notice: &'static str, cx: &mut Context<Self>) {
        self.notice = Some(notice.into());
        cx.notify();
    }

    /// Um comando do campo do chat.
    pub fn command(&mut self, command: Command, cx: &mut Context<Self>) {
        self.notice = None;
        match command {
            Command::Play(None) => self.request(None, None, cx),
            Command::Play(Some(text)) => match video_id(&text) {
                Some(id) => self.open_link(id, cx),
                None => self.open_search(text, cx),
            },
            Command::Pause => self.control("pause", cx),
            Command::Skip => self.control("skip", cx),
            Command::Stop => self.control("stop", cx),
        }
        cx.notify();
    }

    /// Manda uma chamada ao serviço; recusada, vira aviso.
    fn call(
        &mut self,
        work: impl Future<Output = Result<(), Refusal>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            if let Some(Err(refusal)) = on_runtime(work).await {
                this.update(cx, |this, cx| this.tell(refusal.notice(), cx))
                    .ok();
            }
        })
        .detach();
    }

    fn control(&mut self, action: &'static str, cx: &mut Context<Self>) {
        self.call(self.server.clone().control(action), cx);
    }

    /// `permille` da música, limitado ao que já chegou ao servidor.
    fn seek(&mut self, permille: f32, cx: &mut Context<Self>) {
        let Some(playing) = self.state.current.as_mut() else {
            return;
        };
        let wanted = (permille / 1000. * playing.duration_ms as f32) as u64;
        let position = wanted.min(playing.received_ms);
        // Anda na hora; o estado do bot confirma.
        playing.position_ms = position;
        self.received = Instant::now();
        self.call(self.server.clone().seek(position), cx);
    }

    fn remove(&mut self, index: usize, cx: &mut Context<Self>) {
        self.call(self.server.clone().remove(index), cx);
    }

    fn redownload(&mut self, id: String, cx: &mut Context<Self>) {
        self.ask(self.server.clone().redownload(id), cx);
    }

    fn resume(&mut self, cx: &mut Context<Self>) {
        self.ask(self.server.clone().resume(), cx);
    }

    /// Uma chamada que pode pedir o arquivo daqui (`/redownload`, `/resume`).
    fn ask(
        &mut self,
        work: impl Future<Output = Result<Option<String>, Refusal>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let started = Instant::now();
        cx.spawn(async move |this, cx| {
            let answer = on_runtime(work).await.unwrap_or(Err(Refusal::Offline));
            this.update(cx, |this, cx| this.answered(answer, None, started, cx))
                .ok();
        })
        .detach();
    }

    /// O serviço respondeu a um pedido: se quer o arquivo daqui, baixa e envia.
    fn answered(
        &mut self,
        answer: Result<Option<String>, Refusal>,
        track: Option<Track>,
        started: Instant,
        cx: &mut Context<Self>,
    ) {
        match answer {
            // Sem as ferramentas, `/resume` e o baixar de novo só avisam: o `/failed` de `deliver`
            // tiraria a música da vez.
            Ok(Some(_)) if track.is_none() && self.tools(cx).is_none() => {}
            Ok(Some(id)) => {
                let track = track
                    .filter(|track| track.id == id)
                    .unwrap_or_else(|| self.track_of(id));
                self.deliver(track, started, cx);
            }
            Ok(None) => {}
            Err(refusal) => self.tell(refusal.notice(), cx),
        }
    }

    /// Os dados de uma música que está no estado; só o id se não está.
    fn track_of(&self, id: String) -> Track {
        let playing = self
            .state
            .current
            .iter()
            .filter(|playing| playing.video_id == id)
            .map(|playing| (&playing.title, &playing.channel, playing.duration_ms));
        let queued = self
            .state
            .queue
            .iter()
            .filter(|queued| queued.video_id == id)
            .map(|queued| (&queued.title, &queued.channel, queued.duration_ms));
        let (title, channel, duration_ms) = playing
            .chain(queued)
            .next()
            .map(|(title, channel, ms)| (title.clone(), channel.clone(), ms))
            .unwrap_or_else(|| (id.clone(), String::new(), 0));
        Track {
            id,
            title,
            channel,
            duration_ms,
        }
    }

    /// O yt-dlp e o Deno, se já estão neste PC. Se não, pede de novo e avisa.
    fn tools(&mut self, cx: &mut Context<Self>) -> Option<Tools> {
        let found = tools::ready();
        if found.is_none() {
            tools::prepare();
            self.tell(
                "O Peep Music está se preparando neste PC. Tente de novo em instantes",
                cx,
            );
        }
        found
    }

    fn open_search(&mut self, query: String, cx: &mut Context<Self>) {
        let Some(tools) = self.tools(cx) else {
            return;
        };
        self.search = Some(Search {
            query: query.clone(),
            results: Results::Loading,
            selected: 0,
        });
        let server = self.server.clone();
        self._search = cx.spawn(async move |this, cx| {
            let results = match on_runtime(search::search(tools.ytdlp, query.clone())).await {
                Some(Ok(found)) => {
                    let ids = found
                        .iter()
                        .map(|track| track.id.as_str())
                        .collect::<Vec<_>>()
                        .join(",");
                    // Sem resposta do Peep Music, a lista sai na ordem do YouTube e sem o check.
                    let ranking = on_runtime(server.search(query.clone(), ids))
                        .await
                        .and_then(Result::ok)
                        .unwrap_or_default();
                    let found = rank(found, &ranking.ranked)
                        .into_iter()
                        .map(|track| {
                            let cached = ranking.cached.contains(&track.id);
                            (track, cached)
                        })
                        .collect();
                    Results::Ready(found)
                }
                Some(Err(Failure::Restricted(why))) => Results::Failed(why.into()),
                Some(Err(Failure::Offline)) => Results::Failed("Sem conexão com o YouTube".into()),
                _ => Results::Failed("A busca não deu certo".into()),
            };
            this.update(cx, |this, cx| {
                let Some(search) = this.search.as_mut().filter(|search| search.query == query)
                else {
                    return;
                };
                let mut ids = Vec::new();
                if let Results::Ready(found) = &results {
                    search.selected = found
                        .iter()
                        .position(|(track, _)| !track.too_long())
                        .unwrap_or(0);
                    ids = found.iter().map(|(track, _)| track.id.clone()).collect();
                }
                search.results = results;
                this.fetch_thumbs(ids, cx);
                cx.notify();
            })
            .ok();
        });
    }

    /// Seta para cima (`-1`) ou para baixo (`1`), pulando o que não dá para escolher.
    pub fn select(&mut self, step: isize, cx: &mut Context<Self>) {
        let Some(Search {
            results: Results::Ready(found),
            selected,
            ..
        }) = &mut self.search
        else {
            return;
        };
        let count = found.len() as isize;
        let mut at = *selected as isize;
        for _ in 0..count {
            at = (at + step).rem_euclid(count);
            if !found[at as usize].0.too_long() {
                *selected = at as usize;
                break;
            }
        }
        cx.notify();
    }

    /// Pede o resultado `index`, ou o destacado. Devolve se pediu.
    pub fn choose(&mut self, index: Option<usize>, cx: &mut Context<Self>) -> bool {
        let Some(search) = &self.search else {
            return false;
        };
        let Results::Ready(found) = &search.results else {
            return false;
        };
        let Some((track, _)) = found
            .get(index.unwrap_or(search.selected))
            .filter(|(track, _)| !track.too_long())
        else {
            return false;
        };
        let (track, query) = (track.clone(), search.query.clone());
        self.search = None;
        self.request(Some(track), Some(query), cx);
        cx.notify();
        true
    }

    pub fn close_search(&mut self, cx: &mut Context<Self>) {
        if self.search.take().is_some() {
            cx.notify();
        }
    }

    /// Link colado: pula a lista. Os dados do vídeo vêm do yt-dlp.
    fn open_link(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(tools) = self.tools(cx) else {
            return;
        };
        self.search = None;
        cx.spawn(async move |this, cx| {
            let found = on_runtime(search::info(tools, id)).await;
            this.update(cx, |this, cx| match found {
                Some(Ok(track)) if track.too_long() => {
                    this.tell("Música com mais de 15 minutos não entra", cx)
                }
                Some(Ok(track)) => this.request(Some(track), None, cx),
                Some(Err(Failure::Restricted(why))) => this.tell(why, cx),
                Some(Err(Failure::Offline)) => this.tell("Sem conexão com o YouTube", cx),
                _ => this.tell("Não deu para ler esse link", cx),
            })
            .ok();
        })
        .detach();
    }

    /// Pede a música (ou só `/play`). Se o serviço quiser o arquivo, já baixa e envia: a próxima
    /// da fila nunca espera.
    fn request(&mut self, track: Option<Track>, query: Option<String>, cx: &mut Context<Self>) {
        let server = self.server.clone();
        let started = Instant::now();
        cx.spawn(async move |this, cx| {
            let answer = on_runtime(server.play(track.clone(), query))
                .await
                .unwrap_or(Err(Refusal::Offline));
            this.update(cx, |this, cx| this.answered(answer, track, started, cx))
                .ok();
        })
        .detach();
    }

    fn deliver(&mut self, track: Track, started: Instant, cx: &mut Context<Self>) {
        let Some(tools) = tools::ready() else {
            tools::prepare();
            return self.give_up(track, "O Peep Music ainda está se preparando neste PC", cx);
        };
        let server = self.server.clone();
        let id = track.id.clone();
        let job = cx.spawn(async move |this, cx| {
            let sent = on_runtime(send(server, tools, track.id.clone(), started))
                .await
                .unwrap_or(Err("O envio parou no meio"));
            this.update(cx, |this, cx| {
                this.jobs.remove(&track.id);
                if let Err(reason) = sent {
                    this.give_up(track, reason, cx);
                }
            })
            .ok();
        });
        self.jobs.insert(id, job);
    }

    fn give_up(&mut self, track: Track, reason: &'static str, cx: &mut Context<Self>) {
        self.call(
            self.server
                .clone()
                .failed(track.id.clone(), reason.to_owned()),
            cx,
        );
        self.missed.retain(|missed| missed.track.id != track.id);
        self.missed.push(Missed {
            track,
            reason: reason.into(),
        });
        cx.notify();
    }

    fn retry(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.missed.len() {
            let missed = self.missed.remove(index);
            self.request(Some(missed.track), None, cx);
            cx.notify();
        }
    }

    fn dismiss(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.missed.len() {
            self.missed.remove(index);
            cx.notify();
        }
    }

    fn fetch_thumbs(&mut self, ids: Vec<String>, cx: &mut Context<Self>) {
        for id in ids {
            if self.thumbs.contains_key(&id) {
                continue;
            }
            self.thumbs.insert(id.clone(), Thumb::Loading);
            let renderer = cx.svg_renderer();
            let url = thumbnail(&id);
            cx.spawn(async move |this, cx| {
                let bytes = on_runtime(async move {
                    let response = HTTP.get(url).send().await.ok()?.error_for_status().ok()?;
                    Some(response.bytes().await.ok()?.to_vec())
                })
                .await
                .flatten();
                let image = match bytes {
                    Some(bytes) => {
                        cx.background_spawn(async move {
                            Image::from_bytes(ImageFormat::Jpeg, bytes)
                                .to_image_data(renderer)
                                .ok()
                        })
                        .await
                    }
                    None => None,
                };
                this.update(cx, |this, cx| {
                    this.thumbs
                        .insert(id, image.map_or(Thumb::Failed, Thumb::Ready));
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
    }

    /// Leva a linha do tempo até a música, menos durante o arrasto.
    fn sync_timeline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.seeking {
            return;
        }
        let value = self.current().map_or(0., |playing| {
            (self.position() as f32 / playing.duration_ms.max(1) as f32 * 1000.).round()
        });
        self.timeline.update(cx, |slider, cx| {
            if (slider.value().start() - value).abs() >= 1. {
                slider.set_value(value, window, cx);
            }
        });
    }

    fn toggle_collapsed(&mut self, cx: &mut Context<Self>) {
        self.collapsed = !self.collapsed;
        cx.emit(MusicEvent::Collapsed(self.collapsed));
        cx.notify();
    }

    fn cover(&self, id: &str, width: Pixels, height: Pixels) -> AnyElement {
        match self.thumbs.get(id) {
            Some(Thumb::Ready(image)) => img(image.clone())
                .w(width)
                .h(height)
                .flex_shrink_0()
                .rounded(theme::RADIUS)
                .object_fit(ObjectFit::Cover)
                .into_any_element(),
            _ => div()
                .w(width)
                .h(height)
                .flex_shrink_0()
                .rounded(theme::RADIUS)
                .bg(rgb(theme::HOVER))
                .into_any_element(),
        }
    }
}

/// Baixa e envia a música `id`, tentando de novo como [`next_step`] manda. Roda no tokio.
async fn send(
    server: Arc<Server>,
    tools: Tools,
    id: String,
    started: Instant,
) -> Result<(), &'static str> {
    let (mut updated, mut redownloaded, mut uploads) = (false, false, 0);
    loop {
        let failure = match attempt(&server, &tools, &id, started, &mut uploads).await {
            Ok(()) => {
                search::forget(&id);
                return Ok(());
            }
            Err(failure) => failure,
        };
        match next_step(&failure, started.elapsed(), updated, redownloaded, uploads) {
            Step::Retry if failure == Failure::Refused => {
                redownloaded = true;
                search::forget(&id);
            }
            Step::Retry => tokio::time::sleep(Duration::from_secs(2)).await,
            Step::Update => {
                updated = true;
                // Um `-U` travado também não passa dos 30 s.
                let left = PATIENCE.saturating_sub(started.elapsed());
                tokio::time::timeout(left, search::update(&tools.ytdlp))
                    .await
                    .ok();
            }
            Step::GiveUp(why) => {
                search::forget(&id);
                return Err(why);
            }
            // O envio já começou: o serviço cuida do prazo dele, sem `/failed` daqui.
            Step::Stop => {
                search::forget(&id);
                return Ok(());
            }
        }
    }
}

/// Uma tentativa: baixa (ou continua o download, ou acha o arquivo já baixado) e envia do início.
/// O serviço desiste 30 s depois do pedido se nada chegou: até o envio começar, um yt-dlp travado
/// não passa disso; depois, o envio só desiste parado.
async fn attempt(
    server: &Arc<Server>,
    tools: &Tools,
    id: &str,
    started: Instant,
    uploads: &mut u32,
) -> Result<(), Failure> {
    let file = if *uploads > 0 {
        // Toda tentativa depois do primeiro envio conta, mesmo a que não chega a enviar.
        *uploads += 1;
        search::download(tools, id).await?
    } else {
        let left = PATIENCE.saturating_sub(started.elapsed());
        tokio::time::timeout(left, search::download(tools, id))
            .await
            .map_err(|_| Failure::Offline)??
    };
    let bytes = std::fs::read(&file).map_err(|_| Failure::Broken)?;
    *uploads = (*uploads).max(1);
    match server.clone().upload(id.to_owned(), bytes).await {
        Ok(()) => Ok(()),
        Err(Refusal::Status(StatusCode::BAD_REQUEST)) => Err(Failure::Refused),
        // Envio caiu, ou muitos seguidos (429): manda de novo do início.
        Err(_) => Err(Failure::Offline),
    }
}

/// Um clique num resultado da busca, pelo índice.
pub type Choose = Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// Um clique que chama `act` no Peep Music.
fn on(
    music: &WeakEntity<Music>,
    act: impl Fn(&mut Music, &mut Context<Music>) + 'static,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let music = music.clone();
    move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
        music.update(cx, |music, cx| act(music, cx)).ok();
    }
}

fn play_button(id: &'static str, paused: bool, music: &WeakEntity<Music>) -> Button {
    Button::new(id)
        .ghost()
        .icon(Icon::new(if paused {
            IconName::Play
        } else {
            IconName::Pause
        }))
        .tooltip(if paused { "Continuar" } else { "Pausar" })
        .on_click(on(music, move |music, cx| {
            if paused {
                music.resume(cx)
            } else {
                music.control("pause", cx)
            }
        }))
}

fn skip_button(id: &'static str, music: &WeakEntity<Music>) -> Button {
    Button::new(id)
        .ghost()
        .icon(Icon::new(IconName::SkipForward))
        .tooltip("Pular")
        .on_click(on(music, |music, cx| music.control("skip", cx)))
}

/// O que a lateral mostra no lugar do nome do bot.
pub fn bot_label(music: Option<&Entity<Music>>, cx: &App) -> SharedString {
    music.map_or_else(|| MUSIC_NAME.into(), |music| music.read(cx).label())
}

/// O cartão fixo no topo do chat; recolhido, ou com o chat rolado para cima (`compact`), é uma
/// linha só. `None` sem música.
pub fn card(
    entity: &Entity<Music>,
    compact: bool,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyElement> {
    entity.update(cx, |music, cx| music.sync_timeline(window, cx));
    let music = entity.read(cx);
    let playing = music.current()?;
    let weak = entity.downgrade();
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let robot = || Icon::new(IconName::Bot).small().text_color(muted);
    let title = SharedString::from(playing.title.clone());
    let frame = v_flex()
        .flex_shrink_0()
        .mx_2()
        .mt_2()
        .p_2()
        .gap_2()
        .rounded(theme::RADIUS_PANEL)
        .border_1()
        .border_color(theme.primary)
        .bg(theme.background);
    let toggle = play_button("musica-pausar", playing.paused, &weak).small();
    let skip = skip_button("musica-pular", &weak).small();
    let fold = |collapsed: bool| {
        Button::new("musica-recolher")
            .ghost()
            .small()
            .icon(Icon::new(if collapsed {
                IconName::ChevronDown
            } else {
                IconName::ChevronUp
            }))
            .tooltip(if collapsed { "Abrir" } else { "Recolher" })
            .on_click(on(&weak, |music, cx| music.toggle_collapsed(cx)))
    };
    let position = if music.seeking {
        (music.timeline.read(cx).value().start() / 1000. * playing.duration_ms as f32) as u64
    } else {
        music.position()
    };
    if compact || music.collapsed {
        let done = (position as f32 / playing.duration_ms.max(1) as f32).clamp(0., 1.);
        return Some(
            frame
                .child(
                    h_flex()
                        .gap_2()
                        .child(music.cover(&playing.video_id, px(36.), px(20.)))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_1()
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(theme::TEXT_SECONDARY)
                                        .font_semibold()
                                        .child(title),
                                )
                                .child(
                                    div().h(px(3.)).rounded_full().bg(rgb(theme::HOVER)).child(
                                        div()
                                            .h_full()
                                            .w(relative(done))
                                            .rounded_full()
                                            .bg(theme.primary),
                                    ),
                                ),
                        )
                        .child(toggle)
                        .child(skip)
                        // Rolado para cima sem estar recolhido, a seta não mudaria nada na hora.
                        .when(music.collapsed, |row| row.child(fold(true))),
                )
                .into_any_element(),
        );
    }
    let waiting = music.state.queue.len();
    let fila = Button::new("musica-fila")
        .ghost()
        .small()
        .label(if waiting == 0 {
            "Fila vazia ›".to_string()
        } else {
            format!("{waiting} na fila ›")
        });
    let queue = Popover::new("musica-fila-lista")
        .anchor(Anchor::TopRight)
        .trigger(fila)
        .child(queue_list(music, playing, &weak, cx));
    Some(
        frame
            .child(
                h_flex()
                    .gap_2()
                    .text_size(theme::TEXT_SMALL)
                    .text_color(muted)
                    .child(robot())
                    .child(div().flex_1().child(MUSIC_NAME))
                    .when(music.state.reconnecting, |row| row.child("Reconectando"))
                    .child(fold(false)),
            )
            .child(
                h_flex()
                    .gap_3()
                    .child(music.cover(&playing.video_id, px(64.), px(36.)))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(theme::TEXT_STRONG)
                                    .font_bold()
                                    .child(title),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(theme::TEXT_SECONDARY)
                                    .text_color(muted)
                                    .child(SharedString::from(playing.channel.clone())),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(theme::TEXT_SMALL)
                                    .text_color(muted)
                                    .child(format!("pedida por {}", playing.requested_by)),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .font_family(theme::MONO_FONT)
                    .text_size(theme::TEXT_LABEL)
                    .text_color(muted)
                    .child(clock(position))
                    .child(div().flex_1().child(Slider::new(&music.timeline)))
                    .child(clock(playing.duration_ms)),
            )
            .child(
                h_flex()
                    .gap_1()
                    .child(toggle)
                    .child(skip)
                    .child(
                        Button::new("musica-parar")
                            .ghost()
                            .small()
                            .icon(Icon::new(IconName::Square))
                            .tooltip("Parar")
                            .on_click(on(&weak, |music, cx| music.control("stop", cx))),
                    )
                    .child(
                        Icon::new(IconName::Volume2)
                            .small()
                            .text_color(muted)
                            .ml_2(),
                    )
                    .child(
                        div()
                            .w(px(80.))
                            .child(Slider::new(&music.volume).disabled(music.silenced)),
                    )
                    .child(div().flex_1())
                    .child(queue),
            )
            .into_any_element(),
    )
}

/// A fila aberta pelo "N na fila": tirar músicas e baixar de novo.
fn queue_list(music: &Music, playing: &Playing, weak: &WeakEntity<Music>, cx: &App) -> Div {
    let muted = cx.theme().muted_foreground;
    let row = |title: &str, detail: String| {
        h_flex().gap_1().child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .truncate()
                        .text_size(theme::TEXT_SECONDARY)
                        .child(SharedString::from(title.to_owned())),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(theme::TEXT_LABEL)
                        .text_color(muted)
                        .child(detail),
                ),
        )
    };
    let redownload = |key: usize, id: &str| {
        let id = id.to_owned();
        Button::new(("baixar-de-novo", key))
            .ghost()
            .small()
            .icon(Icon::new(IconName::RotateCw))
            .tooltip("Baixar de novo")
            .on_click(on(weak, move |music, cx| music.redownload(id.clone(), cx)))
    };
    // A da vez é a chave 0; as da fila vêm depois.
    let now = row(
        &playing.title,
        format!("Tocando agora · pedida por {}", playing.requested_by),
    )
    .child(redownload(0, &playing.video_id));
    let queued = music.state.queue.iter().enumerate().map(|(index, item)| {
        let detail = match item.status {
            Status::Waiting => format!("Baixando no PC de {}", item.requested_by),
            Status::Failed => "Não deu para baixar".to_string(),
            Status::Ready => format!("{} · {}", item.channel, clock(item.duration_ms)),
        };
        row(&item.title, detail)
            .child(redownload(index + 1, &item.video_id))
            .child(
                Button::new(("tirar-da-fila", index))
                    .ghost()
                    .small()
                    .icon(Icon::new(IconName::Trash))
                    .tooltip("Tirar da fila")
                    .on_click(on(weak, move |music, cx| music.remove(index, cx))),
            )
    });
    v_flex()
        .w(px(280.))
        .gap_2()
        .child(
            div()
                .text_size(theme::TEXT_SECONDARY)
                .font_semibold()
                .child("Fila"),
        )
        .child(now)
        .children(queued)
        .when(music.state.queue.is_empty(), |list| {
            list.child(
                div()
                    .text_size(theme::TEXT_SMALL)
                    .text_color(muted)
                    .child("Nada na fila"),
            )
        })
}

/// Acima do campo do chat: a lista do `/play`, ou as minhas músicas que não chegaram e o aviso.
/// `choose` pede o resultado clicado (o chat limpa o campo).
pub fn popup(entity: &Entity<Music>, choose: Choose, cx: &App) -> Option<AnyElement> {
    let music = entity.read(cx);
    let weak = entity.downgrade();
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let frame = v_flex()
        .flex_shrink_0()
        .mx_2()
        .mb_1()
        .p_1()
        .gap_1()
        .rounded(theme::RADIUS_PANEL)
        .border_1()
        .border_color(theme.border)
        .bg(theme.background);
    let line = |text: SharedString| {
        div()
            .p_2()
            .text_size(theme::TEXT_SMALL)
            .text_color(muted)
            .child(text)
            .into_any_element()
    };
    if let Some(search) = &music.search {
        let rows = match &search.results {
            Results::Loading => vec![line("Buscando…".into())],
            Results::Failed(why) => vec![line(why.clone())],
            Results::Ready(found) if found.is_empty() => vec![line("Nada encontrado".into())],
            Results::Ready(found) => found
                .iter()
                .enumerate()
                .map(|(index, (track, cached))| {
                    let long = track.too_long();
                    let detail = if long {
                        "Mais de 15 minutos".to_string()
                    } else {
                        format!("{} · {}", track.channel, clock(track.duration_ms))
                    };
                    let choose = choose.clone();
                    h_flex()
                        .id(("resultado", index))
                        .p_1()
                        .gap_2()
                        .rounded(theme::RADIUS)
                        .when(index == search.selected && !long, |row| {
                            row.bg(rgb(theme::HOVER))
                        })
                        .when(long, |row| row.opacity(0.5))
                        .when(!long, |row| {
                            row.cursor_pointer()
                                .on_click(move |_, window, cx| choose(index, window, cx))
                        })
                        .child(music.cover(&track.id, px(56.), px(32.)))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(theme::TEXT_SECONDARY)
                                        .font_semibold()
                                        .child(SharedString::from(track.title.clone())),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(theme::TEXT_LABEL)
                                        .text_color(muted)
                                        .child(detail),
                                ),
                        )
                        .when(*cached, |row| {
                            row.child(
                                div()
                                    .id(("no-servidor", index))
                                    .child(
                                        Icon::new(IconName::CircleCheck).xsmall().text_color(muted),
                                    )
                                    .tooltip(|window, cx| {
                                        Tooltip::new("No servidor").build(window, cx)
                                    }),
                            )
                        })
                        .into_any_element()
                })
                .collect(),
        };
        return Some(frame.children(rows).into_any_element());
    }
    if music.missed.is_empty() && music.notice.is_none() {
        return None;
    }
    let missed = music.missed.iter().enumerate().map(|(index, missed)| {
        h_flex()
            .gap_1()
            .px_1()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(theme::TEXT_SMALL)
                    .text_color(muted)
                    .child(format!("{}: {}", missed.track.title, missed.reason)),
            )
            .child(
                Button::new(("tentar-musica", index))
                    .ghost()
                    .small()
                    .label("Tentar de novo")
                    .on_click(on(&weak, move |music, cx| music.retry(index, cx))),
            )
            .child(
                Button::new(("esquecer-musica", index))
                    .ghost()
                    .small()
                    .icon(Icon::new(IconName::X))
                    .tooltip("Fechar")
                    .on_click(on(&weak, move |music, cx| music.dismiss(index, cx))),
            )
    });
    Some(
        frame
            .when_some(music.notice.clone(), |frame, notice| {
                frame.child(
                    div()
                        .px_1()
                        .text_size(theme::TEXT_SMALL)
                        .text_color(rgb(theme::LIVE))
                        .child(notice),
                )
            })
            .children(missed)
            .into_any_element(),
    )
}

/// A pílula da barra do topo com o chat fechado: a música, o progresso, pausar e pular.
/// Clicar nela abre o chat (`open`).
pub fn pill(
    entity: &Entity<Music>,
    open: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> Option<AnyElement> {
    let music = entity.read(cx);
    let playing = music.current()?;
    let weak = entity.downgrade();
    let theme = cx.theme();
    let done = music.position() as f32 / playing.duration_ms.max(1) as f32;
    Some(
        h_flex()
            .w(px(240.))
            .flex_shrink_0()
            .h(theme::HEIGHT_MD)
            .pl_3()
            .pr_1()
            .gap_1()
            .rounded_full()
            .border_1()
            .border_color(theme.primary)
            .bg(theme.background)
            .child(
                h_flex()
                    .id("musica-abrir")
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .cursor_pointer()
                    .on_click(move |_, window, cx| open(window, cx))
                    .child(
                        Icon::new(IconName::Bot)
                            .xsmall()
                            .text_color(theme.muted_foreground),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(theme::SPACE_XS)
                            .child(
                                div()
                                    .truncate()
                                    .text_size(theme::TEXT_SMALL)
                                    .child(SharedString::from(playing.title.clone())),
                            )
                            .child(
                                div()
                                    .h(px(2.))
                                    .w_full()
                                    .rounded_full()
                                    .bg(theme.border)
                                    .child(
                                        div()
                                            .h_full()
                                            .w(relative(done.clamp(0., 1.)))
                                            .rounded_full()
                                            .bg(theme.primary),
                                    ),
                            ),
                    ),
            )
            .child(play_button("pilula-pausar", playing.paused, &weak).small())
            .child(skip_button("pilula-pular", &weak).small())
            .into_any_element(),
    )
}
