//! A lateral: servidor, salas com quem está em cada uma, a sala aberta e o painel da pessoa.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::Arc;
use std::time::Instant;

use gpui_kit::assets::IconName;
use gpui_kit::base::motion::transition;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::hover_card::HoverCard;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::skeleton::Skeleton;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, StyledExt as _,
    h_flex, v_flex,
};
use gpui_kit::{
    Anchor, AnyElement, App, Context, Div, ElementId, InteractiveElement as _, IntoElement,
    ObjectFit, ParentElement as _, Pixels, RenderImage, SharedString, Size,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, Task, Window, div, img,
    prelude::FluentBuilder as _, px, rgb,
};

use super::card::face_avatar;
use super::{
    Active, Face, Peep, RAIL, SIDEBAR, Section, ToggleCamera, ToggleMuted, ToggleScreen, avatar,
    faces, halo, live_badge, people, tint,
};
use crate::api::{self, Room, Server};
use crate::music;
use crate::room::{Feed, Link};
use crate::theme;

/// A miniatura embaixo de quem está ao vivo numa sala em que não estou.
const THUMB: Size<Pixels> = Size {
    width: px(176.),
    height: px(99.),
};

/// A miniatura da tela de alguém numa sala em que não estou.
pub(super) struct Thumb {
    /// O `preview` da room-api da miniatura que está na tela.
    stamp: String,
    /// O que está sendo baixado; uma falha solta, e a próxima consulta pede de novo.
    asked: Option<String>,
    image: Option<Arc<RenderImage>>,
    /// A de antes, que a placa de vídeo pode ainda estar lendo.
    previous: Option<Arc<RenderImage>>,
    _load: Task<()>,
}

impl Thumb {
    fn release(self, window: &mut Window) {
        for image in [self.image, self.previous].into_iter().flatten() {
            window.drop_image(image).ok();
        }
    }
}

/// Quanto de uma linha da lateral aparece enquanto ela entra (`present`) ou sai da lista.
#[derive(Clone, Copy)]
struct Shown {
    progress: f32,
    present: bool,
}

/// Uma linha que a lateral lembra para animar quem sai depois que ele já saiu da lista.
#[derive(Clone)]
struct Kept<T> {
    item: T,
    present: bool,
    /// Quando entrou ou saiu.
    since: Instant,
}

/// `now` com os que acabaram de sair, cada um no lugar em que estava, e quanto de cada um
/// aparece: quem chega abre e quem sai fecha em `theme::MOTION`. Na primeira vez a lista já
/// aparece inteira.
fn arriving<T: Clone + 'static>(
    id: impl Into<ElementId>,
    now: Vec<T>,
    key: impl Fn(&T) -> String,
    window: &mut Window,
    cx: &mut App,
) -> Vec<(T, Shown)> {
    let state = window.use_keyed_state(id, cx, |_, _| None::<Vec<Kept<T>>>);
    let at = Instant::now();
    let still = cx.reduce_motion();
    let before = state.read(cx).clone();
    let first = before.is_none();
    let before = before.unwrap_or_default();
    let settled = at.checked_sub(theme::MOTION).unwrap_or(at);
    let mut kept: Vec<Kept<T>> = now
        .into_iter()
        .map(|item| {
            let since = match before.iter().find(|old| key(&old.item) == key(&item)) {
                Some(old) if old.present => old.since,
                // Voltou enquanto saía, ou chegou agora.
                Some(_) => at,
                None if first => settled,
                None => at,
            };
            Kept {
                item,
                present: true,
                since,
            }
        })
        .collect();
    for (index, old) in before.into_iter().enumerate() {
        if kept.iter().any(|shown| key(&shown.item) == key(&old.item)) {
            continue;
        }
        let since = if old.present { at } else { old.since };
        if still || at.saturating_duration_since(since) >= theme::MOTION {
            continue;
        }
        let index = index.min(kept.len());
        kept.insert(
            index,
            Kept {
                present: false,
                since,
                ..old
            },
        );
    }
    let mut moving = false;
    let shown = kept
        .iter()
        .map(|row| {
            let left = theme::fade_out(at.saturating_duration_since(row.since), theme::MOTION);
            moving |= left > 0.;
            let progress = match (still, row.present) {
                (true, _) => 1.,
                (false, true) => 1. - left,
                (false, false) => left,
            };
            let present = row.present;
            (row.item.clone(), Shown { progress, present })
        })
        .collect();
    if moving && !still {
        window.request_animation_frame();
    }
    state.update(cx, |state, _| *state = Some(kept));
    shown
}

