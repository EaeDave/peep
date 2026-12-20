//! Como a galera me vê: nome e emoji. Não há conta: os dois ficam no `Config` deste PC e o emoji
//! vai à sala como atributo do participante. O formulário serve à primeira abertura e às
//! Configurações; cada uma põe em volta o título e os botões dela.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    App, AppContext as _, Context, Div, Entity, EventEmitter, IntoElement, ParentElement as _,
    Render, SharedString, Styled as _, Subscription, Window, div,
};

use crate::theme;

/// Os da primeira linha, sempre à vista.
const QUICK: [&str; 7] = ["🦊", "🎧", "🐸", "👾", "🌙", "🔥", "🐼"];
/// Os que o `+` abre, em linhas do mesmo tamanho da primeira.
const MORE: [&str; 24] = [
    "😎", "🤖", "👻", "🐱", "🐶", "🐻", "🐨", "🦁", "🐯", "🐙", "🦄", "🐝", "🐧", "🦉", "🌵", "🍀",
    "🌈", "⚡", "⭐", "🍕", "🎮", "🎸", "🚀", "☕",
];
/// Quantos botões cabem numa linha: os sete e o `+`.
const ROW: usize = QUICK.len() + 1;

pub enum ProfileEvent {
    /// O nome ou o emoji mudou.
    Changed,
    /// Enter no nome.
    Submit,
}

pub struct ProfileForm {
    name: Entity<InputState>,
    /// Vazio sem emoji.
    emoji: String,
    /// O `+` abriu os outros emojis.
    more: bool,
    _name_events: Subscription,
}

impl EventEmitter<ProfileEvent> for ProfileForm {}

impl ProfileForm {
    pub fn new(name: &str, emoji: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).default_value(name.to_owned()));
        let name_events = cx.subscribe(&name, |_, _, event: &InputEvent, cx| match event {
            InputEvent::PressEnter { .. } => cx.emit(ProfileEvent::Submit),
            InputEvent::Change => {
                cx.emit(ProfileEvent::Changed);
                cx.notify();
            }
            _ => {}
        });
        Self {
            name,
            more: !emoji.is_empty() && !QUICK.contains(&emoji),
            emoji: emoji.to_owned(),
            _name_events: name_events,
        }
    }

    pub fn name(&self, cx: &App) -> String {
        self.name.read(cx).value().trim().to_owned()
    }

    pub fn emoji(&self) -> &str {
        &self.emoji
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.name.update(cx, |name, cx| name.focus(window, cx));
    }

    /// Escolher o emoji que já está escolhido tira: ele é opcional.
    fn choose(&mut self, emoji: &str, cx: &mut Context<Self>) {
        if self.emoji == emoji {
            self.emoji.clear();
        } else {
            self.emoji = emoji.to_owned();
        }
        cx.emit(ProfileEvent::Changed);
        cx.notify();
    }

    fn emoji_button(&self, emoji: &'static str, cx: &mut Context<Self>) -> Button {
        let chosen = self.emoji == emoji;
        square(SharedString::from(format!("emoji-{emoji}")), chosen, cx)
            .child(div().text_size(theme::TEXT_TITLE).child(emoji))
            .on_click(cx.listener(move |this, _, _, cx| this.choose(emoji, cx)))
    }

    fn picker(&self, cx: &mut Context<Self>) -> Div {
        let row = |buttons: Vec<Button>| h_flex().justify_between().children(buttons);
        let mut first: Vec<Button> = QUICK
            .iter()
            .map(|emoji| self.emoji_button(emoji, cx))
            .collect();
        first.push(
            square("emoji-mais", self.more, cx)
                .child(Icon::new(IconName::Plus).small())
                .tooltip(if self.more {
                    "Menos emojis"
                } else {
                    "Mais emojis"
                })
                .on_click(cx.listener(|this, _, _, cx| {
                    this.more = !this.more;
                    cx.notify();
                })),
        );
        let more: Vec<Div> = if self.more {
            MORE.chunks(ROW)
                .map(|chunk| row(chunk.iter().map(|e| self.emoji_button(e, cx)).collect()))
                .collect()
        } else {
            Vec::new()
        };
        v_flex().gap_2().child(row(first)).children(more)
    }
}

/// O quadrado de cada escolha; o escolhido em destaque.
fn square(id: impl Into<gpui_kit::ElementId>, chosen: bool, cx: &App) -> Button {
    let button = Button::new(id)
        .active(theme::sink)
        .with_size(theme::HEIGHT_LG)
        .size(theme::HEIGHT_LG);
    if chosen {
        let action = cx.theme().primary;
        return button
            .custom(
                ButtonCustomVariant::new(cx)
                    .color(action)
                    .hover(action.opacity(0.35))
                    .active(action.opacity(0.45)),
            )
            .outline();
    }
    button.secondary()
}

impl Render for ProfileForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let name = self.name(cx);
        let preview = v_flex()
            .items_center()
            .gap_3()
            .child(theme::avatar(&name, &self.emoji, theme::AVATAR_HERO))
            .child(
                div()
                    .h(theme::HEIGHT_SM)
                    .text_size(theme::TEXT_STRONG)
                    .font_weight(gpui_kit::FontWeight::BOLD)
                    .child(name),
            );
        let field = |label: &str| v_flex().gap_2().child(theme::section_label(label));
        v_flex()
            .gap_6()
            .child(preview)
            .child(field("Nome").child(Input::new(&self.name).h(theme::HEIGHT_LG)))
            .child(field("Emoji (opcional)").child(self.picker(cx)))
    }
}
