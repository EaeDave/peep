//! A primeira abertura e conectar a um servidor. Sem nome salvo, primeiro o perfil (como a galera
//! te vê); depois, quando falta servidor, o endereço e a chave, testada antes de aceitar.
//!
//! Quem entra por link sem nome salvo vê só o perfil: o link já é a entrada. Um link de servidor
//! ainda não conectado abre este formulário com o endereço dele: o link só vale com a chave.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, IntoElement, ParentElement as _, Render,
    Styled as _, Subscription, Task, Window, div, prelude::FluentBuilder as _, px, rgb,
};

use crate::api;
use crate::config::{Config, normalize_url, sends_key_in_clear};
use crate::profile::{ProfileEvent, ProfileForm};
use crate::theme;

pub enum ConnectEvent {
    Connected(Box<Config>),
    /// Só o perfil, sem servidor para conectar.
    Named {
        name: String,
        emoji: String,
    },
    Cancelled,
}

#[derive(Clone, Copy, PartialEq)]
enum Step {
    Profile,
    Server,
}

pub struct Connect {
    /// O que já estava salvo, com o perfil escolhido aqui: as chaves que este formulário não
    /// edita voltam com ele.
    saved: Config,
    step: Step,
    /// Depois do perfil vem o servidor.
    needs_server: bool,
    profile: Entity<ProfileForm>,
    address: Entity<InputState>,
    key: Entity<InputState>,
    error: Option<&'static str>,
    testing: Option<Task<()>>,
    /// Aviso embaixo do título do servidor: por que conectar agora.
    notice: Option<String>,
    /// Há para onde voltar: mostra Cancelar.
    back: bool,
    _subscriptions: [Subscription; 3],
}

impl EventEmitter<ConnectEvent> for Connect {}

impl Connect {
    /// `needs_server` falso pede só o perfil.
    pub fn new(
        saved: &Config,
        needs_server: bool,
        notice: Option<String>,
        back: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let typed = saved
            .api_url
            .strip_prefix("https://")
            .unwrap_or(&saved.api_url)
            .to_string();
        let address = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("peep.exemplo.com")
                .default_value(typed)
        });
        let key = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .default_value(saved.invite_secret.clone())
        });
        let profile = cx.new(|cx| ProfileForm::new(&saved.name, &saved.emoji, window, cx));
        let on_enter = |this: &mut Self,
                        _: &Entity<InputState>,
                        event: &InputEvent,
                        window: &mut Window,
                        cx: &mut Context<Self>| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit(window, cx);
            }
        };
        let subscriptions = [
            cx.subscribe_in(&address, window, on_enter),
            cx.subscribe_in(&key, window, on_enter),
            cx.subscribe_in(&profile, window, |this, _, event, window, cx| {
                if matches!(event, ProfileEvent::Submit) {
                    this.submit(window, cx);
                }
            }),
        ];
        let step = if saved.name.is_empty() || !needs_server {
            Step::Profile
        } else {
            Step::Server
        };
        let this = Self {
            saved: saved.clone(),
            step,
            needs_server,
            profile,
            address,
            key,
            error: None,
            testing: None,
            notice,
            back,
            _subscriptions: subscriptions,
        };
        this.focus_step(window, cx);
        this
    }

    fn focus_step(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.step {
            Step::Profile => self
                .profile
                .update(cx, |profile, cx| profile.focus(window, cx)),
            Step::Server => self
                .address
                .update(cx, |address, cx| address.focus(window, cx)),
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.testing.is_some() {
            return;
        }
        match self.step {
            Step::Profile => self.submit_profile(window, cx),
            Step::Server => self.submit_server(cx),
        }
    }

    fn submit_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let profile = self.profile.read(cx);
        let (name, emoji) = (profile.name(cx), profile.emoji().to_owned());
        if name.is_empty() {
            self.error = Some("Preencha o nome");
            return cx.notify();
        }
        if !self.needs_server {
            return cx.emit(ConnectEvent::Named { name, emoji });
        }
        self.saved.name = name;
        self.saved.emoji = emoji;
        self.error = None;
        self.step = Step::Server;
        self.focus_step(window, cx);
        cx.notify();
    }

    fn submit_server(&mut self, cx: &mut Context<Self>) {
        let mut config = self.saved.clone();
        config.api_url = normalize_url(&self.address.read(cx).value());
        config.invite_secret = self.key.read(cx).value().trim().to_string();
        let refused = if !config.ready() {
            Some("Preencha o endereço e a chave")
        } else if sends_key_in_clear(&config.api_url) {
            Some("Sem https, só servidor nesta máquina")
        } else {
            None
        };
        if refused.is_some() {
            self.error = refused;
            cx.notify();
            return;
        }
        self.error = None;
        self.testing = Some(cx.spawn(async move |this, cx| {
            let answer = api::rooms(config.api_url.clone(), config.invite_secret.clone()).await;
            this.update(cx, |this, cx| {
                this.testing = None;
                match answer {
                    Ok(_) => cx.emit(ConnectEvent::Connected(Box::new(config))),
                    Err(api::Error::Key) => this.error = Some("Chave recusada"),
                    Err(api::Error::Offline | api::Error::Missing) => {
                        this.error = Some("Servidor não respondeu")
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }
}

impl Render for Connect {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let profile = self.step == Step::Profile;
        let field = |label: &'static str, input: &Entity<InputState>| {
            v_flex()
                .gap_2()
                .child(theme::section_label(label))
                .child(Input::new(input).h(theme::HEIGHT_LG))
        };
        // No perfil, Continuar ocupa a largura toda, como no desenho.
        let actions = h_flex()
            .pt_1()
            .gap_2()
            .when(!profile || self.error.is_some(), |row| {
                row.child(
                    div()
                        .flex_1()
                        .text_size(theme::TEXT_SECONDARY)
                        .text_color(rgb(theme::LIVE))
                        .when_some(self.error, |row, error| row.child(error)),
                )
            })
            .when(self.back, |row| {
                row.child(
                    Button::new("cancelar")
                        .active(theme::sink)
                        .outline()
                        .label("Cancelar")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(ConnectEvent::Cancelled))),
                )
            })
            .child(
                Button::new("conectar")
                    .active(theme::sink)
                    .primary()
                    .when(profile && self.error.is_none(), |button| button.flex_1())
                    .label(if profile { "Continuar" } else { "Conectar" })
                    .loading(self.testing.is_some())
                    .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
            );
        let form = v_flex()
            .w(px(420.))
            .p_6()
            .gap_6()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border);
        if profile {
            return form
                .child(
                    div()
                        .text_center()
                        .text_size(theme::TEXT_HERO)
                        .font_bold()
                        .child("Como a galera te vê"),
                )
                .child(self.profile.clone())
                .child(actions);
        }
        form.child(
            div()
                .text_size(theme::TEXT_TITLE)
                .font_bold()
                .child("Conectar a um servidor"),
        )
        .when_some(self.notice.clone(), |form, notice| {
            form.child(
                div()
                    .text_size(theme::TEXT_SECONDARY)
                    .text_color(theme.muted_foreground)
                    .child(notice),
            )
        })
        .child(field("Endereço", &self.address))
        .child(field("Chave de acesso", &self.key))
        .child(actions)
    }
}
