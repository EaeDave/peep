//! Compartilhar a tela: o painel de escolha (o que mostrar, resolução, fps e som) e, durante a
//! transmissão, o menu do botão Tela.

use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _, WindowExt as _, h_flex,
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Div, ElementId, EventEmitter,
    InteractiveElement as _, IntoElement, ObjectFit, ParentElement as _, Render, RenderImage,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, StyledImage as _, Task,
    Window, div, img, prelude::FluentBuilder as _, px, rgb,
};

use super::Peep;
use crate::config::ScreenChoice;
use crate::room::{self, Candidate, HEIGHTS, Quality, RATES, Share, Source};
use crate::theme;

/// Um botão de escolha (resolução ou fps): o escolhido ganha a borda da cor principal.
pub(super) fn choice(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    enabled: bool,
    cx: &App,
) -> Button {
    let primary = cx.theme().primary;
    Button::new(id)
        .outline()
        .large()
        .label(label)
        .min_w(px(110.))
        .disabled(!enabled)
        .when(selected, |button| {
            button.border_2().border_color(primary).font_bold()
        })
}

/// Uma linha clicável do menu, alinhada à esquerda.
fn action(id: &'static str, text: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .px_2()
        .py_1p5()
        .rounded(px(6.))
        .cursor_pointer()
        .text_size(px(15.))
        .hover(|row| row.bg(rgb(theme::HOVER)))
        .child(text)
}

pub(super) fn heading(text: &'static str, cx: &App) -> Div {
    div()
        .text_size(px(14.))
        .font_semibold()
        .text_color(cx.theme().muted_foreground)
        .child(text)
}

/// A maior resolução permitida para a fonte, quando a escolhida passa dela, e o fps oferecido
/// mais perto do salvo.
pub(super) fn clamp(quality: Quality, source: Option<(u32, u32)>) -> Quality {
    let quality = quality.sane();
    let height = HEIGHTS
        .iter()
        .rev()
        .copied()
        .find(|&height| height <= quality.height && room::allowed(height, source))
        .unwrap_or(HEIGHTS[0]);
    Quality { height, ..quality }
}

/// Uma tela ou janela da lista, com a miniatura já pronta para desenhar.
struct Shown {
    source: Source,
    title: SharedString,
    size: (u32, u32),
    image: Arc<RenderImage>,
}

pub(super) enum ShareEvent {
    /// Compartilhar, com o nome do que foi escolhido (o seletor do sistema não diz) e a escolha
    /// do painel como a pessoa fez, antes de limitar pela fonte.
    Share(Share, Option<SharedString>, ScreenChoice),
    Cancel,
}

pub(super) struct SharePanel {
    /// `None` enquanto as miniaturas carregam. No Wayland não há lista: quem escolhe é o sistema.
    shown: Option<Vec<Shown>>,
    tab: usize,
    selected: Option<Source>,
    choice: ScreenChoice,
    _load: Option<Task<()>>,
}

impl EventEmitter<ShareEvent> for SharePanel {}

impl SharePanel {
    pub(super) fn new(choice: ScreenChoice, cx: &mut Context<Self>) -> Self {
        let load = (!room::portal()).then(|| {
            cx.spawn(async move |this, cx| {
                let found = cx.background_spawn(async { room::candidates() }).await;
                this.update(cx, |this, cx| {
                    this.shown = Some(found.into_iter().filter_map(shown).collect());
                    this.selected = this.first_in_tab();
                    cx.notify();
                })
                .ok();
            })
        });
        Self {
            shown: None,
            tab: 0,
            selected: None,
            choice,
            _load: load,
        }
    }

    fn tab_items(&self) -> impl Iterator<Item = &Shown> {
        let screens = self.tab == 1;
        self.shown
            .iter()
            .flatten()
            .filter(move |shown| matches!(shown.source, Source::Screen(_)) == screens)
    }

    fn first_in_tab(&self) -> Option<Source> {
        self.tab_items().next().map(|shown| shown.source)
    }

    fn selected(&self) -> Option<&Shown> {
        self.shown
            .iter()
            .flatten()
            .find(|shown| Some(shown.source) == self.selected)
    }

    /// Solta as texturas das miniaturas quando o painel fecha.
    pub(super) fn release(&mut self, window: &mut Window) {
        for shown in self.shown.take().into_iter().flatten() {
            window.drop_image(shown.image).ok();
        }
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        let (source, title, size) = match self.selected() {
            Some(shown) => (shown.source, Some(shown.title.clone()), Some(shown.size)),
            None if room::portal() => (Source::Portal, None, None),
            None => return,
        };
        let share = Share {
            source,
            quality: clamp(self.choice.quality, size),
            sound: self.choice.sound,
        };
        cx.emit(ShareEvent::Share(share, title, self.choice));
    }
}

