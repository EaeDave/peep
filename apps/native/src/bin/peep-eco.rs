//! Conferência manual do motor da sala (PEEP-23) contra um servidor de verdade, sem fazer som.
//!
//! `peep-eco`: duas sessões na mesma sala. A Ana publica um tom de 440 Hz e a Bia confere o que
//! chega: a mistura que tocaria no alto-falante vai para a medição no lugar da saída de som.
//!
//! No meio, o Caio entra pelo SDK direto transmitindo uma tela com som e uma câmera, e a Bia
//! confere que só baixa o que assiste, na camada que pede.
//!
//! Com a tela da Ana em 1080p a 60 fps no palco, a coluna de câmeras da tela cheia (PEEP-40):
//! desligada não assina câmera nenhuma; com quatro câmeras, assina três na camada de baixo, e a
//! tela segue nos mesmos fps.
//!
//! Depois, a sala privada: fora da lista, o link sem a chave não abre nada; a Bia entra pelo
//! link com a chave, ouve a Ana e fala no chat com o passe da sala; trocar o link derruba o
//! antigo e quem está dentro fica.
//!
//! `peep-eco transmissao CÓDIGO`: só o Caio, transmitindo na sala até Ctrl+C, para conferir a
//! janela.
//!
//! `peep-eco real`: uma sessão sozinha com o microfone e a saída de som de verdade. Sozinha na
//! sala ela não toca nada. Confere que os dispositivos abrem e fecham, e mede processador e
//! memória com a sessão parada.
//!
//! O servidor vem de `PEEP_API` e `PEEP_SECRET`; sem eles, o servidor de teste local.

// O `RUNTIME`, o `HTTP` e as entradas por link interessam aqui.
#[allow(dead_code)]
#[path = "../api.rs"]
mod api;
// Sem `allow`: este teste usa o motor inteiro, então código morto nele aparece aqui.
#[path = "../room.rs"]
mod room;
// A mesma escolha de câmeras da janela.
#[path = "../app/column.rs"]
mod column;

use std::collections::HashMap;
use std::fmt::Display;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use livekit::options::{TrackPublishOptions, VideoEncoding};
use livekit::prelude::{
    LocalAudioTrack, LocalTrack, LocalVideoTrack, Room, RoomEvent, RoomOptions, TrackSource,
};
use livekit::webrtc::audio_frame::AudioFrame;
use livekit::webrtc::audio_source::native::NativeAudioSource;
use livekit::webrtc::audio_source::{AudioSourceOptions, RtcAudioSource};
use livekit::webrtc::prelude::{
    I420Buffer, RtcVideoSource, VideoFrame, VideoResolution, VideoRotation,
};
use livekit::webrtc::video_source::native::NativeVideoSource;
use room::{
    CameraPreview, Feed, Join, Link, Lost, Member, MicSource, Options, Quality, Render, Session,
    Share, Snapshot, Source, Still, Watch,
};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

/// Quanto cada passo pode demorar. O servidor leva até uns 2 s para avisar quem está falando.
const LIMIT: Duration = Duration::from_secs(10);
const RATE: f32 = 48_000.0;

struct Checks {
    failed: u32,
}

impl Checks {
    fn check(&mut self, name: &str, ok: bool, detail: impl Display) {
        println!("{} {name}: {detail}", if ok { "ok    " } else { "FALHOU" });
        self.failed += !ok as u32;
    }
}

/// O endereço da room-api e a chave.
fn server() -> (String, String) {
    let env = |key, default: &str| std::env::var(key).unwrap_or_else(|_| default.to_owned());
    let base = env("PEEP_API", "http://127.0.0.1:8097");
    (
        base.trim_end_matches('/').to_owned(),
        env("PEEP_SECRET", "teste-local"),
    )
}

async fn post(path: &str, body: Value) -> Result<Value> {
    let (base, secret) = server();
    let response = api::HTTP
        .post(format!("{base}{path}"))
        .bearer_auth(secret)
        .json(&body)
        .send()
        .await
        .with_context(|| format!("sem resposta da room-api em {base}"))?
        .error_for_status()?;
    Ok(response.json().await?)
}

async fn create_room() -> Result<String> {
    let room = post("/rooms", json!({ "name": "peep-eco" })).await?;
    Ok(room["code"].as_str().context("sala sem código")?.to_owned())
}

async fn join(code: &str, name: &str) -> Result<Join> {
    let join = post(&format!("/rooms/{code}/join"), json!({ "name": name })).await?;
    let text = |key: &str| {
        let value = join[key].as_str().context("entrada incompleta")?;
        Ok::<_, anyhow::Error>(value.to_owned())
    };
    let (base, secret) = server();
    Ok(Join {
        url: text("url")?,
        token: text("token")?,
        still: Some(Still {
            url: format!("{base}/rooms/{code}"),
            secret,
        }),
    })
}

/// Manda uma mensagem ao chat da sala `code` com a chave `bearer`; devolve o status.
async fn chat_as(bearer: &str, code: &str, name: &str, identity: &str, text: &str) -> u16 {
    let (base, _) = server();
    let sent = api::HTTP
        .post(format!("{base}/rooms/{code}/messages"))
        .bearer_auth(bearer)
        .json(&json!({ "name": name, "identity": identity, "text": text }))
        .send()
        .await;
    sent.map_or(0, |response| response.status().as_u16())
}

/// O próximo pacote de `topic` que chega pela sala.
async fn next_packet(
    inbox: &mut mpsc::UnboundedReceiver<room::Data>,
    topic: &str,
) -> Option<room::Data> {
    let found = async {
        while let Some(data) = inbox.recv().await {
            if data.topic.as_deref() == Some(topic) {
                return Some(data);
            }
        }
        None
    };
    tokio::time::timeout(LIMIT, found).await.ok().flatten()
}

