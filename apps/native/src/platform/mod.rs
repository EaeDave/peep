//! O que o app faz junto do sistema: uma instância só, bandeja, iniciar com o sistema, sons e
//! avisos.

pub mod autostart;
pub mod handler;
pub mod single;
pub mod sounds;
pub mod tray;

use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::{App, SharedString, SystemNotification};

/// O nome do app para o sistema: o nome no D-Bus e o AppUserModelID do Windows.
pub const APP_ID: &str = "app.peep.Peep";

/// Avisos do sistema ligados nas Configurações.
static NOTIFY: AtomicBool = AtomicBool::new(true);

pub fn set_notify(on: bool) {
    NOTIFY.store(on, Ordering::Relaxed);
}

/// Avisa pelo sistema. Com a janela em foco não avisa: o aviso dentro da janela basta. Clicar no
/// aviso abre a janela.
pub fn notify(cx: &mut App, title: impl Into<SharedString>, body: impl Into<SharedString>) {
    if cx.active_window().is_some() || !NOTIFY.load(Ordering::Relaxed) {
        return;
    }
    let body = body.into();
    cx.show_system_notification(SystemNotification {
        // O mesmo aviso repetido troca o anterior em vez de empilhar.
        tag: format!("peep-{body}").into(),
        title: title.into(),
        body,
        actions: Vec::new(),
    });
}
