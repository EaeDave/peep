//! O cartão da pessoa: clicar no nome dela na lateral ou no bloco mostra quem é, desde quando
//! está na sala, o volume dela e o Silenciar. O do Peep Music é igual, com o volume do bot; o
//! meu traz só o nome e o atalho para as Configurações.

use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::slider::Slider;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Selectable as _, Sizable as _, StyledExt as _, h_flex, v_flex,
};
use gpui_kit::{
    Anchor, AnyElement, App, Context, Div, IntoElement, ParentElement as _, Pixels, SharedString,
    Styled as _, div, prelude::FluentBuilder as _, px, rgb,
};

use super::{Active, Face, Peep, Section, tint};
use crate::music;
use crate::theme;

const WIDTH: Pixels = px(248.);

/// O avatar de `face`; o do Peep Music é um robô num círculo.
pub(super) fn face_avatar(face: &Face, size: Pixels, cx: &App) -> Div {
    if face.identity != music::BOT {
        return theme::avatar(&face.name, &face.emoji, size);
    }
    div()
        .size(size)
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(rgb(theme::SURFACE))
        .child(
            Icon::new(IconName::Bot)
                .size(size * 0.6)
                .text_color(cx.theme().primary),
        )
}

/// "há 42 min" desde `joined_at` (milissegundos desde 1970, como `now`); vazio quando não se
/// sabe.
fn since(joined_at: i64, now: i64) -> String {
    if joined_at <= 0 {
        return String::new();
    }
    match (now - joined_at).max(0) / 60_000 {
        0 => "agora".into(),
        minutes @ 1..60 => format!("há {minutes} min"),
        minutes => format!("há {} h", minutes / 60),
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |now| now.as_millis() as i64)
}

impl Peep {
    pub(super) fn is_silenced(&self, name: &str) -> bool {
        self.config.silenced.iter().any(|silenced| silenced == name)
    }

    /// O volume da voz de uma pessoa da sala ou, com `stream`, do som da tela dela.
    pub(super) fn volume(
        &self,
        open: &Active,
        face: &Face,
        stream: bool,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let (slider, _) = open.sliders.get(&(face.identity.to_string(), stream))?;
        Some(
            h_flex()
                .gap_3()
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(theme::TEXT_SMALL)
                        .text_color(cx.theme().muted_foreground)
                        .child(if stream { "Transmissão" } else { "Volume" }),
                )
                .child(
                    div()
                        .flex_1()
                        .child(Slider::new(slider).disabled(self.is_silenced(&face.name))),
                ),
        )
    }

    /// O cartão de `face` na sala aberta, que `trigger` abre. `id` distingue o da lateral do
    /// do bloco.
    pub(super) fn person_card(
        &self,
        id: SharedString,
        face: &Face,
        open: &Active,
        anchor: Anchor,
        trigger: Button,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let joined = since(face.joined_at, now_ms());
        let place = if joined.is_empty() {
            format!("em {}", open.label)
        } else {
            format!("em {} {joined}", open.label)
        };
        let header = h_flex()
            .px_3()
            .gap_3()
            .child(face_avatar(face, theme::AVATAR_CARD, cx))
            .child(
                v_flex()
                    .min_w_0()
                    .pt(theme::SPACE_SM)
                    .child(
                        div()
                            .truncate()
                            .text_size(theme::TEXT_STRONG)
                            .font_bold()
                            .child(face.name.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(theme::TEXT_LABEL)
                            .text_color(muted)
                            .child(place),
                    ),
            );
        let body = if face.me {
            v_flex().child(
                Button::new(SharedString::from(format!("{id}-configuracoes")))
                    .active(theme::sink)
                    .outline()
                    .small()
                    .icon(Icon::new(IconName::Settings))
                    .label("Configurações")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_settings(Section::Profile, window, cx)
                    })),
            )
        } else {
            let silenced = self.is_silenced(&face.name);
            let (identity, name) = (face.identity.to_string(), face.name.to_string());
            v_flex()
                .gap_3()
                .children(self.volume(open, face, false, cx))
                .when(face.screen, |body| {
                    body.children(self.volume(open, face, true, cx))
                })
                .child(
                    h_flex().child(
                        Button::new(SharedString::from(format!("{id}-silenciar")))
                            .active(theme::sink)
                            .outline()
                            .small()
                            .selected(silenced)
                            .label(if silenced { "Silenciado" } else { "Silenciar" })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_silenced(&identity, &name, !silenced, cx)
                            })),
                    ),
                )
        };
        Popover::new(id)
            .anchor(anchor)
            .trigger(trigger)
            .p_0()
            .rounded(theme::RADIUS_PANEL)
            .overflow_hidden()
            .child(
                v_flex()
                    .w(WIDTH)
                    .pb_3()
                    .child(
                        div()
                            .h(theme::SPACE_XL)
                            .bg(tint(theme::person_color(&face.name), 0.45)),
                    )
                    .child(header)
                    .child(div().px_3().pt_3().child(body)),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::since;

    #[test]
    fn says_how_long_the_person_has_been_in_the_room() {
        let joined = 1_700_000_000_000;
        assert_eq!(since(joined, joined + 30_000), "agora");
        assert_eq!(since(joined, joined + 42 * 60_000 + 59_000), "há 42 min");
        assert_eq!(since(joined, joined + 125 * 60_000), "há 2 h");
        // Relógio atrasado não dá tempo negativo, e sem a hora de entrada não diz nada.
        assert_eq!(since(joined, joined - 5_000), "agora");
        assert_eq!(since(0, joined), "");
    }
}
