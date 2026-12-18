//! Teste do PEEP-17: entra numa sala pela room-api, mostra a tela de alguém numa janela GPUI
//! e publica uma tela em 1080p a 60 fps, anotando quadros, processador e memória.
//! Sem visual, sem chat, sem bandeja.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use futures::StreamExt as _;
use gpui_kit::{
    App, Bounds, Context, IntoElement, ObjectFit, Render, RenderImage, Task, Window, WindowBounds,
    WindowOptions, div, img, prelude::*, px, size,
};
use livekit::options::{
    TrackPublishOptions, VideoCodec, VideoEncoderBackend, VideoEncoding, VideoPreset,
};
use livekit::prelude::*;
use livekit::webrtc::desktop_capturer::{
    DesktopCaptureSourceType, DesktopCapturer, DesktopCapturerOptions,
};
use livekit::webrtc::native::yuv_helper;
use livekit::webrtc::prelude::{
    I420Buffer, RtcVideoSource, VideoBuffer, VideoFormatType, VideoFrame, VideoResolution,
    VideoRotation,
};
use livekit::webrtc::rtp_parameters::DegradationPreference;
use livekit::webrtc::stats::RtcStats;
use livekit::webrtc::video_source::native::NativeVideoSource;
use livekit::webrtc::video_stream::native::NativeVideoStream;
use serde_json::{Value, json};
use tokio::sync::watch;

const USAGE: &str = "\
peep-native: teste de tela em 1080p a 60 fps (PEEP-17)

  --api URL          endereço da room-api (ou PEEP_API)
  --secret CHAVE     chave de acesso ao servidor (ou PEEP_SECRET)
  --code CODIGO      sala para entrar; sem isto, cria uma sala nova
  --name NOME        nome na sala
  --publish FONTE    publica uma tela: screen (a tela de verdade) ou o caminho de um vídeo cru
                     I420 de 1920x1080 (gameplay gravado, tocado em laço)
  --codec CODEC      vp9 (padrão), h264 ou av1
  --encoder MODO     auto (padrão), software ou hardware
  --fps N            quadros por segundo publicados (padrão 60)
  --kbps N           teto de bitrate do vídeo (padrão 6000, o do modo Jogo)
  --simulcast        publica também uma camada de 720p a 30 fps
  --no-view          não abre janela (só publica)
  --seconds N        duração do teste (padrão 30)";

/// Largura e altura publicadas: o modo Jogo de hoje.
const WIDTH: u32 = 1920;
const HEIGHT: u32 = 1080;
/// Segundos iniciais fora da média (conexão, primeiro quadro-chave, rampa de bitrate).
const WARMUP: u64 = 5;

struct Args {
    api: String,
    secret: String,
    code: Option<String>,
    name: String,
    publish: Option<String>,
    codec: VideoCodec,
    encoder: VideoEncoderBackend,
    fps: u32,
    kbps: u64,
    simulcast: bool,
    view: bool,
    seconds: u64,
}

fn args() -> Result<Args> {
    let env = |k| std::env::var(k).unwrap_or_default();
    let mut a = Args {
        api: env("PEEP_API"),
        secret: env("PEEP_SECRET"),
        code: None,
        name: format!("teste-{}", std::process::id()),
        publish: None,
        codec: VideoCodec::VP9,
        encoder: VideoEncoderBackend::Auto,
        fps: 60,
        kbps: 6000,
        simulcast: false,
        view: true,
        seconds: 30,
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let mut v = || {
            it.next()
                .with_context(|| format!("{k} precisa de um valor"))
        };
        match k.as_str() {
            "--api" => a.api = v()?,
            "--secret" => a.secret = v()?,
            "--code" => a.code = Some(v()?),
            "--name" => a.name = v()?,
            "--publish" => a.publish = Some(v()?),
            "--codec" => {
                a.codec = match v()?.as_str() {
                    "vp9" => VideoCodec::VP9,
                    "h264" => VideoCodec::H264,
                    "av1" => VideoCodec::AV1,
                    other => bail!("codec desconhecido: {other}"),
                }
            }
            "--encoder" => {
                a.encoder = match v()?.as_str() {
                    "auto" => VideoEncoderBackend::Auto,
                    "software" => VideoEncoderBackend::Software,
                    "hardware" => VideoEncoderBackend::Hardware,
                    other => bail!("encoder desconhecido: {other}"),
                }
            }
            "--fps" => a.fps = v()?.parse().context("--fps")?,
            "--kbps" => a.kbps = v()?.parse().context("--kbps")?,
            "--seconds" => a.seconds = v()?.parse().context("--seconds")?,
            "--simulcast" => a.simulcast = true,
            "--no-view" => a.view = false,
            _ => bail!("opção desconhecida: {k}\n\n{USAGE}"),
        }
    }
    if a.api.is_empty() || a.secret.is_empty() {
        bail!("faltou --api ou --secret\n\n{USAGE}");
    }
    if a.fps == 0 || a.seconds <= WARMUP {
        bail!("--fps precisa ser maior que 0 e --seconds maior que {WARMUP}");
    }
    Ok(a)
}

