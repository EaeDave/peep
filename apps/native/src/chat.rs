//! O chat da sala: histórico, texto, imagem e vídeo, e quem está digitando. A room-api guarda as
//! mensagens enquanto a sala existe e espalha cada nova pela sala; quem monta o painel entrega
//! aqui os pacotes de dados que o LiveKit recebe.

mod model;
mod net;

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures::StreamExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::base::motion::Sequence;
use gpui_kit::component::attachment::{
    Attachment, AttachmentActions, AttachmentContent, AttachmentDescription, AttachmentMedia,
    AttachmentStatus, AttachmentTitle,
};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui_kit::component::skeleton::Skeleton;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _, Theme, h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, ClickEvent, ClipboardEntry, ClipboardItem, Context, Div,
    Entity, EventEmitter, Focusable as _, HighlightStyle, Hsla, Image, ImageFormat,
    InteractiveElement as _, InteractiveText, IntoElement, Keystroke, KeystrokeEvent,
    ListAlignment, ParentElement as _, PathPromptOptions, Pixels, Render, RenderImage,
    SharedString, StatefulInteractiveElement as _, StyleRefinement, Styled as _, StyledText,
    Subscription, Task, UnderlineStyle, Window, div, img, prelude::FluentBuilder as _, px,
    relative, rgb,
};

use self::model::{File, Log, Message, Packet};
use self::net::Source;
use crate::music::{self, Music};
use crate::theme;

pub const WIDTH: Pixels = px(320.);
/// A altura da caixa de texto com uma linha: os botões ao lado acompanham.
const COMPOSER: Pixels = theme::HEIGHT_LG;
/// A margem das linhas: a barra de rolagem ocupa 16 px da direita quando aparece.
const INSET: Pixels = theme::SPACE_LG;

/// Enquanto digita, o aviso sai de novo a cada 3 s; quem recebe o esquece em 6 s.
const TYPING_EVERY: Duration = Duration::from_secs(3);
const TYPING_TTL: Duration = Duration::from_secs(6);

/// Imagem maior que isto vira anexo: baixar e decodificar 100 MB travaria o painel.
const INLINE_MAX: u64 = 20 << 20;
/// A caixa em que uma imagem cabe: a largura do painel menos a borda e as margens, e a altura
/// do web.
const IMAGE_MAX: (f32, f32) = (287., 280.);
/// Só a mensagem recém-chegada entra com movimento; a que volta ao rolar a lista, não.
const ENTERING: Duration = Duration::from_secs(1);

/// Onde a sala vive e quem está nela nesta sessão.
#[derive(Clone)]
pub struct ChatServer {
    pub api_url: String,
    pub invite_secret: String,
    pub code: String,
    pub name: String,
    pub identity: String,
}

pub enum ChatEvent {
    /// Mandar `payload` para a sala pelo LiveKit, com entrega confiável: é o aviso de
    /// "digitando", pequeno e raro, e um "parou" perdido deixaria o nome na tela dos outros.
    Publish {
        payload: Vec<u8>,
        topic: Option<String>,
    },
}

#[derive(Clone, Copy, PartialEq)]
enum History {
    Loading,
    Ready,
    Failed(&'static str),
}

enum Thumb {
    Loading,
    Ready(Arc<RenderImage>),
    Failed,
}

#[derive(Clone)]
struct Upload {
    name: SharedString,
    mime: &'static str,
    source: Source,
    size: u64,
    sent: u64,
    /// O arquivo já está no servidor: tentar de novo só publica a mensagem.
    id: Option<String>,
}

enum Body {
    Text(SharedString),
    File(Upload),
}

/// Um envio que o servidor ainda não confirmou. Fica no fim da lista até virar mensagem.
struct Outgoing {
    key: u64,
    at: i64,
    body: Body,
    error: Option<&'static str>,
    /// Soltar cancela o envio.
    _task: Option<Task<()>>,
}

impl Outgoing {
    /// A sala entrega a mensagem a quem enviou também, às vezes antes da resposta do envio.
    fn became(&self, message: &Message) -> bool {
        self.error.is_none()
            && match (&self.body, &message.file) {
                (Body::Text(text), None) => *text == message.text,
                (Body::File(upload), Some(file)) => upload.id.as_ref() == Some(&file.id),
                _ => false,
            }
    }
}

struct Typist {
    identity: String,
    name: SharedString,
    _expiry: Task<()>,
}

pub struct Chat {
    server: Arc<ChatServer>,
    name: SharedString,
    log: Log,
    history: History,
    outgoing: Vec<Outgoing>,
    next_key: u64,
    /// Mensagens que chegaram com a lista rolada para cima.
    below: usize,
    typing: Vec<Typist>,
    /// Quando o último "digitando" saiu daqui.
    typing_sent: Option<Instant>,
    /// Por id de arquivo. shortcut: toda imagem vista fica decodificada até a sala fechar;
    /// limitar se uma sala cheia de fotos pesar na memória.
    images: HashMap<String, Thumb>,
    /// Um envio recusado antes de sair (tipo, tamanho); some na próxima tecla.
    notice: Option<SharedString>,
    has_text: bool,
    /// O comando sendo digitado (`/pa`), para as dicas; `None` fora de um comando.
    slash: Option<String>,
    /// O Peep Music da sala; `None` quando o servidor não tem música.
    music: Option<Entity<Music>>,
    _music: Option<Subscription>,
    scroller: Entity<MessageScrollerState>,
    composer: Entity<TextareaState>,
    _load: Task<()>,
    _subscriptions: [Subscription; 2],
    /// As setas, o Enter e o Esc da lista do `/play`, antes da caixa de texto.
    _keys: Subscription,
}

impl EventEmitter<ChatEvent> for Chat {}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as i64)
}

