//! A lateral: servidor, salas com quem está em cada uma, a sala aberta e o painel da pessoa.

use gpui_kit::assets::IconName;
use gpui_kit::base::motion::transition;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::skeleton::Skeleton;
use gpui_kit::component::slider::Slider;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, StyledExt as _,
    WindowExt as _, h_flex, v_flex,
};
use gpui_kit::{
    Anchor, AnyElement, App, Context, Div, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px, rgb,
};

use super::{Active, BAR, Face, Peep, RAIL, SIDEBAR, Section, avatar, live_badge, tint};
use crate::api::{self, Room};
use crate::room::Link;
use crate::theme;
use crate::update::{self, UpdateState};

impl Peep {
    pub(super) fn sidebar(
        &self,
        rail: bool,
        appear: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = cx.theme();
        let (muted, line) = (theme.muted_foreground, theme.sidebar_border);
        let (sidebar, foreground) = (theme.sidebar, theme.sidebar_foreground);
        let name = self.server_name.clone();
        let rooms: AnyElement = match &self.server {
            None => v_flex()
                .gap_3()
                .p_2()
                .children(
                    (0..3).map(|row| Skeleton::new().h(px(14.)).w(px(72. + 28. * row as f32))),
                )
                .into_any_element(),
            Some(Err(error)) => div()
                .p_2()
                .text_size(px(13.))
                .text_color(muted)
                .child(match error {
                    api::Error::Key => "Chave recusada",
                    api::Error::Offline | api::Error::Missing => "Servidor não respondeu",
                })
                .into_any_element(),
            Some(Ok(server)) => {
                // A sala recém-criada só entra na lista na próxima consulta: aparece já.
                let unlisted = self
                    .room
                    .as_ref()
                    .filter(|open| !server.rooms.iter().any(|room| room.code == open.code))
                    .map(|open| Room {
                        code: open.code.clone(),
                        name: String::new(),
                        fixed: false,
                        people: Vec::new(),
                    });
                let blocks: Vec<_> = server
                    .rooms
                    .iter()
                    .chain(unlisted.as_ref())
                    .map(|room| self.room_block(room, rail, window, cx))
                    .collect();
                v_flex()
                    .gap_1()
                    .opacity(appear)
                    .children(blocks)
                    .into_any_element()
            }
        };
        // Botão de verdade: entra no Tab e abre com Enter. O menu troca entre os servidores
        // salvos e põe o botão dentro de outro elemento: a altura vem escrita, sem a borda.
        let server = Button::new("servidor")
            .ghost()
            .w_full()
            .h(BAR - px(1.))
            .rounded_none();
        let saved: Vec<_> = self
            .config
            .servers
            .iter()
            .map(|saved| {
                let current = self.config.is_current(&saved.api_url);
                (saved.api_url.clone(), saved.label().to_string(), current)
            })
            .collect();
        let peep = cx.entity().downgrade();
        let menu = move |menu: PopupMenu, _: &mut Window, _: &mut Context<PopupMenu>| {
            let item =
                |label: &'static str, act: fn(&mut Peep, &mut Window, &mut Context<Peep>)| {
                    let peep = peep.clone();
                    PopupMenuItem::new(label).on_click(
                        move |_, window: &mut Window, cx: &mut App| {
                            peep.update(cx, |this, cx| act(this, window, cx)).ok();
                        },
                    )
                };
            let mut menu = menu.min_w(px(220.));
            for (url, label, current) in &saved {
                let (peep, url) = (peep.clone(), url.clone());
                menu = menu.item(
                    // O nome vem do servidor e pode repetir: o endereço desempata.
                    PopupMenuItem::new(format!("{label} · {}", crate::config::host(&url)))
                        .checked(*current)
                        .on_click(move |_, _: &mut Window, cx: &mut App| {
                            peep.update(cx, |this, cx| this.switch_server(&url, cx))
                                .ok();
                        }),
                );
            }
            menu.separator()
                .item(item("Gerenciar servidores", |this, window, cx| {
                    this.open_settings(Section::Servers, window, cx)
                }))
                .item(item("Conectar a um servidor", |this, window, cx| {
                    this.open_connect(window, cx)
                }))
        };
        let create = Button::new("criar-sala")
            .ghost()
            .xsmall()
            .icon(Icon::new(IconName::Plus))
            .tooltip("Criar sala")
            .on_click(cx.listener(|this, _, window, cx| this.create(window, cx)));
        v_flex()
            .w(if rail { RAIL } else { SIDEBAR })
            .h_full()
            .bg(sidebar)
            .text_color(foreground)
            .child(
                v_flex()
                    .h(BAR)
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(line)
                    .child(
                        if rail {
                            server.child(avatar(&name, px(30.)))
                        } else {
                            server.px_4().dropdown_caret(true).child(
                                div()
                                    .flex_1()
                                    .truncate()
                                    .text_left()
                                    .text_size(px(15.))
                                    .font_semibold()
                                    .child(name),
                            )
                        }
                        .dropdown_menu(menu),
                    ),
            )
            .child(
                v_flex()
                    .id("salas")
                    .flex_1()
                    .overflow_y_scroll()
                    .p_2()
                    .child(if rail {
                        h_flex().justify_center().pb_1().child(create)
                    } else {
                        h_flex()
                            .justify_between()
                            .pl_2()
                            .pb_1()
                            .text_size(px(12.))
                            .font_semibold()
                            .text_color(muted)
                            .child("Salas")
                            .child(create)
                    })
                    .child(rooms),
            )
            .when_some(self.room.as_ref(), |sidebar, room| {
                sidebar.child(self.connected(room, rail, cx))
            })
            .child(self.user(rail, cx))
    }

    /// Uma sala da lista e quem está nela. A sala aberta mostra as pessoas como o motor vê, ao
    /// vivo; as outras, como a última consulta trouxe.
    fn room_block(
        &self,
        room: &Room,
        rail: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let open = self.room.as_ref().filter(|open| open.code == room.code);
        let faces: Vec<Face> = match open.and_then(|open| open.snapshot.as_ref()) {
            Some(snapshot) => snapshot.members.iter().map(Face::from).collect(),
            None => room.people.iter().map(Face::from).collect(),
        };
        let code = room.code.clone();
        let enter = Button::new(SharedString::from(format!("sala-{}", room.code)))
            .ghost()
            .selected(open.is_some())
            .on_click(cx.listener(move |this, _, _, cx| this.enter(code.clone(), cx)));
        let icon = Icon::new(IconName::Volume2).text_color(muted);
        if rail {
            return enter
                .size(px(40.))
                .tooltip(SharedString::from(room.label()))
                // A contagem ao lado do ícone: com dois dígitos, sobreposta, ela era cortada.
                .child(
                    h_flex()
                        .gap(px(1.))
                        .child(icon.small())
                        .when(!faces.is_empty(), |icon| {
                            icon.child(
                                div()
                                    .text_size(px(11.))
                                    .font_semibold()
                                    .child(faces.len().to_string()),
                            )
                        }),
                )
                .into_any_element();
        }
        let label = div()
            .flex_1()
            .truncate()
            .text_left()
            .text_size(px(15.))
            .when(room.name.is_empty(), |label| {
                label.font_family(theme::CODE_FONT).text_size(px(13.))
            })
            .when(faces.is_empty() && open.is_none(), |label| {
                label.text_color(muted)
            })
            .child(SharedString::from(room.label()));
        let people: Vec<_> = faces
            .iter()
            .map(|face| self.person(face, open, window, cx))
            .collect();
        v_flex()
            .child(
                enter.w_full().h(px(34.)).px_2().child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .child(icon.small())
                        .child(label),
                ),
            )
            .children(people)
            .into_any_element()
    }

    /// Uma pessoa numa sala da lista. Na sala aberta, clicar em outra pessoa abre o menu dela.
    fn person(
        &self,
        face: &Face,
        open: Option<&Active>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (muted, background) = (theme.muted_foreground, theme.background);
        let ring = transition(
            (face.identity.clone(), "anel"),
            if face.speaking { 1. } else { 0. },
            theme::motion(),
            window,
            cx,
        );
        let row = h_flex()
            .flex_1()
            .min_w_0()
            .gap_2()
            .child(
                // O anel fica fora do avatar para ele não mudar de tamanho quando alguém fala.
                div()
                    .p(px(2.))
                    .rounded_full()
                    .border_2()
                    .border_color(tint(theme::SPEAKING, ring))
                    .child(avatar(&face.name, px(20.))),
            )
            .child(
                div()
                    .flex_1()
                    .truncate()
                    .text_left()
                    .child(face.name.clone()),
            )
            .when(face.screen, |row| {
                row.child(live_badge(
                    SharedString::from(format!("ao-vivo-{}", face.identity)),
                    background,
                ))
            })
            .when(!face.mic, |row| {
                row.child(Icon::new(IconName::MicOff).small().text_color(muted))
            })
            .when(face.camera, |row| {
                row.child(Icon::new(IconName::Video).small().text_color(muted))
            });
        let open = open.filter(|_| !face.me);
        let Some(voice) = open.and_then(|open| self.volume(open, face, false, cx)) else {
            return row.h(px(30.)).pl(px(26.)).pr_2().into_any_element();
        };
        let stream = open
            .filter(|_| face.screen)
            .and_then(|open| self.volume(open, face, true, cx));
        let silenced = self.is_silenced(&face.name);
        let (identity, name) = (face.identity.to_string(), face.name.to_string());
        Popover::new(SharedString::from(format!("pessoa-{}", face.identity)))
            .anchor(Anchor::TopLeft)
            .trigger(
                Button::new(SharedString::from(format!("abrir-{}", face.identity)))
                    .ghost()
                    .w_full()
                    .h(px(30.))
                    .pl(px(26.))
                    .pr_2()
                    .child(row),
            )
            .child(
                v_flex()
                    .w(px(220.))
                    .gap_3()
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_semibold()
                            .child(face.name.clone()),
                    )
                    .child(voice)
                    .children(stream)
                    .child(
                        Checkbox::new(SharedString::from(format!("silenciar-{}", face.identity)))
                            .label("Silenciar para mim")
                            .checked(silenced)
                            .on_click(cx.listener(move |this, silenced: &bool, _, cx| {
                                this.set_silenced(&identity, &name, *silenced, cx)
                            })),
                    ),
            )
            .into_any_element()
    }

    fn is_silenced(&self, name: &str) -> bool {
        self.config.silenced.iter().any(|silenced| silenced == name)
    }

    /// O controle de volume da voz de uma pessoa da sala ou, com `stream`, do som da tela dela.
    pub(super) fn volume(
        &self,
        open: &Active,
        face: &Face,
        stream: bool,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let (slider, _) = open.sliders.get(&(face.identity.to_string(), stream))?;
        let volumes = if stream {
            &self.config.stream_volumes
        } else {
            &self.config.volumes
        };
        let percent = volumes.get(face.name.as_ref()).copied().unwrap_or(1.) * 100.;
        Some(
            v_flex()
                .gap_2()
                .child(
                    h_flex()
                        .justify_between()
                        .child(if stream {
                            "Volume da transmissão"
                        } else {
                            "Volume"
                        })
                        .child(
                            div()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("{}%", percent.round() as u32)),
                        ),
                )
                .child(Slider::new(slider).disabled(self.is_silenced(&face.name))),
        )
    }

    /// O painel da sala aberta: como está a conexão e o botão de sair.
    fn connected(&self, room: &Active, rail: bool, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let (muted, line) = (theme.muted_foreground, theme.sidebar_border);
        let (state, color) = match room.snapshot.as_ref().map(|snapshot| &snapshot.link) {
            Some(Link::Connected) => ("Conectado", theme::SPEAKING),
            Some(Link::Reconnecting) => ("Reconectando", theme::WARNING),
            _ => ("Conectando", theme::WARNING),
        };
        let leave = Button::new("sair")
            .ghost()
            .icon(Icon::new(IconName::LogOut).text_color(rgb(theme::LIVE)))
            .tooltip("Sair da sala")
            .on_click(cx.listener(|this, _, _, cx| this.leave(None, cx)));
        let panel = h_flex().flex_shrink_0().border_t_1().border_color(line);
        if rail {
            return panel.justify_center().py_2().child(leave);
        }
        let status = h_flex()
            .gap_2()
            .child(Icon::new(IconName::Signal).text_color(rgb(color)))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_semibold()
                            .text_color(rgb(color))
                            .child(state),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(12.))
                            .text_color(muted)
                            .child(room.label.clone()),
                    ),
            )
            .child(leave);
        let snapshot = room.snapshot.as_ref();
        let ready = snapshot.is_some_and(|snapshot| snapshot.link == Link::Connected);
        let sharing = snapshot.and_then(|snapshot| snapshot.sharing);
        let camera = snapshot.is_some_and(|snapshot| snapshot.camera);
        let screen = Button::new("tela")
            .outline()
            .w_full()
            .icon(Icon::new(IconName::Monitor))
            .label("Tela")
            .disabled(!ready)
            .selected(sharing.is_some())
            .tooltip("Compartilhar tela (Ctrl+Shift+S)");
        let screen = match sharing {
            Some(sharing) => Popover::new("menu-tela")
                .anchor(Anchor::BottomLeft)
                .trigger(screen)
                .child(self.live_menu(sharing, cx))
                .into_any_element(),
            None => screen
                .on_click(cx.listener(|this, _, window, cx| this.open_share(window, cx)))
                .into_any_element(),
        };
        let camera = Button::new("camera")
            .outline()
            .w_full()
            .icon(Icon::new(IconName::Video))
            .label("Câmera")
            .disabled(!ready)
            .selected(camera)
            .tooltip("Câmera (Ctrl+Shift+C)")
            .on_click(cx.listener(|this, _, window, _| this.toggle_camera(window)));
        v_flex()
            .flex_shrink_0()
            .border_t_1()
            .border_color(line)
            .px_3()
            .py_2()
            .gap_2()
            .child(status)
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(screen))
                    .child(div().flex_1().child(camera)),
            )
    }

    /// O painel da pessoa: quem ela é, microfone e som. Vale dentro e fora de sala.
    fn user(&self, rail: bool, cx: &mut Context<Self>) -> Div {
        let line = cx.theme().sidebar_border;
        let (muted, deafened) = (
            self.config.muted || self.config.deafened,
            self.config.deafened,
        );
        // Dispositivo que não abriu: o botão fica em amarelo e a dica diz o motivo.
        let snapshot = self.room.as_ref().and_then(|room| room.snapshot.as_ref());
        let mic_error = snapshot.and_then(|snapshot| snapshot.mic_error.clone());
        let output_error = snapshot.and_then(|snapshot| snapshot.output_error.clone());
        let toggle =
            |id: &'static str, off: bool, broken: bool, on_icon: IconName, off_icon: IconName| {
                let icon = Icon::new(if off || broken { off_icon } else { on_icon });
                Button::new(id).ghost().small().icon(match (off, broken) {
                    (true, _) => icon.text_color(rgb(theme::LIVE)),
                    (false, true) => icon.text_color(rgb(theme::WARNING)),
                    (false, false) => icon,
                })
            };
        let tip = |error: Option<String>, label: &'static str| {
            error.map_or_else(|| SharedString::from(label), SharedString::from)
        };
        let mic = toggle(
            "microfone",
            muted,
            mic_error.is_some(),
            IconName::Mic,
            IconName::MicOff,
        )
        .tooltip(tip(
            mic_error,
            if muted {
                "Abrir microfone"
            } else {
                "Fechar microfone"
            },
        ))
        .on_click(cx.listener(|this, _, _, cx| this.toggle_muted(cx)));
        let sound = toggle(
            "som",
            deafened,
            output_error.is_some(),
            IconName::Headphones,
            IconName::HeadphoneOff,
        )
        .tooltip(tip(
            output_error,
            if deafened {
                "Ligar som"
            } else {
                "Desligar som"
            },
        ))
        .on_click(cx.listener(|this, _, _, cx| this.toggle_deafened(cx)));
        let gear = Button::new("configuracoes")
            .ghost()
            .small()
            .icon(Icon::new(IconName::Settings))
            .tooltip("Configurações")
            .on_click(
                cx.listener(|this, _, window, cx| this.open_settings(Section::Voice, window, cx)),
            );
        let state = update::current();
        let busy = matches!(state, UpdateState::Downloading | UpdateState::Ready);
        let tip = match state {
            UpdateState::Available(version) => Some(format!("Instalar o Peep {version}")),
            UpdateState::Failed(error) => Some(format!("A atualização falhou: {error}")),
            _ if busy => Some("Atualizando…".into()),
            _ => None,
        };
        let updating = tip.map(|tip| {
            let button = Button::new("atualizar")
                .small()
                .primary()
                .loading(busy)
                .tooltip(tip)
                .on_click(cx.listener(|this, _, window, cx| {
                    // O app reabre ao atualizar, e isso derrubaria a sala.
                    if this.room.is_some() {
                        window.push_notification("Saia da sala para atualizar", cx);
                    } else {
                        update::install();
                    }
                }));
            if rail {
                button.icon(IconName::Download)
            } else {
                button.label("Atualizar")
            }
        });
        let me = avatar(&self.config.name, px(30.));
        let panel = div().flex().flex_shrink_0().border_t_1().border_color(line);
        if rail {
            return panel
                .flex_col()
                .items_center()
                .gap_1()
                .py_2()
                .children(updating)
                .child(mic)
                .child(sound)
                .child(gear)
                .child(me);
        }
        panel
            .items_center()
            .h(px(52.))
            .px_3()
            .gap_2()
            .child(me)
            .child(
                div()
                    .flex_1()
                    .truncate()
                    .font_semibold()
                    .child(SharedString::from(&self.config.name)),
            )
            .children(updating)
            .child(mic)
            .child(sound)
            .child(gear)
    }
}