#[derive(Default)]
struct Counters {
    /// Quadros entregues ao encoder.
    captured: AtomicU64,
    /// Quadros decodificados que chegaram ao app.
    received: AtomicU64,
    /// Quadros diferentes que a janela desenhou.
    drawn: AtomicU64,
}

type Frame = Option<Arc<RenderImage>>;

async fn api(a: &Args, path: &str, body: Value) -> Result<Value> {
    let res = reqwest::Client::new()
        .post(format!("{}{path}", a.api.trim_end_matches('/')))
        .bearer_auth(&a.secret)
        .json(&body)
        .send()
        .await
        .with_context(|| format!("sem conexão com a room-api em {}", a.api))?;
    let status = res.status();
    let text = res.text().await?;
    if !status.is_success() {
        bail!("room-api {path}: {status} {text}");
    }
    Ok(serde_json::from_str(&text)?)
}

fn text(v: &Value, key: &str) -> Result<String> {
    Ok(v[key]
        .as_str()
        .with_context(|| format!("resposta da room-api sem {key}"))?
        .to_owned())
}

/// Tudo que roda fora da janela: sala, publicação, recepção e medição. Termina o processo.
async fn session(a: Args, counters: Arc<Counters>, frames: watch::Sender<Frame>) -> Result<()> {
    let code = match &a.code {
        Some(code) => code.clone(),
        None => text(&api(&a, "/rooms", json!({ "name": a.name })).await?, "code")?,
    };
    let join = api(
        &a,
        &format!("/rooms/{code}/join"),
        json!({ "name": a.name }),
    )
    .await?;
    let mut options = RoomOptions::default();
    options.dynacast = true;
    let (room, mut events) =
        Room::connect(&text(&join, "url")?, &text(&join, "token")?, options).await?;
    println!("sala {code} conectada como {}", a.name);

    let published = match a.publish.as_deref() {
        Some(kind) => Some(publish(&room, &a, kind, counters.clone()).await?),
        None => None,
    };

    let remote: Arc<Mutex<Option<RemoteVideoTrack>>> = Arc::default();
    tokio::spawn({
        let (remote, counters, view) = (remote.clone(), counters.clone(), a.view);
        async move {
            while let Some(event) = events.recv().await {
                match event {
                    RoomEvent::TrackSubscribed {
                        track: RemoteTrack::Video(track),
                        ..
                    } => {
                        // Só a primeira tela: o teste mede um vídeo de cada vez.
                        if remote.lock().unwrap().replace(track.clone()).is_none() {
                            tokio::spawn(play(track, view, counters.clone(), frames.clone()));
                        }
                    }
                    RoomEvent::Disconnected { reason }
                        if reason != livekit::DisconnectReason::ClientInitiated =>
                    {
                        eprintln!("desconectado: {reason:?}");
                        std::process::exit(1);
                    }
                    _ => {}
                }
            }
        }
    });

    measure(&a, &counters, published.as_ref(), &remote).await;
    room.close().await.ok();
    // Sai sem rodar destrutores: desmontar libwebrtc e GPUI com as threads vivas dá double free,
    // e o teste já acabou. No Windows o `exit` do Rust já não roda os destrutores do C++.
    std::io::stdout().flush().ok();
    #[cfg(unix)]
    unsafe {
        libc::_exit(0)
    }
    #[cfg(not(unix))]
    std::process::exit(0)
}