/// O formato de uma imagem que cabe mostrar dentro da conversa.
fn inline_format(file: &File) -> Option<ImageFormat> {
    if file.size > INLINE_MAX {
        return None;
    }
    // shortcut: GIF e WebP abrem fora do app; o GPUI guarda todo quadro sem limite e um arquivo
    // pequeno pediria gigabytes. Mostrar dentro decodificando com limite, se a galera sentir falta.
    Some(match file.mime.as_str() {
        "image/png" => ImageFormat::Png,
        "image/jpeg" => ImageFormat::Jpeg,
        _ => return None,
    })
}

/// O cabeçalho diz o tamanho antes de decodificar: imagem enorme vira anexo em vez de encher a
/// memória de todo mundo na sala.
fn fits_in_memory(format: ImageFormat, bytes: &[u8]) -> bool {
    const PIXELS_MAX: u64 = 16_000_000;
    let format = match format {
        ImageFormat::Png => image::ImageFormat::Png,
        _ => image::ImageFormat::Jpeg,
    };
    image::ImageReader::with_format(std::io::Cursor::new(bytes), format)
        .into_dimensions()
        .is_ok_and(|(width, height)| u64::from(width) * u64::from(height) <= PIXELS_MAX)
}

/// O tamanho na tela de uma imagem de `width` por `height`: encolhe para caber, nunca cresce.
fn fit(width: f32, height: f32) -> (f32, f32) {
    let scale = (IMAGE_MAX.0 / width).min(IMAGE_MAX.1 / height).min(1.);
    (width * scale, height * scale)
}

fn file_icon(mime: &str) -> Icon {
    Icon::new(if mime.starts_with("video/") {
        IconName::Film
    } else {
        IconName::Image
    })
}

/// `bot`: a linha é do Peep Music, que leva o robô antes do nome.
fn header(author: &SharedString, at: Option<i64>, bot: bool, theme: &Theme) -> Div {
    h_flex()
        .items_baseline()
        .gap_2()
        .mb(theme::SPACE_XS)
        .when(bot, |header| {
            header.child(
                Icon::new(IconName::Bot)
                    .xsmall()
                    .text_color(theme.muted_foreground),
            )
        })
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(theme::TEXT_SECONDARY)
                .font_bold()
                // O Peep Music na cor de ação, como na lateral; as pessoas na cor delas.
                .text_color(if bot {
                    theme.primary
                } else {
                    rgb(theme::person_color(author)).into()
                })
                .child(author.clone()),
        )
        .when_some(at, |header, at| {
            header.child(
                div()
                    .flex_shrink_0()
                    .font_family(theme::MONO_FONT)
                    .text_size(theme::TEXT_LABEL)
                    .text_color(theme.muted_foreground)
                    .child(model::clock(at)),
            )
        })
}

fn text_block(message: &Message, link: Hsla) -> Div {
    let links = model::links(&message.text);
    let style = HighlightStyle {
        color: Some(link),
        underline: Some(UnderlineStyle {
            thickness: px(1.),
            ..Default::default()
        }),
        ..Default::default()
    };
    let styled = StyledText::new(message.text.clone())
        .with_highlights(links.iter().map(|link| (link.clone(), style)));
    let content = message.text.clone();
    div().line_height(relative(1.45)).child(
        InteractiveText::new(("texto", message.id as u64), styled)
            .on_click(links.clone(), move |link, _, cx| {
                cx.open_url(&content[links[link].clone()])
            }),
    )
}

impl Chat {
    /// A chave das requisições trocou: o link da sala privada mudou, e o passe junto.
    pub fn set_secret(&mut self, secret: String) {
        self.server = Arc::new(ChatServer {
            invite_secret: secret,
            ..(*self.server).clone()
        });
    }

