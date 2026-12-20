//! Paleta, fontes, tamanhos e movimento do Peep (docs/design/redesign.md). Nenhum outro arquivo
//! escreve cor, tamanho de texto, altura de controle, canto ou duração de animação.
//!
//! O rem da janela é 16 px (`font.size` do tema), então os atalhos do Tailwind caem na escala:
//! `p_1`..`p_6` e `gap_1`..`gap_6` são 4, 8, 12, 16, 20 e 24 (o 20 fora da escala); `h_6`, `h_8`, `h_10` e `h_12` são as
//! alturas. O texto base (14) vem de [`TEXT`], posto na raiz da janela.

use std::borrow::Cow;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::base::motion::Transition;
use gpui_kit::component::{Theme, ThemeConfig};
use gpui_kit::{
    App, Div, FontWeight, Pixels, SharedString, StyleRefinement, div, prelude::*, px, rgb,
};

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
/// Rótulos de seção e dados secundários.
pub const MUTED: u32 = 0x979CA6;
/// A cor de cada pessoa vem daqui, pelo nome: [`person_color`].
pub const PERSON_COLORS: [u32; 8] = [
    0xE8775A, 0x4F9DF0, 0xE5A23A, 0xC76BD9, 0x3FB68B, 0x5CC1C9, 0xD9607A, 0x8C7CF0,
];

/// Só para números que mudam no lugar: tempo da música, ping, horários do chat.
pub const MONO_FONT: &str = "Geist Mono";

// Texto. Nomes e corpo usam o base; secundários 12-13 em `MUTED`.
pub const TEXT: Pixels = px(14.);
pub const TEXT_SECONDARY: Pixels = px(13.);
pub const TEXT_SMALL: Pixels = px(12.);
/// Rótulos de seção, em caixa alta: [`section_label`].
pub const TEXT_LABEL: Pixels = px(11.);
/// Selos como AO VIVO e a contagem de não lidas.
pub const TEXT_BADGE: Pixels = px(10.);
/// Nome em destaque: sala da lista (700 na ativa), nome no cartão da pessoa.
pub const TEXT_STRONG: Pixels = px(15.);
/// Títulos de topo, em 700.
pub const TEXT_TITLE: Pixels = px(17.);
/// O título da primeira abertura, em 700.
pub const TEXT_HERO: Pixels = px(22.);

// A escala única de alturas de linhas, botões e campos.
pub const HEIGHT_SM: Pixels = px(24.);
/// Botões e linhas da lateral.
pub const HEIGHT_MD: Pixels = px(32.);
/// Campos de texto e escolhas.
pub const HEIGHT_LG: Pixels = px(40.);
/// Linhas de lista das configurações.
pub const HEIGHT_XL: Pixels = px(48.);
/// A barra do topo e a barra da pessoa, embaixo da lateral.
pub const BAR: Pixels = px(56.);

// Espaços, para quando o atalho do Tailwind não serve (constantes de layout).
pub const SPACE_XS: Pixels = px(4.);
pub const SPACE_SM: Pixels = px(8.);
pub const SPACE_MD: Pixels = px(12.);
pub const SPACE_LG: Pixels = px(16.);
pub const SPACE_XL: Pixels = px(24.);

// Cantos. `theme.radius` e `theme.radius_lg` do tema são os dois primeiros.
/// Botões, linhas e campos.
pub const RADIUS: Pixels = px(8.);
/// Painéis, cartões e popovers.
pub const RADIUS_PANEL: Pixels = px(12.);
/// Blocos de vídeo.
pub const RADIUS_TILE: Pixels = px(14.);

// Avatares.
pub const AVATAR_ROW: Pixels = px(22.);
/// O chat e os cartões do Início.
pub const AVATAR_LIST: Pixels = px(28.);
pub const AVATAR_USER: Pixels = px(32.);
/// O cartão da pessoa.
pub const AVATAR_CARD: Pixels = px(40.);
/// A prévia da primeira abertura e do perfil.
pub const AVATAR_HERO: Pixels = px(72.);

// Movimento: quatro velocidades e uma curva (ease-out, a de `Transition::new`).
/// Hover, pressionar, o anel de quem fala acender.
pub const MOTION_FAST: Duration = Duration::from_millis(120);
/// Linha entra e sai, algo aparece.
pub const MOTION: Duration = Duration::from_millis(180);
/// Painel do chat desliza, cartão recolhe, lateral abre.
pub const MOTION_PANEL: Duration = Duration::from_millis(220);
/// O anel de quem fala apagar.
pub const MOTION_SLOW: Duration = Duration::from_millis(300);
/// Uma pulsação da bolinha do AO VIVO.
pub const LIVE_PULSE: Duration = Duration::from_millis(1600);
/// O aviso sobe com fade.
pub const MOTION_NOTICE: Duration = Duration::from_millis(200);
/// A linha da sala em que acabei de entrar acende e apaga.
pub const MOTION_GLOW: Duration = Duration::from_millis(600);
/// Quanto o aviso fica na tela.
pub const NOTICE_TIME: Duration = Duration::from_secs(3);
/// Quanto o ✓ fica no botão que copiou o link.
pub const COPIED_TIME: Duration = Duration::from_millis(1500);
/// O brilho da linha da sala em que acabei de entrar: a cor de ação nesta opacidade.
pub const GLOW: f32 = 0.15;
/// O halo verde de quem fala: na lateral, em volta do anel do avatar.
pub const HALO_ROW: f32 = 0.12;
/// O halo verde de quem fala em volta do bloco, de 4 px.
pub const HALO_TILE: f32 = 0.15;
/// Uma sala temporária vazia esmaece até esta opacidade antes de sumir.
pub const EMPTY_ROOM: f32 = 0.35;

