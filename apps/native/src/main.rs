//! Peep: app nativo de Windows e Linux.
// Sem isto o Windows abre um terminal junto com a janela.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod api;
mod app;
mod chat;
mod config;
mod connect;
mod room;
mod theme;

use gpui_kit::{
    App, AppContext as _, Bounds, KeyBinding, TitlebarOptions, WindowBounds, WindowOptions, px,
    size,
};

struct Stderr;

impl log::Log for Stderr {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            eprintln!("{} {}: {}", record.level(), record.target(), record.args());
        }
    }

    fn flush(&self) {}
}

fn main() {
    log::set_logger(&Stderr).ok();
    let debug = std::env::var("PEEP_LOG").is_ok_and(|level| level == "debug");
    log::set_max_level(if debug {
        log::LevelFilter::Debug
    } else {
        log::LevelFilter::Warn
    });

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(|cx: &mut App| {
            gpui_kit::init(cx);
            theme::init(cx);
            cx.bind_keys([KeyBinding::new("ctrl-b", app::ToggleSidebar, None)]);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1280.), px(720.)),
                    cx,
                ))),
                window_min_size: Some(size(px(480.), px(360.))),
                titlebar: Some(TitlebarOptions {
                    title: Some("Peep".into()),
                    ..Default::default()
                }),
                app_id: Some("peep".into()),
                // O padrão do GPUI segura janela sem foco em 30 fps. Quem assiste uma tela enquanto
                // joga em outra janela está exatamente nesse caso.
                inactive_frame_interval: None,
                ..Default::default()
            };
            let window = gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| app::Peep::new(config::Config::path(), window, cx))
            });
            // Sem janela não há como usar nem fechar o app: melhor cair com o motivo.
            cx.spawn(async move |_| {
                if let Err(error) = window.await {
                    eprintln!("erro ao abrir a janela: {error:#}");
                    std::process::exit(1);
                }
            })
            .detach();
            cx.activate(true);
        });
}
