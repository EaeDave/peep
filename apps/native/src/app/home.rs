//! O Início: quem está em cada sala, quem transmite, criar sala e entrar com link.

use std::cmp::Reverse;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::component::{ActiveTheme as _, Icon, StyledExt as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Context, Div, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _,
    px, rgb,
};

use super::{Peep, ToggleSidebar, avatar};
use crate::api::{Person, Room, Server, people_label};
use crate::room::Feed;
use crate::theme;

/// Quantos avatares o cartão da sala empilha: mais que isso só alarga a pilha.
const STACK: usize = 4;

/// As salas com gente, na ordem do servidor, menos a aberta.
fn occupied<'a>(server: &'a Server, open: Option<&str>) -> Vec<&'a Room> {
    server
        .rooms
        .iter()
        .filter(|room| !room.people.is_empty() && Some(room.code.as_str()) != open)
        .collect()
}

/// A sala do "Entrar junto": a com mais gente; no empate, a primeira.
fn fullest<'a>(rooms: &[&'a Room]) -> Option<&'a str> {
    rooms
        .iter()
        .min_by_key(|room| Reverse(room.people.len()))
        .map(|room| room.code.as_str())
}

/// A linha de baixo do cartão da sala: quem está nela. A temporária já leva os nomes no título.
fn who_is_there(room: &Room) -> String {
    if room.name.is_empty() {
        return "sala temporária".into();
    }
    people_label(
        room.people
            .iter()
            .map(|person| (person.identity.as_str(), person.name.as_str())),
    )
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

/// Onde a tela de `person` está e quantos a assistem.
fn share_place(room: &Room, person: &Person) -> String {
    let place = format!("em {}", room.label());
    match room
        .people
        .iter()
        .filter(|other| other.watching == person.identity)
        .count()
    {
        0 => place,
        viewers => format!("{place} · {viewers} assistindo"),
    }
}

/// Nome 15/700 em cima, uma linha 12 apagada embaixo.
fn two_lines(title: String, detail: String, muted: Hsla) -> Div {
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
                .text_size(theme::TEXT_SMALL)
                .text_color(muted)
                .child(detail),
        )
}

/// Os cartões do Início: fundo SURFACE, cantos 12.
fn card() -> Div {
    h_flex()
        .px(theme::SPACE_MD)
        .rounded(theme::RADIUS_PANEL)
        .bg(rgb(theme::SURFACE))
}

/// Os botões do Início: 13/700, como no desenho.
fn action(id: impl Into<SharedString>, label: &'static str) -> Button {
    Button::new(id.into())
        .active(theme::sink)
        .text_size(theme::TEXT_SECONDARY)
        .font_bold()
        .label(label)
}

impl Peep {
    pub(super) fn home(&self, cx: &mut Context<Self>) -> Div {
        let open = self.room.as_ref().map(|room| room.code.as_str());
        let (rooms, shares) = match &self.server {
            Some(Ok(server)) => (occupied(server, open), live(server).collect()),
            _ => (Vec::new(), Vec::new()),
        };
        let together = fullest(&rooms);
        let empty = rooms.is_empty() && shares.is_empty();
        let room_cards: Vec<_> = rooms
            .iter()
            .map(|room| self.room_card(room, together == Some(room.code.as_str()), cx))
            .collect();
        let share_cards: Vec<_> = shares
            .iter()
            .map(|(room, person)| self.share_card(room, person, cx))
            .collect();
        let column = || {
            v_flex()
                .w_full()
                .max_w(px(570.))
                .mx_auto()
                .px(theme::SPACE_XL)
                .gap(theme::SPACE_MD)
        };
        let body: AnyElement = if empty {
            // Ninguém online: só o botão, sem frase.
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .child(self.create_button("criar-vazio", cx))
                .into_any_element()
        } else {
            div()
                .id("inicio")
                .flex_1()
                .overflow_y_scroll()
                .child(
                    column()
                        .pt(theme::SPACE_XL)
                        .pb(theme::SPACE_XL)
                        .when(!room_cards.is_empty(), |content| {
                            content
                                .child(theme::section_label("Agora"))
                                .children(room_cards)
                        })
                        .when(!share_cards.is_empty(), |content| {
                            content
                                .child(div().h(theme::SPACE_XS))
                                .child(theme::section_label("Telas ao vivo"))
                                .children(share_cards)
                        }),
                )
                .into_any_element()
        };
        v_flex()
            .child(self.home_bar(empty, cx))
            .child(body)
            .child(self.link_field(column(), cx))
    }

