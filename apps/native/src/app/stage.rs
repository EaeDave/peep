//! O centro da janela com uma sala aberta: a grade de quem está nela, ou o palco com a tela (ou
//! câmera) assistida grande e uma faixa embaixo com as outras. Em tela cheia, a faixa vira uma
//! coluna de câmeras num canto.

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::motion::{Presence, Transition, transition};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, StyledExt as _,
    h_flex, v_flex,
};
use gpui_kit::{
    Anchor, AnyElement, Context, Div, InteractiveElement as _, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, ObjectFit, ParentElement as _, Pixels, Point, SharedString,
    Size, StatefulInteractiveElement as _, Styled as _, StyledImage as _, Window, div, img, point,
    prelude::FluentBuilder as _, px, rgb, size,
};

use super::{
    Active, Back, Face, Peep, ToggleCameras, ToggleFullscreen, ToggleSidebar, avatar, column,
    column_cameras, faces, live_badge, my_column_camera, people, tint,
};
use crate::config::Corner;
use crate::music;
use crate::room::{Feed, Link};
use crate::theme;

const GAP: Pixels = theme::SPACE_MD;
const MARGIN: Pixels = theme::SPACE_XL;
/// Bloco da faixa embaixo do palco.
const STRIP_TILE: Size<Pixels> = Size {
    width: px(130.),
    height: px(73.),
};
const STRIP_PAD: Pixels = theme::SPACE_SM;
const COLUMN_GAP: Pixels = theme::SPACE_SM;
/// A altura da linha do "+N" embaixo da coluna.
const MORE: Pixels = theme::HEIGHT_MD;
/// Da coluna às bordas. Em cima e embaixo mais longe, para não cobrir os controles.
const COLUMN_MARGIN: Point<Pixels> = Point {
    x: px(16.),
    y: px(56.),
};

/// A coluna de câmeras da tela cheia sendo arrastada.
pub(super) struct ColumnDrag {
    /// Onde o mouse pegou, a partir do canto de cima à esquerda da coluna.
    grab: Point<Pixels>,
    /// O canto de cima à esquerda da coluna agora.
    at: Point<Pixels>,
    size: Size<Pixels>,
}

/// O canto de cima à esquerda de uma coluna de `column` no canto `corner` de `area`.
fn corner_origin(corner: Corner, area: Size<Pixels>, column: Size<Pixels>) -> Point<Pixels> {
    let left = matches!(corner, Corner::TopLeft | Corner::BottomLeft);
    let top = matches!(corner, Corner::TopLeft | Corner::TopRight);
    point(
        if left {
            COLUMN_MARGIN.x
        } else {
            area.width - column.width - COLUMN_MARGIN.x
        },
        if top {
            COLUMN_MARGIN.y
        } else {
            area.height - column.height - COLUMN_MARGIN.y
        },
    )
}

/// O canto mais perto da coluna solta em `at`: o centro dela contra o centro da tela.
fn nearest(at: Point<Pixels>, column: Size<Pixels>, area: Size<Pixels>) -> Corner {
    let left = at.x + column.width / 2. < area.width / 2.;
    let top = at.y + column.height / 2. < area.height / 2.;
    match (top, left) {
        (true, true) => Corner::TopLeft,
        (true, false) => Corner::TopRight,
        (false, true) => Corner::BottomLeft,
        (false, false) => Corner::BottomRight,
    }
}

/// Colunas e linhas da grade: 3 colunas até 9 blocos, 4 até 16, 5 até 25.
fn grid(count: usize) -> (usize, usize) {
    let columns = (1..=5)
        .find(|columns| columns * columns >= count)
        .unwrap_or(5);
    (columns, count.div_ceil(columns).max(1))
}

