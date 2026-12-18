//! Paleta e fontes do Peep (direção visual aprovada no PEEP-16).

use std::borrow::Cow;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::App;
use gpui_kit::base::motion::Transition;
use gpui_kit::component::{Theme, ThemeConfig};

/// Ao vivo e sair.
pub const LIVE: u32 = 0xE5484D;
/// Fundo de linha e botão sob o mouse.
pub const HOVER: u32 = 0x3B344B;

/// Fonte do código da sala, e só dele.
pub const CODE_FONT: &str = "Martian Mono";

/// A transição do app inteiro: curta, para não atrasar um clique. Com "reduzir movimento" ligado
/// no sistema, o valor final é adotado na hora.
pub fn motion() -> Transition {
    Transition::new(Duration::from_millis(180))
}

const THEME: &str = r##"{
  "name": "Peep",
  "mode": "dark",
  "font.family": "Schibsted Grotesk",
  "font.size": 14,
  "mono_font.family": "Martian Mono",
  "radius": 8,
  "radius.lg": 12,
  "colors": {
    "background": "#231F2E",
    "foreground": "#F3EEE3",
    "border": "#4A4458",
    "input.border": "#4A4458",
    "ring": "#E2A93B",
    "caret": "#F3EEE3",
    "selection.background": "#E2A93B4D",
    "muted.background": "#322C40",
    "muted.foreground": "#9A94A6",
    "accent.background": "#3B344B",
    "accent.foreground": "#F3EEE3",
    "primary.background": "#E2A93B",
    "primary.hover.background": "#EBB955",
    "primary.active.background": "#D09A2E",
    "primary.foreground": "#231F2E",
    "secondary.background": "#322C40",
    "secondary.hover.background": "#3B344B",
    "secondary.active.background": "#2C2739",
    "secondary.foreground": "#F3EEE3",
    "popover.background": "#2A2537",
    "popover.foreground": "#F3EEE3",
    "sidebar.background": "#2A2537",
    "sidebar.foreground": "#F3EEE3",
    "sidebar.border": "#4A4458",
    "sidebar.accent.background": "#3B344B",
    "sidebar.accent.foreground": "#F3EEE3",
    "danger.background": "#E5484D",
    "success.background": "#3FCF8E",
    "scrollbar.thumb.background": "#4A4458E6",
    "scrollbar.thumb.hover.background": "#5A5369",
    "title_bar.background": "#231F2E",
    "title_bar.border": "#4A4458",
    "window.border": "#4A4458",
    "overlay": "#00000080"
  }
}"##;

pub fn init(cx: &mut App) {
    let fonts = [
        &include_bytes!("../assets/fonts/SchibstedGrotesk-Regular.ttf")[..],
        include_bytes!("../assets/fonts/SchibstedGrotesk-Medium.ttf"),
        include_bytes!("../assets/fonts/SchibstedGrotesk-SemiBold.ttf"),
        include_bytes!("../assets/fonts/SchibstedGrotesk-Bold.ttf"),
        include_bytes!("../assets/fonts/MartianMono-Medium.ttf"),
    ];
    cx.text_system()
        .add_fonts(fonts.into_iter().map(Cow::Borrowed).collect())
        .expect("fontes embutidas inválidas");
    let config: ThemeConfig = serde_json::from_str(THEME).expect("tema embutido inválido");
    Theme::update(cx, |theme| theme.apply_config(&Rc::new(config)));
}
