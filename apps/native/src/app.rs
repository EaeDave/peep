//! A janela: lateral com as salas e quem está em cada uma, e o Início no centro.

use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::motion::{Presence, transition};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::skeleton::Skeleton;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Div, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, Window, actions, div, prelude::FluentBuilder as _, px, rgb,
};

use crate::api::{self, Person, Room, Server};
use crate::config::Config;
use crate::connect::{Connect, ConnectEvent};
use crate::theme;

actions!(peep, [ToggleSidebar]);

const SIDEBAR: Pixels = px(240.);
const RAIL: Pixels = px(56.);
const BAR: Pixels = px(48.);

/// A lateral vira trilho quando a pessoa recolhe ou quando a janela fica estreita (meia tela).
fn is_rail(collapsed: bool, window_width: Pixels) -> bool {
    collapsed || window_width < px(900.)
}

fn initials(name: &str) -> String {
    name.trim()
        .chars()
        .take(2)
        .flat_map(char::to_uppercase)
        .collect()
}

/// Quem está com a tela aberta, na ordem das salas.
fn live(server: &Server) -> impl Iterator<Item = (&Room, &Person)> {
    server.rooms.iter().flat_map(|room| {
        room.people
            .iter()
            .filter(|person| person.screen)
            .map(move |p| (room, p))
    })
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

fn people_count(count: usize) -> String {
    if count == 1 {
        "1 pessoa".into()
    } else {
        format!("{count} pessoas")
    }
}

pub struct Peep {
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
    connect: Option<Entity<Connect>>,
    focus: FocusHandle,
    _poll: Option<Task<()>>,
    _connect_events: Option<Subscription>,
}

impl Peep {
    pub fn new(path: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            config: Config::load(&path),
            path,
            server: None,
            server_name: SharedString::default(),
            missed: false,
            collapsed: false,
            connect: None,
            focus: cx.focus_handle(),
            _poll: None,
            _connect_events: None,
        };
        if this.config.ready() {
            this.poll(cx);
            window.focus(&this.focus, cx);
        } else {
            this.open_connect(window, cx);
        }
        this
    }

    /// Consulta as salas a cada 5 s, como o admin faz. Trocar de servidor troca a consulta.
    fn poll(&mut self, cx: &mut Context<Self>) {
        let (base, secret) = (
            self.config.api_url.clone(),
            self.config.invite_secret.clone(),
        );
        self.server = None;
        self.server_name = self.config.host().to_string().into();
        self._poll = Some(cx.spawn(async move |this, cx| {
            loop {
                let answer = api::rooms(base.clone(), secret.clone()).await;
                let alive = this.update(cx, |this, cx| {
                    this.missed = is_blip(&this.server, &answer, this.missed);
                    if this.missed || this.server.as_ref() == Some(&answer) {
                        return;
                    }
                    if let Ok(Server { name, .. }) = &answer
                        && !name.is_empty()
                    {
                        this.server_name = name.clone().into();
                    }
                    this.server = Some(answer);
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
                cx.background_executor().timer(Duration::from_secs(5)).await;
            }
        }));
    }

    fn open_connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let connect = cx.new(|cx| Connect::new(&self.config, window, cx));
        self._connect_events = Some(cx.subscribe_in(
            &connect,
            window,
            |this, _, event: &ConnectEvent, window, cx| {
                if let ConnectEvent::Connected(config) = event {
                    this.config = config.clone();
                    if let Err(error) = this.config.save(&this.path) {
                        log::error!("configuração não foi salva: {error}");
                        window.push_notification("A configuração não foi salva", cx);
                    }
                    this.poll(cx);
                }
                this.connect = None;
                window.focus(&this.focus, cx);
                cx.notify();
            },
        ));
        self.connect = Some(connect);
        cx.notify();
    }

    fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.collapsed = !self.collapsed;
        cx.notify();
    }

    fn sidebar(&self, rail: bool, appear: f32, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let name = self.server_name.clone();
        let rooms: AnyElement = match &self.server {
            None => v_flex()
                .gap_3()
                .p_2()
                .children(
                    (0..3).map(|row| Skeleton::new().h(px(14.)).w(px(72. + 28. * row as f32))),
                )
                .into_any_element(),
            Some(Err(error)) => div()
                .p_2()
                .text_size(px(13.))
                .text_color(muted)
                .child(match error {
                    api::Error::Key => "Chave recusada",
                    api::Error::Offline => "Servidor não respondeu",
                })
                .into_any_element(),
            Some(Ok(server)) => v_flex()
                .gap_1()
                .opacity(appear)
                .children(server.rooms.iter().map(|room| room_block(room, rail, cx)))
                .into_any_element(),
        };
        let header = h_flex()
            .id("servidor")
            .h(BAR)
            .flex_shrink_0()
            .px_4()
            .gap_2()
            .border_b_1()
            .border_color(theme.sidebar_border)
            .cursor_pointer()
            .hover(|style| style.bg(rgb(theme::HOVER)))
            .on_click(cx.listener(|this, _, window, cx| this.open_connect(window, cx)));
        let user = h_flex()
            .h(px(52.))
            .flex_shrink_0()
            .px_3()
            .gap_2()
            .border_t_1()
            .border_color(theme.sidebar_border)
            .child(avatar(&self.config.name, px(30.)));
        v_flex()
            .w(if rail { RAIL } else { SIDEBAR })
            .h_full()
            .bg(theme.sidebar)
            .text_color(theme.sidebar_foreground)
            .child(if rail {
                header.justify_center().px_0().child(avatar(&name, px(30.)))
            } else {
                header
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .text_size(px(15.))
                            .font_semibold()
                            .child(name),
                    )
                    .child(Icon::new(IconName::ChevronDown).small().text_color(muted))
            })
            .child(
                v_flex()
                    .id("salas")
                    .flex_1()
                    .overflow_y_scroll()
                    .p_2()
                    .when(!rail, |list| {
                        list.child(
                            div()
                                .px_2()
                                .py_1p5()
                                .text_size(px(12.))
                                .font_semibold()
                                .text_color(muted)
                                .child("Salas"),
                        )
                    })
                    .child(rooms),
            )
            .child(if rail {
                user.justify_center().px_0()
            } else {
                user.child(
                    div()
                        .truncate()
                        .font_semibold()
                        .child(SharedString::from(&self.config.name)),
                )
            })
    }

    fn home(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let server = match &self.server {
            Some(Ok(server)) => server,
            _ => return div(),
        };
        let cards: Vec<_> = live(server)
            .map(|(room, person)| {
                h_flex()
                    .p_3()
                    .gap_3()
                    .rounded(theme.radius_lg)
                    .border_1()
                    .border_color(theme.border)
                    .child(avatar(&person.name, px(38.)))
                    .child(
                        v_flex()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(15.))
                                    .font_semibold()
                                    .child(SharedString::from(&person.name)),
                            )
                            .child(div().truncate().text_size(px(13.)).text_color(muted).child(
                                format!("{}, {}", room.label(), people_count(room.people.len())),
                            )),
                    )
            })
            .collect();
        let title = div().text_size(px(13.)).font_semibold().text_color(muted);
        v_flex()
            .w_full()
            .max_w(px(570.))
            .mx_auto()
            .pt(px(64.))
            .px_6()
            .gap_3()
            .child(if cards.is_empty() {
                title.child("Ninguém ao vivo agora")
            } else {
                title.child("Ao vivo agora")
            })
            .children(cards)
    }
}

