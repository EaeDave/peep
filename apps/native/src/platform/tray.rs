//! O ícone na bandeja: clicar abre a janela; o menu tem Abrir, Atualizar e reiniciar (com
//! versão pronta), Iniciar com o sistema, Procurar atualização e Sair.
//!
//! Linux: StatusNotifierItem pelo D-Bus (ksni), que precisa de uma barra que mostre bandeja.
//! Windows: área de notificação (tray-icon). Os cliques chegam ao app por `events`.

use resvg::{tiny_skia, usvg};

use super::autostart;
use crate::update::UpdateState;

/// O que a pessoa pediu na bandeja.
#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    /// Com o token de ativação do Wayland, quando a barra manda um.
    Open(Option<String>),
    ToggleAutostart,
    /// Reiniciar na versão pronta.
    Restart,
    CheckUpdate,
    Quit,
}

/// Os itens de atualização que o menu mostra: Atualizar e reiniciar, Procurar atualização.
fn update_items(state: &UpdateState) -> (bool, bool) {
    (
        matches!(state, UpdateState::Ready(_)),
        !matches!(state, UpdateState::Disabled),
    )
}

/// O favicon do site.
const SVG: &str = include_str!("../../assets/icon.svg");
/// A bolinha verde (SPEAKING) de Atualizar e reiniciar.
const DOT: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><circle cx="8" cy="8" r="4" fill="#2FBF71"/></svg>"##;

fn pixmap(svg: &str, size: u32) -> tiny_skia::Pixmap {
    let tree = usvg::Tree::from_str(svg, &usvg::Options::default()).expect("o ícone é SVG válido");
    let mut pixmap = tiny_skia::Pixmap::new(size, size).expect("o ícone tem tamanho");
    let scale = size as f32 / tree.size().width();
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    pixmap
}

/// O ícone `svg` em `size` × `size`, RGBA sem pré-multiplicar.
fn rgba(svg: &str, size: u32) -> Vec<u8> {
    pixmap(svg, size)
        .pixels()
        .iter()
        .flat_map(|pixel| {
            let color = pixel.demultiply();
            [color.red(), color.green(), color.blue(), color.alpha()]
        })
        .collect()
}

/// Liga ou desliga o início com o sistema, avisando no log se não der.
fn toggle_autostart() {
    if let Err(error) = autostart::set(!autostart::enabled()) {
        log::error!("iniciar com o sistema: {error}");
    }
}

#[cfg(target_os = "linux")]
pub use linux::{Tray, spawn};

#[cfg(windows)]
pub use win32::{Tray, spawn};

#[cfg(target_os = "linux")]
mod linux {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use futures::channel::mpsc::UnboundedSender;
    use ksni::blocking::TrayMethods as _;
    use ksni::menu::{CheckmarkItem, StandardItem};
    use ksni::{MenuItem, OfflineReason, ToolTip};

    use super::{DOT, Event, SVG, UpdateState, autostart, pixmap, rgba, update_items};

    const SIZE: u32 = 64;

    struct Item {
        events: UnboundedSender<Event>,
        /// Se há uma barra mostrando o ícone agora.
        shown: Arc<AtomicBool>,
        icon: ksni::Icon,
        /// PNG da bolinha de Atualizar e reiniciar.
        dot: Vec<u8>,
        update: UpdateState,
    }

    impl Item {
        fn open(&self) {
            // O KDE às vezes entrega o token logo depois do clique.
            let token = ksni::current_xdg_activation_token().or_else(|| {
                std::thread::sleep(Duration::from_millis(1));
                ksni::current_xdg_activation_token()
            });
            self.events.unbounded_send(Event::Open(token)).ok();
        }
    }

    impl ksni::Tray for Item {
        fn id(&self) -> String {
            "peep".into()
        }

        fn title(&self) -> String {
            "Peep".into()
        }

        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            vec![self.icon.clone()]
        }

        fn tool_tip(&self) -> ToolTip {
            ToolTip {
                title: "Peep".into(),
                ..Default::default()
            }
        }

        fn activate(&mut self, _x: i32, _y: i32) {
            self.open();
        }