/// A sala privada (PEEP-39, PEEP-45): fora da lista, entrada pelo link com a chave (nunca só um
/// dos dois), e o Trocar link.
async fn private(checks: &mut Checks) -> Result<()> {
    let (base, secret) = server();
    let created = post("/rooms", json!({ "name": "peep-eco", "private": true })).await?;
    let code = created["code"]
        .as_str()
        .context("sala sem código")?
        .to_owned();
    let link = created["link"]
        .as_str()
        .context("sala privada sem link")?
        .to_owned();
    let listed = api::rooms(base.clone(), secret.clone()).await;
    checks.check(
        "a sala privada não aparece na lista",
        listed
            .as_ref()
            .is_ok_and(|server| server.rooms.iter().all(|room| room.code != code)),
        format!("{code} fora de GET /rooms"),
    );

    let options = |muted, hz| Options {
        muted,
        deafened: false,
        mic: MicSource::Tone(hz),
        output: None,
        denoise: false,
        camera: None,
        volumes: HashMap::new(),
        stream_volumes: HashMap::new(),
        emoji: String::new(),
    };
    let entry =
        |name: &str| api::invite(base.clone(), secret.clone(), link.clone(), name.to_owned());
    let invited = |result: Result<api::Invited, api::Error>| {
        result.map_err(|error| anyhow::anyhow!("entrada pelo link recusada: {error:?}"))
    };
    let keyless = api::invite(base.clone(), String::new(), link.clone(), "Caio".into()).await;
    checks.check(
        "o link sem a chave do servidor não abre a sala",
        matches!(keyless, Err(api::Error::Key)),
        format!("{:?}", keyless.err()),
    );
    let ana_in = invited(entry("Ana").await)?;
    let ana = Session::start(ana_in.join, options(false, 440.0), tap().0);
    let mut ana_state = ana.snapshot();
    let mut ana_inbox = ana.data().context("sem dados da Ana")?;
    let bia_in = invited(entry("Bia").await)?;
    checks.check(
        "a Bia entra pelo link com a chave e recebe o passe da sala",
        bia_in.code == code && bia_in.pass.as_ref().is_some_and(|pass| !pass.is_empty()),
        format!("sala {}", bia_in.code),
    );
    let bia_pass = bia_in.pass.clone().unwrap_or_default();
    let (play, mut ear) = tap();
    let bia = Session::start(bia_in.join, options(true, 880.0), play);
    let mut state = bia.snapshot();
    let mut bia_inbox = bia.data().context("sem dados da Bia")?;
    let seen = until(&mut state, |s| {
        s.link == Link::Connected && named(s, "Ana").is_some_and(|ana| ana.mic)
    })
    .await;
    // O que já estava a caminho antes de a Ana aparecer fica de fora.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let heard = listen(&mut ear.heard, 1.0).await;
    let (hz, level) = (peak(&heard), dbfs(&heard));
    checks.check(
        "a Bia vê e ouve a Ana",
        seen && (hz - 440.0).abs() <= 4.0 && level > -40.0,
        format!("pico em {hz:.0} Hz, {level:.1} dBFS"),
    );

    until(&mut ana_state, |s| named(s, "Bia").is_some()).await;
    let bia_id = state.borrow().members[0].identity.clone();
    let status = chat_as(&bia_pass, &code, "Bia", &bia_id, "oi pelo link").await;
    let received = next_packet(&mut ana_inbox, "chat").await;
    checks.check(
        "a Bia fala no chat com o passe da sala",
        status < 300
            && received.as_ref().is_some_and(|data| {
                String::from_utf8_lossy(&data.payload).contains("oi pelo link")
            }),
        format!("status {status}"),
    );
    let other = api::rooms(base.clone(), bia_pass.clone()).await;
    let elsewhere = chat_as(&bia_pass, "ABC-DEF", "Bia", &bia_id, "x").await;
    checks.check(
        "o passe não lista salas nem serve em outra",
        matches!(other, Err(api::Error::Key)) && elsewhere == 401,
        format!("GET /rooms {:?}, outra sala {elsewhere}", other.err()),
    );

    let keyed = chat_as(&secret, &code, "Bia", &bia_id, "com a chave").await;
    checks.check(
        "na sala privada a chave do servidor sozinha não vale, só o passe",
        keyed == 404,
        format!("status {keyed}"),
    );

    let rotated = api::new_link(base.clone(), ana_in.pass.unwrap_or_default(), code.clone())
        .await
        .map_err(|error| anyhow::anyhow!("trocar link: {error:?}"))?;
    let old = api::invite(
        base.clone(),
        secret.clone(),
        link.clone(),
        "Caio".to_owned(),
    )
    .await;
    let fresh = api::invite(
        base.clone(),
        secret.clone(),
        rotated.link.clone(),
        "Caio".to_owned(),
    )
    .await;
    checks.check(
        "depois do Trocar link o antigo não entra e o novo entra",
        rotated.link != link && matches!(old, Err(api::Error::Missing)) && fresh.is_ok(),
        format!("antigo: {:?}", old.err()),
    );
    let stale = chat_as(&bia_pass, &code, "Bia", &bia_id, "chave velha").await;
    checks.check(
        "o passe do link antigo para de valer",
        stale == 401,
        format!("status {stale}"),
    );
    // Quem está dentro sabe do link novo pela sala e pega o passe novo com ele.
    let told = next_packet(&mut bia_inbox, "peep.link").await;
    let told_link = told
        .as_ref()
        .and_then(|data| serde_json::from_slice::<Value>(&data.payload).ok())
        .and_then(|value| value["link"].as_str().map(str::to_owned));
    checks.check(
        "a sala avisa quem está dentro do link novo",
        told.as_ref().is_some_and(|data| data.from.is_none())
            && told_link.as_deref() == Some(rotated.link.as_str()),
        format!("{told_link:?}"),
    );
    let renewed = api::invite(
        base.clone(),
        secret.clone(),
        told_link.unwrap_or_default(),
        "Bia".to_owned(),
    )
    .await;
    let status = match renewed.ok().and_then(|renewed| renewed.pass) {
        Some(pass) => chat_as(&pass, &code, "Bia", &bia_id, "segui na sala").await,
        None => 0,
    };
    let received = next_packet(&mut ana_inbox, "chat").await;
    checks.check(
        "depois do Trocar link a Bia segue na sala e no chat",
        state.borrow().link == Link::Connected
            && status < 300
            && status > 0
            && received.as_ref().is_some_and(|data| {
                String::from_utf8_lossy(&data.payload).contains("segui na sala")
            }),
        format!("status {status}"),
    );
    drop(bia);
    drop(ana);
    Ok(())
}

/// O que o teste tem de uma sessão que toca pelo `tap`.
struct Ear {
    /// A mistura, em quadros de 10 ms.
    heard: mpsc::UnboundedReceiver<Vec<i16>>,
    /// Cada saída que o motor abriu: a escolhida e o aviso de "a saída parou", para o teste
    /// disparar.
    lost: mpsc::UnboundedReceiver<(Option<String>, Lost)>,
}

/// O que o motor chama para abrir a saída de som.
type Play = Box<dyn FnMut(Option<&str>, Render, Lost) -> Result<Box<dyn Send>, String> + Send>;

/// No lugar da saída de som: puxa a mistura no ritmo de um alto-falante e entrega ao `Ear`.
fn tap() -> (Play, Ear) {
    let (hearing, heard) = mpsc::unbounded_channel();
    let (losing, lost) = mpsc::unbounded_channel();
    let play = move |id: Option<&str>, mut render: Render, lost: Lost| {
        losing.send((id.map(str::to_owned), lost)).ok();
        let hearing = hearing.clone();
        // O motor solta o `stop` quando a saída fecha, e a tarefa para junto.
        let (stop, mut stopped) = oneshot::channel::<()>();
        api::RUNTIME.spawn(async move {
            let mut beat = tokio::time::interval(Duration::from_millis(10));
            loop {
                tokio::select! {
                    _ = &mut stopped => break,
                    _ = beat.tick() => {
                        let mut frame = vec![0; 480];
                        render(&mut frame, Duration::ZERO);
                        hearing.send(frame).ok();
                    }
                }
            }
        });
        Ok(Box::new(stop) as Box<dyn Send>)
    };
    (Box::new(play), Ear { heard, lost })
}

/// Espera o estado passar em `test`.
async fn until(
    snapshot: &mut watch::Receiver<Snapshot>,
    test: impl FnMut(&Snapshot) -> bool,
) -> bool {
    let found = tokio::time::timeout(LIMIT, snapshot.wait_for(test)).await;
    found.is_ok_and(|found| found.is_ok())
}

/// Alguém de fora transmitindo: a sala e as tarefas que alimentam as trilhas.
struct Broadcast {
    room: Room,
    feeds: Vec<JoinHandle<()>>,
}

/// O Caio entra pelo SDK direto e transmite uma tela de 1280x720 a 30 fps (com a camada de
/// simulcast padrão de tela, a metade), o som dela (um tom de 660 Hz) e uma câmera.
async fn broadcast(code: &str) -> Result<Broadcast> {
    let join = join(code, "Caio").await?;
    let (room, _) = Room::connect(&join.url, &join.token, RoomOptions::default()).await?;
    let local = room.local_participant();
    let mut feeds = Vec::new();
    for (source, name, tint) in [
        (TrackSource::Screenshare, "tela", (90, 150)),
        (TrackSource::Camera, "camera", (160, 110)),
    ] {
        let video = NativeVideoSource::new(
            VideoResolution {
                width: 1280,
                height: 720,
            },
            false,
        );
        let track =
            LocalVideoTrack::create_video_track(name, RtcVideoSource::Native(video.clone()));
        // Sem isto o SDK escolhe para tela 15 fps ou menos.
        let options = TrackPublishOptions {
            source,
            video_encoding: Some(VideoEncoding {
                max_bitrate: 1_500_000,
                max_framerate: 30.0,
            }),
            ..Default::default()
        };
        local
            .publish_track(LocalTrack::Video(track), options)
            .await?;
        feeds.push(pump(video, tint));
    }
    let sound = NativeAudioSource::new(AudioSourceOptions::default(), RATE as u32, 1, 0);
    let track =
        LocalAudioTrack::create_audio_track("som-da-tela", RtcAudioSource::Native(sound.clone()));
    let options = TrackPublishOptions {
        source: TrackSource::ScreenshareAudio,
        ..Default::default()
    };
    local
        .publish_track(LocalTrack::Audio(track), options)
        .await?;
    feeds.push(api::RUNTIME.spawn(async move {
        let step = std::f32::consts::TAU * 660.0 / RATE;
        let mut phase = 0f32;
        let mut beat = tokio::time::interval(Duration::from_millis(10));
        loop {
            beat.tick().await;
            let data: Vec<i16> = (0..480)
                .map(|_| {
                    phase = (phase + step) % std::f32::consts::TAU;
                    (phase.sin() * 8000.0) as i16
                })
                .collect();
            let frame = AudioFrame {
                data: data.into(),
                sample_rate: RATE as u32,
                num_channels: 1,
                samples_per_channel: 480,
            };
            sound.capture_frame(&frame).await.ok();
        }
    }));
    Ok(Broadcast { room, feeds })
}

/// Quadros de 1280x720 a 30 fps em `video`: faixas que andam, porque imagem parada o codificador
/// quase não manda.
fn pump(video: NativeVideoSource, tint: (u8, u8)) -> JoinHandle<()> {
    api::RUNTIME.spawn(async move {
        let mut beat = tokio::time::interval(Duration::from_micros(33_333));
        let mut n = 0u64;
        loop {
            beat.tick().await;
            n += 1;
            let mut buffer = I420Buffer::new(1280, 720);
            let (stride, _, _) = buffer.strides();
            let (y, u, v) = buffer.data_mut();
            let ramp: Vec<u8> = (0..1280 + 720)
                .map(|x| (x / 4 + n as usize * 3) as u8 | 0x40)
                .collect();
            for (row, line) in y.chunks_mut(stride as usize).enumerate() {
                line[..1280].copy_from_slice(&ramp[row..row + 1280]);
            }
            u.fill(tint.0);
            v.fill(tint.1);
            video.capture_frame(&VideoFrame {
                rotation: VideoRotation::VideoRotation0,
                timestamp_us: n as i64 * 33_333,
                frame_metadata: None,
                buffer,
            });
        }
    })
}

