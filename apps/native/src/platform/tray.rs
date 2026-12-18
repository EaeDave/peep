//! O ícone na bandeja: clicar abre a janela; o menu tem Abrir, Iniciar com o sistema e Sair.
//!
//! Linux: StatusNotifierItem pelo D-Bus (ksni), que precisa de uma barra que mostre bandeja.
//! Windows: área de notificação (tray-icon). Os cliques chegam ao app por `events`.

use resvg::{tiny_skia, usvg};

use super::autostart;

/// O que a pessoa pediu na bandeja.
#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    /// Com o token de ativação do Wayland, quando a barra manda um.
    Open(Option<String>),
    ToggleAutostart,
    Quit,
}

/// O favicon do site.
const SVG: &str = include_str!("../../assets/icon.svg");

/// O ícone em `size` × `size`, RGBA sem pré-multiplicar.
fn rgba(size: u32) -> Vec<u8> {
    let tree = usvg::Tree::from_str(SVG, &usvg::Options::default()).expect("o ícone é SVG válido");
    let mut pixmap = tiny_skia::Pixmap::new(size, size).expect("o ícone tem tamanho");
    let scale = size as f32 / tree.size().width();
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    pixmap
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

    use super::{Event, autostart, rgba};

    const SIZE: u32 = 64;

    struct Item {
        events: UnboundedSender<Event>,
        /// Se há uma barra mostrando o ícone agora.
        shown: Arc<AtomicBool>,
        icon: ksni::Icon,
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
            vec![
                StandardItem {
                    label: "Abrir".into(),
                    activate: Box::new(|item: &mut Self| item.open()),
                    ..Default::default()
                }
                .into(),
                CheckmarkItem {
                    label: "Iniciar com o sistema".into(),
                    checked: autostart::enabled(),
                    activate: Box::new(|item: &mut Self| {
                        item.events.unbounded_send(Event::ToggleAutostart).ok();
                    }),
                    ..Default::default()
                }
                .into(),
                MenuItem::Separator,
                StandardItem {
                    label: "Sair".into(),
                    activate: Box::new(|item: &mut Self| {
                        item.events.unbounded_send(Event::Quit).ok();
                    }),
                    ..Default::default()
                }
                .into(),
            ]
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
    }

    /// Põe o ícone na bandeja. `None` sem D-Bus de sessão.
    pub fn spawn(events: UnboundedSender<Event>) -> Option<Tray> {
        let shown = Arc::new(AtomicBool::new(true));
        // O SNI quer ARGB.
        let data = rgba(SIZE)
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
    use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{
        Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    };

    use super::{Event, autostart, rgba};

    const SIZE: u32 = 32;
    const OPEN: &str = "abrir";
    const AUTOSTART: &str = "iniciar";
    const QUIT: &str = "sair";

    pub struct Tray {
        /// Solto, o ícone sai da área de notificação.
        _icon: TrayIcon,
        autostart: CheckMenuItem,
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
        let menu = Menu::with_items(&[
            &MenuItem::with_id(OPEN, "Abrir", true, None),
            &autostart,
            &PredefinedMenuItem::separator(),
            &MenuItem::with_id(QUIT, "Sair", true, None),
        ]);
        let icon = Icon::from_rgba(rgba(SIZE), SIZE, SIZE);
        let built = match (menu, icon) {
            (Ok(menu), Ok(icon)) => TrayIconBuilder::new()
                .with_tooltip("Peep")
                .with_icon(icon)
                .with_menu(Box::new(menu))
                .with_menu_on_left_click(false)
                .build()
                .map_err(|error| error.to_string()),
            (Err(error), _) => Err(error.to_string()),
            (_, Err(error)) => Err(error.to_string()),
        };
        let icon = match built {
            Ok(icon) => icon,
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
            } else if event.id == AUTOSTART {
                Event::ToggleAutostart
            } else if event.id == QUIT {
                Event::Quit
            } else {
                return;
            };
            events.unbounded_send(event).ok();
        })));
        Some(Tray {
            _icon: icon,
            autostart,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_is_the_purple_rounded_square_with_eyes() {
        let size = 32;
        let pixels = rgba(size);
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