        fn menu(&self) -> Vec<MenuItem<Self>> {
            let send = |event: fn() -> Event| -> Box<dyn Fn(&mut Self) + Send> {
                Box::new(move |item: &mut Self| {
                    item.events.unbounded_send(event()).ok();
                })
            };
            let (ready, checkable) = update_items(&self.update);
            let restart = ready.then(|| {
                StandardItem {
                    label: "Atualizar e reiniciar".into(),
                    icon_data: self.dot.clone(),
                    activate: send(|| Event::Restart),
                    ..Default::default()
                }
                .into()
            });
            let check = checkable.then(|| {
                StandardItem {
                    label: "Procurar atualização".into(),
                    activate: send(|| Event::CheckUpdate),
                    ..Default::default()
                }
                .into()
            });
            let open = StandardItem {
                label: "Abrir".into(),
                activate: Box::new(|item: &mut Self| item.open()),
                ..Default::default()
            }
            .into();
            let autostart = CheckmarkItem {
                label: "Iniciar com o sistema".into(),
                checked: autostart::enabled(),
                activate: send(|| Event::ToggleAutostart),
                ..Default::default()
            }
            .into();
            let quit = StandardItem {
                label: "Sair".into(),
                activate: send(|| Event::Quit),
                ..Default::default()
            }
            .into();
            [Some(open), restart, Some(autostart), check]
                .into_iter()
                .flatten()
                .chain([MenuItem::Separator, quit])
                .collect()
        }

        fn watcher_online(&self) {
            self.shown.store(true, Ordering::Relaxed);
        }

        fn watcher_offline(&self, reason: OfflineReason) -> bool {
            log::info!("bandeja indisponível: {reason:?}");
            self.shown.store(false, Ordering::Relaxed);
            // Segue esperando: a barra pode subir depois do app, ou reiniciar.
            true
        }
    }

    pub struct Tray {
        handle: ksni::blocking::Handle<Item>,
        shown: Arc<AtomicBool>,
    }

    impl Tray {
        /// Se o ícone está numa barra agora; sem ele, fechar a janela tem que fechar o app.
        pub fn shown(&self) -> bool {
            self.shown.load(Ordering::Relaxed)
        }

        pub fn toggle_autostart(&self) {
            super::toggle_autostart();
            // O menu lê o estado do disco; isto só o manda de novo para a barra.
            self.handle.update(|_| {});
        }

        /// O menu acompanha a atualização: Atualizar e reiniciar só com versão pronta.
        pub fn show_update(&self, state: &UpdateState) {
            let state = state.clone();
            self.handle.update(move |item| item.update = state);
        }
    }

    /// Põe o ícone na bandeja. `None` sem D-Bus de sessão.
    pub fn spawn(events: UnboundedSender<Event>) -> Option<Tray> {
        let shown = Arc::new(AtomicBool::new(true));
        // O SNI quer ARGB.
        let data = rgba(SVG, SIZE)
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|&[r, g, b, a]| [a, r, g, b])
            .collect();
        let item = Item {
            events,
            shown: shown.clone(),
            icon: ksni::Icon {
                width: SIZE as i32,
                height: SIZE as i32,
                data,
            },
            dot: pixmap(DOT, 16).encode_png().unwrap_or_default(),
            update: crate::update::current(),
        };
        // Sem barra agora, o ícone aparece quando ela aparecer; `watcher_offline` diz que falta.
        match item.assume_sni_available(true).spawn() {
            Ok(handle) => Some(Tray { handle, shown }),
            Err(error) => {
                log::warn!("sem bandeja: {error}");
                None
            }
        }
    }
}

#[cfg(windows)]
mod win32 {
    use std::sync::Arc;

    use futures::channel::mpsc::UnboundedSender;
    use tray_icon::menu::{
        CheckMenuItem, IconMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem,
    };
    use tray_icon::{
        Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    };

    use super::{DOT, Event, SVG, UpdateState, autostart, rgba, update_items};

    const SIZE: u32 = 32;
    const OPEN: &str = "abrir";
    const RESTART: &str = "reiniciar";
    const AUTOSTART: &str = "iniciar";
    const CHECK: &str = "procurar";
    const QUIT: &str = "sair";

    pub struct Tray {
        /// Solto, o ícone sai da área de notificação.
        _icon: TrayIcon,
        menu: Menu,
        restart: IconMenuItem,
        autostart: CheckMenuItem,
        check: MenuItem,
    }