/// Alguém de fora só com a câmera ligada (720p com simulcast). `subscribed` acende quando o
/// servidor avisa que alguém assinou a câmera: a prova de que a assinatura chegou lá.
struct Lens {
    room: Room,
    subscribed: Arc<AtomicBool>,
    feeds: [JoinHandle<()>; 2],
}

async fn lens(code: &str, name: &str) -> Result<Lens> {
    let join = join(code, name).await?;
    // Sem assinar as outras câmeras: o aviso de assinatura é só o da Bia.
    let mut options = RoomOptions::default();
    options.auto_subscribe = false;
    let (room, mut events) = Room::connect(&join.url, &join.token, options).await?;
    let video = NativeVideoSource::new(
        VideoResolution {
            width: 1280,
            height: 720,
        },
        false,
    );
    let track =
        LocalVideoTrack::create_video_track("camera", RtcVideoSource::Native(video.clone()));
    let options = TrackPublishOptions {
        source: TrackSource::Camera,
        simulcast: true,
        ..Default::default()
    };
    room.local_participant()
        .publish_track(LocalTrack::Video(track), options)
        .await?;
    let subscribed = Arc::new(AtomicBool::new(false));
    let told = subscribed.clone();
    let listen = api::RUNTIME.spawn(async move {
        while let Some(event) = events.recv().await {
            if matches!(event, RoomEvent::LocalTrackSubscribed { .. }) {
                told.store(true, Ordering::Relaxed);
            }
        }
    });
    Ok(Lens {
        room,
        subscribed,
        feeds: [pump(video, (160, 110)), listen],
    })
}

/// Quais câmeras alguém assinou até agora.
fn subscribed(lenses: &[Lens]) -> Vec<bool> {
    lenses
        .iter()
        .map(|lens| lens.subscribed.load(Ordering::Relaxed))
        .collect()
}