fn shown(candidate: Candidate) -> Option<Shown> {
    // A própria janela do Peep não entra na lista.
    if candidate.title == "Peep" {
        return None;
    }
    let picture = candidate.thumbnail;
    let pixels = image::RgbaImage::from_raw(picture.width, picture.height, picture.bgra)?;
    Some(Shown {
        source: candidate.source,
        title: candidate.title.into(),
        size: candidate.size,
        image: Arc::new(RenderImage::new([image::Frame::new(pixels)])),
    })
}

impl Render for SharePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (primary, muted, radius) = (theme.primary, theme.muted_foreground, theme.radius_lg);
        let portal = room::portal();
        let size = self.selected().map(|shown| shown.size);
        let quality = clamp(self.choice.quality, size);
        let sources = (!portal).then(|| {
            let tabs = TabBar::new("abas")
                .underline()
                .selected_index(self.tab)
                .child(Tab::new().label("Aplicativos"))
                .child(Tab::new().label("Telas"))
                .on_click(cx.listener(|this, tab: &usize, _, cx| {
                    this.tab = *tab;
                    this.selected = this.first_in_tab();
                    cx.notify();
                }));
            let items: Vec<AnyElement> = self
                .tab_items()
                .map(|shown| {
                    let source = shown.source;
                    let selected = Some(source) == self.selected;
                    v_flex()
                        .id(SharedString::from(format!("fonte-{source:?}")))
                        .w(px(250.))
                        .gap_2()
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.selected = Some(source);
                            cx.notify();
                        }))
                        .child(
                            div()
                                .h(px(140.))
                                .rounded(radius)
                                .overflow_hidden()
                                .bg(rgb(theme::SURFACE))
                                .border_2()
                                .border_color(if selected {
                                    primary
                                } else {
                                    rgb(theme::HOVER).into()
                                })
                                .child(
                                    img(shown.image.clone())
                                        .size_full()
                                        .object_fit(ObjectFit::Contain),
                                ),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(px(14.))
                                .when(selected, |title| title.font_semibold())
                                .child(shown.title.clone()),
                        )
                        .into_any_element()
                })
                .collect();
            let note = |text: &'static str| {
                div()
                    .h(px(170.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(muted)
                    .child(text)
                    .into_any_element()
            };
            let grid = match &self.shown {
                None => note("Procurando janelas e telas"),
                Some(_) if items.is_empty() => note("Nada para compartilhar aqui"),
                Some(_) => div()
                    .id("fontes")
                    .max_h(px(360.))
                    .overflow_y_scroll()
                    .child(h_flex().flex_wrap().gap_5().children(items))
                    .into_any_element(),
            };
            v_flex().gap_4().child(tabs).child(grid)
        });
        let heights = HEIGHTS.map(|height| {
            choice(
                SharedString::from(format!("painel-{height}p")),
                format!("{height}p"),
                quality.height == height,
                room::allowed(height, size),
                cx,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.choice.quality.height = height;
                cx.notify();
            }))
        });
        let rates = RATES.map(|fps| {
            choice(
                SharedString::from(format!("painel-{fps}fps")),
                fps.to_string(),
                quality.fps == fps,
                true,
                cx,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.choice.quality.fps = fps;
                cx.notify();
            }))
        });
        let ready = portal || self.selected.is_some();
        v_flex()
            .gap_6()
            .children(sources)
            .child(
                h_flex()
                    .gap_12()
                    .items_start()
                    .child(
                        v_flex()
                            .gap_2()
                            .child(heading("Resolução", cx))
                            .child(h_flex().gap_2().children(heights)),
                    )
                    .child(
                        v_flex()
                            .gap_2()
                            .child(heading("Quadros por segundo", cx))
                            .child(h_flex().gap_2().children(rates)),
                    ),
            )
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        Switch::new("incluir-som")
                            .checked(self.choice.sound)
                            .label("Incluir som")
                            .on_click(cx.listener(|this, sound: &bool, _, cx| {
                                this.choice.sound = *sound;
                                cx.notify();
                            })),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("cancelar-tela")
                                    .outline()
                                    .large()
                                    .label("Cancelar")
                                    .on_click(
                                        cx.listener(|_, _, _, cx| cx.emit(ShareEvent::Cancel)),
                                    ),
                            )
                            .child(
                                Button::new("compartilhar")
                                    .primary()
                                    .large()
                                    .label("Compartilhar")
                                    .disabled(!ready)
                                    .on_click(cx.listener(|this, _, _, cx| this.confirm(cx))),
                            ),
                    ),
            )
    }
}