/// Converte cada quadro recebido para a imagem que o GPUI desenha. Só o mais novo fica na fila.
/// Sem janela, só conta: a conversão não pode pesar na medição de quem só publica.
async fn play(
    track: RemoteVideoTrack,
    view: bool,
    counters: Arc<Counters>,
    frames: watch::Sender<Frame>,
) {
    let mut stream = NativeVideoStream::new(track.rtc_track());
    while let Some(frame) = stream.next().await {
        counters.received.fetch_add(1, Relaxed);
        if !view {
            continue;
        }
        let (width, height) = (frame.buffer.width(), frame.buffer.height());
        let mut bgra = vec![0u8; (width * height * 4) as usize];
        // ARGB do libyuv é BGRA na memória, o formato que o RenderImage espera (igual ao Zed).
        frame.buffer.to_argb(
            VideoFormatType::ARGB,
            &mut bgra,
            width * 4,
            width as i32,
            height as i32,
        );
        let Some(pixels) = image::RgbaImage::from_raw(width, height, bgra) else {
            continue;
        };
        let frame = image::Frame::new(pixels);
        frames.send_replace(Some(Arc::new(RenderImage::new(
            smallvec::SmallVec::from_elem(frame, 1),
        ))));
    }
}

async fn publish(
    room: &Room,
    a: &Args,
    kind: &str,
    counters: Arc<Counters>,
) -> Result<LocalVideoTrack> {
    // Modo Jogo: sem o modo "screencast" do WebRTC, que derruba para 5 fps quando acha a tela
    // parada. O Chromium faz o mesmo quando a página pede contentHint "motion", como hoje.
    let source = NativeVideoSource::new(
        VideoResolution {
            width: WIDTH,
            height: HEIGHT,
        },
        false,
    );
    let (feed, fps) = (source.clone(), a.fps);
    let path = kind.to_owned();
    match kind {
        "screen" => std::thread::spawn(move || screen(feed, fps, counters)),
        _ => std::thread::spawn(move || file(path, feed, fps, counters)),
    };
    let track = LocalVideoTrack::create_video_track("screen", RtcVideoSource::Native(source));
    // Os mesmos parâmetros do modo Jogo em apps/web/src/lib/livekit/session.svelte.ts. Diferença
    // do SDK Rust: scalability_mode vale por uma camada só (1080p com 3 camadas temporais), e
    // simulcast sem ele vira, no VP9, SVC antigo de duas camadas espaciais num fluxo só.
    let options = TrackPublishOptions {
        source: TrackSource::Screenshare,
        video_codec: a.codec,
        video_encoder: a.encoder,
        simulcast: a.simulcast,
        scalability_mode: (!a.simulcast).then(|| "L1T3".to_owned()),
        video_encoding: Some(VideoEncoding {
            max_bitrate: a.kbps * 1000,
            max_framerate: fps as f64,
        }),
        simulcast_layers: Some(vec![VideoPreset {
            width: 1280,
            height: 720,
            encoding: VideoEncoding {
                max_bitrate: 2_000_000,
                max_framerate: 30.0,
            },
        }]),
        degradation_preference: Some(DegradationPreference::MaintainFramerate),
        ..Default::default()
    };
    room.local_participant()
        .publish_track(LocalTrack::Video(track.clone()), options)
        .await?;
    Ok(track)
}

/// Dorme até a hora do quadro `n` contada desde `start`, sem acumular atraso.
fn pace(start: Instant, n: u64, fps: u32) {
    let due = start + Duration::from_secs_f64(n as f64 / fps as f64);
    std::thread::sleep(due.saturating_duration_since(Instant::now()));
}