    /// Título e Criar sala; sem ninguém online o botão fica no meio da tela.
    fn home_bar(&self, empty: bool, cx: &mut Context<Self>) -> Div {
        h_flex()
            .h(theme::BAR)
            .flex_shrink_0()
            .px_3()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                Button::new("lateral")
                    .active(theme::sink)
                    .ghost()
                    .icon(Icon::new(IconName::PanelLeft))
                    .tooltip_with_action("Lateral", &ToggleSidebar, None)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))),
            )
            .child(
                div()
                    .flex_1()
                    .text_size(theme::TEXT_TITLE)
                    .font_bold()
                    .child("Início"),
            )
            .children(self.update_ready_button(cx))
            .when(!empty, |bar| bar.child(self.create_button("criar", cx)))
    }

    /// Criar sala, com o menu Aberta/Privada.
    fn create_button(&self, id: &'static str, cx: &mut Context<Self>) -> impl IntoElement {
        action(id, "Criar sala")
            .primary()
            .dropdown_menu_with_anchor(gpui_kit::Anchor::TopRight, self.create_menu(cx))
    }

    /// Avatares sobrepostos, nome, quem está e o botão de entrar.
    fn room_card(&self, room: &Room, together: bool, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let code = room.code.clone();
        let enter = action(
            format!("entrar-{}", room.code),
            if together { "Entrar junto" } else { "Entrar" },
        )
        .on_click(cx.listener(move |this, _, _, cx| this.enter(code.clone(), cx)));
        card()
            .py(theme::SPACE_LG)
            .gap(theme::SPACE_LG)
            .child(
                h_flex().children(
                    room.people
                        .iter()
                        .take(STACK)
                        .enumerate()
                        .map(|(i, person)| {
                            avatar(&person.name, &person.emoji, theme::AVATAR_LIST)
                                .when(i > 0, |face| face.ml(-theme::SPACE_SM))
                        }),
                ),
            )
            .child(two_lines(room.label(), who_is_there(room), muted))
            .child(if together {
                enter.primary()
            } else {
                enter.ghost()
            })
    }

    /// Quem transmite, onde e quantos assistem; Assistir entra na sala com a tela dela no palco.
    fn share_card(&self, room: &Room, person: &Person, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let (code, identity) = (room.code.clone(), person.identity.clone());
        card()
            .py(theme::SPACE_MD)
            .gap(theme::SPACE_MD)
            .child(avatar(&person.name, &person.emoji, theme::AVATAR_LIST))
            .child(two_lines(
                person.name.clone(),
                share_place(room, person),
                muted,
            ))
            .child(
                action(format!("assistir-{}", person.identity), "Assistir")
                    .primary()
                    .outline()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.enter(code.clone(), cx);
                        this.watch(Some((identity.clone(), Feed::Screen)), cx);
                    })),
            )
    }

    /// Entrar com link, discreto embaixo.
    fn link_field(&self, column: Div, cx: &mut Context<Self>) -> Div {
        column
            .flex_shrink_0()
            .pb(theme::SPACE_XL)
            .child(theme::section_label("Entrar com link"))
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.code)))
                    .child(
                        action("entrar-link", "Entrar").outline().on_click(
                            cx.listener(|this, _, window, cx| this.enter_typed(window, cx)),
                        ),
                    ),
            )
            .when_some(self.code_error, |content, error| {
                content.child(
                    div()
                        .text_size(theme::TEXT_SECONDARY)
                        .text_color(rgb(theme::LIVE))
                        .child(error),
                )
            })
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
            deafened: false,
            emoji: String::new(),
            watching: String::new(),
            preview: None,
        }
    }

    fn room(code: &str, name: &str, people: Vec<Person>) -> Room {
        Room {
            code: code.into(),
            name: name.into(),
            fixed: !name.is_empty(),
            people,
        }
    }

    #[test]
    fn live_lists_only_people_sharing_their_screen() {
        let server = Server {
            name: String::new(),
            rooms: vec![
                room(
                    "AAA",
                    "Jogatina",
                    vec![person("Dudu", true), person("Léo", false)],
                ),
                room("BBB", "Trabalho", vec![]),
                room("CCC", "", vec![person("Ana", true)]),
            ],
            music: None,
        };
        let found: Vec<_> = live(&server)
            .map(|(room, p)| (room.label(), p.name.as_str()))
            .collect();
        // A temporária leva o nome de quem está nela.
        assert_eq!(
            found,
            [("Jogatina".to_owned(), "Dudu"), ("Ana".to_owned(), "Ana")]
        );
    }

    #[test]
    fn join_together_goes_to_the_fullest_room_but_never_the_open_one() {
        let server = Server {
            name: String::new(),
            rooms: vec![
                room("AAA", "Vazia", vec![]),
                room(
                    "BBB",
                    "Dupla",
                    vec![person("Bia", false), person("Léo", false)],
                ),
                room(
                    "CCC",
                    "Outra dupla",
                    vec![person("Ana", false), person("Caio", false)],
                ),
                room(
                    "DDD",
                    "Trio",
                    vec![person("A", false), person("B", false), person("C", false)],
                ),
            ],
            music: None,
        };
        let codes = |rooms: &[&Room]| {
            rooms
                .iter()
                .map(|room| room.code.clone())
                .collect::<Vec<_>>()
        };
        let all = occupied(&server, None);
        assert_eq!(codes(&all), ["BBB", "CCC", "DDD"]);
        assert_eq!(fullest(&all), Some("DDD"));
        // Dentro do Trio, ele some e o empate fica com a primeira.
        let others = occupied(&server, Some("DDD"));
        assert_eq!(codes(&others), ["BBB", "CCC"]);
        assert_eq!(fullest(&others), Some("BBB"));
        assert_eq!(fullest(&[]), None);
    }

    #[test]
    fn room_cards_say_who_is_there() {
        let crowd = room(
            "AAA",
            "OS CRIA",
            vec![
                person("Charlie", false),
                person("jominha", false),
                person("Bia", false),
            ],
        );
        assert_eq!(who_is_there(&crowd), "Charlie, jominha e Bia");
        let temporary = room("BBB", "", vec![person("Bia", false), person("Léo", false)]);
        assert_eq!(temporary.label(), "Bia e Léo");
        assert_eq!(who_is_there(&temporary), "sala temporária");
    }

    #[test]
    fn a_share_says_where_and_how_many_watch() {
        let watcher = |name: &str| Person {
            watching: "jominha".into(),
            ..person(name, false)
        };
        let mut room = room("AAA", "OS CRIA", vec![person("jominha", true)]);
        assert_eq!(share_place(&room, &room.people[0]), "em OS CRIA");
        room.people
            .extend([watcher("Charlie"), watcher("Bia"), person("Léo", false)]);
        assert_eq!(
            share_place(&room, &room.people[0]),
            "em OS CRIA · 2 assistindo"
        );
    }
}