    pub fn new(server: ChatServer, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let scroller =
            cx.new(|cx| MessageScrollerState::new(0, cx).with_alignment(ListAlignment::Bottom));
        let composer = Self::composer(window, cx);
        let subscriptions = [
            cx.observe(&scroller, |this, scroller, cx| {
                if !scroller.read(cx).is_scrolled_up() {
                    this.below = 0;
                }
                cx.notify();
            }),
            cx.subscribe_in(&composer, window, Self::on_composer),
        ];
        let chat = cx.weak_entity();
        let keys = cx.intercept_keystrokes(move |event: &KeystrokeEvent, window, cx| {
            let taken = chat
                .update(cx, |chat, cx| chat.on_key(&event.keystroke, window, cx))
                .unwrap_or(false);
            if taken {
                cx.stop_propagation();
            }
        });
        let mut this = Self {
            name: SharedString::from(&server.name),
            server: Arc::new(server),
            log: Log::default(),
            history: History::Loading,
            outgoing: Vec::new(),
            next_key: 0,
            below: 0,
            typing: Vec::new(),
            typing_sent: None,
            images: HashMap::new(),
            notice: None,
            has_text: false,
            slash: None,
            music: None,
            _music: None,
            scroller,
            composer,
            _load: Task::ready(()),
            _subscriptions: subscriptions,
            _keys: keys,
        };
        // As texturas das imagens são do chat: sem isto ficariam na GPU depois da sala.
        cx.on_release(|this, cx| {
            for thumb in this.images.values() {
                if let Thumb::Ready(image) = thumb {
                    cx.drop_image(image.clone(), None);
                }
            }
        })
        .detach();
        this.load(cx);
        this
    }