/// Vídeo cru I420 de 1920x1080 em laço: gameplay de verdade sem depender da captura de tela.
/// `ffmpeg -i jogo.mp4 -vf scale=1920:1080 -pix_fmt yuv420p -f rawvideo jogo.yuv`
fn file(path: String, source: NativeVideoSource, fps: u32, counters: Arc<Counters>) {
    let (w, h) = (WIDTH as usize, HEIGHT as usize);
    let fail = |error: std::io::Error| -> ! {
        eprintln!("erro lendo {path}: {error}");
        std::process::exit(1);
    };
    let mut input = std::fs::File::open(&path).unwrap_or_else(|e| fail(e));
    let mut raw = vec![0u8; w * h * 3 / 2];
    let mut frame = VideoFrame {
        rotation: VideoRotation::VideoRotation0,
        timestamp_us: 0,
        frame_metadata: None,
        buffer: I420Buffer::new(WIDTH, HEIGHT),
    };
    let copy = |dst: &mut [u8], stride: u32, src: &[u8], w: usize| {
        for (to, from) in dst.chunks_mut(stride as usize).zip(src.chunks(w)) {
            to[..w].copy_from_slice(from);
        }
    };
    let (start, mut n) = (Instant::now(), 0u64);
    loop {
        n += 1;
        if input.read_exact(&mut raw).is_err() {
            // Fim do arquivo: volta ao começo. Um arquivo menor que um quadro é erro.
            input
                .seek(SeekFrom::Start(0))
                .and_then(|_| input.read_exact(&mut raw))
                .unwrap_or_else(|e| fail(e));
        }
        // Buffer novo a cada quadro: o encoder ainda pode estar lendo o anterior.
        frame.buffer = I420Buffer::new(WIDTH, HEIGHT);
        let (sy, su, sv) = frame.buffer.strides();
        let (y, u, v) = frame.buffer.data_mut();
        copy(y, sy, &raw[..w * h], w);
        copy(u, su, &raw[w * h..w * h * 5 / 4], w / 2);
        copy(v, sv, &raw[w * h * 5 / 4..], w / 2);
        frame.timestamp_us = start.elapsed().as_micros() as i64;
        if source.capture_frame(&frame) {
            counters.captured.fetch_add(1, Relaxed);
        }
        pace(start, n, fps);
    }
}

/// A tela de verdade pelo capturador do libwebrtc, reduzida quando o monitor passa de 1920x1080.
fn screen(source: NativeVideoSource, fps: u32, counters: Arc<Counters>) {
    // No Wayland a escolha da tela é do portal do sistema; no X11 e no Windows, a primeira tela.
    #[cfg(target_os = "linux")]
    let (kind, portal) = match std::env::var_os("WAYLAND_DISPLAY") {
        Some(_) => (DesktopCaptureSourceType::Generic, true),
        None => (DesktopCaptureSourceType::Screen, false),
    };
    #[cfg(not(target_os = "linux"))]
    let (kind, portal) = (DesktopCaptureSourceType::Screen, false);
    let mut options = DesktopCapturerOptions::new(kind);
    options.set_include_cursor(true);
    let Some(mut capturer) = DesktopCapturer::new(options) else {
        eprintln!("captura de tela indisponível neste sistema");
        std::process::exit(1);
    };
    let first = if portal {
        None
    } else {
        capturer.get_source_list().into_iter().next()
    };
    let start = Instant::now();
    let mut full = I420Buffer::new(1, 1);
    capturer.start_capture(first, move |result| {
        let Ok(captured) = result else { return };
        let (w, h) = (captured.width(), captured.height());
        if (full.width(), full.height()) != (w as u32, h as u32) {
            println!("captura em {w}x{h}");
            full = I420Buffer::new(w as u32, h as u32);
        }
        let (sy, su, sv) = full.strides();
        let (y, u, v) = full.data_mut();
        yuv_helper::argb_to_i420(
            captured.data(),
            captured.stride(),
            y,
            sy,
            u,
            su,
            v,
            sv,
            w,
            h,
        );
        // Cabe em 1920x1080 sem esticar, como o modo Jogo de hoje; lados pares para o encoder.
        let fit = (WIDTH as f64 / w as f64)
            .min(HEIGHT as f64 / h as f64)
            .min(1.0);
        let buffer = full.scale((w as f64 * fit) as i32 & !1, (h as f64 * fit) as i32 & !1);
        let frame = VideoFrame {
            rotation: VideoRotation::VideoRotation0,
            timestamp_us: start.elapsed().as_micros() as i64,
            frame_metadata: None,
            buffer,
        };
        if source.capture_frame(&frame) {
            counters.captured.fetch_add(1, Relaxed);
        }
    });
    let mut n = 0u64;
    loop {
        n += 1;
        capturer.capture_frame();
        pace(start, n, fps);
    }
}

