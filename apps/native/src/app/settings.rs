//! Configurações: página por cima da janela, com voz e vídeo, notificações, servidores e atalhos.

use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::select::{Select, SelectEvent, SelectItem, SelectState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IndexPath, Selectable as _, Sizable as _,
    StyledExt as _, h_flex, v_flex,
};
use gpui_kit::{
    AppContext as _, Context, Div, Entity, FocusHandle, InteractiveElement as _, ObjectFit,
    ParentElement as _, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _,
    StyledImage as _, Subscription, Task, Window, div, img, prelude::FluentBuilder as _, px,
    relative, rgb,
};

use super::video::Frames;
use super::{CloseSettings, Peep, SETTINGS_CONTEXT};
use crate::api;
use crate::config::{Noise, normalize_url, sends_key_in_clear};
use crate::platform::{self, autostart};
use crate::profile::{ProfileEvent, ProfileForm};
use crate::room::{self, CameraPreview, Feed, MicTest};
use crate::theme;
use crate::update::{self, UpdateState};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Section {
    Profile,
    Voice,
    Notifications,
    Servers,
    Shortcuts,
    Updates,
}

impl Section {
    const ALL: [Self; 6] = [
        Self::Profile,
        Self::Voice,
        Self::Notifications,
        Self::Servers,
        Self::Shortcuts,
        Self::Updates,
    ];

    fn title(self) -> &'static str {
        match self {
            Self::Profile => "Perfil",
            Self::Voice => "Voz e vídeo",
            Self::Notifications => "Notificações",
            Self::Servers => "Servidores",
            Self::Shortcuts => "Atalhos",
            Self::Updates => "Atualizações",
        }
    }
}

/// Um microfone ou saída de som no seletor. `None` é o padrão do sistema.
#[derive(Clone)]
pub struct Device {
    id: Option<String>,
    name: SharedString,
}

impl SelectItem for Device {
    type Value = Option<String>;

    fn title(&self) -> SharedString {
        self.name.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.id
    }
}

type Devices = SelectState<Vec<Device>>;

/// Os dispositivos de um lado, com o padrão do sistema primeiro, e qual está escolhido. Um
/// dispositivo salvo que sumiu mostra o padrão, que é o que o motor abre no lugar dele.
fn devices(input: bool, saved: &Option<String>) -> (Vec<Device>, IndexPath) {
    let default = Device {
        id: None,
        name: "Padrão do sistema".into(),
    };
    let found = room::devices(input).into_iter().map(|choice| Device {
        id: Some(choice.id),
        name: choice.name.into(),
    });
    let list: Vec<_> = std::iter::once(default).chain(found).collect();
    let row = list
        .iter()
        .position(|device| &device.id == saved)
        .unwrap_or(0);
    (list, IndexPath::new(row))
}

/// As câmeras do sistema e qual está escolhida: a salva, ou a primeira se ela sumiu. Sem câmera
/// nenhuma, a lista fica vazia.
fn cameras(saved: &Option<String>) -> (Vec<Device>, Option<IndexPath>) {
    let list: Vec<_> = room::cameras()
        .into_iter()
        .map(|choice| Device {
            id: Some(choice.id),
            name: choice.name.into(),
        })
        .collect();
    let row = list
        .iter()
        .position(|camera| &camera.id == saved)
        .unwrap_or(0);
    let row = (!list.is_empty()).then(|| IndexPath::new(row));
    (list, row)
}

/// A câmera aberta só para a prévia, e os quadros dela a caminho da tela.
struct Preview {
    id: String,
    camera: Rc<CameraPreview>,
    frames: Frames,
    _feed: Task<()>,
}

/// Os atalhos que o app tem de verdade (`main.rs` e o campo do chat).
const SHORTCUTS: [(&str, &str); 10] = [
    ("Ctrl B", "Recolher ou abrir a lateral"),
    ("Ctrl M", "Silenciar ou abrir o microfone"),
    ("Ctrl Q", "Fechar o Peep"),
    ("F", "Tela cheia na sala"),
    ("C", "Câmeras na tela cheia"),
    ("Ctrl Shift S", "Compartilhar a tela"),
    ("Ctrl Shift C", "Ligar ou desligar a câmera"),
    ("Enter", "Enviar a mensagem do chat"),
    ("Shift Enter", "Nova linha no chat"),
    ("Esc", "Fechar as configurações"),
];