    impl Tray {
        /// O Windows sempre tem onde mostrar o ícone.
        pub fn shown(&self) -> bool {
            true
        }

        pub fn toggle_autostart(&self) {
            super::toggle_autostart();
            // O clique já trocou a marca; ela volta ao que vale se a troca falhou.
            self.autostart.set_checked(autostart::enabled());
        }

        /// O menu acompanha a atualização: Atualizar e reiniciar só com versão pronta.
        pub fn show_update(&self, state: &UpdateState) {
            let (ready, checkable) = update_items(state);
            // Tirar o que não está no menu só devolve erro.
            self.menu.remove(&self.restart).ok();
            self.menu.remove(&self.check).ok();
            if ready {
                self.menu.insert(&self.restart, 1).ok();
            }
            if checkable {
                self.menu
                    .insert(&self.check, if ready { 3 } else { 2 })
                    .ok();
            }
        }
    }

    /// Põe o ícone na área de notificação. Precisa da thread principal, que roda o laço de
    /// mensagens do GPUI.
    pub fn spawn(events: UnboundedSender<Event>) -> Option<Tray> {
        let autostart = CheckMenuItem::with_id(
            AUTOSTART,
            "Iniciar com o sistema",
            true,
            autostart::enabled(),
            None,
        );
        let restart = IconMenuItem::with_id(
            RESTART,
            "Atualizar e reiniciar",
            true,
            tray_icon::menu::Icon::from_rgba(rgba(DOT, 16), 16, 16).ok(),
            None,
        );
        let check = MenuItem::with_id(CHECK, "Procurar atualização", true, None);
        let menu = Menu::with_items(&[
            &MenuItem::with_id(OPEN, "Abrir", true, None),
            &autostart,
            &PredefinedMenuItem::separator(),
            &MenuItem::with_id(QUIT, "Sair", true, None),
        ]);
        let icon = Icon::from_rgba(rgba(SVG, SIZE), SIZE, SIZE);
        let built = match (menu, icon) {
            (Ok(menu), Ok(icon)) => TrayIconBuilder::new()
                .with_tooltip("Peep")
                .with_icon(icon)
                // O menu é por referência: o que o Tray guarda é o mesmo que a bandeja mostra.
                .with_menu(Box::new(menu.clone()))
                .with_menu_on_left_click(false)
                .build()
                .map(|icon| (icon, menu))
                .map_err(|error| error.to_string()),
            (Err(error), _) => Err(error.to_string()),
            (_, Err(error)) => Err(error.to_string()),
        };
        let (icon, menu) = match built {
            Ok(built) => built,
            Err(error) => {
                log::warn!("sem bandeja: {error}");
                return None;
            }
        };
        let clicks = events.clone();
        TrayIconEvent::set_event_handler(Some(move |event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                clicks.unbounded_send(Event::Open(None)).ok();
            }
        }));
        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            let event = if event.id == OPEN {
                Event::Open(None)
            } else if event.id == RESTART {
                Event::Restart
            } else if event.id == AUTOSTART {
                Event::ToggleAutostart
            } else if event.id == CHECK {
                Event::CheckUpdate
            } else if event.id == QUIT {
                Event::Quit
            } else {
                return;
            };
            events.unbounded_send(event).ok();
        })));
        let tray = Tray {
            _icon: icon,
            menu,
            restart,
            autostart,
            check,
        };
        tray.show_update(&crate::update::current());
        Some(tray)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_is_the_purple_rounded_square_with_eyes() {
        let size = 32;
        let pixels = rgba(SVG, size);
        assert_eq!(pixels.len(), (size * size * 4) as usize);
        let at = |x: u32, y: u32| {
            let start = ((y * size + x) * 4) as usize;
            [
                pixels[start],
                pixels[start + 1],
                pixels[start + 2],
                pixels[start + 3],
            ]
        };
        // Canto arredondado transparente, fundo #7c5cff, olho branco, pupila #1b1530.
        assert_eq!(at(0, 0)[3], 0);
        assert_eq!(at(16, 4), [0x7c, 0x5c, 0xff, 0xff]);
        assert_eq!(at(9, 13), [0xff, 0xff, 0xff, 0xff]);
        assert_eq!(at(13, 15), [0x1b, 0x15, 0x30, 0xff]);
    }
}
