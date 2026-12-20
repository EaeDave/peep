//! O aviso único da janela: caixa com o ícone do estado e um rótulo curto, centrada embaixo do
//! palco. Sobe com fade e some sozinha. Todo aviso do app passa por aqui.

use gpui_kit::assets::IconName;
use gpui_kit::base::motion::Presence;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, StyledExt as _, h_flex};
use gpui_kit::{
    AnyElement, App, Global, Hsla, Pixels, SharedString, Task, Window, deferred, div, prelude::*,
    px, rgb,
};

use crate::theme;

/// O círculo do ícone de estado.
const MARK: Pixels = px(18.);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Done,
    Warning,
    Failed,
}

struct Shown {
    tone: Tone,
    text: SharedString,
    serial: u64,
}

#[derive(Default)]
struct Notices {
    /// O último aviso: fica depois de esconder para apagar com fade.
    shown: Option<Shown>,
    visible: bool,
    serial: u64,
    _hide: Option<Task<()>>,
}

impl Global for Notices {}

pub fn done(text: impl Into<SharedString>, cx: &mut App) {
    show(Tone::Done, text, cx);
}

pub fn warning(text: impl Into<SharedString>, cx: &mut App) {
    show(Tone::Warning, text, cx);
}

pub fn failed(text: impl Into<SharedString>, cx: &mut App) {
    show(Tone::Failed, text, cx);
}

/// Mostra `text` no lugar do aviso que estiver na tela.
pub fn show(tone: Tone, text: impl Into<SharedString>, cx: &mut App) {
    // Trocar a tarefa cancela o prazo do aviso anterior.
    let hide = cx.spawn(async |cx| {
        cx.background_executor().timer(theme::NOTICE_TIME).await;
        cx.update(|cx| {
            cx.global_mut::<Notices>().visible = false;
            cx.refresh_windows();
        });
    });
    let notices = cx.default_global::<Notices>();
    notices.serial += 1;
    notices.shown = Some(Shown {
        tone,
        text: text.into(),
        serial: notices.serial,
    });
    notices.visible = true;
    notices._hide = Some(hide);
    cx.refresh_windows();
}

/// O aviso, centrado entre `left` e `right` (a lateral e o chat) no pé da janela.
pub fn layer(left: Pixels, right: Pixels, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let notices = cx.try_global::<Notices>()?;
    let shown = notices.shown.as_ref()?;
    let (tone, text, visible) = (shown.tone, shown.text.clone(), notices.visible);
    // Um aviso novo sobe de novo, mesmo trocando outro ainda na tela.
    let id = SharedString::from(format!("aviso-{}", shown.serial));
    let sample = Presence::new(id, visible)
        .transition(theme::motion(theme::MOTION_NOTICE))
        .sample(window, cx);
    if !sample.should_render() {
        return None;
    }
    let shown = sample.progress;
    let theme = cx.theme();
    let color: Hsla = rgb(match tone {
        Tone::Done => theme::SPEAKING,
        Tone::Warning => theme::WARNING,
        Tone::Failed => theme::LIVE,
    })
    .into();
    let mark = div()
        .size(MARK)
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(color.opacity(0.2))
        .text_color(color)
        .child(match tone {
            Tone::Done => Icon::new(IconName::Check).xsmall().into_any_element(),
            Tone::Failed => Icon::new(IconName::X).xsmall().into_any_element(),
            Tone::Warning => div()
                .text_size(theme::TEXT_SMALL)
                .font_bold()
                .child("!")
                .into_any_element(),
        });
    let card = h_flex()
        .relative()
        .max_w_full()
        .top(theme::SPACE_SM * (1. - shown))
        .opacity(shown)
        .h(theme::HEIGHT_LG)
        .px_3()
        .gap_2()
        .bg(theme.popover)
        .border_1()
        .border_color(theme.border)
        .rounded(theme::RADIUS_PANEL)
        .shadow_md()
        .text_size(theme::TEXT_SECONDARY)
        .font_semibold()
        .text_color(theme.popover_foreground)
        .child(mark)
        // Uma linha só: um motivo longo (nome de arquivo, erro do servidor) corta em vez de vazar.
        .child(div().min_w_0().truncate().child(text));
    // Por cima de tudo, até do vídeo do palco e dos menus.
    Some(
        deferred(
            h_flex()
                .absolute()
                .left(left)
                .right(right)
                .bottom(theme::SPACE_XL)
                .px_4()
                .justify_center()
                .child(card),
        )
        .with_priority(1)
        .into_any_element(),
    )
}