/// O que o WebRTC conta sobre uma camada de vídeo publicada ou sobre o vídeo recebido.
#[derive(Default, Clone)]
struct Rtc {
    ssrc: u32,
    rid: String,
    /// Quadros por segundo segundo o WebRTC. Contar quadros codificados não serve: com camadas
    /// SVC o contador soma cada camada espacial.
    fps: f64,
    seconds: f64,
    bytes: u64,
    size: (u32, u32),
    codec: String,
    note: String,
}

fn outbound(stats: &[RtcStats]) -> Vec<Rtc> {
    let layer = |s: &RtcStats| match s {
        RtcStats::OutboundRtp(o) if o.stream.kind == "video" => Some(Rtc {
            ssrc: o.stream.ssrc,
            rid: o.outbound.rid.clone(),
            fps: o.outbound.frames_per_second,
            seconds: o.outbound.total_encode_time,
            bytes: o.sent.bytes_sent,
            size: (o.outbound.frame_width, o.outbound.frame_height),
            codec: o.outbound.encoder_implementation.clone(),
            note: format!("{:?}", o.outbound.quality_limitation_reason),
        }),
        _ => None,
    };
    stats.iter().filter_map(layer).collect()
}

fn inbound(stats: &[RtcStats]) -> Vec<Rtc> {
    let video = |s: &RtcStats| match s {
        RtcStats::InboundRtp(i) if i.stream.kind == "video" => Some(Rtc {
            ssrc: i.stream.ssrc,
            rid: String::new(),
            fps: i.inbound.frames_per_second,
            seconds: i.inbound.total_decode_time,
            bytes: i.inbound.bytes_received,
            size: (i.inbound.frame_width, i.inbound.frame_height),
            codec: i.inbound.decoder_implementation.clone(),
            note: format!("{} descartados", i.inbound.frames_dropped),
        }),
        _ => None,
    };
    stats.iter().filter_map(video).collect()
}

/// Quadros por segundo de `now` e ms gastos por quadro desde a leitura anterior do mesmo ssrc.
fn since(previous: &HashMap<u32, Rtc>, now: &Rtc) -> (f64, f64) {
    let Some(old) = previous.get(&now.ssrc) else {
        return (0.0, 0.0);
    };
    (
        now.fps,
        if now.fps > 0.0 {
            (now.seconds - old.seconds) * 1000.0 / now.fps
        } else {
            0.0
        },
    )
}