/// O JPEG da room-api pronto para desenhar.
fn decode(jpeg: &[u8]) -> Option<Arc<RenderImage>> {
    // A room-api antiga não confere o tamanho: uma imagem enorme não chega a ser aberta.
    let reader =
        image::ImageReader::with_format(std::io::Cursor::new(jpeg), image::ImageFormat::Jpeg);
    let (width, height) = reader.into_dimensions().ok()?;
    if width > 640 || height > 360 {
        return None;
    }
    let mut pixels = image::load_from_memory_with_format(jpeg, image::ImageFormat::Jpeg)
        .ok()?
        .into_rgba8();
    // O GPUI desenha BGRA.
    for pixel in pixels.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new([image::Frame::new(pixels)])))
}

impl Peep {
    /// Pede as miniaturas novas das telas ao vivo nas salas em que não estou, e solta as de quem
    /// parou, saiu, ou está na minha sala.
    pub(super) fn sync_thumbs(&mut self, server: &Server, cx: &mut Context<Self>) {
        let open = self.room.as_ref().map(|room| room.code.as_str());
        let wanted: HashMap<(String, String), &String> = server
            .rooms
            .iter()
            .filter(|room| Some(room.code.as_str()) != open)
            .flat_map(|room| {
                room.people.iter().filter_map(|person| {
                    let stamp = person.preview.as_ref().filter(|_| person.screen)?;
                    Some(((room.code.clone(), person.identity.clone()), stamp))
                })
            })
            .collect();
        let gone: Vec<Thumb> = self
            .thumbs
            .extract_if(|key, _| !wanted.contains_key(key))
            .map(|(_, thumb)| thumb)
            .collect();
        if !gone.is_empty() {
            let id = cx.entity_id();
            cx.with_window(id, |window, _| {
                for thumb in gone {
                    thumb.release(window);
                }
            });
        }
        for (key, stamp) in wanted {
            if self
                .thumbs
                .get(&key)
                .is_some_and(|thumb| &thumb.stamp == stamp || thumb.asked.as_ref() == Some(stamp))
            {
                continue;
            }
            let load = self.load_thumb(key.clone(), cx);
            match self.thumbs.entry(key) {
                Entry::Occupied(mut entry) => {
                    let thumb = entry.get_mut();
                    thumb.asked = Some(stamp.clone());
                    thumb._load = load;
                }
                Entry::Vacant(entry) => {
                    entry.insert(Thumb {
                        stamp: String::new(),
                        asked: Some(stamp.clone()),
                        image: None,
                        previous: None,
                        _load: load,
                    });
                }
            }
        }
    }

    fn load_thumb(&self, key: (String, String), cx: &mut Context<Self>) -> Task<()> {
        let asked = api::still(
            self.config.api_url.clone(),
            self.config.invite_secret.clone(),
            key.0.clone(),
            key.1.clone(),
        );
        cx.spawn(async move |this, cx| {
            let image = match asked.await {
                Ok(jpeg) => {
                    cx.background_executor()
                        .spawn(async move { decode(&jpeg) })
                        .await
                }
                Err(_) => None,
            };
            this.update(cx, |this, cx| {
                let Some(thumb) = this.thumbs.get_mut(&key) else {
                    return;
                };
                let Some(stamp) = thumb.asked.take() else {
                    return;
                };
                let Some(image) = image else {
                    return;
                };
                thumb.stamp = stamp;
                let old = thumb.previous.take();
                thumb.previous = thumb.image.replace(image);
                if let Some(old) = old {
                    let id = cx.entity_id();
                    cx.with_window(id, |window, _| window.drop_image(old).ok());
                }
                cx.notify();
            })
            .ok();
        })
    }