    fn composer(window: &mut Window, cx: &mut Context<Self>) -> Entity<TextareaState> {
        cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 6)
                .submit_on_enter(true)
                .placeholder("Mensagem")
        })
    }

    /// Passa o chat para uma janela nova (a que volta da bandeja): só a caixa de texto é da
    /// janela; mensagens, envios em curso e não lidas continuam.
    pub fn attach(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.composer.read(cx).value();
        self.composer = Self::composer(window, cx);
        self.composer
            .update(cx, |composer, cx| composer.set_value(typed, window, cx));
        self._subscriptions[1] = cx.subscribe_in(&self.composer, window, Self::on_composer);
        cx.notify();
    }

    /// Busca o histórico. Roda ao abrir; vale chamar de novo quando a sala reconecta, porque o
    /// que o servidor espalhou com a conexão caída só está no histórico.
    pub fn load(&mut self, cx: &mut Context<Self>) {
        if self.history != History::Ready {
            self.history = History::Loading;
        }
        let server = self.server.clone();
        self._load = cx.spawn(async move |this, cx| {
            let answer = net::on_runtime(net::history(server)).await;
            this.update(cx, |this, cx| {
                match answer {
                    Ok(messages) => {
                        this.history = History::Ready;
                        for message in messages {
                            this.insert(message, false, cx);
                        }
                    }
                    // O histórico que já veio continua na tela.
                    Err(_) if this.history == History::Ready => {}
                    Err(error) => this.history = History::Failed(error),
                }
                cx.notify();
            })
            .ok();
        });
        cx.notify();
    }

    /// Recebe todo pacote de dados da sala; o que não é do chat é ignorado. `from` é quem mandou
    /// pelo LiveKit: mensagem de chat só vale vinda do servidor (`None`), e o aviso de digitando
    /// vale pela identidade real de quem mandou, não pela que vem escrita no pacote.
    pub fn on_data(&mut self, payload: &[u8], from: Option<&str>, cx: &mut Context<Self>) {
        match model::parse(payload) {
            Some(Packet::Message(_)) if from.is_some() => return,
            Some(Packet::Message(mut message)) => {
                if message.identity == self.server.identity {
                    if let Some(sent) = self.outgoing.iter().position(|o| o.became(&message)) {
                        self.remove_outgoing(sent, cx);
                    }
                } else {
                    message.arrived = Some(Instant::now());
                }
                self.insert(message, true, cx);
            }
            Some(Packet::Typing { on, name, identity }) => {
                let identity = from.map_or(identity, str::to_owned);
                if identity == self.server.identity {
                    return;
                }
                let name: SharedString = name.chars().take(40).collect::<String>().into();
                self.typing.retain(|typist| typist.identity != identity);
                if on {
                    let gone = identity.clone();
                    let expiry = cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(TYPING_TTL).await;
                        this.update(cx, |this, cx| {
                            this.typing.retain(|typist| typist.identity != gone);
                            cx.notify();
                        })
                        .ok();
                    });
                    self.typing.push(Typist {
                        identity,
                        name,
                        _expiry: expiry,
                    });
                }
            }
            None => return,
        }
        cx.notify();
    }

    /// Mensagens de outras pessoas que chegaram com o painel fechado.
    pub fn unread(&self) -> usize {
        self.log.unread
    }

    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        self.log.set_visible(visible);
        cx.notify();
    }

    fn insert(&mut self, message: Message, live: bool, cx: &mut Context<Self>) {
        let scrolled_up = self.scroller.read(cx).is_scrolled_up();
        // Quem mandou já não está digitando.
        self.typing
            .retain(|typist| typist.identity != message.identity);
        let Some(at) = self.log.insert(message, live, &self.server.identity) else {
            return;
        };
        if live && scrolled_up {
            self.below += 1;
        }
        self.scroller.update(cx, |scroller, cx| {
            scroller.splice(at..at, 1, cx);
        });
    }

    fn remove_outgoing(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.outgoing.remove(ix);
        let row = self.log.messages.len() + ix;
        self.scroller.update(cx, |scroller, cx| {
            scroller.splice(row..row + 1, 0, cx);
        });
    }

    fn enqueue(&mut self, body: Body, cx: &mut Context<Self>) {
        let key = self.next_key;
        self.next_key += 1;
        self.outgoing.push(Outgoing {
            key,
            at: now(),
            body,
            error: None,
            _task: None,
        });
        self.scroller.update(cx, |scroller, cx| {
            scroller.append(1, cx);
            scroller.scroll_to_end(cx);
        });
        self.dispatch(key, cx);
    }

    /// Envia (ou tenta de novo) o que está na fila com esta chave.
    fn dispatch(&mut self, key: u64, cx: &mut Context<Self>) {
        let Some(outgoing) = self.outgoing.iter_mut().find(|o| o.key == key) else {
            return;
        };
        outgoing.error = None;
        let (text, upload) = match &mut outgoing.body {
            Body::Text(text) => (text.to_string(), None),
            Body::File(upload) => {
                if upload.id.is_none() {
                    upload.sent = 0;
                }
                (String::new(), Some(upload.clone()))
            }
        };
        let server = self.server.clone();
        outgoing._task = Some(cx.spawn(async move |this, cx| {
            let sent = async {
                let file = match upload {
                    None => None,
                    Some(Upload { id: Some(id), .. }) => Some(id),
                    Some(upload) => {
                        let (progress, mut steps) = futures::channel::mpsc::unbounded();
                        let request = net::on_runtime(net::upload(
                            server.clone(),
                            upload.name.to_string(),
                            upload.mime,
                            upload.source,
                            upload.size,
                            progress,
                        ));
                        while let Some(sent) = steps.next().await {
                            this.update(cx, |this, cx| this.uploaded(key, sent, None, cx))
                                .ok();
                        }
                        let id = request.await?.id;
                        this.update(cx, |this, cx| {
                            this.uploaded(key, upload.size, Some(id.clone()), cx)
                        })
                        .ok();
                        Some(id)
                    }
                };
                net::on_runtime(net::post(server, text, file)).await
            }
            .await;
            this.update(cx, |this, cx| this.settled(key, sent, cx)).ok();
        }));
        cx.notify();
    }

    fn uploaded(&mut self, key: u64, sent: u64, id: Option<String>, cx: &mut Context<Self>) {
        if let Some(Outgoing {
            body: Body::File(upload),
            ..
        }) = self.outgoing.iter_mut().find(|o| o.key == key)
        {
            upload.sent = sent;
            upload.id = id;
            cx.notify();
        }
    }

    fn settled(&mut self, key: u64, sent: Result<Message, &'static str>, cx: &mut Context<Self>) {
        let Some(ix) = self.outgoing.iter().position(|o| o.key == key) else {
            return;
        };
        match sent {
            Ok(message) => {
                self.remove_outgoing(ix, cx);
                self.insert(message, false, cx);
            }
            Err(error) => {
                self.outgoing[ix].error = Some(error);
                let row = self.log.messages.len() + ix;
                self.scroller.update(cx, |scroller, cx| {
                    scroller.remeasure_items(row..row + 1, cx);
                });
            }
        }
        cx.notify();
    }

    fn discard(&mut self, key: u64, cx: &mut Context<Self>) {
        if let Some(ix) = self.outgoing.iter().position(|o| o.key == key) {
            self.remove_outgoing(ix, cx);
            cx.notify();
        }
    }

    fn refuse(&mut self, notice: String, cx: &mut Context<Self>) {
        self.notice = Some(notice.into());
        cx.notify();
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.composer.read(cx).value().trim().to_string();
        if text.is_empty() {
            return;
        }
        if let (Some(music), Some(command)) = (self.music.clone(), music::command(&text)) {
            // A busca fica com o texto no campo enquanto a lista está aberta.
            let searching = matches!(&command, music::Command::Play(Some(query)) if music::video_id(query).is_none());
            if !searching {
                self.clear(window, cx);
            }
            music.update(cx, |music, cx| music.command(command, cx));
            return;
        }
        if text.chars().count() > model::MAX_TEXT {
            return self.refuse("Mensagem passa de 2000 caracteres".into(), cx);
        }
        self.clear(window, cx);
        self.enqueue(Body::Text(text.into()), cx);
    }

    fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // `set_value` não avisa a mudança: o botão de enviar e as dicas são apagados aqui.
        self.composer
            .update(cx, |composer, cx| composer.set_value("", window, cx));
        self.has_text = false;
        self.slash = None;
        self.stopped_typing(cx);
        cx.notify();
    }

    /// O Peep Music da sala, ou `None` quando o servidor não tem música.
    pub fn set_music(&mut self, music: Option<Entity<Music>>, cx: &mut Context<Self>) {
        self._music = music
            .as_ref()
            .map(|music| cx.observe(music, |_, _, cx| cx.notify()));
        self.music = music;
        cx.notify();
    }

    /// Uma tecla, antes da caixa de texto: com a lista do `/play` aberta e o campo com foco, as
    /// setas escolhem, o Enter pede e o Esc fecha. Devolve se a tecla foi usada.
    fn on_key(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(music) = self.music.clone() else {
            return false;
        };
        if keystroke.modifiers.modified()
            || !music.read(cx).searching()
            || !self.composer.read(cx).focus_handle(cx).is_focused(window)
        {
            return false;
        }
        match keystroke.key.as_str() {
            "up" => music.update(cx, |music, cx| music.select(-1, cx)),
            "down" => music.update(cx, |music, cx| music.select(1, cx)),
            "enter" => {
                if music.update(cx, |music, cx| music.choose(None, cx)) {
                    self.clear(window, cx);
                } else if music.read(cx).search_failed() {
                    // Busca que falhou: o Enter vai para o campo e busca de novo.
                    music.update(cx, |music, cx| music.close_search(cx));
                    return false;
                }
            }
            "escape" => music.update(cx, |music, cx| music.close_search(cx)),
            _ => return false,
        }
        true
    }

    /// Clicou num resultado do `/play`.
    fn choose(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(music) = self.music.clone()
            && music.update(cx, |music, cx| music.choose(Some(index), cx))
        {
            self.clear(window, cx);
        }
    }

    /// Clicou numa dica de comando: ela vai para o campo.
    fn hint(&mut self, command: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = if command == "/play" {
            "/play ".to_string()
        } else {
            command.to_string()
        };
        self.composer.update(cx, |composer, cx| {
            composer.set_value(text, window, cx);
            composer.focus(window, cx);
        });
        self.has_text = true;
        self.slash = None;
        cx.notify();
    }

    fn send_file(&mut self, name: String, source: Source, size: u64, cx: &mut Context<Self>) {
        let Some(mime) = model::mime_for(&name) else {
            return self.refuse(format!("{name}: só imagem ou vídeo"), cx);
        };
        if size > model::MAX_FILE {
            return self.refuse(format!("{name}: maior que 100 MB"), cx);
        }
        self.enqueue(
            Body::File(Upload {
                name: name.into(),
                mime,
                source,
                size,
                sent: 0,
                id: None,
            }),
            cx,
        );
    }

    fn send_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let name = path
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
        match std::fs::metadata(&path) {
            Ok(file) if file.is_file() => self.send_file(name, Source::Path(path), file.len(), cx),
            _ => self.refuse(format!("{name}: não abriu"), cx),
        }
    }

    fn pick_files(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let picked = picked.await;
            this.update(cx, |this, cx| match picked {
                Ok(Ok(Some(paths))) => {
                    for path in paths {
                        this.send_path(path, cx);
                    }
                }
                Ok(Err(error)) => {
                    log::warn!("chat: seletor de arquivos: {error:#}");
                    this.refuse("O seletor de arquivos não abriu".into(), cx);
                }
                _ => {}
            })
            .ok();
        })
        .detach();
    }

    /// Imagem ou arquivo copiado vira envio; texto segue para a caixa.
    fn paste(&mut self, item: &ClipboardItem, cx: &mut Context<Self>) -> bool {
        let mut taken = false;
        for entry in item.entries() {
            match entry {
                ClipboardEntry::Image(image) => {
                    let extension = match image.format {
                        ImageFormat::Png => "png",
                        ImageFormat::Jpeg => "jpg",
                        ImageFormat::Gif => "gif",
                        ImageFormat::Webp => "webp",
                        _ => continue,
                    };
                    let bytes: Arc<[u8]> = image.bytes.as_slice().into();
                    let size = bytes.len() as u64;
                    self.send_file(
                        format!("colado.{extension}"),
                        Source::Bytes(bytes),
                        size,
                        cx,
                    );
                    taken = true;
                }
                ClipboardEntry::ExternalPaths(paths) => {
                    for path in paths.paths() {
                        self.send_path(path.clone(), cx);
                    }
                    taken = true;
                }
                ClipboardEntry::String(_) => {}
            }
        }
        taken
    }

    fn on_composer(
        &mut self,
        composer: &Entity<TextareaState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::PressEnter { shift: false, .. } => self.submit(window, cx),
            InputEvent::Change => {
                let typed = composer.read(cx).value();
                let slash = (self.music.is_some()
                    && typed.starts_with('/')
                    && !typed.contains(char::is_whitespace))
                .then(|| typed.to_lowercase());
                if slash != self.slash {
                    self.slash = slash;
                    cx.notify();
                }
                if let Some(music) = self.music.clone() {
                    // Mudou a busca: a lista é de outra.
                    if !music.read(cx).searching_for(&typed) {
                        music.update(cx, |music, cx| music.close_search(cx));
                    }
                    if music.read(cx).has_notice() {
                        music.update(cx, |music, cx| music.clear_notice(cx));
                    }
                }
                let has_text = !typed.trim().is_empty();
                if has_text {
                    if self
                        .typing_sent
                        .is_none_or(|sent| sent.elapsed() > TYPING_EVERY)
                    {
                        self.publish_typing(true, cx);
                    }
                } else {
                    self.stopped_typing(cx);
                }
                // Só redesenha quando o botão de enviar muda: digitar não refaz a lista.
                if has_text != self.has_text || self.notice.is_some() {
                    self.has_text = has_text;
                    self.notice = None;
                    cx.notify();
                }
            }
            InputEvent::Blur => self.stopped_typing(cx),
            _ => {}
        }
    }

    fn publish_typing(&mut self, on: bool, cx: &mut Context<Self>) {
        self.typing_sent = on.then(Instant::now);
        cx.emit(ChatEvent::Publish {
            payload: model::typing_payload(on, &self.server.name, &self.server.identity),
            topic: Some(model::TYPING_TOPIC.into()),
        });
    }

    fn stopped_typing(&mut self, cx: &mut Context<Self>) {
        if self.typing_sent.is_some() {
            self.publish_typing(false, cx);
        }
    }

    fn fetch_image(&mut self, id: String, format: ImageFormat, cx: &mut Context<Self>) {
        self.images.insert(id.clone(), Thumb::Loading);
        let server = self.server.clone();
        let renderer = cx.svg_renderer();
        cx.spawn(async move |this, cx| {
            let image = match net::on_runtime(net::image(server, id.clone())).await {
                Ok(bytes) => {
                    cx.background_spawn(async move {
                        if !fits_in_memory(format, &bytes) {
                            return None;
                        }
                        Image::from_bytes(format, bytes)
                            .to_image_data(renderer)
                            .ok()
                    })
                    .await
                }
                Err(_) => None,
            };
            this.update(cx, |this, cx| {
                let row = this
                    .log
                    .messages
                    .iter()
                    .position(|m| m.file.as_ref().is_some_and(|file| file.id == id));
                this.images
                    .insert(id, image.map_or(Thumb::Failed, Thumb::Ready));
                if let Some(row) = row {
                    this.scroller.update(cx, |scroller, cx| {
                        scroller.remeasure_items(row..row + 1, cx);
                    });
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Quem mandou a linha `ix` e quando: as confirmadas primeiro, depois a fila de envio.
    fn sender(&self, ix: usize) -> Option<(&str, i64)> {
        match self.log.messages.get(ix) {
            Some(message) => Some((&message.identity, message.at)),
            None => self
                .outgoing
                .get(ix - self.log.messages.len())
                .map(|outgoing| (self.server.identity.as_str(), outgoing.at)),
        }
    }

    fn row(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let wanted = self.log.messages.get(ix).and_then(|message| {
            let file = message.file.as_ref()?;
            let format = inline_format(file)?;
            (!self.images.contains_key(&file.id)).then(|| (file.id.clone(), format))
        });
        if let Some((id, format)) = wanted {
            self.fetch_image(id, format, cx);
        }
        let grouped = ix
            .checked_sub(1)
            .and_then(|previous| Some(model::grouped(self.sender(previous)?, self.sender(ix)?)))
            .unwrap_or(false);
        let entering = self
            .log
            .messages
            .get(ix)
            .filter(|message| message.arrived.is_some_and(|at| at.elapsed() < ENTERING));
        let enter = entering.map_or(1., |message| {
            *Sequence::new((("mensagem", message.id as u64), "entrada"), 0.)
                .with_step(1., theme::motion(theme::MOTION))
                .sample(window, cx)
                .value()
        });
        let theme = cx.theme();
        let block = v_flex().w_full().px(INSET).pt(if grouped {
            theme::SPACE_XS
        } else {
            theme::SPACE_MD
        });
        let Some(message) = self.log.messages.get(ix) else {
            return match self.outgoing.get(ix - self.log.messages.len()) {
                Some(outgoing) => self.outgoing_row(block, grouped, outgoing, cx),
                None => block.into_any_element(),
            };
        };
        block
            .relative()
            .top(px(6.) * (1. - enter))
            .opacity(enter)
            .when(!grouped, |block| {
                block.child(header(
                    &message.author,
                    Some(message.at),
                    message.identity == music::BOT,
                    theme,
                ))
            })
            .when(!message.text.is_empty(), |block| {
                block.child(text_block(message, theme.primary))
            })
            .when_some(message.file.as_ref(), |block, file| {
                block.child(self.file(message.id as u64, file, cx))
            })
            .into_any_element()
    }

    fn file(&self, id: u64, file: &File, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let url = net::file_url(&self.server.api_url, &file.id);
        let open = move |_: &ClickEvent, _: &mut Window, cx: &mut App| cx.open_url(&url);
        let size = model::size_label(file.size);
        match self.images.get(&file.id) {
            Some(Thumb::Ready(image)) => v_flex()
                .mt_1()
                .gap(theme::SPACE_XS)
                .child({
                    let pixels = image.size(0);
                    let (width, height) = fit(pixels.width.0 as f32, pixels.height.0 as f32);
                    img(image.clone())
                        .id(("imagem", id))
                        .w(px(width))
                        .h(px(height))
                        .rounded(theme::RADIUS_PANEL)
                        .cursor_pointer()
                        .on_click(open)
                })
                .child(
                    div()
                        .max_w_full()
                        .truncate()
                        .text_size(theme::TEXT_LABEL)
                        .text_color(theme.muted_foreground)
                        .child(format!("{} · {size}", file.name)),
                )
                .into_any_element(),
            Some(Thumb::Loading) => Skeleton::new()
                .mt_1()
                .w_full()
                .h(px(120.))
                .rounded(theme::RADIUS_PANEL)
                .into_any_element(),
            // Vídeo, imagem grande demais ou que não baixou: abre fora do app.
            _ => div()
                .mt_1()
                .child(
                    Attachment::new()
                        .id(("anexo", id))
                        .w_full()
                        .on_click(open)
                        .media(AttachmentMedia::new().child(file_icon(&file.mime)))
                        .content(
                            AttachmentContent::new()
                                .title(AttachmentTitle::new(file.name.clone()))
                                .description(AttachmentDescription::new(size)),
                        ),
                )
                .into_any_element(),
        }
    }

    fn outgoing_row(
        &self,
        block: Div,
        grouped: bool,
        outgoing: &Outgoing,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let key = outgoing.key;
        let content = match &outgoing.body {
            Body::Text(text) => div()
                .line_height(relative(1.45))
                .text_color(theme.muted_foreground)
                .child(text.clone())
                .into_any_element(),
            Body::File(upload) => Attachment::new()
                .id(("envio", key))
                .w_full()
                .status(if outgoing.error.is_some() {
                    AttachmentStatus::Failed
                } else {
                    AttachmentStatus::Uploading
                })
                .progress(upload.sent as f32 / upload.size.max(1) as f32 * 100.)
                .media(AttachmentMedia::new().child(file_icon(upload.mime)))
                .content(
                    AttachmentContent::new()
                        .title(AttachmentTitle::new(upload.name.clone()))
                        .description(AttachmentDescription::new(model::size_label(upload.size))),
                )
                .when(outgoing.error.is_none(), |attachment| {
                    attachment.actions(
                        AttachmentActions::new().child(
                            Button::new(("cancelar", key))
                                .ghost()
                                .small()
                                .icon(Icon::new(IconName::X))
                                .tooltip("Cancelar")
                                .on_click(cx.listener(move |this, _, _, cx| this.discard(key, cx))),
                        ),
                    )
                })
                .into_any_element(),
        };
        block
            .when(!grouped, |block| {
                block.child(header(&self.name, None, false, theme))
            })
            .child(content)
            .when_some(outgoing.error, |block, error| {
                block
                    .child(
                        div()
                            .mt_1()
                            .text_size(theme::TEXT_SMALL)
                            .text_color(rgb(theme::LIVE))
                            .child(error),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new(("tentar", key))
                                    .ghost()
                                    .small()
                                    .label("Tentar de novo")
                                    .on_click(
                                        cx.listener(move |this, _, _, cx| this.dispatch(key, cx)),
                                    ),
                            )
                            .child(
                                Button::new(("descartar", key))
                                    .ghost()
                                    .small()
                                    .label("Descartar")
                                    .on_click(
                                        cx.listener(move |this, _, _, cx| this.discard(key, cx)),
                                    ),
                            ),
                    )
            })
            .into_any_element()
    }

    /// As dicas dos comandos do Peep Music enquanto um é digitado.
    fn hints(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let typed = self.slash.as_deref()?;
        let theme = cx.theme();
        let rows: Vec<_> = music::COMMANDS
            .iter()
            .filter(|(command, _)| command.starts_with(typed))
            .map(|&(command, hint)| {
                h_flex()
                    .id(command)
                    .px_2()
                    .py_1()
                    .gap_2()
                    .rounded(theme::RADIUS)
                    .cursor_pointer()
                    .hover(|row| row.bg(rgb(theme::HOVER)))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.hint(command, window, cx)),
                    )
                    .child(
                        div()
                            .text_size(theme::TEXT_SECONDARY)
                            .font_semibold()
                            .child(command),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::TEXT_SMALL)
                            .text_color(theme.muted_foreground)
                            .child(hint),
                    )
            })
            .collect();
        (!rows.is_empty()).then(|| {
            v_flex()
                .flex_shrink_0()
                .mx_2()
                .mb_1()
                .p_1()
                .rounded(theme::RADIUS_PANEL)
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .children(rows)
                .into_any_element()
        })
    }

    fn body(&self, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let centered = || v_flex().size_full().items_center().justify_center().gap_3();
        if self.log.messages.len() + self.outgoing.len() > 0 {
            let below = self.below;
            return MessageScroller::new(
                "mensagens",
                self.scroller.clone(),
                cx.processor(|this: &mut Self, ix, window, cx| this.row(ix, window, cx)),
            )
            // O espaçamento é o do agrupamento, linha a linha.
            .with_row_style(StyleRefinement::default().px_0().pb_0())
            .with_jump_button_label("Ir para o fim")
            .with_jump_button_renderer(move |button| match below {
                0 => button,
                1 => button.label("1 nova"),
                _ => button.label(format!("{below} novas")),
            })
            .into_any_element();
        }
        match self.history {
            History::Loading => v_flex()
                .size_full()
                .justify_end()
                .gap_3()
                .p(INSET)
                .children(
                    (0..3).map(|row| Skeleton::new().h(px(14.)).w(px(96. + 56. * row as f32))),
                )
                .into_any_element(),
            History::Failed(error) => centered()
                .child(
                    div()
                        .text_size(theme::TEXT_SECONDARY)
                        .text_color(muted)
                        .child(error),
                )
                .child(
                    Button::new("recarregar")
                        .outline()
                        .small()
                        .label("Tentar de novo")
                        .on_click(cx.listener(|this, _, _, cx| this.load(cx))),
                )
                .into_any_element(),
            History::Ready => centered()
                .child(
                    div()
                        .text_size(theme::TEXT_SECONDARY)
                        .text_color(muted)
                        .child("Nenhuma mensagem ainda"),
                )
                .into_any_element(),
        }
    }
}

impl Render for Chat {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = self.body(cx);
        // Rolado para cima, o cartão do Peep Music vira uma linha e continua no topo.
        let compact = self.scroller.read(cx).is_scrolled_up();
        let card = self
            .music
            .as_ref()
            .and_then(|music| music::card(music, compact, window, cx));
        let popup = self.music.as_ref().and_then(|music| {
            let chat = cx.weak_entity();
            let choose: music::Choose =
                Rc::new(move |index: usize, window: &mut Window, cx: &mut App| {
                    chat.update(cx, |chat, cx| chat.choose(index, window, cx))
                        .ok();
                });
            music::popup(music, choose, cx)
        });
        let hints = self.hints(cx);
        let theme = cx.theme();
        let status = match &self.notice {
            Some(notice) => div().text_color(rgb(theme::LIVE)).child(notice.clone()),
            None => {
                let names: Vec<_> = self.typing.iter().map(|t| t.name.as_ref()).collect();
                div()
                    .text_color(theme.muted_foreground)
                    .child(model::typing_label(&names))
            }
        };
        let chat = cx.weak_entity();
        v_flex()
            .w(WIDTH)
            .h_full()
            .flex_shrink_0()
            .bg(theme.sidebar)
            .text_color(theme.sidebar_foreground)
            .border_l_1()
            .border_color(theme.sidebar_border)
            .child(
                h_flex()
                    .h(theme::BAR)
                    .flex_shrink_0()
                    .px_4()
                    .border_b_1()
                    .border_color(theme.sidebar_border)
                    .text_size(theme::TEXT_TITLE)
                    .font_bold()
                    .child("Chat"),
            )
            .children(card)
            .child(div().flex_1().min_h_0().child(body))
            .children(hints)
            .children(popup)
            .child(
                h_flex()
                    .items_end()
                    .gap_1()
                    .p_2()
                    .border_t_1()
                    .border_color(theme.sidebar_border)
                    .child(
                        Button::new("anexar")
                            .ghost()
                            .size(COMPOSER)
                            .icon(Icon::new(IconName::Paperclip))
                            .tooltip("Imagem ou vídeo")
                            .on_click(cx.listener(|this, _, _, cx| this.pick_files(cx))),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Textarea::new(&self.composer)
                                .aria_label("Mensagem")
                                .on_paste(move |item, _, cx| {
                                    chat.update(cx, |this, cx| this.paste(item, cx))
                                        .unwrap_or(false)
                                }),
                        ),
                    )
                    .child(
                        Button::new("enviar")
                            .primary()
                            .size(COMPOSER)
                            .icon(Icon::new(IconName::SendHorizontal))
                            .tooltip("Enviar")
                            .disabled(!self.has_text)
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
            .child(
                status
                    .h(theme::HEIGHT_SM)
                    .flex_shrink_0()
                    .px(INSET)
                    .truncate()
                    .text_size(theme::TEXT_LABEL),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_shrink_to_the_panel_and_never_grow() {
        assert_eq!(fit(2870., 1435.), (287., 143.5));
        assert_eq!(fit(400., 2800.), (40., 280.));
        assert_eq!(fit(64., 48.), (64., 48.));
    }

    /// Um PNG cujo cabeçalho diz `width` por `height`, sem os pixels: o decodificador lê até o
    /// começo dos dados, e isso basta para saber o tamanho.
    fn png_header(width: u32, height: u32) -> Vec<u8> {
        let mut ihdr = b"IHDR".to_vec();
        ihdr.extend(width.to_be_bytes());
        ihdr.extend(height.to_be_bytes());
        ihdr.extend([8, 6, 0, 0, 0]);
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        for chunk in [ihdr, b"IDAT".to_vec()] {
            png.extend((chunk.len() as u32 - 4).to_be_bytes());
            png.extend(&chunk);
            png.extend(crc32(&chunk).to_be_bytes());
        }
        png
    }

    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = !0u32;
        for byte in bytes {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    #[test]
    fn huge_images_from_the_room_are_not_decoded() {
        assert!(fits_in_memory(ImageFormat::Png, &png_header(1920, 1080)));
        assert!(!fits_in_memory(ImageFormat::Png, &png_header(65535, 65535)));
        assert!(!fits_in_memory(ImageFormat::Png, b"lixo"));
    }
}