/// As Configurações abertas. Os campos são da janela em que nasceram.
pub struct Settings {
    pub section: Section,
    pub focus: FocusHandle,
    mic: Entity<Devices>,
    output: Entity<Devices>,
    camera: Entity<Devices>,
    /// A câmera escolhida aberta para a prévia: com Voz e vídeo na tela e a câmera desligada na
    /// sala (ligada, a prévia é o meu próprio vídeo).
    preview: Option<Preview>,
    /// A câmera da sala foi pedida agora há pouco e o `Snapshot` ainda não mostra: a prévia não
    /// reabre até lá, para não disputar o dispositivo com ela.
    held: Option<Instant>,
    /// A câmera da sala estava ligada no último passo.
    room_camera: bool,
    profile: Entity<ProfileForm>,
    address: Entity<InputState>,
    key: Entity<InputState>,
    error: Option<&'static str>,
    adding: Option<Task<()>>,
    /// O microfone aberto só para o teste: fora da sala, com Voz e vídeo na tela.
    test: Option<Result<MicTest, String>>,
    /// Redesenha o teste do microfone e abre ou fecha a captura dele.
    _tick: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl Peep {
    pub(super) fn open_settings(
        &mut self,
        section: Section,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(settings) = &mut self.settings {
            settings.section = section;
            return cx.notify();
        }
        let select =
            |input: bool, saved: &Option<String>, window: &mut Window, cx: &mut Context<Self>| {
                let (list, row) = devices(input, saved);
                cx.new(|cx| SelectState::new(list, Some(row), window, cx))
            };
        let mic = select(true, &self.config.mic, window, cx);
        let output = select(false, &self.config.output, window, cx);
        let (list, row) = cameras(&self.config.camera);
        let camera = cx.new(|cx| SelectState::new(list, row, window, cx));
        let (name, emoji) = (&self.config.name, &self.config.emoji);
        let profile = cx.new(|cx| ProfileForm::new(name, emoji, window, cx));
        let address = cx.new(|cx| InputState::new(window, cx).placeholder("peep.exemplo.com"));
        let key = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder("Chave de acesso")
        });
        let on_enter = |this: &mut Self,
                        _: &Entity<InputState>,
                        event: &InputEvent,
                        window: &mut Window,
                        cx: &mut Context<Self>| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.add_server(window, cx);
            }
        };
        let subscriptions = vec![
            cx.subscribe(&mic, |this, _, event: &SelectEvent<Vec<Device>>, cx| {
                let SelectEvent::Confirm(Some(id)) = event else {
                    return;
                };
                this.config.mic = id.clone();
                if let Some(session) = this.session() {
                    session.set_mic(id.clone());
                }
                // O teste reabre com o microfone novo.
                if let Some(settings) = &mut this.settings {
                    settings.test = None;
                }
                this.save_soon(cx);
            }),
            cx.subscribe(&output, |this, _, event: &SelectEvent<Vec<Device>>, cx| {
                let SelectEvent::Confirm(Some(id)) = event else {
                    return;
                };
                this.config.output = id.clone();
                if let Some(session) = this.session() {
                    session.set_output(id.clone());
                }
                this.save_soon(cx);
            }),
            cx.subscribe_in(
                &camera,
                window,
                |this, _, event: &SelectEvent<Vec<Device>>, window, cx| {
                    let SelectEvent::Confirm(Some(id)) = event else {
                        return;
                    };
                    this.config.camera = id.clone();
                    if let Some(session) = this.session() {
                        session.choose_camera(id.clone());
                    }
                    // A prévia reabre com a câmera nova.
                    this.sync_test(window, cx);
                    this.save_soon(cx);
                    cx.notify();
                },
            ),
            cx.subscribe_in(&address, window, on_enter),
            cx.subscribe_in(&key, window, on_enter),
            cx.subscribe(&profile, |this, profile, event: &ProfileEvent, cx| {
                if matches!(event, ProfileEvent::Changed) {
                    this.set_profile(&profile, cx);
                }
            }),
        ];
        let tick = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
                let alive = this.update_in(cx, |this, window, cx| {
                    if this.sync_test(window, cx) {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.settings = Some(Settings {
            section,
            focus,
            mic,
            output,
            camera,
            preview: None,
            held: None,
            room_camera: false,
            profile,
            address,
            key,
            error: None,
            adding: None,
            test: None,
            _tick: tick,
            _subscriptions: subscriptions,
        });
        cx.notify();
    }

    pub(super) fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(preview) = self.settings.take().and_then(|settings| settings.preview) {
            preview.frames.release(window);
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn session(&self) -> Option<&room::Session> {
        self.room.as_ref().and_then(|room| room.session.as_ref())
    }

    /// Abre o teste do microfone com Voz e vídeo na tela e fora da sala; fecha nos outros casos.
    /// Numa sala o nível vem do motor, sem abrir outra captura. A prévia da câmera abre do mesmo
    /// jeito, mas também numa sala com a câmera desligada. Devolve se a seção precisa ser
    /// redesenhada.
    fn sync_test(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let in_room = self.room.is_some();
        let room_camera = self
            .room
            .as_ref()
            .and_then(|room| room.snapshot.as_ref())
            .is_some_and(|snapshot| snapshot.camera);
        let Some(settings) = &mut self.settings else {
            return false;
        };
        if room_camera {
            settings.held = None;
        }
        let held = settings.held.is_some_and(|until| Instant::now() < until);
        let camera_on = room_camera || held;
        // A câmera da sala acabou de soltar o dispositivo: a prévia que falhou por ele tenta de
        // novo.
        let released = settings.room_camera && !room_camera;
        settings.room_camera = room_camera;
        if released
            && let Some(old) = settings
                .preview
                .take_if(|preview| preview.camera.failed().is_some())
        {
            old.frames.release(window);
        }
        let voice = settings.section == Section::Voice;
        if !voice || in_room {
            settings.test = None;
        } else if settings.test.is_none() {
            settings.test = Some(MicTest::open(self.config.mic.as_deref()));
        }
        let wanted = settings
            .camera
            .read(cx)
            .selected_value()
            .cloned()
            .flatten()
            .filter(|_| voice && !camera_on);
        if settings.preview.as_ref().map(|preview| &preview.id) != wanted.as_ref() {
            if let Some(old) = settings.preview.take() {
                old.frames.release(window);
            }
            settings.preview = wanted.map(|id| preview(id, cx));
        }
        voice
    }

    /// Solta a prévia antes de a câmera da sala ligar: as duas não abrem o mesmo dispositivo.
    pub(super) fn hold_preview(&mut self, window: &mut Window) {
        if let Some(settings) = &mut self.settings {
            settings.held = Some(Instant::now() + Duration::from_secs(2));
            if let Some(old) = settings.preview.take() {
                old.frames.release(window);
            }
        }
    }

    /// As Configurações fecham junto com a janela (na bandeja): o teste do microfone e a prévia
    /// da câmera não ficam abertos sem ninguém ver. As texturas foram com a janela.
    pub fn drop_settings(&mut self) {
        self.settings = None;
    }

    /// Passa à prévia o quadro mais novo, antes de desenhar.
    pub(super) fn present_preview(&mut self, window: &mut Window) {
        if let Some(preview) = self.settings.as_mut().and_then(|s| s.preview.as_mut()) {
            preview.frames.present(window);
        }
    }

    /// A minha identidade na sala, com a câmera ligada.
    fn my_camera(&self) -> Option<String> {
        let snapshot = self.room.as_ref()?.snapshot.as_ref()?;
        let me = snapshot.members.iter().find(|member| member.me)?;
        (snapshot.camera && me.camera).then(|| me.identity.clone())
    }

    fn set_noise(&mut self, noise: Noise, cx: &mut Context<Self>) {
        self.config.noise = noise;
        if let Some(session) = self.session() {
            session.set_denoise(noise == Noise::Light);
        }
        self.save_soon(cx);
        cx.notify();
    }

    /// Vale na hora no perfil, no emoji da sala aberta e na próxima lista; o nome na sala, na
    /// próxima entrada (é ele que a room-api põe no passe). Sem nome fica o anterior.
    fn set_profile(&mut self, profile: &Entity<ProfileForm>, cx: &mut Context<Self>) {
        let profile = profile.read(cx);
        let name = profile.name(cx);
        if name.is_empty() {
            return;
        }
        self.config.name = name;
        self.config.emoji = profile.emoji().to_owned();
        if let Some(session) = self.session() {
            session.set_emoji(&self.config.emoji);
        }
        self.save_soon(cx);
        cx.notify();
    }

    fn set_sounds(&mut self, on: bool, cx: &mut Context<Self>) {
        self.config.sounds = on;
        platform::sounds::set_enabled(on);
        self.save_soon(cx);
        cx.notify();
    }

    fn set_notifications(&mut self, on: bool, cx: &mut Context<Self>) {
        self.config.notifications = on;
        platform::set_notify(on);
        self.save_soon(cx);
        cx.notify();
    }

    /// Torna atual outro servidor salvo. A sala aberta era do anterior e fecha.
    pub(super) fn switch_server(&mut self, api_url: &str, cx: &mut Context<Self>) {
        if !self.config.switch_server(api_url) {
            return;
        }
        self.leave(None, cx);
        self.save_soon(cx);
        self.poll(cx);
    }

    fn remove_server(&mut self, api_url: &str, cx: &mut Context<Self>) {
        self.config.remove_server(api_url);
        self.save_soon(cx);
        cx.notify();
    }

    /// Testa o endereço e a chave digitados, como Conectar faz, e guarda o servidor na lista.
    fn add_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(settings) = &mut self.settings else {
            return;
        };
        if settings.adding.is_some() {
            return;
        }
        let url = normalize_url(&settings.address.read(cx).value());
        let key = settings.key.read(cx).value().trim().to_string();
        settings.error = if url.is_empty() || key.is_empty() {
            Some("Preencha o endereço e a chave")
        } else if sends_key_in_clear(&url) {
            Some("Sem https, só servidor nesta máquina")
        } else {
            None
        };
        if settings.error.is_some() {
            return cx.notify();
        }
        settings.adding = Some(cx.spawn_in(window, async move |this, cx| {
            let answer = api::rooms(url.clone(), key.clone()).await;
            this.update_in(cx, |this, window, cx| {
                let Some(settings) = &mut this.settings else {
                    return;
                };
                settings.adding = None;
                match answer {
                    Ok(server) => {
                        for input in [&settings.address, &settings.key] {
                            input.update(cx, |input, cx| input.set_value("", window, cx));
                        }
                        // O atual com chave nova: a consulta das salas passa a usar a nova.
                        let current = crate::config::same(&url, &this.config.api_url);
                        this.config.add_server(url, key, &server.name);
                        if current {
                            this.poll(cx);
                        }
                        this.save_soon(cx);
                    }
                    Err(api::Error::Key) => settings.error = Some("Chave recusada"),
                    Err(api::Error::Offline | api::Error::Missing) => {
                        settings.error = Some("Servidor não respondeu")
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    pub(super) fn settings_page(
        &self,
        settings: &Settings,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let body = match settings.section {
            Section::Profile => v_flex().w(px(420.)).child(settings.profile.clone()),
            Section::Voice => self.voice(settings, cx),
            Section::Notifications => self.notifications(cx),
            Section::Servers => self.servers(settings, cx),
            Section::Shortcuts => shortcuts(),
            Section::Updates => self.updates(cx),
        };
        let theme = cx.theme();
        let (muted, line, sidebar) = (theme.muted_foreground, theme.sidebar_border, theme.sidebar);
        let nav = Section::ALL.map(|section| {
            Button::new(SharedString::from(format!("secao-{section:?}")))
                .active(theme::sink)
                .ghost()
                .selected(section == settings.section)
                .w_full()
                .h(theme::HEIGHT_LG)
                .px_4()
                .child(
                    div()
                        .flex_1()
                        .text_left()
                        .when(section == settings.section, |label| label.font_semibold())
                        .child(section.title()),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(settings) = &mut this.settings {
                        settings.section = section;
                    }
                    cx.notify();
                }))
        });
        h_flex()
            .id("configuracoes")
            .key_context(SETTINGS_CONTEXT)
            .track_focus(&settings.focus)
            .on_action(
                cx.listener(|this, _: &CloseSettings, window, cx| this.close_settings(window, cx)),
            )
            .size_full()
            .child(
                v_flex()
                    .w(px(300.))
                    .h_full()
                    .flex_shrink_0()
                    .px_4()
                    .pt(px(40.))
                    .pb_6()
                    .gap_1()
                    .bg(sidebar)
                    .border_r_1()
                    .border_color(line)
                    .child(theme::section_label("Configurações").px_4().pb_2())
                    .children(nav)
                    .child(div().flex_1())
                    .child(
                        div()
                            .px_4()
                            .text_size(theme::TEXT_SMALL)
                            .text_color(muted)
                            .child(concat!("Peep ", env!("CARGO_PKG_VERSION"))),
                    ),
            )
            .child(
                div()
                    .id("secao")
                    .flex_1()
                    .h_full()
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .max_w(px(880.))
                            .pl(px(52.))
                            .pr(px(68.))
                            .pt(px(32.))
                            .pb_8()
                            .gap_6()
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_start()
                                    .child(
                                        div()
                                            .text_size(theme::TEXT_TITLE)
                                            .font_bold()
                                            .child(settings.section.title()),
                                    )
                                    .child(
                                        v_flex()
                                            .items_center()
                                            .gap_1()
                                            .child(
                                                Button::new("fechar-configuracoes")
                                                    .active(theme::sink)
                                                    .ghost()
                                                    .icon(Icon::new(IconName::X))
                                                    .tooltip("Fechar")
                                                    .on_click(cx.listener(
                                                        |this, _, window, cx| {
                                                            this.close_settings(window, cx)
                                                        },
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .text_size(theme::TEXT_LABEL)
                                                    .text_color(muted)
                                                    .child("Esc"),
                                            ),
                                    ),
                            )
                            .child(body),
                    ),
            )
    }

    /// Microfone e saída, o teste do microfone e a supressão de ruído. A câmera entra embaixo.
    fn voice(&self, settings: &Settings, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let level = match (&self.room, &settings.test) {
            // Numa sala, o nível que o motor já mede.
            (Some(room), _) => room
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.members.first())
                .map_or(0., |me| me.level),
            (None, Some(Ok(test))) => test.level(),
            _ => 0.,
        };
        let test_error = match &settings.test {
            Some(Err(why)) if self.room.is_none() => Some(SharedString::from(why.clone())),
            _ => None,
        };
        let noise = |id: &'static str, label: &'static str, value: Noise| {
            let active = self.config.noise == value;
            Button::new(id)
                .active(theme::sink)
                .outline()
                .w(px(164.))
                .h(theme::HEIGHT_LG)
                .px_4()
                .bg(rgb(theme::SURFACE))
                .when(active, |button| button.border_2().border_color(theme.ring))
                .child(
                    div()
                        .flex_1()
                        .text_left()
                        .when(active, |label| label.font_semibold())
                        .child(label),
                )
                .on_click(cx.listener(move |this, _, _, cx| this.set_noise(value, cx)))
        };
        v_flex()
            .gap_6()
            .child(
                h_flex()
                    .gap_6()
                    .child(
                        field("Microfone").flex_1().child(
                            Select::new(&settings.mic)
                                .h(theme::HEIGHT_LG)
                                .menu_width(px(360.)),
                        ),
                    )
                    .child(
                        field("Saída").flex_1().child(
                            Select::new(&settings.output)
                                .h(theme::HEIGHT_LG)
                                .menu_width(px(360.)),
                        ),
                    ),
            )
            .child(
                field("Teste do microfone")
                    .child(
                        div()
                            .h(px(10.))
                            .w_full()
                            .rounded_full()
                            .bg(rgb(theme::HOVER))
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(level.clamp(0., 1.)))
                                    .rounded_full()
                                    .bg(rgb(theme::SPEAKING)),
                            ),
                    )
                    .when_some(test_error, |field, why| {
                        field.child(
                            div()
                                .text_size(theme::TEXT_SECONDARY)
                                .text_color(rgb(theme::WARNING))
                                .child(why),
                        )
                    }),
            )
            .child(
                field("Supressão de ruído").child(
                    h_flex()
                        .gap_3()
                        // Sem modelo forte que rode bem em tempo real ainda.
                        .child(
                            noise("ruido-forte", "Forte", Noise::Strong)
                                .disabled(true)
                                .tooltip("Em breve"),
                        )
                        .child(noise("ruido-leve", "Leve", Noise::Light))
                        .child(noise("ruido-desligado", "Desligada", Noise::Off)),
                ),
            )
            .child(self.camera_row(settings, cx))
    }

    /// A câmera escolhida e a prévia dela ao lado. Ligada na sala, a prévia é o meu vídeo.
    fn camera_row(&self, settings: &Settings, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let none = settings.camera.read(cx).selected_value().is_none();
        let own = self
            .my_camera()
            .and_then(|me| self.video(&me, Feed::Camera))
            .and_then(|video| video.image());
        let preview = settings.preview.as_ref();
        let image = own.or_else(|| preview.and_then(|preview| preview.frames.image()));
        let failed = preview.and_then(|preview| preview.camera.failed());
        let radius = theme.radius_lg;
        let caption = match (&failed, none) {
            (Some(why), _) => SharedString::from(why.clone()),
            (None, true) => "Nenhuma câmera encontrada".into(),
            (None, false) => "Prévia".into(),
        };
        field("Câmera").child(
            h_flex()
                .gap_6()
                .items_start()
                .child(
                    div().flex_1().child(
                        Select::new(&settings.camera)
                            .h(theme::HEIGHT_LG)
                            .menu_width(px(360.))
                            .placeholder("Nenhuma câmera")
                            .disabled(none),
                    ),
                )
                .child(
                    div()
                        .flex_1()
                        .h(px(236.))
                        .relative()
                        .overflow_hidden()
                        .rounded(radius)
                        .bg(rgb(theme::SURFACE))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(theme.muted_foreground)
                        .map(|frame| match image {
                            Some(image) => frame.child(
                                img(image)
                                    .absolute()
                                    .inset_0()
                                    .size_full()
                                    .rounded(radius)
                                    .object_fit(ObjectFit::Cover),
                            ),
                            None => frame.child(caption),
                        }),
                ),
        )
    }

    fn notifications(&self, cx: &mut Context<Self>) -> Div {
        let row = |label: &'static str, switch: Switch| {
            h_flex()
                .h(theme::HEIGHT_XL)
                .px_4()
                .rounded(theme::RADIUS)
                .bg(rgb(theme::SURFACE))
                .justify_between()
                .child(label)
                .child(switch.accessibility_label(label))
        };
        v_flex()
            .gap_6()
            .child(
                v_flex()
                    .gap_2()
                    .child(row(
                        "Sons",
                        Switch::new("sons").checked(self.config.sounds).on_click(
                            cx.listener(|this, on: &bool, _, cx| this.set_sounds(*on, cx)),
                        ),
                    ))
                    .child(row(
                        "Avisos do sistema",
                        Switch::new("avisos")
                            .checked(self.config.notifications)
                            .on_click(cx.listener(|this, on: &bool, _, cx| {
                                this.set_notifications(*on, cx)
                            })),
                    )),
            )
            .child(
                field("App").child(row(
                    "Iniciar com o sistema",
                    // Lido do disco: a bandeja muda o mesmo estado.
                    Switch::new("iniciar")
                        .checked(autostart::enabled())
                        .on_click(cx.listener(|_, _: &bool, _, cx| {
                            crate::toggle_autostart(cx);
                            cx.notify();
                        })),
                )),
            )
    }

    fn updates(&self, cx: &mut Context<Self>) -> Div {
        let muted = muted(cx);
        let state = update::current();
        let status: SharedString = match &state {
            UpdateState::Idle => "Esta é a versão mais nova".into(),
            UpdateState::Disabled => "Atualizada pelo instalador do sistema".into(),
            UpdateState::Downloading(version) => format!("Baixando o Peep {version}…").into(),
            UpdateState::Ready(version) => format!("Peep {version} pronta").into(),
            UpdateState::Failed(error) => format!("A atualização falhou: {error}").into(),
        };
        let button = match &state {
            UpdateState::Ready(_) => Some(
                Button::new("reiniciar")
                    .active(theme::sink)
                    .primary()
                    .small()
                    .label("Reiniciar")
                    .on_click(cx.listener(|this, _, window, cx| this.ask_restart(window, cx))),
            ),
            UpdateState::Idle | UpdateState::Failed(_) => Some(
                Button::new("procurar")
                    .active(theme::sink)
                    .small()
                    .label("Procurar")
                    .on_click(|_, _, _| update::check_now()),
            ),
            UpdateState::Downloading(_) | UpdateState::Disabled => None,
        };
        v_flex().gap_2().child(
            h_flex()
                .min_h(theme::HEIGHT_XL)
                .py_2()
                .px_4()
                .gap_3()
                .rounded(theme::RADIUS)
                .bg(rgb(theme::SURFACE))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(concat!("Peep ", env!("CARGO_PKG_VERSION")))
                        .child(
                            div()
                                .truncate()
                                .text_size(theme::TEXT_SECONDARY)
                                .text_color(muted)
                                .child(status),
                        ),
                )
                .children(button),
        )
    }

    fn servers(&self, settings: &Settings, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let rows: Vec<_> = self
            .config
            .servers
            .iter()
            .map(|server| {
                let current = self.config.is_current(&server.api_url);
                let url = server.api_url.clone();
                let id = |what: &str| SharedString::from(format!("{what}-{}", server.api_url));
                h_flex()
                    .min_h(theme::HEIGHT_XL)
                    .py_2()
                    .px_4()
                    .gap_3()
                    .rounded(theme::RADIUS)
                    .bg(rgb(theme::SURFACE))
                    .when(current, |row| row.border_2().border_color(theme.ring))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .font_semibold()
                                    .child(SharedString::from(server.label().to_string())),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(theme::TEXT_SECONDARY)
                                    .text_color(muted)
                                    .child(SharedString::from(server.api_url.clone())),
                            ),
                    )
                    .map(|row| {
                        if current {
                            return row.child(
                                div()
                                    .text_size(theme::TEXT_SECONDARY)
                                    .font_semibold()
                                    .text_color(rgb(theme::SPEAKING))
                                    .child("Atual"),
                            );
                        }
                        let remove = url.clone();
                        row.child(
                            Button::new(id("usar"))
                                .active(theme::sink)
                                .outline()
                                .label("Trocar")
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.switch_server(&url, cx)),
                                ),
                        )
                        .child(
                            Button::new(id("remover"))
                                .active(theme::sink)
                                .ghost()
                                .icon(Icon::new(IconName::Trash))
                                .tooltip("Remover")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.remove_server(&remove, cx)
                                })),
                        )
                    })
            })
            .collect();
        v_flex()
            .gap_6()
            .child(v_flex().gap_2().children(rows))
            .child(
                field("Adicionar servidor")
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .child(Input::new(&settings.address).h(theme::HEIGHT_LG)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .child(Input::new(&settings.key).h(theme::HEIGHT_LG)),
                            )
                            .child(
                                Button::new("adicionar-servidor")
                                    .active(theme::sink)
                                    .primary()
                                    .h(theme::HEIGHT_LG)
                                    .label("Adicionar")
                                    .loading(settings.adding.is_some())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add_server(window, cx)
                                    })),
                            ),
                    )
                    .when_some(settings.error, |field, error| {
                        field.child(
                            div()
                                .text_size(theme::TEXT_SECONDARY)
                                .text_color(rgb(theme::LIVE))
                                .child(error),
                        )
                    }),
            )
    }
}