/// O maior bloco 16:9 que deixa `count` blocos caberem em `area` sem rolar.
fn tile(area: Size<Pixels>, count: usize) -> Size<Pixels> {
    let (columns, rows) = grid(count);
    let wide = (area.width - MARGIN * 2. - GAP * (columns - 1) as f32) / columns as f32;
    let tall = (area.height - MARGIN * 2. - GAP * (rows - 1) as f32) / rows as f32;
    // Sem mínimo: 25 pessoas em janela pequena ainda cabem, só que menores.
    let width = wide.min(tall * (16. / 9.)).min(px(640.)).max(px(1.));
    size(width, width * (9. / 16.))
}

/// O maior retângulo com a proporção `aspect` (largura sobre altura) dentro de `area`: o tamanho
/// em que o vídeo do palco aparece.
fn fit(area: Size<Pixels>, aspect: f32) -> Size<Pixels> {
    let width = area.width.min(area.height * aspect);
    size(width, width / aspect)
}

/// Um bloco da grade ou da faixa.
enum Tile {
    Person(Face),
    /// A tela que a pessoa transmite; a minha é o bloco Tua tela.
    Screen(Face),
}

/// Por cima da prévia da minha tela com a janela sem foco: o último quadro, escurecido.
fn paused() -> Div {
    v_flex()
        .absolute()
        .inset_0()
        .items_center()
        .justify_center()
        .gap_1()
        .p_2()
        .bg(tint(theme::BLACK, 0.6))
        .text_center()
        .text_size(theme::TEXT_SECONDARY)
        .child(div().font_semibold().child("A transmissão continua."))
        .child("Prévia pausada para economizar.")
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
                    .active(theme::sink)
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
                        .text_size(theme::TEXT_BADGE)
                        .font_bold()
                        .child(if unread > 99 {
                            "99+".to_string()
                        } else {
                            unread.to_string()
                        }),
                )
            })
    }

    /// `area` é o espaço do palco, sem a barra do topo. Em tela cheia (`full`) não há barra nem
    /// faixa, e os controles somem quando o mouse para.
    pub(super) fn stage(
        &self,
        area: Size<Pixels>,
        full: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let Some(room) = &self.room else {
            return div();
        };
        let private = self.private_of(&room.code).is_some();
        let watching = Presence::new("assistindo", room.watching.is_some())
            .transition(theme::motion(theme::MOTION))
            .sample(window, cx)
            .progress;
        let controls = Presence::new("controles", !full || self.controls_shown())
            .transition(theme::motion(theme::MOTION))
            .sample(window, cx)
            .progress;
        let body = match room.snapshot.as_ref() {
            Some(snapshot) if snapshot.link != Link::Connecting => {
                // shortcut: mostra só as 25 primeiras pessoas; paginar quando uma sala passar disso.
                // O Peep Music aparece na lateral, não na grade.
                let mut faces = faces(&snapshot.members);
                faces.retain(|face| face.identity != music::BOT);
                let screens = faces
                    .iter()
                    .filter(|face| face.screen)
                    .cloned()
                    .map(Tile::Screen);
                let tiles: Vec<Tile> = faces
                    .iter()
                    .cloned()
                    .map(Tile::Person)
                    .take(25)
                    // As telas ao vivo aparecem sempre, mesmo numa sala cheia.
                    .chain(screens)
                    .collect();
                let content = match &room.watching {
                    Some(key) => self
                        .watching(room, key, tiles, area, full, controls, window, cx)
                        .opacity(watching),
                    None => self
                        .grid(tiles, area, window, cx)
                        .opacity(1. - watching)
                        .when(full, |grid| {
                            grid.child(
                                h_flex()
                                    .absolute()
                                    .bottom_3()
                                    .right_3()
                                    .opacity(controls)
                                    .child(self.fullscreen_button("tela-cheia-grade", full, cx)),
                            )
                        }),
                };
                content.when(snapshot.link == Link::Reconnecting, |content| {
                    content.child(
                        h_flex()
                            .absolute()
                            .top_3()
                            .left_0()
                            .right_0()
                            .justify_center()
                            .child(waiting("Reconectando", muted)),
                    )
                })
            }
            _ => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(waiting("Conectando", muted)),
        };
        let body = div()
            .id("corpo")
            .relative()
            .flex_1()
            .min_h_0()
            .bg(rgb(theme::DEEP))
            .when(full, |body| {
                body.on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                    // Soltou fora da janela: o mouse_up não chega aqui.
                    if event.pressed_button != Some(MouseButton::Left) {
                        this.drop_column(area, cx);
                    } else if let Some(drag) = &mut this.column_drag {
                        drag.at = event.position - drag.grab;
                        cx.notify();
                    }
                    this.poke(cx)
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| this.drop_column(area, cx)),
                )
            })
            .child(body.size_full());
        if full {
            return v_flex().child(body);
        }
        let bar = h_flex()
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
                Icon::new(if private {
                    IconName::Lock
                } else {
                    IconName::Volume2
                })
                .small()
                .text_color(muted),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(theme::TEXT_TITLE)
                    .font_bold()
                    .child(room.label.clone()),
            )
            .children(
                room.snapshot
                    .as_ref()
                    .filter(|snapshot| snapshot.link != Link::Connecting)
                    .map(|snapshot| {
                        div()
                            .flex_shrink_0()
                            .text_size(theme::TEXT_SECONDARY)
                            .text_color(muted)
                            .child(match people(&faces(&snapshot.members)) {
                                1 => "1 pessoa".to_owned(),
                                count => format!("{count} pessoas"),
                            })
                    }),
            )
            .child(div().flex_1())
            .children(self.update_ready_button(cx))
            .child(
                Button::new("convite")
                    .active(theme::sink)
                    .ghost()
                    .icon(if self.copied.is_some() {
                        Icon::new(IconName::Check).text_color(rgb(theme::SPEAKING))
                    } else {
                        Icon::new(IconName::UserPlus)
                    })
                    .tooltip(if self.copied.is_some() {
                        "Link copiado"
                    } else {
                        "Copiar link"
                    })
                    // A sala aberta só tem link depois que alguém entrou de fato.
                    .disabled(!self.in_room())
                    .on_click(cx.listener(|this, _, window, cx| this.copy_invite(window, cx))),
            )
            .when(private, |bar| {
                bar.child(
                    Button::new("trocar-link")
                        .active(theme::sink)
                        .ghost()
                        .icon(Icon::new(IconName::RefreshCw))
                        .tooltip("Trocar link")
                        .on_click(cx.listener(|this, _, window, cx| this.new_link(window, cx))),
                )
            })
            .when(!self.chat_open, |bar| {
                let peep = cx.weak_entity();
                bar.children(room.music.as_ref().and_then(|music| {
                    music::pill(
                        music,
                        move |_, cx| {
                            peep.update(cx, |this, cx| this.toggle_chat(cx)).ok();
                        },
                        cx,
                    )
                }))
            })
            .child(self.chat_button(cx))
            .child(self.fullscreen_button("tela-cheia", full, cx));
        v_flex().child(bar).child(body)
    }

    /// Solta a coluna de câmeras: ela vai para o canto mais perto, que fica salvo.
    fn drop_column(&mut self, area: Size<Pixels>, cx: &mut Context<Self>) {
        let Some(drag) = self.column_drag.take() else {
            return;
        };
        let corner = nearest(drag.at, drag.size, area);
        if corner != self.config.cameras_corner {
            self.config.cameras_corner = corner;
            self.save_soon(cx);
        }
        cx.notify();
    }

    /// A coluna de câmeras no canto da tela cheia: até 3 blocos dos outros, a minha câmera por
    /// último e "+N" com as outras, que sai da tela cheia. Arrastar leva a outro canto.
    fn camera_column(
        &self,
        room: &Active,
        area: Size<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let snapshot = room.snapshot.as_ref()?;
        let mine = my_column_camera(snapshot, room.watching.as_ref());
        if room.column.is_empty() && mine.is_none() {
            return None;
        }
        let rest = column_cameras(snapshot, room.watching.as_ref()).count() - room.column.len();
        let width = px(column::width(area.width.as_f32()));
        let tile = size(width, width * (9. / 16.));
        let blocks: Vec<AnyElement> = room
            .column
            .iter()
            .filter_map(|identity| snapshot.members.iter().find(|m| &m.identity == identity))
            .chain(mine)
            .map(|member| self.person_tile(&Face::from(member), tile, window, cx))
            .collect();
        let count = blocks.len() as f32;
        let height = tile.height * count
            + COLUMN_GAP * (count - 1.)
            + if rest > 0 { COLUMN_GAP + MORE } else { px(0.) };
        let column = size(width, height);
        // Arrastando, segue o mouse na hora; solta, desliza até o canto.
        let (target, policy) = match &self.column_drag {
            Some(drag) => (drag.at, Transition::new(Duration::ZERO)),
            None => (
                corner_origin(self.config.cameras_corner, area, column),
                theme::motion(theme::MOTION_PANEL),
            ),
        };
        let at = transition("coluna-cameras", target, policy, window, cx);
        Some(
            v_flex()
                .id("coluna-cameras")
                .absolute()
                .left(at.x)
                .top(at.y)
                .w(width)
                .gap(COLUMN_GAP)
                .cursor_move()
                .children(blocks)
                .when(rest > 0, |column| {
                    column.child(
                        h_flex().h(MORE).justify_center().child(
                            // Fundo opaco: o botão é translúcido e some sobre vídeo claro.
                            // Apertar o +N não começa a arrastar a coluna.
                            div()
                                .rounded(cx.theme().radius)
                                .bg(rgb(theme::DEEP))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .child(
                                    Button::new("mais-cameras")
                                        .active(theme::sink)
                                        .small()
                                        .label(format!("+{rest}"))
                                        .tooltip("Ver todas fora da tela cheia")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.toggle_fullscreen(window, cx)
                                        })),
                                ),
                        ),
                    )
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        this.column_drag = Some(ColumnDrag {
                            grab: event.position - at,
                            at,
                            size: column,
                        });
                        cx.notify();
                    }),
                )
                .into_any_element(),
        )
    }

    fn fullscreen_button(&self, id: &'static str, full: bool, cx: &mut Context<Self>) -> Button {
        let button = Button::new(id).active(theme::sink).ghost();
        let button = if full {
            button
                .icon(Icon::new(IconName::Minimize))
                .tooltip_with_action("Sair da tela cheia", &Back, Some("Sala"))
        } else {
            button
                .icon(Icon::new(IconName::Maximize))
                .tooltip_with_action("Tela cheia", &ToggleFullscreen, Some("Sala"))
        };
        button.on_click(cx.listener(|this, _, window, cx| this.toggle_fullscreen(window, cx)))
    }

    /// Todos os blocos, em linhas centradas.
    fn grid(
        &self,
        tiles: Vec<Tile>,
        area: Size<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let size = tile(area, tiles.len());
        let (columns, _) = grid(tiles.len());
        let mut blocks: Vec<AnyElement> = tiles
            .iter()
            .map(|tile| match tile {
                Tile::Person(face) => self.person_tile(face, size, window, cx),
                Tile::Screen(face) => self.screen_tile(face, size, false, window, cx),
            })
            .collect();
        // Linhas montadas aqui, não por quebra automática: arredondamento de pixel jogava o
        // último bloco de uma linha cheia para a linha de baixo.
        let mut rows = Vec::new();
        while !blocks.is_empty() {
            let rest = blocks.split_off(columns.min(blocks.len()));
            rows.push(h_flex().justify_center().gap(GAP).children(blocks));
            blocks = rest;
        }
        div()
            .flex()
            .items_center()
            .justify_center()
            .child(v_flex().gap(GAP).children(rows))
    }

    /// Uma pessoa: a câmera, se estiver ligada, senão as iniciais.
    fn person_tile(
        &self,
        face: &Face,
        size: Size<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let radius = theme::RADIUS_TILE;
        let ring = transition(
            (face.identity.clone(), "bloco"),
            if face.speaking { 1. } else { 0. },
            theme::speaking_motion(face.speaking),
            window,
            cx,
        );
        let enter = Presence::new((face.identity.clone(), "entra"), true)
            .transition(theme::motion(theme::MOTION))
            .sample(window, cx)
            .progress;
        let camera = self.camera(face, size, window);
        // O nome numa pílula com o microfone dentro; clicar abre o cartão da pessoa.
        let mic_off = !face.mic || face.deafened;
        let pill = h_flex()
            .gap_2()
            .child(div().min_w_0().truncate().child(face.name.clone()))
            .child(
                Icon::new(if mic_off {
                    IconName::MicOff
                } else {
                    IconName::Mic
                })
                .small(),
            )
            .when(face.deafened, |pill| {
                pill.child(Icon::new(IconName::HeadphoneOff).small())
            });
        let pill = match &self.room {
            Some(open) => {
                let trigger = Button::new(SharedString::from(format!("nome-{}", face.identity)))
                    .active(theme::sink)
                    .ghost()
                    .h(theme::HEIGHT_SM)
                    .px_3()
                    .rounded_full()
                    .bg(tint(theme::BLACK, 0.45))
                    .text_size(theme::TEXT_SECONDARY)
                    .font_semibold()
                    .child(pill);
                let id = SharedString::from(format!("cartao-bloco-{}", face.identity));
                self.person_card(id, face, open, Anchor::BottomLeft, trigger, cx)
            }
            None => name_label(face.name.clone()).into_any_element(),
        };
        div()
            .relative()
            .w(size.width)
            .h(size.height)
            .flex()
            .items_center()
            .justify_center()
            .rounded(radius)
            .bg(rgb(theme::SURFACE))
            .shadow(super::halo(
                theme::SPEAKING,
                theme::HALO_TILE * ring,
                px(4.),
            ))
            .opacity(enter)
            .map(|tile| match camera {
                Some(camera) => tile.child(camera.rounded(radius)),
                None => tile.child(avatar(
                    &face.name,
                    &face.emoji,
                    (size.height * 0.32).clamp(px(36.), px(96.)),
                )),
            })
            .child(
                h_flex()
                    .absolute()
                    .left_3()
                    .right_3()
                    .bottom_3()
                    .child(pill),
            )
            // Por cima do vídeo, para o anel de quem fala não ficar escondido.
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(radius)
                    .border_2()
                    .border_color(tint(theme::SPEAKING, ring)),
            )
            .into_any_element()
    }

    /// O vídeo da câmera de `face` cobrindo um bloco de `size`, quando já chegou um quadro.
    fn camera(&self, face: &Face, size: Size<Pixels>, window: &Window) -> Option<gpui_kit::Img> {
        let video = self.video(&face.identity, Feed::Camera)?;
        video.set_size(size, window);
        let image = video.image()?;
        Some(
            img(image)
                .absolute()
                .inset_0()
                .size_full()
                .object_fit(ObjectFit::Cover),
        )
    }

    /// A tela que alguém transmite, com o botão de assistir. `small` é o bloco da faixa.
    fn screen_tile(
        &self,
        face: &Face,
        size: Size<Pixels>,
        small: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if face.me {
            return self.my_screen_tile(face, size, small, window, cx);
        }
        let radius = theme::RADIUS_TILE;
        let identity = face.identity.to_string();
        let watch = Button::new(SharedString::from(format!("assistir-{}", face.identity)))
            .active(theme::sink)
            .label("Assistir")
            .on_click(cx.listener(move |this, _, _, cx| {
                this.watch(Some((identity.clone(), Feed::Screen)), cx)
            }));
        div()
            .relative()
            .w(size.width)
            .h(size.height)
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(radius)
            .bg(rgb(theme::HOVER))
            .child(if small {
                watch.primary().outline().small()
            } else {
                watch.primary().h(theme::HEIGHT_MD).px_6().font_semibold()
            })
            .child(div().absolute().top_3().left_3().child(live_badge(
                SharedString::from(format!("ao-vivo-{}", face.identity)),
                true,
                &face.viewers,
            )))
            .when(!small, |tile| {
                tile.child(
                    h_flex()
                        .absolute()
                        .left_3()
                        .right_3()
                        .bottom_2()
                        .child(name_label(format!("Tela de {}", face.name).into())),
                )
            })
            .into_any_element()
    }

    /// O bloco Tua tela: a prévia da minha própria tela, sem passar pela sala. Clicar abre no
    /// palco.
    fn my_screen_tile(
        &self,
        face: &Face,
        tile: Size<Pixels>,
        small: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let radius = theme::RADIUS_TILE;
        let pause = !window.is_window_active();
        let video = self.video(&face.identity, Feed::Screen);
        if let Some(video) = video {
            video.set_rate(15);
            video.set_size(if pause { size(px(0.), px(0.)) } else { tile }, window);
        }
        let image = video.and_then(|video| video.image());
        let key = (face.identity.to_string(), Feed::Screen);
        div()
            .id(SharedString::from(if small {
                "tua-tela-faixa"
            } else {
                "tua-tela"
            }))
            .relative()
            .w(tile.width)
            .h(tile.height)
            .flex_shrink_0()
            .overflow_hidden()
            .rounded(radius)
            .bg(rgb(theme::BLACK))
            .cursor_pointer()
            .when_some(image, |tile, image| {
                tile.child(
                    img(image)
                        .size_full()
                        .rounded(radius)
                        .object_fit(ObjectFit::Contain),
                )
            })
            .when(pause && !small, |tile| tile.child(paused()))
            .when(pause && small, |tile| {
                tile.child(div().absolute().inset_0().bg(tint(theme::BLACK, 0.6)))
            })
            .child(div().absolute().top_3().left_3().child(live_badge(
                SharedString::from(format!("ao-vivo-{}", face.identity)),
                true,
                &face.viewers,
            )))
            .child(
                h_flex()
                    .absolute()
                    .left_3()
                    .right_3()
                    .bottom_3()
                    .child(name_label("Tua tela".into())),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.watch(Some(key.clone()), cx)))
            .into_any_element()
    }

    /// O palco: o vídeo assistido grande sobre preto e, fora da tela cheia, a faixa com as outras
    /// telas e as câmeras.
    #[allow(clippy::too_many_arguments)]
    fn watching(
        &self,
        room: &Active,
        key: &(String, Feed),
        tiles: Vec<Tile>,
        area: Size<Pixels>,
        full: bool,
        controls: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = cx.theme();
        let (background, radius) = (theme.background, theme::RADIUS_TILE);
        let (identity, feed) = key;
        // A faixa: as telas e depois as câmeras que não estão no palco, a minha por último.
        let strip: Vec<AnyElement> = if full {
            Vec::new()
        } else {
            let (screens, mut people): (Vec<&Tile>, Vec<&Tile>) = tiles
                .iter()
                .partition(|tile| matches!(tile, Tile::Screen(_)));
            people.sort_by_key(|tile| matches!(tile, Tile::Person(face) if face.me));
            screens
                .into_iter()
                .chain(people)
                .filter_map(|tile| match tile {
                    Tile::Screen(face)
                        if !(*feed == Feed::Screen
                            && face.identity.as_ref() == identity.as_str()) =>
                    {
                        Some(self.screen_tile(face, STRIP_TILE, true, window, cx))
                    }
                    Tile::Person(face)
                        if face.camera
                            && !(*feed == Feed::Camera
                                && face.identity.as_ref() == identity.as_str()) =>
                    {
                        let camera = self.camera(face, STRIP_TILE, window)?;
                        let key = (face.identity.to_string(), Feed::Camera);
                        Some(
                            div()
                                .id(SharedString::from(format!("faixa-{}", face.identity)))
                                .relative()
                                .w(STRIP_TILE.width)
                                .h(STRIP_TILE.height)
                                .flex_shrink_0()
                                .overflow_hidden()
                                .rounded(radius)
                                .bg(rgb(theme::SURFACE))
                                .cursor_pointer()
                                .child(camera.rounded(radius))
                                .child(
                                    div()
                                        .absolute()
                                        .left_2()
                                        .bottom_1()
                                        .right_2()
                                        .child(name_label(face.name.clone())),
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.watch(Some(key.clone()), cx)
                                }))
                                .into_any_element(),
                        )
                    }
                    _ => None,
                })
                .collect()
        };
        let strip_height = if strip.is_empty() {
            px(0.)
        } else {
            STRIP_TILE.height + STRIP_PAD * 2.
        };
        let face = tiles.iter().find_map(|tile| match tile {
            Tile::Person(face) if face.identity.as_ref() == identity.as_str() => Some(face.clone()),
            _ => None,
        });
        let screen = *feed == Feed::Screen;
        // A minha própria tela no palco: a prévia a 30 fps, pausada com a janela sem foco.
        let mine = screen && face.as_ref().is_some_and(|face| face.me);
        let pause = mine && !window.is_window_active();
        let video = self.video(identity, *feed);
        let image = video.and_then(|video| video.image());
        // O tamanho que o vídeo ocupa: com a proporção do quadro que chegou, senão 16:9.
        let aspect = image.as_ref().map_or(16. / 9., |image| {
            let frame = image.size(0);
            frame.width.0 as f32 / frame.height.0.max(1) as f32
        });
        if let Some(video) = video {
            if mine {
                video.set_rate(30);
            }
            let shown = fit(size(area.width, area.height - strip_height), aspect);
            video.set_size(if pause { size(px(0.), px(0.)) } else { shown }, window);
        }
        let chip = h_flex()
            .absolute()
            .top_3()
            .left_3()
            .gap_1()
            .opacity(controls)
            .child(
                h_flex()
                    .h(theme::HEIGHT_MD)
                    .pl_1()
                    .pr_2()
                    .gap_2()
                    .rounded_full()
                    .bg(tint(theme::SURFACE, 0.85))
                    .when_some(face.as_ref(), |chip, face| {
                        chip.child(avatar(&face.name, &face.emoji, theme::AVATAR_ROW))
                            .child(name_label(face.name.clone()))
                    })
                    .when(screen, |chip| {
                        let viewers = face.as_ref().map_or(&[][..], |face| &face.viewers);
                        chip.child(live_badge(
                            SharedString::from(format!("ao-vivo-palco-{identity}")),
                            true,
                            viewers,
                        ))
                    }),
            )
            .child(
                Button::new("voltar-grade")
                    .active(theme::sink)
                    .ghost()
                    .small()
                    .icon(Icon::new(IconName::Close))
                    // Em tela cheia o Esc sai dela antes: o atalho só vale fora.
                    .map(|button| {
                        if full {
                            button.tooltip("Voltar para a grade")
                        } else {
                            button.tooltip_with_action("Voltar para a grade", &Back, Some("Sala"))
                        }
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.watch(None, cx))),
            );
        let volume = face
            .as_ref()
            .filter(|_| screen)
            .and_then(|face| self.volume(room, face, true, cx))
            .map(|slider| {
                Popover::new("volume-transmissao")
                    .anchor(Anchor::BottomRight)
                    .trigger(
                        Button::new("abrir-volume-transmissao")
                            .active(theme::sink)
                            .ghost()
                            .icon(Icon::new(IconName::Volume2))
                            .tooltip("Volume da transmissão"),
                    )
                    .child(div().w(px(220.)).child(slider))
            });
        let fullscreen = self.fullscreen_button("tela-cheia-palco", full, cx);
        let on = self.config.fullscreen_cameras;
        let cameras = full.then(|| {
            Button::new("cameras")
                .active(theme::sink)
                .ghost()
                .selected(on)
                .icon(Icon::new(IconName::Video))
                .tooltip_with_action(
                    if on {
                        "Esconder as câmeras"
                    } else {
                        "Mostrar as câmeras"
                    },
                    &ToggleCameras,
                    Some("Sala"),
                )
                .on_click(cx.listener(|this, _, window, cx| this.toggle_cameras(window, cx)))
        });
        let column = if full && on {
            self.camera_column(room, area, window, cx)
        } else {
            None
        };
        let stage = div()
            .relative()
            .flex_1()
            .min_h_0()
            .bg(rgb(theme::BLACK))
            .when_some(image, |stage, image| {
                stage.child(img(image).size_full().object_fit(ObjectFit::Contain))
            })
            .when(pause, |stage| stage.child(paused()))
            .when(
                video.is_some_and(|video| video.image().is_none()),
                |stage| {
                    stage.child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(Spinner::new()),
                    )
                },
            )
            .child(chip)
            .child(
                h_flex()
                    .absolute()
                    .bottom_3()
                    .right_3()
                    .gap_1()
                    .opacity(controls)
                    .children(volume)
                    .children(cameras)
                    .child(fullscreen),
            )
            .children(column);
        v_flex().child(stage).when(!strip.is_empty(), |stage| {
            stage.child(
                h_flex()
                    .h(strip_height)
                    .flex_shrink_0()
                    .justify_center()
                    .gap_3()
                    .p(STRIP_PAD)
                    .bg(background)
                    .children(strip),
            )
        })
    }
}