/// A transição de `speed`. Com "reduzir movimento" no sistema (lido pelo `gpui_kit::init`), o
/// valor final é adotado na hora; as `Animation` do GPUI também param.
pub fn motion(speed: Duration) -> Transition {
    Transition::new(speed)
}

/// Botão apertado afunda 1 px: `.active(theme::sink)`.
pub fn sink(style: StyleRefinement) -> StyleRefinement {
    style.top(px(1.))
}

/// O que resta de algo que apaga em `length` (1 no começo, 0 no fim), com a curva ease-out.
pub fn fade_out(elapsed: Duration, length: Duration) -> f32 {
    let done = (elapsed.as_secs_f32() / length.as_secs_f32()).clamp(0., 1.);
    (1. - done).powi(3)
}

/// O anel de quem fala acende rápido e apaga devagar, para não piscar entre palavras.
pub fn speaking_motion(speaking: bool) -> Transition {
    motion(if speaking { MOTION_FAST } else { MOTION_SLOW })
}

/// Rótulo de seção: 11/700, caixa alta, apagado.
// shortcut: sem o letter-spacing 0.8 do desenho, o GPUI não tem espaçamento entre letras.
pub fn section_label(text: &str) -> Div {
    div()
        .text_size(TEXT_LABEL)
        .font_weight(FontWeight::BOLD)
        .text_color(rgb(MUTED))
        .child(SharedString::from(text.to_uppercase()))
}

/// A pessoa como todas as telas mostram: um círculo na cor dela com o emoji, ou as iniciais
/// quando ela não escolheu um (`emoji` vazio).
pub fn avatar(name: &str, emoji: &str, size: Pixels) -> Div {
    let circle = div()
        .size(size)
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(rgb(person_color(name)));
    if !emoji.is_empty() {
        // Um atributo com vários emojis não vaza do círculo.
        return circle
            .overflow_hidden()
            .text_size(size * 0.52)
            .child(SharedString::from(emoji.to_owned()));
    }
    circle
        .text_size(size * 0.36)
        .text_color(rgb(WHITE))
        .font_weight(FontWeight::BOLD)
        .child(initials(name))
}

/// Texto sobre cor forte: iniciais do avatar e o selo AO VIVO.
pub const WHITE: u32 = 0xFFFFFF;

/// A cor da pessoa: o mesmo nome dá a mesma cor em todo app, sem nada guardado no servidor.
/// FNV-1a de 32 bits do nome em minúsculas.
pub fn person_color(name: &str) -> u32 {
    let hash = name
        .trim()
        .to_lowercase()
        .bytes()
        .fold(0x811C_9DC5_u32, |hash, byte| {
            (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
        });
    PERSON_COLORS[hash as usize % PERSON_COLORS.len()]
}

fn initials(name: &str) -> String {
    name.trim()
        .chars()
        .take(2)
        .flat_map(char::to_uppercase)
        .collect()
}

const THEME: &str = r##"{
  "name": "Peep",
  "mode": "dark",
  "font.family": "Figtree",
  "font.size": 16,
  "mono_font.family": "Geist Mono",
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
    // Pesos fixos tirados da Figtree variável: o texto do GPUI no Linux desenha a variável
    // sempre no peso padrão dela.
    let fonts = [
        &include_bytes!("../assets/fonts/Figtree-Regular.ttf")[..],
        include_bytes!("../assets/fonts/Figtree-Medium.ttf"),
        include_bytes!("../assets/fonts/Figtree-SemiBold.ttf"),
        include_bytes!("../assets/fonts/Figtree-Bold.ttf"),
        include_bytes!("../assets/fonts/GeistMono-Regular.ttf"),
    ];
    cx.text_system()
        .add_fonts(fonts.into_iter().map(Cow::Borrowed).collect())
        .expect("fontes embutidas inválidas");
    let config: ThemeConfig = serde_json::from_str(THEME).expect("tema embutido inválido");
    Theme::update(cx, |theme| theme.apply_config(&Rc::new(config)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initials_are_the_first_two_letters_in_capitals() {
        assert_eq!(initials("dudu"), "DU");
        assert_eq!(initials(" léo"), "LÉ");
        assert_eq!(initials("a"), "A");
        assert_eq!(initials(""), "");
    }

    #[test]
    fn a_name_keeps_its_color_whatever_the_case() {
        // FNV-1a de "bia" é 0x55CA_D0DF: % 8 = 7. Outro hash trocaria a cor de todo mundo.
        assert_eq!(person_color("bia"), PERSON_COLORS[7]);
        assert_eq!(person_color("Bia"), person_color("bia"));
        assert_eq!(person_color(" BIA "), person_color("bia"));
    }

    #[test]
    fn names_spread_evenly_over_the_colors() {
        let mut count = [0; PERSON_COLORS.len()];
        for n in 0..800 {
            let color = person_color(&format!("pessoa {n}"));
            count[PERSON_COLORS.iter().position(|&c| c == color).unwrap()] += 1;
        }
        assert!(count.iter().all(|&c| (80..=120).contains(&c)), "{count:?}");
    }

    #[test]
    fn fade_out_starts_full_ends_at_zero_and_only_goes_down() {
        let length = MOTION_GLOW;
        assert_eq!(fade_out(Duration::ZERO, length), 1.);
        assert_eq!(fade_out(length, length), 0.);
        assert_eq!(fade_out(length * 2, length), 0.);
        let half = fade_out(length / 2, length);
        assert!(
            half > 0. && half < 0.5,
            "ease-out apaga mais no começo: {half}"
        );
        assert!(fade_out(length / 4, length) > half);
        assert!(fade_out(length * 3 / 4, length) < half);
    }
}