/// A coluna de câmeras da tela cheia, com a Bia assistindo `screen` em 1080p a 60 fps: quatro
/// pessoas ligam a câmera; desligada, a coluna não assina nenhuma; ligada, assina as três que a
/// janela escolhe na camada de baixo, e a quarta não.
async fn column(
    checks: &mut Checks,
    code: &str,
    bia: &Session,
    state: &mut watch::Receiver<Snapshot>,
    screen: &Watch,
) -> Result<()> {
    let names = ["Cam1", "Cam2", "Cam3", "Cam4"];
    let mut lenses = Vec::new();
    for name in names {
        lenses.push(lens(code, name).await?);
    }
    let seen = until(state, |s| {
        names
            .iter()
            .all(|name| named(s, name).is_some_and(|cam| cam.camera))
    })
    .await;
    checks.check("Bia vê quatro câmeras ligadas", seen, names.join(", "));
    let ids: Vec<String> = names
        .iter()
        .filter_map(|name| named(&state.borrow(), name).map(|cam| cam.identity.clone()))
        .collect();
    let cameras: Vec<&str> = ids.iter().map(String::as_str).collect();

    // A janela em tela cheia com a coluna desligada não assiste câmera nenhuma.
    tokio::time::sleep(Duration::from_secs(5)).await;
    let without = rate(screen).await;
    let none = subscribed(&lenses);
    checks.check(
        "tela cheia com a coluna desligada: nenhuma câmera assinada",
        none.iter().all(|on| !on),
        format!("assinadas {none:?}"),
    );

    let chosen = column::slots(&[], &cameras, &HashMap::new());
    let width = column::width(1920.);
    let tile = (width as u32, (width * 9. / 16.) as u32);
    let watches: Vec<Watch> = chosen
        .iter()
        .map(|identity| {
            let watch = bia.watch(identity, Feed::Camera);
            watch.set_size(tile.0, tile.1);
            watch
        })
        .collect();
    let mut sizes = Vec::new();
    for watch in &watches {
        sizes.push(frame(watch, |width, _| width <= 320).await);
    }
    let wanted: Vec<bool> = ids.iter().map(|id| chosen.contains(id)).collect();
    let reached = tokio::time::timeout(LIMIT, async {
        while subscribed(&lenses) != wanted {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .is_ok();
    let with = rate(screen).await;
    checks.check(
        "com quatro câmeras, a coluna assina três na camada de baixo",
        reached && chosen.len() == 3 && sizes.iter().all(Option::is_some),
        format!(
            "bloco {tile:?}, quadros {sizes:?}, assinadas {:?}",
            subscribed(&lenses)
        ),
    );
    checks.check(
        "a tela em 1080p a 60 fps segue igual com três câmeras na coluna",
        with >= 45.0 && with >= without - 5.0,
        format!("{with:.1} fps com a coluna, {without:.1} fps sem"),
    );

    drop(watches);
    for lens in lenses {
        lens.feeds.iter().for_each(JoinHandle::abort);
        lens.room.close().await?;
    }
    let left = until(state, |s| names.iter().all(|name| named(s, name).is_none())).await;
    checks.check("as câmeras saem", left, "fora da lista");
    Ok(())
}

/// O próximo quadro de `watch` que passa em `test`.
async fn frame(watch: &Watch, mut test: impl FnMut(u32, u32) -> bool) -> Option<(u32, u32)> {
    let found = tokio::time::timeout(LIMIT, async {
        loop {
            let picture = watch.next().await;
            let whole = picture.bgra.len() == (picture.width * picture.height * 4) as usize;
            if whole && test(picture.width, picture.height) {
                return (picture.width, picture.height);
            }
        }
    });
    found.await.ok()
}

/// A Bia assiste o que o Caio transmite: nada desce sem assistir, a tela e o som dela descem
/// juntos, a camada segue o tamanho pedido, e soltar cancela.
async fn video(
    checks: &mut Checks,
    code: &str,
    bia: &Session,
    state: &mut watch::Receiver<Snapshot>,
    ear: &mut Ear,
) -> Result<()> {
    let caio = broadcast(code).await?;
    let seen = until(state, |s| {
        named(s, "Caio")
            .is_some_and(|caio| caio.screen && caio.camera && caio.screen_size == Some((1280, 720)))
    })
    .await;
    let caio_id = named(&state.borrow(), "Caio").map(|caio| caio.identity.clone());
    checks.check(
        "Bia vê o Caio transmitindo a tela e a câmera",
        seen,
        format!(
            "tela {:?}",
            named(&state.borrow(), "Caio").map(|caio| caio.screen_size)
        ),
    );
    let Some(caio_id) = caio_id else {
        return Ok(());
    };
    let level = dbfs(&listen(&mut ear.heard, 1.0).await);
    checks.check(
        "sem assistir, o som da tela não desce",
        level < -60.0,
        format!("{level:.1} dBFS"),
    );

    let screen = bia.watch(&caio_id, Feed::Screen);
    let full = frame(&screen, |width, _| width == 1280).await;
    let start = (screen.decoded(), Instant::now());
    tokio::time::sleep(Duration::from_secs(2)).await;
    let fps = (screen.decoded() - start.0) as f64 / start.1.elapsed().as_secs_f64();
    checks.check(
        "assistir a tela traz os quadros inteiros",
        full == Some((1280, 720)) && fps >= 20.0,
        format!("{full:?}, {fps:.1} fps convertidos (publicados 30)"),
    );
    let tone = listen(&mut ear.heard, 1.0).await;
    let (hz, normal) = (peak(&tone), dbfs(&tone));
    checks.check(
        "assistindo, o som da tela chega",
        (hz - 660.0).abs() <= 4.0 && normal > -40.0,
        format!("pico em {hz:.0} Hz, {normal:.1} dBFS"),
    );
    bia.set_stream_volume(&caio_id, 0.0);
    let zeroed = until(state, |s| {
        named(s, "Caio").is_some_and(|caio| caio.stream_volume == 0.0 && caio.volume == 1.0)
    })
    .await;
    let level = dbfs(&listen(&mut ear.heard, 0.5).await);
    checks.check(
        "o volume da transmissão cala só o som da tela",
        zeroed && level < -60.0,
        format!("{level:.1} dBFS"),
    );
    bia.set_stream_volume(&caio_id, 1.0);

    screen.set_size(320, 180);
    let small = frame(&screen, |width, _| width < 1280).await;
    checks.check(
        "num bloco pequeno desce a camada de baixo",
        small.is_some_and(|(width, _)| width <= 640),
        format!("{small:?}"),
    );
    screen.set_size(1920, 1080);
    let back = frame(&screen, |width, _| width == 1280).await;
    checks.check(
        "no palco volta a camada cheia",
        back.is_some(),
        format!("{back:?}"),
    );

    let camera = bia.watch(&caio_id, Feed::Camera);
    let seen = frame(&camera, |_, _| true).await;
    checks.check(
        "a câmera chega no bloco",
        seen.is_some(),
        format!("{seen:?}"),
    );
    drop(camera);

    drop(screen);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let level = dbfs(&listen(&mut ear.heard, 0.5).await);
    checks.check(
        "soltar a tela para o som dela",
        level < -60.0,
        format!("{level:.1} dBFS"),
    );

    for feed in &caio.feeds {
        feed.abort();
    }
    caio.room.close().await?;
    let left = until(state, |s| named(s, "Caio").is_none()).await;
    checks.check("o Caio sai", left, "fora da lista");
    Ok(())
}

/// Quadros convertidos por segundo em `watch` ao longo de 2 s.
async fn rate(watch: &Watch) -> f64 {
    let start = (watch.decoded(), Instant::now());
    tokio::time::sleep(Duration::from_secs(2)).await;
    (watch.decoded() - start.0) as f64 / start.1.elapsed().as_secs_f64()
}

/// Quantos quadros por segundo `watch` entrega a quem pega cada um, ao longo de `seconds`.
async fn pull(watch: &Watch, seconds: f32) -> f64 {
    let (start, mut count) = (Instant::now(), 0u32);
    let window = Duration::from_secs_f32(seconds);
    tokio::time::timeout(window, async {
        loop {
            watch.next().await;
            count += 1;
        }
    })
    .await
    .ok();
    count as f64 / start.elapsed().as_secs_f64()
}

/// Quanto levou, a cada aviso de `GET /rooms/events` até `deadline`, para a lista mostrar a Ana
/// sem microfone em `code`. Só o aviso conta: a consulta de 5 s do app não entra.
async fn listed_mute(
    changed: &mut tokio::sync::mpsc::Receiver<()>,
    code: &str,
    deadline: Instant,
) -> Option<Duration> {
    let start = Instant::now();
    while tokio::time::timeout_at(deadline.into(), changed.recv())
        .await
        .ok()
        .flatten()
        .is_some()
    {
        let (base, secret) = server();
        let listed = api::rooms(base, secret).await.ok()?;
        let muted = listed
            .rooms
            .iter()
            .filter(|room| room.code == code)
            .flat_map(|room| &room.people)
            .any(|p| p.name == "Ana" && !p.mic);
        if muted {
            return Some(start.elapsed());
        }
    }
    None
}

/// O `preview` que a room-api mostra para `identity` na sala `code`.
async fn listed_still(code: &str, identity: &str) -> Option<String> {
    let (base, secret) = server();
    let listed = api::rooms(base, secret).await.ok()?;
    let room = listed.rooms.into_iter().find(|room| room.code == code)?;
    let person = room.people.into_iter().find(|p| p.identity == identity)?;
    person.preview
}

/// Quantos estão assistindo a tela de `identity`, como `snapshot` mostra.
fn viewers(snapshot: &Snapshot, identity: &str) -> usize {
    snapshot
        .members
        .iter()
        .filter(|member| member.watching.as_deref() == Some(identity))
        .count()
}

/// A Ana vê a própria tela pelo bloco Tua tela: a prévia sai da captura, no tamanho e no ritmo
/// pedidos, para quando ninguém pega, e não baixa os fps da transmissão. Também manda a
/// miniatura para a room-api, e a sala sabe quem está assistindo.
async fn preview(
    checks: &mut Checks,
    code: &str,
    ana: &Session,
    ana_state: &mut watch::Receiver<Snapshot>,
    screen: &Watch,
) -> Result<()> {
    let ana_id = ana_state.borrow().members[0].identity.clone();
    let mirror = ana.watch(&ana_id, Feed::Screen);
    mirror.set_size(640, 360);
    let size = frame(&mirror, |_, _| true).await;
    let (stream, shown) = tokio::join!(rate(screen), pull(&mirror, 2.));
    checks.check(
        "a prévia da própria tela chega no tamanho do bloco a 15 fps",
        size == Some((640, 360)) && (12.0..=16.5).contains(&shown),
        format!("{size:?}, {shown:.1} fps"),
    );
    checks.check(
        "com a prévia aberta a transmissão segue a 30 fps",
        (24.0..=33.0).contains(&stream),
        format!("{stream:.1} fps"),
    );
    mirror.set_rate(30);
    mirror.set_size(1920, 1080);
    let size = frame(&mirror, |width, _| width == 1280).await;
    let shown = pull(&mirror, 2.).await;
    checks.check(
        "no palco a prévia vai a 30 fps e não passa de 720p",
        size == Some((1280, 720)) && (24.0..=33.0).contains(&shown),
        format!("{size:?}, {shown:.1} fps"),
    );
    // Ninguém pega: depois de 250 ms a captura para de fazer prévia.
    tokio::time::sleep(Duration::from_millis(600)).await;
    let before = mirror.decoded();
    tokio::time::sleep(Duration::from_secs(1)).await;
    let idle = mirror.decoded() - before;
    let back = frame(&mirror, |_, _| true).await.is_some()
        && tokio::time::timeout(LIMIT, mirror.next()).await.is_ok();
    checks.check(
        "quadro não pego em 250 ms para a prévia, e pegar volta",
        idle == 0 && back,
        format!("{idle} quadros feitos sem ninguém pegar"),
    );
    mirror.set_size(0, 0);
    // O quadro que já estava a caminho ainda chega.
    tokio::time::sleep(Duration::from_millis(300)).await;
    mirror.latest();
    let paused = pull(&mirror, 1.).await;
    checks.check(
        "a prévia pausada não faz quadros",
        paused == 0.0,
        format!("{paused:.1} fps"),
    );
    drop(mirror);

    // A miniatura vai para a room-api assim que a tela desenha alguma coisa.
    let stamp = tokio::time::timeout(LIMIT, async {
        loop {
            if let Some(stamp) = listed_still(code, &ana_id).await {
                return stamp;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .ok();
    let (base, secret) = server();
    let jpeg = api::still(base, secret, code.to_owned(), ana_id.clone())
        .await
        .ok();
    let decoded = jpeg
        .as_deref()
        .and_then(|jpeg| image::load_from_memory_with_format(jpeg, image::ImageFormat::Jpeg).ok())
        .map(|image| (image.width(), image.height()));
    checks.check(
        "a miniatura 320x180 da tela chega à room-api",
        stamp.is_some() && decoded == Some((320, 180)),
        format!(
            "preview {stamp:?}, {decoded:?}, {} bytes",
            jpeg.map_or(0, |jpeg| jpeg.len())
        ),
    );
    Ok(())
}

/// O atributo `assistindo` com três pessoas: a Bia (que já assiste) e a Duda assistem a Ana, a
/// Duda sai, a Bia para de assistir.
async fn audience(
    checks: &mut Checks,
    code: &str,
    ana_state: &mut watch::Receiver<Snapshot>,
    screen: Watch,
) -> Result<()> {
    let ana_id = ana_state.borrow().members[0].identity.clone();
    let both = until(ana_state, |s| viewers(s, &ana_id) == 1).await;
    let options = Options {
        muted: true,
        deafened: false,
        mic: MicSource::Tone(770.0),
        output: None,
        denoise: false,
        camera: None,
        volumes: HashMap::new(),
        stream_volumes: HashMap::new(),
        emoji: String::new(),
    };
    let duda = Session::start(join(code, "Duda").await?, options, tap().0);
    let mut duda_state = duda.snapshot();
    until(&mut duda_state, |s| s.link == Link::Connected).await;
    let watching = duda.watch(&ana_id, Feed::Screen);
    let two = until(ana_state, |s| viewers(s, &ana_id) == 2).await;
    let names: Vec<String> = ana_state
        .borrow()
        .members
        .iter()
        .filter(|member| member.watching.as_deref() == Some(ana_id.as_str()))
        .map(|member| member.name.clone())
        .collect();
    checks.check(
        "a Ana vê quem assiste a tela dela",
        both && two && names.contains(&"Bia".to_owned()) && names.contains(&"Duda".to_owned()),
        names.join(", "),
    );
    // A Duda desliga o som: a Ana vê o fone cortado dela, e assistir continua contando.
    duda.set_deafened(true);
    let deaf = until(ana_state, |s| {
        named(s, "Duda").is_some_and(|duda| duda.deafened) && viewers(s, &ana_id) == 2
    })
    .await;
    duda.set_deafened(false);
    let hearing = until(ana_state, |s| {
        named(s, "Duda").is_some_and(|duda| !duda.deafened)
    })
    .await;
    checks.check(
        "a Ana vê quando a Duda desliga e religa o som",
        deaf && hearing,
        "ensurdecido",
    );
    // O emoji vai no mesmo pedido de atributos e não apaga os outros.
    duda.set_emoji("🐸");
    let emoji = until(ana_state, |s| {
        named(s, "Duda").is_some_and(|duda| duda.emoji == "🐸") && viewers(s, &ana_id) == 2
    })
    .await;
    checks.check("a Ana vê o emoji que a Duda escolhe", emoji, "emoji");
    drop(watching);
    drop(duda);
    let left = until(ana_state, |s| {
        viewers(s, &ana_id) == 1 && named(s, "Duda").is_none()
    })
    .await;
    checks.check("quem sai deixa de contar", left, "1 assistindo");
    drop(screen);
    let none = until(ana_state, |s| viewers(s, &ana_id) == 0).await;
    checks.check(
        "quem volta para a grade deixa de contar",
        none,
        "0 assistindo",
    );
    Ok(())
}

/// A Ana transmite a tela de teste pelo motor e a Bia assiste: resolução e fps seguem a escolha,
/// a troca no meio não tira a Bia do palco, e parar some com a tela. A câmera é a de teste; a de
/// verdade só com `PEEP_ECO_CAMERA=1`, para não acender a câmera de quem roda o teste sem querer.
async fn share(
    checks: &mut Checks,
    code: &str,
    ana: &Session,
    ana_state: &mut watch::Receiver<Snapshot>,
    bia: &Session,
    state: &mut watch::Receiver<Snapshot>,
) -> Result<()> {
    let mut chosen = Share {
        source: Source::Test,
        quality: Quality {
            height: 720,
            fps: 30,
        },
        sound: false,
    };
    ana.share(chosen);
    let known = until(ana_state, |s| {
        s.sharing
            .is_some_and(|sharing| sharing.size == Some((2560, 1440)))
    })
    .await;
    let seen = until(state, |s| named(s, "Ana").is_some_and(|ana| ana.screen)).await;
    checks.check(
        "a Ana transmite e a Bia vê",
        known && seen,
        format!(
            "fonte {:?}",
            ana_state.borrow().sharing.and_then(|s| s.size)
        ),
    );
    let Some(ana_id) = named(&state.borrow(), "Ana").map(|ana| ana.identity.clone()) else {
        return Ok(());
    };
    let screen = bia.watch(&ana_id, Feed::Screen);
    let size = frame(&screen, |_, _| true).await;
    let fps = rate(&screen).await;
    checks.check(
        "720p a 30 fps chega assim",
        size == Some((1280, 720)) && (24.0..=33.0).contains(&fps),
        format!("{size:?}, {fps:.1} fps"),
    );
    preview(checks, code, ana, ana_state, &screen).await?;

    chosen.quality = Quality {
        height: 1080,
        fps: 60,
    };
    ana.share(chosen);
    let size = frame(&screen, |width, _| width == 1920).await;
    let fps = rate(&screen).await;
    checks.check(
        "trocar para 1080p a 60 fps no meio vale sem sair do palco",
        size == Some((1920, 1080)) && fps >= 45.0,
        format!("{size:?}, {fps:.1} fps"),
    );
    // A mesma conta com a prévia do palco aberta: 30 fps de prévia não podem baixar os 60.
    let ana_self = ana_state.borrow().members[0].identity.clone();
    let mirror = ana.watch(&ana_self, Feed::Screen);
    mirror.set_rate(30);
    mirror.set_size(1280, 720);
    let (with, shown) = tokio::join!(rate(&screen), pull(&mirror, 2.));
    checks.check(
        "1080p a 60 fps segue igual com a prévia do palco aberta",
        with >= 45.0 && with >= fps - 5.0 && shown >= 24.0,
        format!("{with:.1} fps (sem a prévia {fps:.1}), prévia {shown:.1} fps"),
    );
    drop(mirror);
    column(checks, code, bia, state, &screen).await?;

    ana.repick();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let fps = rate(&screen).await;
    checks.check(
        "trocar a fonte segue na mesma transmissão",
        fps >= 45.0,
        format!("{fps:.1} fps"),
    );
    audience(checks, code, ana_state, screen).await?;

    ana.stop_share();
    let gone = until(state, |s| named(s, "Ana").is_some_and(|ana| !ana.screen)).await;
    let off = ana_state.borrow().sharing.is_none();
    checks.check("parar tira a tela da sala", gone && off, "sem tela");
    let ana_id = ana_state.borrow().members[0].identity.clone();
    let cleared = tokio::time::timeout(LIMIT, async {
        while listed_still(code, &ana_id).await.is_some() {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .is_ok();
    checks.check(
        "a miniatura some da lista quando a transmissão para",
        cleared,
        "sem preview",
    );

    // Sem `PEEP_ECO_CAMERA` a Ana usa a câmera de teste: nenhuma câmera de verdade acende.
    let real = std::env::var_os("PEEP_ECO_CAMERA").is_some();
    let lens = (!real).then(|| "teste".to_owned());
    ana.choose_camera(lens.clone());
    ana.set_camera(true);
    let seen = until(state, |s| named(s, "Ana").is_some_and(|ana| ana.camera)).await;
    let camera = bia.watch(&ana_id, Feed::Camera);
    let size = frame(&camera, |_, _| true).await;
    checks.check(
        if real {
            "a câmera de verdade da Ana chega"
        } else {
            "a câmera (de teste) da Ana chega"
        },
        seen && size.is_some(),
        format!("{size:?}"),
    );
    ana.choose_camera(lens);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let fps = rate(&camera).await;
    checks.check(
        "trocar a câmera ligada segue na mesma transmissão",
        fps >= 10.0 && named(&state.borrow(), "Ana").is_some_and(|ana| ana.camera),
        format!("{fps:.1} fps"),
    );
    drop(camera);
    ana.set_camera(false);
    let off = until(state, |s| named(s, "Ana").is_some_and(|ana| !ana.camera)).await;
    checks.check("desligar a câmera tira da sala", off, "sem câmera");

    // A prévia das Configurações: a câmera aberta sem sala, só para a janela.
    let preview = CameraPreview::open(Some("teste"));
    let picture = tokio::time::timeout(LIMIT, preview.next()).await.ok();
    let size = picture.as_ref().map(|p| (p.width, p.height));
    checks.check(
        "a prévia abre a câmera (de teste) fora da sala",
        size == Some((1280, 720)) && preview.failed().is_none(),
        format!("{size:?}"),
    );
    // A própria imagem anda no ritmo da câmera (30 fps), não na metade.
    let start = Instant::now();
    let mut frames = 0;
    while start.elapsed() < Duration::from_secs(2) {
        if tokio::time::timeout(LIMIT, preview.next()).await.is_err() {
            break;
        }
        frames += 1;
    }
    let fps = frames as f64 / start.elapsed().as_secs_f64();
    checks.check(
        "a prévia mostra todos os quadros da câmera",
        fps >= 25.0,
        format!("{fps:.1} fps"),
    );
    Ok(())
}

/// O Edu pede a tela no instante em que a sala conecta, enquanto o microfone ainda publica: o
/// pedido espera e vale.
async fn share_on_arrival(
    checks: &mut Checks,
    code: &str,
    state: &mut watch::Receiver<Snapshot>,
) -> Result<()> {
    let options = Options {
        muted: false,
        deafened: false,
        mic: MicSource::Tone(550.0),
        output: None,
        denoise: false,
        camera: None,
        volumes: HashMap::new(),
        stream_volumes: HashMap::new(),
        emoji: String::new(),
    };
    let edu = Session::start(join(code, "Edu").await?, options, tap().0);
    let mut edu_state = edu.snapshot();
    until(&mut edu_state, |s| s.link == Link::Connected).await;
    edu.share(Share {
        source: Source::Test,
        quality: Quality {
            height: 720,
            fps: 30,
        },
        sound: false,
    });
    let seen = until(state, |s| named(s, "Edu").is_some_and(|edu| edu.screen)).await;
    checks.check(
        "tela pedida logo ao entrar não se perde",
        seen,
        format!(
            "sharing {:?}",
            edu_state.borrow().sharing.map(|s| s.share.quality)
        ),
    );
    drop(edu);
    until(state, |s| named(s, "Edu").is_none()).await;
    Ok(())
}

/// O som da tela da Ana pelo PipeWire. Mexe no PipeWire de quem roda: só num PipeWire de teste
/// (`XDG_RUNTIME_DIR` próprio), com `PEEP_ECO_SOM=chega` quando algo toca 660 Hz nele, ou
/// `PEEP_ECO_SOM=falha` com um `pactl` que trava no PATH. Nos dois casos a tela começa na hora.
async fn screen_sound(
    checks: &mut Checks,
    ana: &Session,
    ana_state: &mut watch::Receiver<Snapshot>,
    bia: &Session,
    state: &mut watch::Receiver<Snapshot>,
    ear: &mut Ear,
) {
    let Some(expect) = std::env::var("PEEP_ECO_SOM").ok() else {
        println!("pulado som da tela: rode num PipeWire de teste com PEEP_ECO_SOM=chega ou falha");
        return;
    };
    room::clean_leftover_sound();
    ana.share(Share {
        source: Source::Test,
        quality: Quality {
            height: 720,
            fps: 30,
        },
        sound: true,
    });
    let start = Instant::now();
    let seen = until(state, |s| named(s, "Ana").is_some_and(|ana| ana.screen)).await;
    let Some(ana_id) = named(&state.borrow(), "Ana").map(|ana| ana.identity.clone()) else {
        checks.check("com som pedido, a tela começa", false, "a Ana não aparece");
        return;
    };
    let screen = bia.watch(&ana_id, Feed::Screen);
    let size = frame(&screen, |_, _| true).await;
    let took = start.elapsed();
    checks.check(
        "com som pedido, a tela começa sem esperar o PipeWire",
        seen && size.is_some() && took < Duration::from_secs(3),
        format!("{size:?} em {took:.1?}"),
    );
    if expect == "falha" {
        let warned = until(ana_state, |s| {
            s.media_error
                .as_ref()
                .is_some_and(|(_, why)| why.starts_with("A tela segue sem som"))
        })
        .await;
        let fps = rate(&screen).await;
        let why = ana_state.borrow().media_error.clone().map(|(_, why)| why);
        checks.check(
            "PipeWire travado: a tela segue sem som e avisa",
            warned && ana_state.borrow().sharing.is_some() && fps >= 24.0,
            format!("{why:?}, {fps:.1} fps"),
        );
    } else {
        let mut last = Vec::new();
        let heard = tokio::time::timeout(LIMIT, async {
            loop {
                last = listen(&mut ear.heard, 1.0).await;
                if (peak(&last) - 660.0).abs() <= 4.0 && dbfs(&last) > -50.0 {
                    return;
                }
            }
        })
        .await;
        checks.check(
            "o som da tela da Ana chega à Bia",
            heard.is_ok(),
            format!(
                "pico em {:.0} Hz, {:.1} dBFS, aviso {:?}",
                peak(&last),
                dbfs(&last),
                ana_state.borrow().media_error
            ),
        );
        // O gravador do PipeWire morre: a tela segue e avisa.
        let recorder = format!("pw-record --raw --target peep_tela_{}", std::process::id());
        std::process::Command::new("pkill")
            .args(["-f", &recorder])
            .status()
            .ok();
        let warned = until(ana_state, |s| {
            s.media_error
                .as_ref()
                .is_some_and(|(_, why)| why.contains("gravador do PipeWire parou"))
        })
        .await;
        let fps = rate(&screen).await;
        checks.check(
            "gravador do PipeWire morto: a tela segue sem som e avisa",
            warned && fps >= 24.0,
            format!("{:?}, {fps:.1} fps", ana_state.borrow().media_error),
        );

        // Transmitindo com som de novo, o app sai: a fonte virtual sai na hora, sem esperar a
        // thread do som.
        ana.stop_share();
        until(ana_state, |s| s.sharing.is_none()).await;
        ana.share(Share {
            source: Source::Test,
            quality: Quality {
                height: 720,
                fps: 30,
            },
            sound: true,
        });
        let modules = || {
            std::process::Command::new("pactl")
                .args(["list", "short", "modules"])
                .output()
                .map(|output| {
                    String::from_utf8_lossy(&output.stdout)
                        .matches("peep_tela_")
                        .count()
                })
                .unwrap_or(0)
        };
        let loaded = tokio::time::timeout(LIMIT, async {
            while modules() == 0 {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .is_ok();
        room::release_sound();
        let left = modules();
        checks.check(
            "sair transmitindo tira a fonte virtual do PipeWire",
            loaded && left == 0,
            format!("carregada: {loaded}, sobraram {left}"),
        );
    }
    drop(screen);
    ana.stop_share();
    until(state, |s| named(s, "Ana").is_some_and(|ana| !ana.screen)).await;
}

fn named<'a>(snapshot: &'a Snapshot, name: &str) -> Option<&'a Member> {
    snapshot.members.iter().find(|member| member.name == name)
}

/// Os próximos `seconds` do que a saída tocaria, sem o que já ficou para trás.
async fn listen(heard: &mut mpsc::UnboundedReceiver<Vec<i16>>, seconds: f32) -> Vec<i16> {
    while heard.try_recv().is_ok() {}
    let mut samples = Vec::new();
    while samples.len() < (seconds * RATE) as usize {
        match heard.recv().await {
            Some(frame) => samples.extend(frame),
            None => break,
        }
    }
    samples
}

fn dbfs(samples: &[i16]) -> f32 {
    let power: f64 = samples.iter().map(|&s| (s as f64).powi(2)).sum();
    (10.0 * (power / samples.len().max(1) as f64 / 32768f64.powi(2)).log10()).max(-120.0) as f32
}

/// A frequência mais forte entre 100 e 2000 Hz, de 2 em 2 Hz (Goertzel).
fn peak(samples: &[i16]) -> f32 {
    let power = |hz: f32| {
        let coefficient = 2.0 * (std::f64::consts::TAU * hz as f64 / RATE as f64).cos();
        let (mut last, mut before) = (0.0, 0.0);
        for &sample in samples {
            (last, before) = (sample as f64 + coefficient * last - before, last);
        }
        last * last + before * before - coefficient * last * before
    };
    let strongest = (50..=1000)
        .map(|step| step as f32 * 2.0)
        .map(|hz| (power(hz), hz))
        .max_by(|a, b| a.0.total_cmp(&b.0));
    strongest.map_or(0.0, |(_, hz)| hz)
}

/// As threads do processo, por id. `None` onde não há `/proc`.
fn threads() -> Option<HashMap<String, String>> {
    let tasks = std::fs::read_dir("/proc/self/task").ok()?;
    let named = tasks.flatten().map(|task| {
        let name = std::fs::read_to_string(task.path().join("comm")).unwrap_or_default();
        (
            task.file_name().to_string_lossy().into_owned(),
            name.trim().to_owned(),
        )
    });
    Some(named.collect())
}

/// Confere que a sessão solta fecha com `Closed(None)` e não deixa thread para trás.
async fn closes(checks: &mut Checks, session: Session, before: Option<HashMap<String, String>>) {
    let mut snapshot = session.snapshot();
    drop(session);
    let closed = until(&mut snapshot, |snapshot| {
        snapshot.link == Link::Closed(None)
    })
    .await;
    checks.check("soltar a sessão fecha a sala", closed, "Closed(None)");
    let Some(before) = before else {
        println!("        threads: sem /proc neste sistema, não conferido");
        return;
    };
    let mut left = Vec::new();
    for _ in 0..50 {
        left = threads()
            .unwrap_or_default()
            .into_iter()
            // Duas não são da sessão, são do processo: as do tokio, que ele cria e aposenta
            // sozinho, e a que o driver da NVIDIA deixa quando o WebRTC sonda o decodificador
            // de vídeo (uma só, por mais salas que se abram).
            .filter(|(id, _)| !before.contains_key(id))
            .filter(|(_, name)| !name.starts_with("tokio-") && !name.starts_with("cuda"))
            .map(|(_, name)| name)
            .collect();
        if left.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    left.sort();
    let detail = match left.is_empty() {
        true => "nenhuma".to_owned(),
        false => left.join(", "),
    };
    checks.check("threads que sobraram da sessão", left.is_empty(), detail);
}

async fn echo(checks: &mut Checks) -> Result<()> {
    let code = create_room().await?;
    let before = threads();
    let options = |muted, hz| Options {
        muted,
        deafened: false,
        mic: MicSource::Tone(hz),
        output: None,
        denoise: false,
        camera: None,
        volumes: HashMap::new(),
        stream_volumes: HashMap::new(),
        emoji: String::new(),
    };
    let ana = Session::start(join(&code, "Ana").await?, options(false, 440.0), tap().0);
    let mut ana_state = ana.snapshot();
    let connected = until(&mut ana_state, |s| s.link == Link::Connected).await;
    checks.check("Ana entra na sala", connected, &code);

    let (play, mut ear) = tap();
    let bia = Session::start(join(&code, "Bia").await?, options(true, 880.0), play);
    let mut state = bia.snapshot();
    let seen = until(&mut state, |s| {
        let ana = named(s, "Ana");
        s.link == Link::Connected && ana.is_some_and(|ana| ana.mic && !ana.camera && !ana.screen)
    })
    .await;
    let names = |state: &watch::Receiver<Snapshot>| -> Vec<String> {
        let members = &state.borrow().members;
        members.iter().map(|member| member.name.clone()).collect()
    };
    checks.check(
        "Bia vê a Ana com o microfone aberto",
        seen && names(&state) == ["Bia", "Ana"] && state.borrow().members[0].me,
        format!("lista {:?}", names(&state)),
    );
    let Some(ana_id) = named(&state.borrow(), "Ana").map(|ana| ana.identity.clone()) else {
        return Ok(());
    };
    let quiet = named(&state.borrow(), "Bia").is_some_and(|bia| !bia.mic && !bia.speaking);
    checks.check(
        "Bia entra muda",
        quiet && state.borrow().muted,
        "mic: false",
    );

    let inbox = bia.data();
    checks.check(
        "data() entrega o receptor uma vez só",
        inbox.is_some() && bia.data().is_none(),
        "Some, depois None",
    );
    let message = json!({ "name": "Ana", "identity": ana_id, "text": "eco de teste" });
    post(&format!("/rooms/{code}/messages"), message).await?;
    let received = match inbox {
        Some(mut inbox) => tokio::time::timeout(LIMIT, inbox.recv())
            .await
            .ok()
            .flatten(),
        None => None,
    };
    let text = received
        .as_ref()
        .map(|data| String::from_utf8_lossy(&data.payload));
    checks.check(
        "a mensagem do chat chega pela sala",
        received
            .as_ref()
            .is_some_and(|data| data.topic.as_deref() == Some("chat"))
            && text
                .as_ref()
                .is_some_and(|text| text.contains("eco de teste")),
        match &received {
            Some(data) => format!(
                "de {:?}, tópico {:?}, {} bytes",
                data.from,
                data.topic,
                data.payload.len()
            ),
            None => "nada chegou".to_owned(),
        },
    );

    let bia_id = state.borrow().members[0].identity.clone();
    // Só quem a Ana já conhece chega com remetente.
    let known = until(&mut ana_state, |s| named(s, "Bia").is_some()).await;
    let mut ana_inbox = ana.data();
    bia.publish(b"digitando".to_vec(), Some("typing".to_owned()));
    // A mensagem do chat de antes também chegou à Ana e está na fila.
    let typing = async {
        let inbox = ana_inbox.as_mut()?;
        while let Some(data) = inbox.recv().await {
            if data.topic.as_deref() == Some("typing") {
                return Some(data);
            }
        }
        None
    };
    let received = tokio::time::timeout(LIMIT, typing).await.ok().flatten();
    checks.check(
        "a Ana recebe o que a Bia publica",
        known
            && received.as_ref().is_some_and(|data| {
                data.from.as_deref() == Some(bia_id.as_str())
                    && data.topic.as_deref() == Some("typing")
                    && data.payload == b"digitando"
            }),
        match &received {
            Some(data) => format!("de {:?}, tópico {:?}", data.from, data.topic),
            None => "nada chegou".to_owned(),
        },
    );

    let speaking = until(&mut state, |s| {
        named(s, "Ana").is_some_and(|ana| ana.speaking && ana.level > 0.0)
    })
    .await;
    let level = named(&state.borrow(), "Ana").map_or(0.0, |ana| ana.level);
    checks.check(
        "Bia vê a Ana falando",
        speaking,
        format!("nível {level:.2}"),
    );
    let talking = until(&mut ana_state, |s| {
        s.members.first().is_some_and(|me| me.speaking)
    })
    .await;
    let level = ana_state
        .borrow()
        .members
        .first()
        .map_or(0.0, |me| me.level);
    checks.check("Ana se vê falando", talking, format!("nível {level:.2}"));

    let tone = listen(&mut ear.heard, 1.0).await;
    let (hz, normal) = (peak(&tone), dbfs(&tone));
    checks.check(
        "o som que chega à Bia é o tom de 440 Hz",
        (hz - 440.0).abs() <= 4.0 && (-30.0..-17.0).contains(&normal),
        format!("pico em {hz:.0} Hz, {normal:.1} dBFS"),
    );

    bia.set_volume(&ana_id, 0.0);
    let zeroed = until(&mut state, |s| {
        named(s, "Ana").is_some_and(|ana| ana.volume == 0.0)
    })
    .await;
    let level = dbfs(&listen(&mut ear.heard, 0.5).await);
    checks.check(
        "volume 0 cala a Ana para a Bia",
        zeroed && level < -60.0,
        format!("{level:.1} dBFS"),
    );
    bia.set_volume(&ana_id, 2.0);
    let doubled = until(&mut state, |s| {
        named(s, "Ana").is_some_and(|ana| ana.volume == 2.0)
    })
    .await;
    let level = dbfs(&listen(&mut ear.heard, 0.5).await);
    checks.check(
        "volume 2 dobra a Ana para a Bia",
        doubled && (4.5..7.5).contains(&(level - normal)),
        format!("{level:.1} dBFS, {:+.1} dB", level - normal),
    );
    bia.set_volume(&ana_id, 1.0);

    // A primeira saída é a padrão; trocar abre a outra sem sair da sala.
    let first = ear.lost.recv().await;
    bia.set_output(Some("fone-b".to_owned()));
    let second = tokio::time::timeout(LIMIT, ear.lost.recv())
        .await
        .ok()
        .flatten();
    let tone = listen(&mut ear.heard, 1.0).await;
    let (hz, level) = (peak(&tone), dbfs(&tone));
    checks.check(
        "Bia troca a saída de som sem sair da sala e segue ouvindo a Ana",
        first.as_ref().is_some_and(|(id, _)| id.is_none())
            && second
                .as_ref()
                .is_some_and(|(id, _)| id.as_deref() == Some("fone-b"))
            && (hz - 440.0).abs() <= 4.0
            && (level - normal).abs() < 1.5
            && state.borrow().link == Link::Connected,
        format!("pico em {hz:.0} Hz, {level:.1} dBFS"),
    );

    // O RNNoise tira ruído de fundo e deixa passar o que soa como voz: o tom segue igual.
    ana.set_denoise(true);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let tone = listen(&mut ear.heard, 1.0).await;
    let (hz, level) = (peak(&tone), dbfs(&tone));
    ana.set_denoise(false);
    checks.check(
        "Ana liga a supressão de ruído ao vivo e a Bia segue ouvindo",
        (hz - 440.0).abs() <= 4.0 && (level - normal).abs() < 3.0,
        format!("pico em {hz:.0} Hz, {level:.1} dBFS"),
    );

    ana.set_deafened(true);
    let closed = until(&mut state, |s| named(s, "Ana").is_some_and(|ana| !ana.mic)).await;
    let kept = until(&mut ana_state, |s| s.deafened && !s.muted).await;
    checks.check(
        "Ana desliga o som e o microfone fecha junto",
        closed && kept,
        "mic: false, muted segue false",
    );
    ana.set_deafened(false);
    let reopened = until(&mut state, |s| named(s, "Ana").is_some_and(|ana| ana.mic)).await;
    checks.check(
        "Ana religa o som e o microfone volta",
        reopened,
        "mic: true",
    );

    let (base, secret) = server();
    let mut changed = api::room_events(base, secret);
    // O stream conecta e o que já estava a caminho passa antes de medir.
    tokio::time::sleep(Duration::from_millis(500)).await;
    while changed.try_recv().is_ok() {}
    let asked = Instant::now();
    ana.set_muted(true);
    let pushed = listed_mute(&mut changed, &code, asked + Duration::from_secs(1)).await;
    checks.check(
        "outra sala vê a Ana muda em menos de 1 s",
        pushed.is_some(),
        format!("{pushed:?}"),
    );
    let muted = until(&mut state, |s| named(s, "Ana").is_some_and(|ana| !ana.mic)).await;
    // O que já estava a caminho ainda toca por um instante.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let level = dbfs(&listen(&mut ear.heard, 0.5).await);
    checks.check(
        "Ana fica muda: a Bia vê e não ouve mais",
        muted && level < -60.0,
        format!("mic: false, {level:.1} dBFS"),
    );
    let silent = until(&mut state, |s| {
        named(s, "Ana").is_some_and(|ana| !ana.speaking)
    })
    .await;
    checks.check("Bia deixa de ver a Ana falando", silent, "speaking: false");

    video(checks, &code, &bia, &mut state, &mut ear).await?;
    share(checks, &code, &ana, &mut ana_state, &bia, &mut state).await?;
    share_on_arrival(checks, &code, &mut state).await?;
    screen_sound(checks, &ana, &mut ana_state, &bia, &mut state, &mut ear).await;

    drop(ana);
    let left = until(&mut state, |s| s.members.len() == 1).await;
    let closed = until(&mut ana_state, |s| s.link == Link::Closed(None)).await;
    checks.check(
        "Ana sai e some da lista da Bia",
        left && closed,
        format!("lista {:?}", names(&state)),
    );

    if let Some((_, mut lost)) = second {
        lost();
    }
    let reported = until(&mut state, |s| s.output_error.is_some()).await;
    // O motor fecha a saída que parou: passado o que já estava a caminho, a mistura deixa de
    // ser puxada. O canal não fecha: o `tap` segue vivo para a próxima saída que o motor abrir.
    tokio::time::sleep(Duration::from_millis(200)).await;
    while ear.heard.try_recv().is_ok() {}
    let pulled = tokio::time::timeout(Duration::from_millis(500), ear.heard.recv()).await;
    let stopped = pulled.is_err();
    checks.check(
        "a saída de som da Bia para: a sessão avisa e segue na sala",
        reported && stopped && state.borrow().link == Link::Connected,
        format!(
            "{:?}",
            state
                .borrow()
                .output_error
                .as_deref()
                .unwrap_or("sem aviso")
        ),
    );

    let refused = Join {
        token: "recusado".to_owned(),
        ..join(&code, "Caio").await?
    };
    let caio = Session::start(refused, options(false, 440.0), tap().0);
    let mut refused = caio.snapshot();
    let closed = until(&mut refused, |s| matches!(s.link, Link::Closed(Some(_)))).await;
    checks.check(
        "entrada com token recusado fecha com o motivo",
        closed,
        format!("{:?}", refused.borrow().link),
    );

    let mut dora =
        Session::start(join(&code, "Dora").await?, options(false, 440.0), tap().0).snapshot();
    let closed = until(&mut dora, |s| s.link == Link::Closed(None)).await;
    checks.check(
        "sair no meio da entrada fecha sem motivo",
        closed,
        "Closed(None)",
    );

    closes(checks, bia, before).await;
    Ok(())
}

/// O processo ao longo de `seconds` com a sessão parada: processador (em % de um núcleo),
/// memória, e o que o medidor do microfone mostrou nesse tempo.
async fn idle(state: &watch::Receiver<Snapshot>, seconds: u32) -> String {
    let pid = sysinfo::get_current_pid().expect("pid do próprio processo");
    let kind = sysinfo::ProcessRefreshKind::new().with_cpu().with_memory();
    let mut system = sysinfo::System::new();
    // Todos os processos: no Linux o sysinfo só calcula o uso de CPU nessa varredura.
    system.refresh_processes_specifics(sysinfo::ProcessesToUpdate::All, kind);
    let (mut peak, mut speaking) = (0f32, 0);
    let ticks = seconds * 20;
    for _ in 0..ticks {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if let Some(me) = state.borrow().members.first() {
            peak = peak.max(me.level);
            speaking += me.speaking as u32;
        }
    }
    system.refresh_processes_specifics(sysinfo::ProcessesToUpdate::All, kind);
    let process = system.process(pid).expect("o próprio processo");
    format!(
        "{:.1}% de um núcleo, {:.0} MiB, nível máximo do microfone {peak:.2}, falando em {}% do tempo",
        process.cpu_usage(),
        process.memory() as f64 / 1_048_576.0,
        speaking * 100 / ticks,
    )
}

async fn alone(checks: &mut Checks) -> Result<()> {
    let code = create_room().await?;
    let before = threads();
    let options = Options {
        muted: false,
        deafened: false,
        mic: MicSource::Device(None),
        output: None,
        denoise: false,
        camera: None,
        volumes: HashMap::new(),
        stream_volumes: HashMap::new(),
        emoji: String::new(),
    };
    let session = Session::join(join(&code, "Sozinho").await?, options);
    let mut state = session.snapshot();
    let published = until(&mut state, |s| {
        s.mic_error.is_some() || s.members.first().is_some_and(|me| me.mic)
    })
    .await;
    let errors = |s: &Snapshot| format!("{:?}", s.mic_error.as_deref().unwrap_or("sem erro"));
    checks.check(
        "o microfone abre e é publicado",
        published && state.borrow().mic_error.is_none(),
        errors(&state.borrow()),
    );
    checks.check(
        "a saída de som abre",
        state.borrow().output_error.is_none(),
        format!(
            "{:?}",
            state.borrow().output_error.as_deref().unwrap_or("sem erro")
        ),
    );

    println!(
        "        parada com o microfone aberto, 10 s: {}",
        idle(&state, 10).await
    );
    session.set_muted(true);
    let muted = until(&mut state, |s| s.members.first().is_some_and(|me| !me.mic)).await;
    checks.check("o microfone fecha no mudo", muted, "mic: false");
    println!("        parada e muda, 10 s: {}", idle(&state, 10).await);

    closes(checks, session, before).await;
    Ok(())
}

/// `peep-eco gente CÓDIGO Nome...`: põe estas pessoas na sala com um tom no lugar do microfone,
/// falando e calando em turnos, para conferir a janela. Cada uma assiste a tela de quem estiver
/// transmitindo; digitar o nome dela (uma linha) desliga ou religa o assistir, `tela Nome`
/// liga ou desliga a transmissão da tela de teste dela (com a miniatura) e `camera Nome`, a
/// câmera de teste. `Nome:🦊` entra com esse emoji. Sai com Ctrl+C.
async fn people(code: &str, people: &[String]) -> Result<()> {
    let mut sessions = Vec::new();
    let mut names = Vec::new();
    for (turn, person) in people.iter().enumerate() {
        let (name, emoji) = person.split_once(':').unwrap_or((person, ""));
        let options = Options {
            muted: false,
            deafened: false,
            mic: MicSource::Tone(330.0 + 110.0 * turn as f32),
            output: None,
            denoise: false,
            camera: None,
            volumes: HashMap::new(),
            stream_volumes: HashMap::new(),
            emoji: emoji.to_owned(),
        };
        sessions.push(Session::start(join(code, name).await?, options, tap().0));
        names.push(name.to_owned());
    }
    println!("gente na sala {code}: {}", names.join(", "));
    let (typing, mut typed) = mpsc::unbounded_channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            if typing.send(line.trim().to_owned()).is_err() {
                break;
            }
        }
    });
    let mut away = vec![false; names.len()];
    let mut sharing = vec![false; names.len()];
    let mut watching: Vec<Option<(String, Watch)>> = names.iter().map(|_| None).collect();
    let mut beat = tokio::time::interval(Duration::from_millis(500));
    let mut round = 0usize;
    loop {
        tokio::select! {
            _ = beat.tick() => {}
            Some(line) = typed.recv() => {
                if let Some(turn) = line
                    .strip_prefix("camera ")
                    .and_then(|name| names.iter().position(|n| n == name))
                {
                    let on = !sessions[turn].snapshot().borrow().camera;
                    sessions[turn].choose_camera(Some("teste".to_owned()));
                    sessions[turn].set_camera(on);
                    continue;
                }
                let (screen, name) = match line.strip_prefix("tela ") {
                    Some(name) => (true, name),
                    None => (false, line.as_str()),
                };
                if let Some(turn) = names.iter().position(|n| n == name) {
                    if !screen {
                        away[turn] = !away[turn];
                    } else if sharing[turn] {
                        sharing[turn] = false;
                        sessions[turn].stop_share();
                    } else {
                        sharing[turn] = true;
                        sessions[turn].share(Share {
                            source: Source::Test,
                            quality: Quality { height: 720, fps: 30 },
                            sound: false,
                        });
                    }
                }
            }
        }
        // Os turnos de fala trocam a cada 3 s.
        if round.is_multiple_of(6) {
            for (turn, session) in sessions.iter().enumerate() {
                session.set_muted(!(round / 6 + turn).is_multiple_of(3));
            }
        }
        round += 1;
        for (turn, session) in sessions.iter().enumerate() {
            let streamer = session
                .snapshot()
                .borrow()
                .members
                .iter()
                .find(|member| !member.me && member.screen)
                .map(|member| member.identity.clone())
                .filter(|_| !away[turn]);
            let current = watching[turn].as_ref().map(|(identity, _)| identity);
            if current == streamer.as_ref() {
                continue;
            }
            watching[turn] = streamer.map(|identity| {
                println!("{} assiste a tela de {identity}", names[turn]);
                let watch = session.watch(&identity, Feed::Screen);
                (identity, watch)
            });
            if watching[turn].is_none() {
                println!("{} parou de assistir", names[turn]);
            }
        }
    }
}

/// `peep-eco ouvir CÓDIGO`: entra na sala com um tom de 880 Hz no lugar do microfone e diz, a
/// cada segundo, o que ouve (a frequência mais forte e o volume), para conferir de fora o que a
/// janela manda e o que ela toca. Sai com Ctrl+C.
async fn hear(code: &str) -> Result<()> {
    let options = Options {
        muted: false,
        deafened: false,
        mic: MicSource::Tone(880.0),
        output: None,
        denoise: false,
        camera: None,
        volumes: HashMap::new(),
        stream_volumes: HashMap::new(),
        emoji: String::new(),
    };
    let (play, mut ear) = tap();
    let _session = Session::start(join(code, "Ouvinte").await?, options, play);
    loop {
        let heard = listen(&mut ear.heard, 1.0).await;
        println!("{:.0} Hz, {:.1} dBFS", peak(&heard), dbfs(&heard));
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("transmissao") && args.len() == 2 {
        let shown = api::RUNTIME.block_on(async {
            let _caio = broadcast(&args[1]).await?;
            println!("Caio transmitindo na sala {}", args[1]);
            std::future::pending::<Result<()>>().await
        });
        if let Err(error) = shown {
            eprintln!("erro: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    let ran = match (args.first().map(String::as_str), args.len()) {
        (Some("gente"), 3..) => Some(api::RUNTIME.block_on(people(&args[1], &args[2..]))),
        (Some("ouvir"), 2) => Some(api::RUNTIME.block_on(hear(&args[1]))),
        _ => None,
    };
    if let Some(ran) = ran {
        if let Err(error) = ran {
            eprintln!("erro: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    let real = args.first().map(String::as_str) == Some("real");
    let mut checks = Checks { failed: 0 };
    let ran = api::RUNTIME.block_on(async {
        match real {
            true => alone(&mut checks).await,
            false => {
                let echoed = echo(&mut checks).await;
                echoed.and(private(&mut checks).await)
            }
        }
    });
    if let Err(error) = ran {
        checks.check("o teste roda até o fim", false, format!("{error:#}"));
    }
    std::process::exit(checks.failed.min(1) as i32);
}