/// Uma linha por segundo e a média no fim. As colunas de fps são quadros naquele segundo;
/// encode, ms e tamanho são da camada cheia, que encolhe quando o WebRTC fica sem processador.
async fn measure(
    a: &Args,
    counters: &Counters,
    published: Option<&LocalVideoTrack>,
    remote: &Mutex<Option<RemoteVideoTrack>>,
) {
    let pid = sysinfo::get_current_pid().expect("pid do próprio processo");
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
    let mut system = sysinfo::System::new();
    let process = sysinfo::ProcessRefreshKind::new().with_cpu().with_memory();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let (mut last, mut last_sent, mut last_received) = ([0u64; 3], 0u64, 0u64);
    let (mut previous_out, mut previous_in) = (HashMap::new(), HashMap::new());
    let (mut top, mut seen) = (Rtc::default(), Rtc::default());
    let mut sizes = BTreeMap::new();
    // captura, encode, ms por quadro no encode, kbps, decode, ms por quadro no decode, recebidos,
    // desenhados, CPU, memória, kbps recebidos
    let mut sums = [0f64; 11];
    let (mut samples, mut min_encoded, mut min_drawn) = (0u32, f64::MAX, f64::MAX);
    println!(
        "  s  captura  encode  ms/q    tamanho   kbps  decode  ms/q  recebe  desenha  CPU%núcleo  MiB"
    );
    for second in 0..=a.seconds {
        tick.tick().await;
        // Todos os processos: no Linux o sysinfo só calcula o uso de CPU nessa varredura.
        system.refresh_processes_specifics(sysinfo::ProcessesToUpdate::All, process);
        let (cpu, mib) = system.process(pid).map_or((0.0, 0.0), |p| {
            (p.cpu_usage() as f64, p.memory() as f64 / 1_048_576.0)
        });
        let now =
            [&counters.captured, &counters.received, &counters.drawn].map(|c| c.load(Relaxed));
        let layers = match published {
            Some(track) => track
                .get_stats()
                .await
                .map(|s| outbound(&s))
                .unwrap_or_default(),
            None => Vec::new(),
        };
        let track = remote.lock().unwrap().clone();
        let received = match track {
            Some(track) => track
                .get_stats()
                .await
                .map(|s| inbound(&s))
                .unwrap_or_default(),
            None => Vec::new(),
        };
        // Camadas do simulcast: q, h, f (cheia). Com uma camada só o rid vem vazio.
        if let Some(layer) = layers.iter().max_by_key(|l| "qhf".find(l.rid.as_str())) {
            top = layer.clone();
        }
        if let Some(video) = received.first() {
            seen = video.clone();
        }
        for l in &layers {
            log::debug!(
                "camada {:?} {}x{} {} fps {} bytes",
                l.rid,
                l.size.0,
                l.size.1,
                l.fps,
                l.bytes
            );
        }
        let sent: u64 = layers.iter().map(|l| l.bytes).sum();
        let (encoded, encode_ms) = since(&previous_out, &top);
        let (decoded, decode_ms) = since(&previous_in, &seen);
        let row = [
            (now[0] - last[0]) as f64,
            encoded,
            encode_ms,
            sent.saturating_sub(last_sent) as f64 * 8.0 / 1000.0,
            decoded,
            decode_ms,
            (now[1] - last[1]) as f64,
            (now[2] - last[2]) as f64,
            cpu,
            mib,
            seen.bytes.saturating_sub(last_received) as f64 * 8.0 / 1000.0,
        ];
        println!(
            "{second:3}  {:7.0}  {:6.0}  {:4.1}  {:>9}  {:5.0}  {:6.0}  {:4.1}  {:6.0}  {:7.0}  {:10.0}  {:3.0}",
            row[0],
            row[1],
            row[2],
            format!("{}x{}", top.size.0, top.size.1),
            row[3],
            row[4],
            row[5],
            row[6],
            row[7],
            row[8],
            row[9]
        );
        if second > WARMUP {
            samples += 1;
            for (sum, value) in sums.iter_mut().zip(row) {
                *sum += value;
            }
            min_encoded = min_encoded.min(row[1]);
            min_drawn = min_drawn.min(row[7]);
            *sizes.entry(top.size).or_insert(0u32) += 1;
        }
        (last, last_sent, last_received) = (now, sent, seen.bytes);
        previous_out = layers.into_iter().map(|l| (l.ssrc, l)).collect();
        previous_in = received.into_iter().map(|l| (l.ssrc, l)).collect();
    }
    let avg = sums.map(|sum| sum / samples as f64);
    println!("\nmédia de {samples} s (os {WARMUP} primeiros ficam fora)");
    if published.is_some() {
        let sizes: Vec<_> = sizes
            .iter()
            .map(|((w, h), s)| format!("{w}x{h} por {s} s"))
            .collect();
        println!(
            "publicado: {} | captura {:.1} fps | camada cheia {:.1} fps (mínimo {:.0}), {:.1} ms por quadro, {} | {:.0} kbps no total | limitado por: {}",
            top.codec,
            avg[0],
            avg[1],
            min_encoded,
            avg[2],
            sizes.join(", "),
            avg[3],
            top.note
        );
    }
    if !seen.codec.is_empty() {
        let drawn = match a.view {
            true => format!(" | desenhado {:.1} fps (mínimo {min_drawn:.0})", avg[7]),
            false => String::new(),
        };
        println!(
            "recebido: {}x{} {} | {:.0} kbps | decode {:.1} fps, {:.1} ms por quadro, {} | chegou ao app {:.1} fps{drawn}",
            seen.size.0, seen.size.1, seen.codec, avg[10], avg[4], avg[5], seen.note, avg[6]
        );
    }
    println!(
        "processo: {:.0}% de um núcleo ({:.1}% do processador de {cores:.0} núcleos) | {:.0} MiB",
        avg[8],
        avg[8] / cores,
        avg[9]
    );
}