fn waiting(label: &'static str, muted: gpui_kit::Hsla) -> Div {
    h_flex()
        .gap_2()
        .text_color(muted)
        .child(Spinner::new().small())
        .child(label)
}

/// O nome no canto de um bloco, legível também sobre vídeo.
fn name_label(name: SharedString) -> Div {
    div()
        .min_w_0()
        .truncate()
        .px_3()
        .py(px(3.))
        .rounded_full()
        .bg(tint(theme::BLACK, 0.45))
        .text_size(theme::TEXT_SECONDARY)
        .font_semibold()
        .child(name)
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

    #[test]
    fn dropped_column_snaps_to_the_nearest_corner_and_back_to_its_place() {
        let area = size(px(1920.), px(1080.));
        let column = size(px(230.), px(400.));
        let corners = [
            Corner::TopLeft,
            Corner::TopRight,
            Corner::BottomLeft,
            Corner::BottomRight,
        ];
        for corner in corners {
            assert_eq!(
                nearest(corner_origin(corner, area, column), column, area),
                corner
            );
        }
        // Solta com o centro um pouco à esquerda e acima do meio da tela.
        let at = point(px(960. - 116.), px(540. - 201.));
        assert_eq!(nearest(at, column, area), Corner::TopLeft);
        assert_eq!(
            corner_origin(Corner::BottomRight, area, column),
            point(px(1920. - 230. - 16.), px(1080. - 400. - 56.))
        );
    }

    #[test]
    fn stage_video_fills_one_side_and_keeps_its_shape() {
        let wide = 16. / 9.;
        // Palco mais largo que 16:9: a altura manda, sobra preto dos lados.
        assert_eq!(
            fit(size(px(1040.), px(500.)), wide),
            size(px(500. * wide), px(500.))
        );
        // Palco alto (janela em meia tela): a largura manda.
        let tall = fit(size(px(600.), px(800.)), wide);
        assert_eq!(tall.width, px(600.));
        assert!((tall.height.as_f32() - 337.5).abs() < 0.01);
        // Tela 4:3 num palco 16:9.
        assert_eq!(
            fit(size(px(1600.), px(900.)), 4. / 3.),
            size(px(1200.), px(900.))
        );
    }
}
