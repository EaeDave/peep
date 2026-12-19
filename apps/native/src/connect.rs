//! Conectar a um servidor: endereço, chave e nome. Testa a chave antes de aceitar.
//!
//! Quem entra por link sem nome salvo vê só o nome: o link já é a entrada. Um link de servidor
//! ainda não conectado abre este formulário com o endereço dele: o link só vale com a chave.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, IntoElement, ParentElement as _, Render,
    Styled as _, Subscription, Task, Window, div, prelude::FluentBuilder as _, px, rgb,
};

use crate::api;
use crate::config::{Config, normalize_url, sends_key_in_clear};
use crate::theme;

pub enum ConnectEvent {
    Connected(Box<Config>),
    /// O nome, no formulário só de nome.
    Named(String),
    Cancelled,
}

pub struct Connect {
    /// O que já estava salvo: as chaves que este formulário não edita voltam com ele.
    saved: Config,
    address: Entity<InputState>,
    key: Entity<InputState>,
    name: Entity<InputState>,
    error: Option<&'static str>,
    testing: Option<Task<()>>,
    /// Só o nome, para entrar por link: o título diz onde ("Entrar em <servidor>").
    only_name: Option<String>,
    /// Aviso embaixo do título: por que conectar agora.
    notice: Option<&'static str>,
    /// Há para onde voltar: mostra Cancelar.
    back: bool,
    _subscriptions: [Subscription; 3],
}

impl EventEmitter<ConnectEvent> for Connect {}

impl Connect {
    pub fn new(
        saved: &Config,
        only_name: Option<String>,
        notice: Option<&'static str>,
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
        let name = cx.new(|cx| InputState::new(window, cx).default_value(saved.name.clone()));
        let on_enter = |this: &mut Self,
                        _: &Entity<InputState>,
                        event: &InputEvent,
                        _: &mut Window,
                        cx: &mut Context<Self>| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit(cx);
            }
        };
        let subscriptions = [
            cx.subscribe_in(&address, window, on_enter),
            cx.subscribe_in(&key, window, on_enter),
            cx.subscribe_in(&name, window, on_enter),
        ];
        let first = if only_name.is_some() { &name } else { &address };
        first.update(cx, |first, cx| first.focus(window, cx));
        Self {
            saved: saved.clone(),
            address,
            key,
            name,
            error: None,
            testing: None,
            only_name,
            notice,
            back,
            _subscriptions: subscriptions,
        }
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if self.testing.is_some() {
            return;
        }
        if self.only_name.is_some() {
            let name = self.name.read(cx).value().trim().to_string();
            if name.is_empty() {
                self.error = Some("Preencha o nome");
                cx.notify();
            } else {
                cx.emit(ConnectEvent::Named(name));
            }
            return;
        }
        let mut config = self.saved.clone();
        config.api_url = normalize_url(&self.address.read(cx).value());
        config.invite_secret = self.key.read(cx).value().trim().to_string();
        config.name = self.name.read(cx).value().trim().to_string();
        let refused = if !config.ready() {
            Some("Preencha os três campos")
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
        let field = |label: &'static str, input: &Entity<InputState>| {
            v_flex()
                .gap_2()
                .child(
                    div()
                        .text_size(px(12.))
                        .font_semibold()
                        .text_color(theme.muted_foreground)
                        .child(label),
                )
                .child(Input::new(input).large())
        };
        v_flex()
            .w(px(420.))
            .p_6()
            .gap_5()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .child(
                div().text_size(px(20.)).font_bold().child(
                    self.only_name
                        .clone()
                        .unwrap_or_else(|| "Conectar a um servidor".into()),
                ),
            )
            .when_some(self.notice, |form, notice| {
                form.child(
                    div()
                        .text_size(px(13.))
                        .text_color(theme.muted_foreground)
                        .child(notice),
                )
            })
            .when(self.only_name.is_none(), |form| {
                form.child(field("Endereço", &self.address))
                    .child(field("Chave de acesso", &self.key))
            })
            .child(field("Seu nome", &self.name))
            .child(
                h_flex()
                    .pt_1()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(13.))
                            .text_color(rgb(theme::LIVE))
                            .when_some(self.error, |row, error| row.child(error)),
                    )
                    .when(self.back, |row| {
                        row.child(
                            Button::new("cancelar")
                                .outline()
                                .large()
                                .label("Cancelar")
                                .on_click(
                                    cx.listener(|_, _, _, cx| cx.emit(ConnectEvent::Cancelled)),
                                ),
                        )
                    })
                    .child(
                        Button::new("conectar")
                            .primary()
                            .large()
                            .label(if self.only_name.is_some() {
                                "Entrar"
                            } else {
                                "Conectar"
                            })
                            .loading(self.testing.is_some())
                            .on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
                    ),
            )
    }
}
