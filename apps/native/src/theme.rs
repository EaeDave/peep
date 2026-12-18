//! Paleta e fontes do Peep (direção visual do PEEP-16: cinzas neutros, uma cor de ação). Nenhum
//! outro arquivo escreve cor.

use std::borrow::Cow;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::App;
use gpui_kit::base::motion::Transition;
use gpui_kit::component::{Theme, ThemeConfig};

/// Ao vivo e sair.
pub const LIVE: u32 = 0xF26363;
/// Falando e conectado.
pub const SPEAKING: u32 = 0x2FBF71;
/// Conectando e reconectando.
pub const WARNING: u32 = 0xF0B232;
/// Fundo de linha e botão sob o mouse.
pub const HOVER: u32 = 0x383B43;
/// O fundo mais fundo: atrás dos blocos da sala.
pub const DEEP: u32 = 0x17181C;
/// Atrás do vídeo do palco: preto puro, como num player.
pub const BLACK: u32 = 0x000000;
/// Bloco, campo e cartão.
pub const SURFACE: u32 = 0x2F3239;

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
    "background": "#26282E",
    "foreground": "#E6E7EA",
    "border": "#3A3D45",
    "input.border": "#3A3D45",
    "ring": "#7F77FF",
    "caret": "#E6E7EA",
    "selection.background": "#5E55F259",
    "muted.background": "#2F3239",
    "muted.foreground": "#979CA6",
    "accent.background": "#383B43",
    "accent.foreground": "#E6E7EA",
    "primary.background": "#5E55F2",
    "primary.hover.background": "#5248E0",
    "primary.active.background": "#4A41CF",
    "primary.foreground": "#FFFFFF",
    "secondary.background": "#2F3239",
    "secondary.hover.background": "#383B43",
    "secondary.active.background": "#2A2C33",
    "secondary.foreground": "#E6E7EA",
    "popover.background": "#1B1C21",
    "popover.foreground": "#E6E7EA",
    "sidebar.background": "#1F2126",
    "sidebar.foreground": "#E6E7EA",
    "sidebar.border": "#2E3037",
    "sidebar.accent.background": "#383B43",
    "sidebar.accent.foreground": "#E6E7EA",
    "danger.background": "#F26363",
    "success.background": "#2FBF71",
    "warning.background": "#F0B232",
    "slider.background": "#5E55F2",
    "slider.thumb.background": "#FFFFFF",
    "switch.background": "#4A4E57",
    "skeleton.background": "#2F3239",
    "scrollbar.thumb.background": "#3A3D45E6",
    "scrollbar.thumb.hover.background": "#4A4E57",
    "title_bar.background": "#1F2126",
    "title_bar.border": "#2E3037",
    "window.border": "#2E3037",
    "overlay": "#000000A0"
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
