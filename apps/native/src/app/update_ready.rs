//! A versão nova pronta: o ícone verde no topo, reiniciar com um clique e voltar à mesma sala.

use gpui_kit::assets::IconName;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, StyledExt as _, WindowExt as _, v_flex,
};
use gpui_kit::{
    Context, Div, InteractiveElement as _, ParentElement as _, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Window, div, px, rgb,
};

use super::{Peep, tint};
use crate::link;
use crate::theme;
use crate::update::{self, UpdateState};

impl Peep {
    /// O ícone do topo; `None` sem versão pronta.
    pub(super) fn update_ready_button(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let UpdateState::Ready(version) = update::current() else {
            return None;
        };
        let detail = SharedString::from(format!("Peep {version} · clique para reiniciar"));
        let button = div()
            .id("atualizacao-pronta")
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .size(px(28.))
            .rounded_full()
            .bg(tint(theme::SPEAKING, 0.15))
            .hover(|style| style.bg(tint(theme::SPEAKING, 0.25)))
            .cursor_pointer()
            .child(
                Icon::new(IconName::Download)
                    .small()
                    .text_color(rgb(theme::SPEAKING)),
            )
            .tooltip(move |window, cx| {
                let detail = detail.clone();
                Tooltip::element(move |_, cx| {
                    v_flex()
                        .child(div().font_semibold().child("Atualização pronta"))
                        .child(
                            div()
                                .text_color(cx.theme().muted_foreground)
                                .child(detail.clone()),
                        )
                })
                .build(window, cx)
            })
            .on_click(cx.listener(|this, _, window, cx| this.ask_restart(window, cx)));
        Some(button)
    }

    /// Reinicia na versão pronta. Numa sala pergunta antes: ela cai por alguns segundos.
    pub(super) fn ask_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.room.is_none() {
            return self.restart_now(cx);
        }
        let peep = cx.weak_entity();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let peep = peep.clone();
            dialog
                .confirm()
                .title("Reiniciar para atualizar?")
                .description("Você sai da sala por alguns segundos e volta sozinho.")
                .cancel_text("Depois")
                .ok_text("Reiniciar")
                .on_ok(move |_, _, cx| {
                    peep.update(cx, |this, cx| this.restart_now(cx)).ok();
                    true
                })
        });
    }

    fn restart_now(&mut self, cx: &mut Context<Self>) {
        // O processo sai sem passar pelo Drop, que gravaria a configuração.
        self.save_now();
        crate::restart_for_update(self.rejoin_target(), cx);
    }

    /// A sala a que a versão nova volta: o código, ou o link da sala privada (só ele traz o
    /// passe dela).
    pub fn rejoin_target(&self) -> Option<String> {
        let room = self.room.as_ref()?;
        Some(match self.private_of(&room.code) {
            Some(private) => format!("peep://s/{}?api={}", private.link, private.api_url),
            None => room.code.clone(),
        })
    }

    /// Esta é a versão nova aberta por um reinício numa sala: volta a ela.
    pub(super) fn rejoin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(room) = update::rejoin() else {
            return;
        };
        let Some(link) = link::parse(&room) else {
            return self.enter(room, cx);
        };
        // Depois de a janela nascer inteira: um aviso antes disso derrubaria o app.
        let peep = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            peep.update(cx, |this, cx| this.follow_link(link, window, cx))
                .ok();
        });
    }
}