    /// A miniatura da tela de `face` na sala `code`, quando já chegou: maior ao passar o mouse,
    /// e clicar entra na sala assistindo.
    fn thumb(&self, code: &str, face: &Face, cx: &mut Context<Self>) -> Option<AnyElement> {
        let key = (code.to_owned(), face.identity.to_string());
        let image = self.thumbs.get(&key)?.image.clone()?;
        let radius = cx.theme().radius;
        let id = format!("miniatura-{code}-{}", face.identity);
        let trigger = div()
            .id(SharedString::from(format!("{id}-abrir")))
            .ml(px(26.))
            .mb_1()
            .w(THUMB.width)
            .h(THUMB.height)
            .cursor_pointer()
            .child(
                img(image.clone())
                    .size_full()
                    .rounded(radius)
                    .object_fit(ObjectFit::Cover),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.enter(key.0.clone(), cx);
                this.watch(Some((key.1.clone(), Feed::Screen)), cx);
            }));
        Some(
            HoverCard::new(SharedString::from(id))
                .anchor(Anchor::TopLeft)
                .trigger(trigger)
                .child(
                    img(image)
                        .w(px(320.))
                        .h(px(180.))
                        .rounded(radius)
                        .object_fit(ObjectFit::Contain),
                )
                .into_any_element(),
        )
    }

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
                .text_size(theme::TEXT_SECONDARY)
                .text_color(muted)
                .child(match error {
                    api::Error::Key => "Chave recusada",
                    api::Error::Offline | api::Error::Missing => "Servidor não respondeu",
                })
                .into_any_element(),
            Some(Ok(server)) => {
                // A sala recém-criada só entra na lista na próxima consulta: aparece já. A privada
                // nunca entra: fica aqui enquanto o app a guarda.
                let mut unlisted: Vec<Room> = Vec::new();
                let codes = self.private.as_ref().map(|private| &private.code);
                for code in codes
                    .into_iter()
                    .chain(self.room.as_ref().map(|open| &open.code))
                {
                    let listed = server
                        .rooms
                        .iter()
                        .chain(&unlisted)
                        .any(|room| &room.code == code);
                    if !listed {
                        unlisted.push(Room {
                            code: code.clone(),
                            name: String::new(),
                            fixed: false,
                            people: Vec::new(),
                        });
                    }
                }
                let (fixed, now): (Vec<Room>, Vec<Room>) = server
                    .rooms
                    .iter()
                    .chain(&unlisted)
                    .cloned()
                    .partition(|room| room.fixed);
                let mut list = v_flex().gap_1().opacity(appear);
                for (section, rooms) in [("FIXAS", fixed), ("AGORA", now)] {
                    let fixed = section == "FIXAS";
                    let blocks: Vec<AnyElement> =
                        arriving(section, rooms, |room| room.code.clone(), window, cx)
                            .into_iter()
                            .map(|(room, shown)| self.room_block(&room, shown, rail, window, cx))
                            .collect();
                    if rail {
                        list = list.children(blocks);
                        continue;
                    }
                    if fixed && blocks.is_empty() {
                        continue;
                    }
                    let label = h_flex()
                        .h(theme::HEIGHT_SM)
                        .justify_between()
                        .pl_2()
                        .when(!fixed, |label| label.mt_3())
                        .child(theme::section_label(section))
                        .when(!fixed, |label| label.child(self.new_room_button(cx)));
                    list = list.child(label).children(blocks);
                }
                list.into_any_element()
            }
        };
        // Botão de verdade: entra no Tab e abre com Enter. O menu troca entre os servidores
        // salvos e põe o botão dentro de outro elemento: a altura vem escrita, sem a borda.
        let server = Button::new("servidor")
            .active(theme::sink)
            .ghost()
            .w_full()
            .h(theme::BAR - px(1.))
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
        v_flex()
            .w(if rail { RAIL } else { SIDEBAR })
            .h_full()
            .bg(sidebar)
            .text_color(foreground)
            .child(
                v_flex()
                    .h(theme::BAR)
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(line)
                    .child(
                        if rail {
                            server.child(avatar(&name, "", theme::AVATAR_USER))
                        } else {
                            server.px_4().dropdown_caret(true).child(
                                div()
                                    .flex_1()
                                    .truncate()
                                    .text_left()
                                    .text_size(theme::TEXT_TITLE)
                                    .font_bold()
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
                    .when(!rail, |list| list.px_3())
                    .when(rail, |list| {
                        list.child(
                            h_flex()
                                .justify_center()
                                .pb_1()
                                .child(self.new_room_button(cx)),
                        )
                    })
                    .child(rooms),
            )
            .when_some(self.room.as_ref(), |sidebar, room| {
                sidebar.child(self.connected(room, rail, cx))
            })
            .child(self.user(rail, window, cx))
    }

    fn new_room_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        Button::new("criar-sala")
            .active(theme::sink)
            .ghost()
            .xsmall()
            .icon(Icon::new(IconName::Plus))
            .tooltip("Criar sala")
            .dropdown_menu(self.create_menu(cx))
    }

    /// Uma sala da lista e quem está nela. A sala aberta mostra as pessoas como o motor vê, ao
    /// vivo; as outras, como a última consulta trouxe. `shown` é quanto da sala aparece enquanto
    /// ela entra ou sai da lista.
    fn room_block(
        &self,
        room: &Room,
        shown: Shown,
        rail: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let open = self.room.as_ref().filter(|open| open.code == room.code);
        let faces: Vec<Face> = match open.and_then(|open| open.snapshot.as_ref()) {
            Some(snapshot) => faces(&snapshot.members),
            None => room.people.iter().map(Face::from).collect(),
        };
        let code = room.code.clone();
        let enter = Button::new(SharedString::from(format!("sala-{}", room.code)))
            .active(theme::sink)
            .ghost()
            .selected(open.is_some())
            .on_click(cx.listener(move |this, _, _, cx| this.enter(code.clone(), cx)));
        let private = self.private_of(&room.code).is_some();
        // A temporária vazia esmaece e, quando o servidor a fecha, some com fade.
        let empty = !room.fixed && !private && open.is_none() && faces.is_empty();
        let fade = transition(
            (SharedString::from(room.code.clone()), "vazia"),
            if empty { theme::EMPTY_ROOM } else { 1. },
            theme::motion(theme::MOTION_SLOW),
            window,
            cx,
        ) * shown.progress;
        // A aberta já tem o nome do jeito que o motor vê; a privada só aparece pelo código.
        let label: SharedString = match open {
            Some(open) => open.label.clone(),
            None if private => room.code.clone().into(),
            None => room.label().into(),
        };
        let count = people(&faces);
        let icon = Icon::new(if private {
            IconName::Lock
        } else {
            IconName::Volume2
        })
        .text_color(muted);
        if rail {
            return enter
                .size(theme::HEIGHT_LG)
                .opacity(fade)
                .tooltip(label.clone())
                // A contagem ao lado do ícone: com dois dígitos, sobreposta, ela era cortada.
                .child(
                    h_flex()
                        .gap(px(1.))
                        .child(icon.small())
                        .when(count > 0, |icon| {
                            icon.child(
                                div()
                                    .text_size(theme::TEXT_LABEL)
                                    .font_semibold()
                                    .child(count.to_string()),
                            )
                        }),
                )
                .into_any_element();
        }
        let label = div()
            .flex_1()
            .truncate()
            .text_left()
            .text_size(theme::TEXT_STRONG)
            .when(open.is_some(), |label| label.font_bold())
            .child(label);
        let mut people = Vec::new();
        let key = SharedString::from(format!("pessoas-{}", room.code));
        for (face, shown) in arriving(key, faces, |face| face.identity.to_string(), window, cx) {
            let thumb = (open.is_none() && face.screen)
                .then(|| self.thumb(&room.code, &face, cx))
                .flatten()
                .map(|thumb| {
                    div()
                        .opacity(shown.progress)
                        .when(!shown.present, |thumb| {
                            thumb.h(THUMB.height * shown.progress).overflow_hidden()
                        })
                        .child(thumb)
                        .into_any_element()
                });
            people.push(self.person(&face, shown, open, window, cx));
            people.extend(thumb);
        }
        // A sala em que acabei de entrar acende e apaga.
        let glow = open.filter(|_| !cx.reduce_motion()).map_or(0., |open| {
            theme::fade_out(open.entered.elapsed(), theme::MOTION_GLOW)
        });
        if glow > 0. {
            window.request_animation_frame();
        }
        let action = cx.theme().primary;
        v_flex()
            .opacity(fade)
            .when(!shown.present, |block| {
                block.h(theme::HEIGHT_MD * shown.progress).overflow_hidden()
            })
            .child(
                div()
                    .relative()
                    .child(
                        enter.w_full().h(theme::HEIGHT_MD).px_2().child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_2()
                                .child(icon.small())
                                .child(label),
                        ),
                    )
                    .when(glow > 0., |row| {
                        row.child(
                            div()
                                .absolute()
                                .inset_0()
                                .rounded(theme::RADIUS)
                                .bg(action.opacity(theme::GLOW * glow)),
                        )
                    }),
            )
            .children(people)
            .into_any_element()
    }

    /// Uma pessoa numa sala da lista; abre e fecha a altura quando entra e sai (`shown`). Na
    /// sala aberta, clicar abre o cartão dela.
    fn person(
        &self,
        face: &Face,
        shown: Shown,
        open: Option<&Active>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (muted, action) = (theme.muted_foreground, theme.primary);
        let bot = face.identity == music::BOT;
        let ring = transition(
            (face.identity.clone(), "anel"),
            if face.speaking { 1. } else { 0. },
            theme::speaking_motion(face.speaking),
            window,
            cx,
        );
        // O Peep Music: o nome na cor de ação e a música tocando ao lado.
        let name = h_flex()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(
                div()
                    .truncate()
                    .text_left()
                    .when(bot, |name| name.text_color(action))
                    .when(face.me, |name| name.font_medium())
                    .child(face.name.clone()),
            )
            .when(bot, |name| {
                name.children(
                    music::bot_title(open.and_then(|open| open.music.as_ref()), cx).map(|title| {
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::TEXT_SMALL)
                            .text_color(muted)
                            .child(format!("· {title}"))
                    }),
                )
            });
        let row = h_flex()
            .flex_1()
            .min_w_0()
            .gap_2()
            .child(
                // O anel fica fora do avatar para ele não mudar de tamanho quando alguém fala.
                div()
                    .p(px(1.))
                    .rounded_full()
                    .border_2()
                    .border_color(tint(theme::SPEAKING, ring))
                    .shadow(halo(theme::SPEAKING, theme::HALO_ROW * ring, px(3.)))
                    .child(face_avatar(face, theme::AVATAR_ROW, cx)),
            )
            .child(name)
            .when(face.screen, |row| {
                row.child(live_badge(
                    SharedString::from(format!("ao-vivo-{}", face.identity)),
                    false,
                    &face.viewers,
                ))
            })
            // Com o som desligado o microfone também está: os dois ícones, como no Discord.
            .when(!bot && (!face.mic || face.deafened), |row| {
                row.child(Icon::new(IconName::MicOff).small().text_color(muted))
            })
            .when(face.deafened, |row| {
                row.child(Icon::new(IconName::HeadphoneOff).small().text_color(muted))
            })
            .when(face.camera, |row| {
                row.child(Icon::new(IconName::Video).small().text_color(muted))
            });
        let height = theme::HEIGHT_MD * shown.progress;
        let Some(open) = open else {
            return row
                .h(height)
                .opacity(shown.progress)
                .overflow_hidden()
                .pl_4()
                .pr_2()
                .into_any_element();
        };
        let trigger = Button::new(SharedString::from(format!("abrir-{}", face.identity)))
            .active(theme::sink)
            .ghost()
            .w_full()
            .h(height)
            .opacity(shown.progress)
            .overflow_hidden()
            .pl_4()
            .pr_2()
            .child(row);
        let id = SharedString::from(format!("cartao-lateral-{}", face.identity));
        self.person_card(id, face, open, Anchor::TopLeft, trigger, cx)
    }

    /// O painel da sala aberta: como está a conexão e o botão de sair.
    fn connected(&self, room: &Active, rail: bool, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let (muted, line) = (theme.muted_foreground, theme.sidebar_border);
        let snapshot = room.snapshot.as_ref();
        let ping = snapshot
            .filter(|snapshot| snapshot.link == Link::Connected)
            .and_then(|snapshot| snapshot.ping.map(|ping| (ping, snapshot.server.clone())));
        let (state, color) = match snapshot.map(|snapshot| &snapshot.link) {
            Some(Link::Connected) => ("Conectado", theme::SPEAKING),
            Some(Link::Reconnecting) => ("Reconectando", theme::WARNING),
            _ => ("Conectando", theme::WARNING),
        };
        let leave = Button::new("sair")
            .active(theme::sink)
            .ghost()
            .icon(Icon::new(IconName::LogOut).text_color(rgb(theme::LIVE)))
            .tooltip("Sair da sala")
            .on_click(cx.listener(|this, _, _, cx| this.leave(None, cx)));
        let panel = h_flex().flex_shrink_0().border_t_1().border_color(line);
        if rail {
            return panel.justify_center().py_2().child(leave);
        }
        let tip = ping.as_ref().map(|(ping, server)| {
            let loss = format!("{:.1}", ping.loss * 100.).replace('.', ",");
            SharedString::from(format!("Ping {} ms · perda {loss}% · {server}", ping.ms))
        });
        let status = h_flex()
            .gap_3()
            .items_start()
            .child(
                v_flex()
                    .id("conexao")
                    .flex_1()
                    .min_w_0()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Icon::new(IconName::Signal).size_5().text_color(rgb(color)))
                            .child(div().font_bold().text_color(rgb(color)).child(state))
                            .children(ping.as_ref().map(|(ping, _)| {
                                div()
                                    .flex_shrink_0()
                                    .font_family(theme::MONO_FONT)
                                    .text_size(theme::TEXT_SECONDARY)
                                    .text_color(muted)
                                    .child(format!("· {} ms", ping.ms))
                            })),
                    )
                    .child(
                        div()
                            .pl(px(28.))
                            .truncate()
                            .text_size(theme::TEXT_SMALL)
                            .text_color(muted)
                            .child(room.label.clone()),
                    )
                    .when_some(tip, |status, tip| {
                        status
                            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    }),
            )
            .child(leave);
        let ready = snapshot.is_some_and(|snapshot| snapshot.link == Link::Connected);
        let sharing = snapshot.and_then(|snapshot| snapshot.sharing);
        let camera = snapshot.is_some_and(|snapshot| snapshot.camera);
        let screen = Button::new("tela")
            .active(theme::sink)
            .secondary()
            .w_full()
            .h(theme::HEIGHT_MD)
            .text_size(theme::TEXT_SECONDARY)
            .font_semibold()
            .icon(Icon::new(IconName::Monitor))
            .label("Tela")
            .disabled(!ready)
            .selected(sharing.is_some())
            .map(|button| match sharing {
                Some(_) => button.tooltip_with_action("Parar tela", &ToggleScreen, Some("Sala")),
                None => {
                    button.tooltip_with_action("Compartilhar tela", &ToggleScreen, Some("Sala"))
                }
            });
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
            .active(theme::sink)
            .secondary()
            .w_full()
            .h(theme::HEIGHT_MD)
            .text_size(theme::TEXT_SECONDARY)
            .font_semibold()
            .icon(Icon::new(IconName::Video))
            .label("Câmera")
            .disabled(!ready || (!camera && !self.has_camera))
            .selected(camera)
            .map(|button| match (camera, self.has_camera) {
                (true, _) => {
                    button.tooltip_with_action("Desligar câmera", &ToggleCamera, Some("Sala"))
                }
                (false, true) => {
                    button.tooltip_with_action("Ligar câmera", &ToggleCamera, Some("Sala"))
                }
                (false, false) => button.tooltip("Nenhuma câmera"),
            })
            .on_click(cx.listener(|this, _, window, _| this.toggle_camera(window)));
        v_flex()
            .flex_shrink_0()
            .border_t_1()
            .border_color(line)
            .px_3()
            .pt_3()
            .pb_3()
            .gap_3()
            .child(status)
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(screen))
                    .child(div().flex_1().child(camera)),
            )
    }

    /// O painel da pessoa: quem ela é, microfone e som. Vale dentro e fora de sala.
    fn user(&self, rail: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let (line, foreground) = (cx.theme().sidebar_border, cx.theme().sidebar_foreground);
        let (muted, deafened) = (
            self.config.muted || self.config.deafened,
            self.config.deafened,
        );
        // Dispositivo que não abriu: o botão fica em amarelo e a dica diz o motivo.
        let snapshot = self.room.as_ref().and_then(|room| room.snapshot.as_ref());
        let mic_error = snapshot.and_then(|snapshot| snapshot.mic_error.clone());
        let output_error = snapshot.and_then(|snapshot| snapshot.output_error.clone());
        // Desligado fica vermelho e quebrado amarelo, com a cor andando até lá.
        let toggle = |id: &'static str,
                      (off, broken): (bool, bool),
                      (on_icon, off_icon): (IconName, IconName),
                      window: &mut Window,
                      cx: &mut Context<Self>| {
            let color = match (off, broken) {
                (true, _) => rgb(theme::LIVE).into(),
                (false, true) => rgb(theme::WARNING).into(),
                (false, false) => foreground,
            };
            let motion = theme::motion(theme::MOTION_FAST);
            let color = transition((id, "cor"), color, motion, window, cx);
            let icon = Icon::new(if off || broken { off_icon } else { on_icon });
            Button::new(id)
                .active(theme::sink)
                .ghost()
                .small()
                .icon(icon.text_color(color))
        };
        let mic = toggle(
            "microfone",
            (muted, mic_error.is_some()),
            (IconName::Mic, IconName::MicOff),
            window,
            cx,
        );
        let mic = match mic_error {
            Some(error) => mic.tooltip(error),
            None if muted => mic.tooltip_with_action("Abrir microfone", &ToggleMuted, None),
            None => mic.tooltip_with_action("Silenciar microfone", &ToggleMuted, None),
        }
        .on_click(cx.listener(|this, _, _, cx| this.toggle_muted(cx)));
        let sound = toggle(
            "som",
            (deafened, output_error.is_some()),
            (IconName::Headphones, IconName::HeadphoneOff),
            window,
            cx,
        )
        .tooltip(output_error.map_or_else(
            || {
                SharedString::from(if deafened {
                    "Ligar som"
                } else {
                    "Desligar som"
                })
            },
            SharedString::from,
        ))
        .on_click(cx.listener(|this, _, _, cx| this.toggle_deafened(cx)));
        let gear = Button::new("configuracoes")
            .active(theme::sink)
            .ghost()
            .small()
            .icon(Icon::new(IconName::Settings))
            .tooltip("Configurações")
            .on_click(
                cx.listener(|this, _, window, cx| this.open_settings(Section::Voice, window, cx)),
            );
        let me = avatar(&self.config.name, &self.config.emoji, theme::AVATAR_USER);
        let panel = div().flex().flex_shrink_0().border_t_1().border_color(line);
        if rail {
            return panel
                .flex_col()
                .items_center()
                .gap_1()
                .py_2()
                .child(mic)
                .child(sound)
                .child(gear)
                .child(me);
        }
        let place = self.room.as_ref().map(|room| format!("em {}", room.label));
        panel
            .items_center()
            .h(theme::BAR)
            .px_4()
            .gap_3()
            .child(me)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .font_bold()
                            .child(SharedString::from(&self.config.name)),
                    )
                    .children(place.map(|place| {
                        div()
                            .truncate()
                            .text_size(theme::TEXT_LABEL)
                            .text_color(cx.theme().muted_foreground)
                            .child(place)
                    })),
            )
            .child(mic)
            .child(sound)
            .child(gear)
    }
}

#[cfg(test)]
mod tests {
    use super::decode;

    fn jpeg(width: u32, height: u32) -> Vec<u8> {
        let mut out = Vec::new();
        image::GrayImage::new(width, height)
            .write_to(
                &mut std::io::Cursor::new(&mut out),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        out
    }

    #[test]
    fn a_thumbnail_claiming_a_huge_picture_is_never_opened() {
        assert!(decode(&jpeg(320, 180)).is_some());
        assert!(decode(&jpeg(641, 10)).is_none());
        assert!(decode(b"nada").is_none());
    }
}