impl Peep {
    /// Tela: abre o painel, ou para a transmissão (o atalho).
    pub(super) fn toggle_screen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(room) = &self.room else {
            return;
        };
        if room.snapshot.as_ref().is_some_and(|s| s.sharing.is_some()) {
            if let Some(session) = &room.session {
                session.stop_share();
            }
        } else {
            self.open_share(window, cx);
        }
    }

    pub(super) fn toggle_camera(&mut self, window: &mut Window) {
        // Como o botão Câmera: só com a sala conectada.
        let Some(on) = self
            .room
            .as_ref()
            .and_then(|room| room.snapshot.as_ref())
            .filter(|snapshot| snapshot.link == room::Link::Connected)
            .map(|snapshot| !snapshot.camera)
        else {
            return;
        };
        // Sem câmera nenhuma o atalho não liga nada, como o botão apagado.
        if on && !self.has_camera {
            return;
        }
        if on {
            self.hold_preview(window);
        }
        if let Some(session) = self.room.as_ref().and_then(|room| room.session.as_ref()) {
            session.set_camera(on);
        }
    }

    /// O painel de compartilhar. Durante a transmissão, troca a janela ou tela no lugar.
    pub(super) fn open_share(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let connected = self.room.as_ref().is_some_and(|room| {
            room.snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.link == room::Link::Connected)
        });
        if !connected || window.has_active_dialog(cx) {
            return;
        }
        let panel = cx.new(|cx| SharePanel::new(self.config.screen_share, cx));
        let events = cx.subscribe_in(&panel, window, |this, panel, event, window, cx| {
            if let ShareEvent::Share(share, title, choice) = event {
                this.config.screen_share = *choice;
                this.save_soon(cx);
                if let Some(room) = &mut this.room {
                    room.share_title = title.clone();
                    if let Some(session) = &room.session {
                        session.share(*share);
                    }
                }
            }
            panel.update(cx, |panel, _| panel.release(window));
            window.close_dialog(cx);
        });
        let closing = panel.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let closing = closing.clone();
            dialog
                .title(
                    div()
                        .text_size(px(20.))
                        .font_semibold()
                        .child("Compartilhar tela"),
                )
                .w(px(860.))
                .on_close(move |_, window, cx| {
                    closing.update(cx, |panel, _| panel.release(window));
                })
                .child(panel.clone())
        });
        self._share = Some(events);
    }

    /// Trocar janela ou tela: no Wayland o seletor do sistema abre de novo.
    pub(super) fn switch_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if room::portal() {
            if let Some(session) = self.room.as_ref().and_then(|room| room.session.as_ref()) {
                session.repick();
            }
        } else {
            self.open_share(window, cx);
        }
    }

    /// Troca resolução e fps durante a transmissão, e guarda a escolha.
    pub(super) fn set_quality(&mut self, quality: Quality, cx: &mut Context<Self>) {
        self.config.screen_share.quality = quality;
        self.save_soon(cx);
        let Some(room) = &self.room else {
            return;
        };
        let sharing = room.snapshot.as_ref().and_then(|snapshot| snapshot.sharing);
        if let (Some(session), Some(sharing)) = (&room.session, sharing) {
            session.share(Share {
                quality,
                ..sharing.share
            });
        }
        cx.notify();
    }

    /// O menu do botão Tela durante a transmissão.
    pub(super) fn live_menu(&self, sharing: room::Sharing, cx: &mut Context<Self>) -> Div {
        let quality = sharing.share.quality;
        let title = self
            .room
            .as_ref()
            .and_then(|room| room.share_title.clone())
            .unwrap_or_else(|| "Sua tela".into());
        let background = cx.theme().background;
        let heights = HEIGHTS.map(|height| {
            choice(
                SharedString::from(format!("ao-vivo-{height}p")),
                format!("{height}p"),
                quality.height == height,
                room::allowed(height, sharing.size),
                cx,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.set_quality(Quality { height, ..quality }, cx)
            }))
        });
        let rates = RATES.map(|fps| {
            choice(
                SharedString::from(format!("ao-vivo-{fps}fps")),
                fps.to_string(),
                quality.fps == fps,
                true,
                cx,
            )
            .on_click(
                cx.listener(move |this, _, _, cx| this.set_quality(Quality { fps, ..quality }, cx)),
            )
        });
        let line = cx.theme().border;
        v_flex()
            .w(px(340.))
            .gap_4()
            .child(
                h_flex()
                    .justify_between()
                    .gap_2()
                    .child(div().truncate().font_semibold().child(title))
                    .child(super::live_badge("ao-vivo-meu".into(), background, &[])),
            )
            .child(
                v_flex()
                    .gap_2()
                    .child(heading("Resolução", cx))
                    .child(h_flex().gap_2().children(heights)),
            )
            .child(
                v_flex()
                    .gap_2()
                    .child(heading("Quadros por segundo", cx))
                    .child(h_flex().gap_2().children(rates)),
            )
            .child(
                v_flex()
                    .border_t_1()
                    .border_color(line)
                    .pt_2()
                    .child(action("trocar-fonte", "Trocar janela ou tela").on_click(
                        cx.listener(|this, _, window, cx| this.switch_source(window, cx)),
                    ))
                    .child(
                        action("parar-tela", "Parar transmissão")
                            .font_semibold()
                            .text_color(rgb(theme::LIVE))
                            .on_click(cx.listener(|this, _, _, _| {
                                if let Some(session) =
                                    this.room.as_ref().and_then(|room| room.session.as_ref())
                                {
                                    session.stop_share();
                                }
                            })),
                    ),
            )
    }
}
