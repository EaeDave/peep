//! O Início: quem está ao vivo, criar sala e entrar com link.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::component::{ActiveTheme as _, Icon, StyledExt as _, h_flex, v_flex};
use gpui_kit::{
    Context, Div, InteractiveElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _, px, rgb,
};

use super::{Peep, ToggleSidebar, avatar};
use crate::api::{Person, Room, Server};
use crate::room::Feed;
use crate::theme;

/// Quem está com a tela aberta, na ordem das salas.
fn live(server: &Server) -> impl Iterator<Item = (&Room, &Person)> {
    server.rooms.iter().flat_map(|room| {
        room.people
            .iter()
            .filter(|person| person.screen)
            .map(move |p| (room, p))
    })
}

pub(super) fn people_count(count: usize) -> String {
    if count == 1 {
        "1 pessoa".into()
    } else {
        format!("{count} pessoas")
    }
}

impl Peep {
    pub(super) fn home(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let (muted, border, radius) = (theme.muted_foreground, theme.border, theme.radius_lg);
        let cards: Vec<_> = match &self.server {
            Some(Ok(server)) => live(server)
                .map(|(room, person)| {
                    let (code, identity) = (room.code.clone(), person.identity.clone());
                    h_flex()
                        .p_3()
                        .gap_3()
                        .rounded(radius)
                        .bg(rgb(theme::SURFACE))
                        .child(avatar(&person.name, &person.emoji, theme::AVATAR_CARD))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .truncate()
                                        .font_semibold()
                                        .child(SharedString::from(&person.name)),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(theme::TEXT_SECONDARY)
                                        .text_color(muted)
                                        .child(format!(
                                            "{}, {}",
                                            room.label(),
                                            people_count(room.people.len())
                                        )),
                                ),
                        )
                        .child(
                            Button::new(SharedString::from(format!(
                                "assistir-{}",
                                person.identity
                            )))
                            .active(theme::sink)
                            .primary()
                            .outline()
                            .label("Assistir")
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.enter(code.clone(), cx);
                                    this.watch(Some((identity.clone(), Feed::Screen)), cx);
                                },
                            )),
                        )
                })
                .collect(),
            _ => Vec::new(),
        };
        let content = v_flex()
            .w_full()
            .max_w(px(570.))
            .mx_auto()
            .pt(px(56.))
            .px_6()
            .gap_3()
            .when(!cards.is_empty(), |content| {
                content
                    .child(theme::section_label("Ao vivo agora"))
                    .children(cards)
                    .child(div().h_4())
            })
            .child(theme::section_label("Entrar com link"))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&self.code).h(theme::HEIGHT_LG)),
                    )
                    .child(
                        Button::new("entrar-link")
                            .active(theme::sink)
                            .outline()
                            .h(theme::HEIGHT_LG) // a altura do campo ao lado
                            .px_4()
                            .label("Entrar")
                            .on_click(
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
            });
        v_flex()
            .child(
                h_flex()
                    .h(theme::BAR)
                    .flex_shrink_0()
                    .px_3()
                    .gap_2()
                    .border_b_1()
                    .border_color(border)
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
                    .child(
                        Button::new("criar")
                            .active(theme::sink)
                            .primary()
                            .label("Criar sala")
                            .dropdown_caret(true)
                            .dropdown_menu_with_anchor(
                                gpui_kit::Anchor::TopRight,
                                self.create_menu(cx),
                            ),
                    ),
            )
            .child(
                div()
                    .id("inicio")
                    .flex_1()
                    .overflow_y_scroll()
                    .child(content),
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
            deafened: false,
            emoji: String::new(),
            preview: None,
        }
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
        assert_eq!(people_count(1), "1 pessoa");
        assert_eq!(people_count(5), "5 pessoas");
    }
}