fn avatar(name: &str, size: Pixels) -> Div {
    div()
        .size(size)
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(rgb(theme::HOVER))
        .text_size(size * 0.36)
        .font_bold()
        .child(initials(name))
}

fn room_block(room: &Room, rail: bool, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let occupied = !room.people.is_empty();
    let icon = Icon::new(IconName::Volume2).text_color(muted);
    if rail {
        let label = SharedString::from(room.label());
        return div()
            .id(SharedString::from(&room.code))
            .relative()
            .size(px(40.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme.radius)
            .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
            .child(icon)
            .when(occupied, |block| {
                block.child(
                    div()
                        .absolute()
                        .right_0()
                        .bottom_0()
                        .text_size(px(11.))
                        .font_semibold()
                        .child(room.people.len().to_string()),
                )
            })
            .into_any_element();
    }
    let label = div()
        .flex_1()
        .truncate()
        .text_size(px(15.))
        .when(room.name.is_empty(), |label| {
            label.font_family(theme::CODE_FONT).text_size(px(13.))
        })
        .when(!occupied, |label| label.text_color(muted))
        .child(SharedString::from(room.label()));
    v_flex()
        .child(
            h_flex()
                .h(px(34.))
                .px_2()
                .gap_2()
                .child(icon.small())
                .child(label),
        )
        .children(room.people.iter().map(|person| {
            h_flex()
                .h(px(28.))
                .pl(px(30.))
                .pr_2()
                .gap_2()
                .child(avatar(&person.name, px(22.)))
                .child(
                    div()
                        .flex_1()
                        .truncate()
                        .child(SharedString::from(&person.name)),
                )
                .when(person.screen, |row| {
                    row.child(
                        div()
                            .px_1()
                            .rounded(px(4.))
                            .bg(rgb(theme::LIVE))
                            .text_color(theme.background)
                            .text_size(px(10.))
                            .font_bold()
                            .child("AO VIVO"),
                    )
                })
                .when(!person.mic, |row| {
                    row.child(Icon::new(IconName::MicOff).small().text_color(muted))
                })
                .when(person.camera, |row| {
                    row.child(Icon::new(IconName::Video).small().text_color(muted))
                })
        }))
        .into_any_element()
}

impl Render for Peep {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let motion = theme::motion;
        let rail = is_rail(self.collapsed, window.viewport_size().width);
        let width = transition(
            "lateral",
            if rail { RAIL } else { SIDEBAR },
            motion(),
            window,
            cx,
        );
        // O conteúdo troca no meio do caminho, cortado pela largura que ainda está andando.
        let rail_content = width < (RAIL + SIDEBAR) / 2.;
        let loaded = matches!(self.server, Some(Ok(_)));
        let appear = Presence::new("salas", loaded)
            .transition(motion())
            .sample(window, cx);
        let enter = Presence::new("conectar", self.connect.is_some())
            .transition(motion())
            .sample(window, cx);
        let theme = cx.theme();
        let root = div()
            .id("peep")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| this.toggle_sidebar(cx)))
            .size_full()
            .flex()
            .bg(theme.background)
            .text_color(theme.foreground);
        if let Some(connect) = &self.connect {
            return root.items_center().justify_center().child(
                div()
                    .relative()
                    .top(px(12.) * (1. - enter.progress))
                    .opacity(enter.progress)
                    .child(connect.clone()),
            );
        }
        let border = theme.border;
        root.child(
            div()
                .w(width)
                .h_full()
                .flex_shrink_0()
                .overflow_hidden()
                .border_r_1()
                .border_color(border)
                .child(self.sidebar(rail_content, appear.progress, cx)),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(
                    h_flex()
                        .h(BAR)
                        .flex_shrink_0()
                        .px_3()
                        .gap_2()
                        .border_b_1()
                        .border_color(border)
                        .child(
                            Button::new("lateral")
                                .ghost()
                                .icon(Icon::new(IconName::PanelLeft))
                                .tooltip("Lateral")
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))),
                        )
                        .child(div().text_size(px(15.)).font_semibold().child("Início")),
                )
                .child(
                    div()
                        .id("inicio")
                        .flex_1()
                        .overflow_y_scroll()
                        .opacity(appear.progress)
                        .child(self.home(cx)),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(name: &str, screen: bool) -> Person {
        Person {
            identity: name.into(),
            name: name.into(),
            mic: true,
            camera: false,
            screen,
        }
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

    #[test]
    fn initials_are_the_first_two_letters_in_capitals() {
        assert_eq!(initials("dudu"), "DU");
        assert_eq!(initials(" léo"), "LÉ");
        assert_eq!(initials("a"), "A");
        assert_eq!(initials(""), "");
    }

    #[test]
    fn live_lists_only_people_sharing_their_screen() {
        let room = |name: &str, people| Room {
            code: "ABC-DEF".into(),
            name: name.into(),
            fixed: true,
            people,
        };
        let server = Server {
            name: String::new(),
            rooms: vec![
                room("Jogatina", vec![person("Dudu", true), person("Léo", false)]),
                room("Trabalho", vec![]),
                room("", vec![person("Ana", true)]),
            ],
        };
        let found: Vec<_> = live(&server)
            .map(|(room, p)| (room.label(), p.name.as_str()))
            .collect();
        assert_eq!(found, [("Jogatina", "Dudu"), ("ABC-DEF", "Ana")]);
        assert_eq!(people_count(1), "1 pessoa");
        assert_eq!(people_count(5), "5 pessoas");
    }
}
