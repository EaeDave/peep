//! Peep: app nativo de Windows e Linux.
// Sem isto o Windows abre um terminal junto com a janela.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod api;
mod app;
mod chat;
mod config;
mod connect;
mod link;
mod music;
mod notice;
mod platform;
mod profile;
mod room;
mod theme;
mod update;

use std::io::Write as _;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::StreamExt as _;
use gpui_kit::{
    App, AppContext as _, Bounds, Entity, Global, KeyBinding, QuitMode, TitlebarOptions,
    WindowBounds, WindowOptions, actions, px, size,
};

use platform::single::{Claim, Message};
use platform::sounds::{self, Sound};
use platform::tray::{self, Tray};

actions!(peep, [Quit]);

struct Stderr;

/// O `peep.log` ao lado da configuração: no Windows não há terminal onde ler o log.
static LOG_FILE: OnceLock<Mutex<std::fs::File>> = OnceLock::new();

impl log::Log for Stderr {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            let line = format!("{} {}: {}", record.level(), record.target(), record.args());
            eprintln!("{line}");
            if let Some(file) = LOG_FILE.get() {
                let mut file = file.lock().unwrap();
                // Um aviso em laço numa sessão longa não enche o disco.
                if file.metadata().is_ok_and(|meta| meta.len() > 4 << 20) {
                    return;
                }
                let day = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |since| since.as_secs() % 86_400);
                let (hours, minutes, seconds) = (day / 3600, day / 60 % 60, day % 60);
                writeln!(file, "{hours:02}:{minutes:02}:{seconds:02} UTC {line}").ok();
            }
        }
    }

    fn flush(&self) {}
}

/// Só o primeiro processo grava. Passou de 1 MB, o anterior vira `peep.old.log`.
fn open_log_file() {
    let path = config::Config::path().with_file_name("peep.log");
    if std::fs::metadata(&path).is_ok_and(|file| file.len() > 1 << 20) {
        std::fs::rename(&path, path.with_file_name("peep.old.log")).ok();
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).ok();
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    // Um erro de rede pode trazer o endereço de um link de sala privada.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(&path);
    if let Ok(mut file) = file {
        writeln!(file, "--- Peep {} ---", env!("CARGO_PKG_VERSION")).ok();
        LOG_FILE.set(Mutex::new(file)).ok();
    }
}

/// O que vive sem a janela. Com a bandeja, fechar a janela não fecha o app: a sala continua, e
/// Abrir mostra o mesmo `Peep` numa janela nova.
struct Shell {
    /// Nasce com a primeira janela.
    peep: Option<Entity<app::Peep>>,
    tray: Option<Tray>,
    /// Uma janela está abrindo: outro pedido não abre a segunda.
    opening: bool,
    /// O link de sala com que o sistema abriu o app, até o `Peep` poder segui-lo.
    link: Option<link::RoomLink>,
}

impl Global for Shell {}

impl Shell {
    fn tray_shown(cx: &App) -> bool {
        cx.global::<Self>().tray.as_ref().is_some_and(Tray::shown)
    }
}

