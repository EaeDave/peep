//! O centro da janela com uma sala aberta: a grade de quem está nela.

use gpui_kit::assets::IconName;
use gpui_kit::base::motion::{Presence, transition};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Selectable as _, Sizable as _, StyledExt as _, h_flex, v_flex,
};
use gpui_kit::{
    Context, Div, ParentElement as _, Pixels, Size, Styled as _, Window, div,
    prelude::FluentBuilder as _, px, rgb, size,
};

use super::{BAR, Face, Peep, avatar, tint};
use crate::room::Link;
use crate::theme;

const GAP: Pixels = px(12.);
const MARGIN: Pixels = px(24.);

/// Colunas e linhas da grade: 3 colunas até 9 pessoas, 4 até 16, 5 até 25.
fn grid(count: usize) -> (usize, usize) {
    let columns = (1..=5)
        .find(|columns| columns * columns >= count)
        .unwrap_or(5);
    (columns, count.div_ceil(columns).max(1))
}

/// O maior bloco 16:9 que deixa `count` pessoas caberem em `area` sem rolar.
fn tile(area: Size<Pixels>, count: usize) -> Size<Pixels> {
    let (columns, rows) = grid(count);
    let wide = (area.width - MARGIN * 2. - GAP * (columns - 1) as f32) / columns as f32;
    let tall = (area.height - MARGIN * 2. - GAP * (rows - 1) as f32) / rows as f32;
    // Sem mínimo: 25 pessoas em janela pequena ainda cabem, só que menores.
    let width = wide.min(tall * (16. / 9.)).min(px(640.)).max(px(1.));
    size(width, width * (9. / 16.))
}

impl Peep {
    /// O balão do chat, com quantas mensagens chegaram com ele fechado.
    fn chat_button(&self, cx: &mut Context<Self>) -> Div {
        let unread = self
            .room
            .as_ref()
            .and_then(|room| room.chat.as_ref())
            .map_or(0, |chat| chat.read(cx).unread());
        let background = cx.theme().background;
        div()
            .relative()
            .child(
                Button::new("chat")
                    .ghost()
                    .selected(self.chat_open)
                    .icon(Icon::new(IconName::MessageSquare))
                    .tooltip(if self.chat_open {
                        "Fechar chat"
                    } else {
                        "Abrir chat"
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_chat(cx))),
            )
            .when(unread > 0 && !self.chat_open, |button| {
                button.child(
                    div()
                        .absolute()
                        .top(px(-2.))
                        .right(px(-2.))
                        .min_w(px(16.))
                        .h(px(16.))
                        .px_1()
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(rgb(theme::LIVE))
                        .text_color(background)
                        .text_size(px(10.))
                        .font_bold()
                        .child(if unread > 99 {
                            "99+".to_string()
                        } else {
                            unread.to_string()
                        }),
                )
            })
    }