/// Abre a câmera `id` para a prévia, com uma tarefa que leva cada quadro à janela.
fn preview(id: String, cx: &mut Context<Peep>) -> Preview {
    let camera = Rc::new(CameraPreview::open(Some(&id)));
    let frames = camera.clone();
    let feed = cx.spawn(async move |this, cx| {
        loop {
            let picture = frames.next().await;
            let alive = this.update(cx, |this, cx| {
                let preview = this.settings.as_mut().and_then(|s| s.preview.as_mut());
                if preview.is_some_and(|preview| preview.frames.push(picture).is_some()) {
                    cx.notify();
                }
            });
            if alive.is_err() {
                break;
            }
        }
    });
    Preview {
        id,
        camera,
        frames: Frames::default(),
        _feed: feed,
    }
}

fn muted(cx: &Context<Peep>) -> gpui_kit::Hsla {
    cx.theme().muted_foreground
}

/// Um bloco com o rótulo em cima.
fn field(label: &'static str) -> Div {
    v_flex().gap_2().child(theme::section_label(label))
}

fn shortcuts() -> Div {
    v_flex().gap_2().children(SHORTCUTS.map(|(keys, what)| {
        h_flex()
            .h(theme::HEIGHT_XL)
            .px_4()
            .rounded(theme::RADIUS)
            .bg(rgb(theme::SURFACE))
            .justify_between()
            .child(what)
            .child(h_flex().gap_1().children(keys.split(' ').map(Kbd::label)))
    }))
}