fn main() {
    log::set_logger(&Stderr).ok();
    let debug = std::env::var("PEEP_LOG").is_ok_and(|level| level == "debug");
    log::set_max_level(if debug {
        log::LevelFilter::Debug
    } else {
        log::LevelFilter::Warn
    });
    if std::env::args_os().any(|arg| arg == "--atualizar") {
        update::from_terminal();
    }

    let background = std::env::args().skip(1).any(|arg| arg == "--background");
    // O sistema entrega o link `peep://` como argumento. Num reinício para atualizar, a sala
    // aberta vale mais que o link que abriu o processo velho.
    let link = std::env::args()
        .skip(1)
        .find(|arg| arg.starts_with("peep://"))
        .filter(|_| update::rejoin().is_none());
    // A versão nova (depois de atualizar) pode subir antes de a velha terminar de sair.
    let mut waits = if std::env::var_os(update::RELAUNCHED).is_some() {
        30
    } else {
        0
    };
    let mut incoming = loop {
        match platform::single::claim(link.as_deref()) {
            Claim::First(incoming) => {
                open_log_file();
                // Antes de tudo: a versão pronta que ficou do último uso abre no lugar desta.
                update::apply_on_launch();
                update::start();
                room::clean_leftover_sound();
                // O yt-dlp e o Deno do Peep Music, logo depois de instalar ou atualizar.
                music::tools::prepare();
                break incoming;
            }
            Claim::Second if waits > 0 => {
                waits -= 1;
                std::thread::sleep(Duration::from_millis(100));
            }
            // O que já está rodando mostra a janela dele.
            Claim::Second => return,
        }
    };
    std::thread::spawn(platform::handler::register);

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        // Fechar a última janela só fecha o app sem bandeja: quem decide é o on_window_closed.
        .with_quit_mode(QuitMode::Explicit)
        .run(move |cx: &mut App| {
            cx.set_app_identity(platform::APP_ID, "Peep");
            gpui_kit::init(cx);
            theme::init(cx);
            cx.bind_keys([
                KeyBinding::new("ctrl-b", app::ToggleSidebar, None),
                KeyBinding::new("ctrl-m", app::ToggleMuted, None),
                KeyBinding::new("f", app::ToggleFullscreen, Some("Sala && !Input")),
                KeyBinding::new("escape", app::Back, Some("Sala && !Input")),
                KeyBinding::new("ctrl-q", Quit, None),
                KeyBinding::new("ctrl-shift-s", app::ToggleScreen, Some("Sala && !Input")),
                KeyBinding::new("ctrl-shift-c", app::ToggleCamera, Some("Sala && !Input")),
                KeyBinding::new("c", app::ToggleCameras, Some("Sala && !Input")),
                KeyBinding::new("escape", app::CloseSettings, Some(app::SETTINGS_CONTEXT)),
            ]);
            cx.on_action(|_: &Quit, cx| quit(cx));

            let (events, mut tray_events) = futures::channel::mpsc::unbounded();
            cx.set_global(Shell {
                peep: None,
                tray: tray::spawn(events),
                opening: false,
                link: link.as_deref().and_then(link::parse),
            });
            // Sem bandeja não sobraria como abrir a janela de novo.
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() && !Shell::tray_shown(cx) {
                    quit(cx);
                }
                // Na bandeja ninguém vê vídeo: para de baixar; voltam quando a janela voltar.
                if let Some(peep) = cx.global::<Shell>().peep.clone() {
                    peep.update(cx, |peep, _| {
                        peep.drop_videos();
                        peep.drop_settings();
                        // Ninguém vê a própria imagem pela bandeja: a câmera não fica ligada.
                        peep.camera_off();
                    });
                }
            })
            .detach();
            cx.on_system_notification_response(|_, cx| open(None, cx));
            cx.spawn(async move |cx| {
                while let Some(event) = tray_events.next().await {
                    cx.update(|cx| match event {
                        tray::Event::Open(token) => {
                            update::check_soon();
                            open(token, cx)
                        }
                        tray::Event::ToggleAutostart => toggle_autostart(cx),
                        tray::Event::Restart => {
                            let rejoin = cx
                                .global::<Shell>()
                                .peep
                                .as_ref()
                                .and_then(|peep| peep.read(cx).rejoin_target());
                            restart_for_update(rejoin, cx)
                        }
                        tray::Event::CheckUpdate => update::check_now(),
                        tray::Event::Quit => quit(cx),
                    });
                }
            })
            .detach();
            let mut updates = update::state();
            cx.spawn(async move |cx| {
                while updates.changed().await.is_ok() {
                    let state = updates.borrow_and_update().clone();
                    cx.update(|cx| {
                        if let Some(tray) = &cx.global::<Shell>().tray {
                            tray.show_update(&state);
                        }
                    });
                }
            })
            .detach();
            cx.spawn(async move |cx| {
                while let Some(Message::Open {
                    activation_token,
                    link,
                }) = incoming.next().await
                {
                    cx.update(|cx| {
                        if let Some(link) = link.as_deref().and_then(link::parse) {
                            cx.global_mut::<Shell>().link = Some(link);
                        }
                        open(activation_token, cx)
                    });
                }
            })
            .detach();

            if !background || cx.global::<Shell>().link.is_some() {
                return open(None, cx);
            }
            // No login o app pode subir antes da barra: espera um pouco a bandeja antes de
            // desistir dela e mostrar a janela.
            cx.spawn(async move |cx| {
                for _ in 0..20 {
                    if cx.update(|cx| Shell::tray_shown(cx)) {
                        return;
                    }
                    cx.background_executor()
                        .timer(Duration::from_millis(250))
                        .await;
                }
                cx.update(|cx| open(None, cx));
            })
            .detach();
        });
}

/// Liga ou desliga o início com o sistema, pela bandeja ou pelas Configurações: a marca da
/// bandeja acompanha.
fn toggle_autostart(cx: &mut App) {
    match &cx.global::<Shell>().tray {
        Some(tray) => tray.toggle_autostart(),
        None => {
            if let Err(error) = platform::autostart::set(!platform::autostart::enabled()) {
                log::error!("iniciar com o sistema: {error}");
            }
        }
    }
}