    /// `area` é o espaço do palco, sem a barra do topo.
    pub(super) fn stage(
        &self,
        area: Size<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = cx.theme();
        let (muted, border, radius) = (theme.muted_foreground, theme.border, theme.radius_lg);
        let Some(room) = &self.room else {
            return div();
        };
        let snapshot = room.snapshot.as_ref();
        let bar = h_flex()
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
            .child(Icon::new(IconName::Volume2).small().text_color(muted))
            .child(
                div()
                    .flex_1()
                    .truncate()
                    .text_size(px(15.))
                    .font_semibold()
                    .when(room.label.as_ref() == room.code, |label| {
                        label.font_family(theme::CODE_FONT).text_size(px(13.))
                    })
                    .child(room.label.clone()),
            )
            .child(
                Button::new("convite")
                    .ghost()
                    .icon(Icon::new(IconName::UserPlus))
                    .tooltip("Copiar código da sala")
                    .on_click(cx.listener(|this, _, window, cx| this.copy_invite(window, cx))),
            )
            .child(self.chat_button(cx));
        let waiting = |label: &'static str| {
            h_flex()
                .gap_2()
                .text_color(muted)
                .child(Spinner::new().small())
                .child(label)
        };
        let body = match snapshot {
            Some(snapshot) if snapshot.link != Link::Connecting => {
                // shortcut: mostra só as 25 primeiras pessoas; paginar quando uma sala passar disso.
                let faces: Vec<Face> = snapshot.members.iter().take(25).map(Face::from).collect();
                let tile = tile(area, faces.len());
                let (columns, _) = grid(faces.len());
                let mut tiles: Vec<_> = faces
                    .iter()
                    .map(|face| {
                        let ring = transition(
                            (face.identity.clone(), "bloco"),
                            if face.speaking { 1. } else { 0. },
                            theme::motion(),
                            window,
                            cx,
                        );
                        let enter = Presence::new((face.identity.clone(), "entra"), true)
                            .transition(theme::motion())
                            .sample(window, cx)
                            .progress;
                        div()
                            .relative()
                            .w(tile.width)
                            .h(tile.height)
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(radius)
                            .bg(rgb(theme::SURFACE))
                            .border_2()
                            .border_color(tint(theme::SPEAKING, ring))
                            .opacity(enter)
                            .child(avatar(
                                &face.name,
                                (tile.height * 0.32).clamp(px(36.), px(96.)),
                            ))
                            .child(
                                h_flex()
                                    .absolute()
                                    .left_3()
                                    .right_3()
                                    .bottom_2()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .truncate()
                                            .text_size(px(13.))
                                            .font_medium()
                                            .child(face.name.clone()),
                                    )
                                    .when(!face.mic, |row| {
                                        row.child(
                                            Icon::new(IconName::MicOff).small().text_color(muted),
                                        )
                                    }),
                            )
                    })
                    .collect();
                // Linhas montadas aqui, não por quebra automática: arredondamento de pixel
                // jogava o último bloco de uma linha cheia para a linha de baixo.
                let mut rows = Vec::new();
                while !tiles.is_empty() {
                    let rest = tiles.split_off(columns.min(tiles.len()));
                    rows.push(h_flex().justify_center().gap(GAP).children(tiles));
                    tiles = rest;
                }
                v_flex()
                    .gap(GAP)
                    .children(rows)
                    .when(snapshot.link == Link::Reconnecting, |grid| {
                        grid.child(h_flex().justify_center().child(waiting("Reconectando")))
                    })
            }
            _ => waiting("Conectando"),
        };
        v_flex().child(bar).child(
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgb(theme::DEEP))
                .child(body),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_grows_a_column_at_10_and_at_17_people() {
        assert_eq!(grid(1), (1, 1));
        assert_eq!(grid(2), (2, 1));
        assert_eq!(grid(4), (2, 2));
        assert_eq!(grid(5), (3, 2));
        assert_eq!(grid(9), (3, 3));
        assert_eq!(grid(10), (4, 3));
        assert_eq!(grid(16), (4, 4));
        assert_eq!(grid(17), (5, 4));
        assert_eq!(grid(25), (5, 5));
        assert_eq!(grid(0), (1, 1));
    }

    #[test]
    fn tiles_fit_the_stage_without_scrolling() {
        let area = size(px(1040.), px(672.));
        for count in 1..=25 {
            let (columns, rows) = grid(count);
            let tile = tile(area, count);
            let wide = tile.width * columns as f32 + GAP * (columns - 1) as f32 + MARGIN * 2.;
            let tall = tile.height * rows as f32 + GAP * (rows - 1) as f32 + MARGIN * 2.;
            assert!(
                wide <= area.width + px(0.5) && tall <= area.height + px(0.5),
                "{count}"
            );
        }
        // Uma pessoa sozinha não vira um bloco do tamanho da janela.
        assert_eq!(tile(area, 1).width, px(640.));
    }
}