struct Viewer {
    latest: Frame,
    shown: Frame,
    previous: Frame,
    counters: Arc<Counters>,
    _feed: Task<()>,
}

impl Viewer {
    fn new(
        mut frames: watch::Receiver<Frame>,
        counters: Arc<Counters>,
        cx: &mut Context<Self>,
    ) -> Self {
        let feed = cx.spawn(async move |this, cx| {
            while frames.changed().await.is_ok() {
                let frame = frames.borrow_and_update().clone();
                let updated = this.update(cx, |this, cx| {
                    this.latest = frame;
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
        });
        Self {
            latest: None,
            shown: None,
            previous: None,
            counters,
            _feed: feed,
        }
    }
}

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let stage = div().size_full().bg(gpui_kit::black());
        let Some(frame) = self.latest.clone() else {
            return stage;
        };
        if self.shown.as_ref().map(|shown| shown.id) != Some(frame.id) {
            self.counters.drawn.fetch_add(1, Relaxed);
            // O GPUI guarda a textura de cada imagem até mandarmos soltar (como o Zed fora do macOS).
            if let Some(old) = self.previous.take() {
                window.drop_image(old).ok();
            }
            self.previous = self.shown.replace(frame.clone());
        }
        stage.child(img(frame).size_full().object_fit(ObjectFit::Contain))
    }
}

/// Avisos e erros do GPUI e do LiveKit no terminal; PEEP_LOG=debug mostra tudo.
struct Stderr;

impl log::Log for Stderr {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            eprintln!(
                "[{}] {}: {}",
                record.level(),
                record.target(),
                record.args()
            );
        }
    }

    fn flush(&self) {}
}

fn main() -> Result<()> {
    log::set_logger(&Stderr).ok();
    let debug = std::env::var("PEEP_LOG").is_ok_and(|v| v == "debug");
    log::set_max_level(if debug {
        log::LevelFilter::Debug
    } else {
        log::LevelFilter::Warn
    });
    let a = args()?;
    let view = a.view;
    let counters = Arc::new(Counters::default());
    let (tx, rx) = watch::channel(None);
    let runtime = tokio::runtime::Runtime::new()?;
    let session = runtime.spawn({
        let counters = counters.clone();
        async move {
            if let Err(error) = session(a, counters, tx).await {
                eprintln!("erro: {error:#}");
                std::process::exit(1);
            }
        }
    });
    if !view {
        return Ok(runtime.block_on(session)?);
    }
    gpui_kit::application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1280.), px(720.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            app_id: Some("peep-native".into()),
            // O padrão do GPUI segura janela sem foco em 30 fps. Quem assiste uma tela enquanto
            // joga em outra janela está exatamente nesse caso.
            inactive_frame_interval: None,
            ..Default::default()
        };
        let window = cx.open_window(options, |_, cx| cx.new(|cx| Viewer::new(rx, counters, cx)));
        cx.spawn(async move |_| {
            if let Err(error) = window.await {
                eprintln!("erro ao abrir a janela: {error:#}");
                std::process::exit(1);
            }
        })
        .detach();
        cx.activate(true);
    });
    Ok(())
}