/// Mostra a janela: traz para a frente a que está aberta, ou abre outra com o mesmo `Peep`. O
/// link de sala que chegou é seguido nela.
fn open(activation_token: Option<String>, cx: &mut App) {
    if let Some(window) = cx.windows().first() {
        let shell = cx.global_mut::<Shell>();
        // Com a janela ainda nascendo, o link fica para ela.
        let follow = match &shell.peep {
            Some(peep) => shell.link.take().map(|link| (peep.clone(), link)),
            None => None,
        };
        // Aqui o token não tem como chegar ao GPUI: sem ele o compositor pode só marcar a
        // janela como urgente em vez de trazê-la.
        window
            .update(cx, |_, window, cx| {
                window.activate_window();
                if let Some((peep, link)) = follow {
                    peep.update(cx, |peep, cx| peep.follow_link(link, window, cx));
                }
            })
            .ok();
        return;
    }
    let shell = cx.global_mut::<Shell>();
    if shell.opening {
        return;
    }
    shell.opening = true;
    cx.spawn(async move |cx| {
        #[cfg(target_os = "linux")]
        if let Some(token) = activation_token {
            reconnect_with(token, cx).await;
        }
        // O Windows não usa token de ativação.
        #[cfg(not(target_os = "linux"))]
        let _ = activation_token;
        cx.update(open_window);
    })
    .detach();
}

/// O GPUI só entrega o token de ativação do Wayland à primeira janela de cada conexão. Sem
/// janela aberta, refazer a conexão com o token de quem pediu deixa a janela nova pegar o foco.
#[cfg(target_os = "linux")]
async fn reconnect_with(token: String, cx: &mut gpui_kit::AsyncApp) {
    use gpui_kit::WindowingRequest;

    let Some(mut environment) = cx.update(|cx| cx.graphical_environment()) else {
        return;
    };
    if environment.wayland_display.is_none() {
        return;
    }
    environment.activation_token = Some(token);
    let headless = cx.update(|cx| cx.request_windowing(WindowingRequest::Headless));
    if let Err(error) = headless.await {
        log::warn!("token de ativação não aplicado: {error:#}");
        return;
    }
    let windowed = cx.update(|cx| cx.request_windowing(WindowingRequest::Windowed(environment)));
    if let Err(error) = windowed.await {
        log::error!("sem conexão com a tela: {error:#}");
    }
}

fn open_window(cx: &mut App) {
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
    let peep = cx.global::<Shell>().peep.clone();
    let window = gpui_kit::open_window(options, cx, move |window, cx| {
        let peep = match peep {
            Some(peep) => {
                peep.update(cx, |peep, cx| peep.attach(window, cx));
                peep
            }
            None => cx.new(|cx| app::Peep::new(config::Config::path(), window, cx)),
        };
        if let Some(link) = cx.global_mut::<Shell>().link.take() {
            // Depois de a janela nascer inteira: um aviso antes disso derrubaria o app.
            let peep = peep.clone();
            window.defer(cx, move |window, cx| {
                peep.update(cx, |peep, cx| peep.follow_link(link, window, cx));
            });
        }
        peep
    });
    cx.spawn(async move |cx| match window.await {
        Ok((_, peep)) => cx.update(|cx| {
            let shell = cx.global_mut::<Shell>();
            shell.peep = Some(peep);
            shell.opening = false;
        }),
        // Sem janela não há como usar o app: melhor cair com o motivo.
        Err(error) => {
            eprintln!("erro ao abrir a janela: {error:#}");
            std::process::exit(1);
        }
    })
    .detach();
    cx.activate(true);
}

/// O que tem de acontecer antes de o processo sair.
fn shut_down(cx: &mut App) {
    music::stop_all();
    // Solto, o ícone sai da bandeja na hora (no Windows ficaria até passar o mouse por cima).
    cx.global_mut::<Shell>().tray = None;
    // O processo sai sem esperar a thread do som da tela, que tiraria a fonte virtual dele.
    room::release_sound();
}

/// Reabre o app na versão pronta. `rejoin` é a sala a que ele volta sozinho. Sem som de saída:
/// a pessoa volta em seguida.
pub fn restart_for_update(rejoin: Option<String>, cx: &mut App) {
    let mut closed = false;
    update::restart(rejoin.as_deref(), || {
        shut_down(cx);
        closed = true;
    });
    // A troca foi feita e só a abertura falhou: sem bandeja, o app fecha e a versão nova abre
    // na próxima vez.
    if closed {
        cx.quit();
    }
}

/// Fecha o app, com a versão pronta no lugar. Numa sala, o som de saída toca antes, como o
/// cliente web faz ao fechar.
fn quit(cx: &mut App) {
    shut_down(cx);
    update::apply_on_quit();
    let in_room = cx
        .global::<Shell>()
        .peep
        .as_ref()
        .is_some_and(|peep| peep.read(cx).in_room());
    if !in_room {
        return cx.quit();
    }
    cx.spawn(async |cx| {
        sounds::play_and_wait(Sound::SelfLeave).await;
        // O último pedaço ainda está no buffer da saída quando a mistura termina.
        cx.background_executor()
            .timer(std::time::Duration::from_millis(150))
            .await;
        cx.update(|cx| cx.quit());
    })
    .detach();
}
