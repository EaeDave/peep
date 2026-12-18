//! A tela que a pessoa transmite: o que capturar, em que resolução e com quantos quadros.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use livekit::webrtc::desktop_capturer::{
    CaptureError, DesktopCaptureSourceType, DesktopCapturer, DesktopCapturerOptions, DesktopFrame,
};
use livekit::webrtc::native::yuv_helper;
use livekit::webrtc::prelude::{I420Buffer, VideoBuffer as _, VideoFrame, VideoRotation};
use livekit::webrtc::video_source::native::NativeVideoSource;
use serde::{Deserialize, Serialize};

use super::mirror::Mirror;
use super::picker::{HEIGHTS, RATES};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Quality {
    pub height: u32,
    pub fps: u32,
}

impl Default for Quality {
    fn default() -> Self {
        Self {
            height: 1080,
            fps: 60,
        }
    }
}

impl Quality {
    /// Teto do VP9 em bits por segundo, por escolha (tabela do PEEP-28; em 720p os 2 e 4 Mbps
    /// dela perdiam quadros com jogo de verdade, medido).
    pub fn bitrate(self) -> u64 {
        let mbps = match (self.height, self.fps > 30) {
            (..=720, false) => 3,
            (..=720, true) => 5,
            (..=1080, false) => 6,
            (..=1080, true) => 12,
            (_, false) => 10,
            (_, true) => 18,
        };
        mbps * 1_000_000
    }

    /// A resolução e o fps oferecidos mais perto destes: o arquivo de configuração editado à mão
    /// pode trazer qualquer número, e fps 0 derrubaria a captura.
    pub fn sane(self) -> Self {
        let near = |options: &[u32], value: u32| {
            options
                .iter()
                .copied()
                .min_by_key(|option| option.abs_diff(value))
                .unwrap_or(value)
        };
        Self {
            height: near(&HEIGHTS, self.height),
            fps: near(&RATES, self.fps),
        }
    }

    /// O tamanho enviado de uma fonte de `source` pixels: cabe na caixa 16:9 desta resolução sem
    /// esticar, com lados pares para o encoder.
    pub fn fit(self, (width, height): (u32, u32)) -> (u32, u32) {
        let scale = (self.height as f64 * 16. / 9. / width as f64)
            .min(self.height as f64 / height as f64)
            .min(1.);
        let even = |side: u32| ((side as f64 * scale) as u32 & !1).max(2);
        (even(width), even(height))
    }
}

/// O que capturar. A janela usa as três primeiras; o peep-eco, `Test`.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// O seletor do sistema escolhe (Wayland).
    Portal,
    /// Uma tela ou janela da lista do sistema, pelo id dela.
    Screen(u64),
    Window(u64),
    /// Faixas que andam, numa fonte de 2560x1440: transmissão sem tela de verdade.
    Test,
}

/// `frame` em I420 no tamanho `target`. Um buffer novo a cada quadro, porque o encoder ainda pode
/// estar lendo o anterior; `full` guarda a conversão em tamanho cheio quando precisa reduzir.
pub(super) fn shrink(
    frame: &DesktopFrame,
    full: &mut I420Buffer,
    target: (u32, u32),
) -> I420Buffer {
    let (width, height) = (frame.width(), frame.height());
    let size = (width as u32, height as u32);
    let mut exact = (target == size).then(|| I420Buffer::new(size.0, size.1));
    let into = match &mut exact {
        Some(exact) => exact,
        None => {
            if (full.width(), full.height()) != size {
                *full = I420Buffer::new(size.0, size.1);
            }
            &mut *full
        }
    };
    let (sy, su, sv) = into.strides();
    let (y, u, v) = into.data_mut();
    yuv_helper::argb_to_i420(
        frame.data(),
        frame.stride(),
        y,
        sy,
        u,
        su,
        v,
        sv,
        width,
        height,
    );
    exact.unwrap_or_else(|| full.scale(target.0 as i32, target.1 as i32))
}

struct Shared {
    quality: Mutex<Quality>,
    /// Tamanho da fonte, depois do primeiro quadro.
    size: Mutex<Option<(u32, u32)>>,
    stop: AtomicBool,
    /// A fonte acabou (janela fechada, seletor cancelado).
    ended: AtomicBool,
    /// Os quadros vão para o vídeo. Uma captura de reserva só passa a entregar quando a
    /// transmissão troca para ela.
    active: AtomicBool,
    /// Avisa o primeiro quadro de uma captura de reserva.
    ready: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Faz a prévia e a miniatura dos quadros que vão para o vídeo.
    mirror: Arc<Mirror>,
}

impl Shared {
    /// Se o quadro que acabou de chegar vai para o vídeo.
    fn shows(&self) -> bool {
        if self.active.load(Relaxed) {
            return true;
        }
        if let Some(ready) = self.ready.lock().unwrap().take() {
            ready();
        }
        false
    }
}

/// Captura `source` numa thread própria e entrega a `video` na resolução e no ritmo escolhidos,
/// até ser solta.
pub(crate) struct Capture {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Capture {
    /// `ended` é chamado (na thread da captura) quando a fonte acaba sem ninguém pedir. Com
    /// `ready`, a captura é de reserva: não entrega nada até `activate`, e chama `ready` no
    /// primeiro quadro. Cada quadro entregue passa depois por `mirror`.
    pub fn start(
        source: Source,
        quality: Quality,
        video: NativeVideoSource,
        ended: impl FnOnce(String) + Send + 'static,
        ready: Option<Box<dyn FnOnce() + Send>>,
        mirror: Arc<Mirror>,
    ) -> Self {
        let shared = Arc::new(Shared {
            quality: Mutex::new(quality.sane()),
            size: Mutex::new(None),
            stop: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            active: AtomicBool::new(ready.is_none()),
            ready: Mutex::new(ready),
            mirror,
        });
        let inner = shared.clone();
        let thread = std::thread::Builder::new()
            .name("captura-da-tela".into())
            .spawn(move || {
                if let Err(why) = capture(source, video, &inner) {
                    ended(why.to_owned());
                }
            })
            .expect("thread da captura da tela");
        Self {
            shared,
            thread: Some(thread),
        }
    }

    pub fn set_quality(&self, quality: Quality) {
        *self.shared.quality.lock().unwrap() = quality.sane();
    }

    pub fn activate(&self) {
        self.shared.active.store(true, Relaxed);
    }

    pub fn size(&self) -> Option<(u32, u32)> {
        *self.shared.size.lock().unwrap()
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.shared.stop.store(true, Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.join().ok();
        }
    }
}

/// Espera a hora do próximo quadro. Conta desde a última troca de fps, para o ritmo não acumular
/// atraso.
pub(super) struct Pace {
    since: Instant,
    fps: u32,
    count: u64,
}

impl Pace {
    pub(super) fn new() -> Self {
        Self {
            since: Instant::now(),
            fps: 0,
            count: 0,
        }
    }

    pub(super) fn wait(&mut self, fps: u32) {
        if fps != self.fps {
            *self = Self {
                since: Instant::now(),
                fps,
                count: 0,
            };
        }
        self.count += 1;
        let mut due = self.since + Duration::from_secs_f64(self.count as f64 / fps as f64);
        let now = Instant::now();
        // Depois de um engasgo, recomeça a conta: correr atrás do atraso soltaria uma rajada.
        if now > due + Duration::from_secs_f64(2. / fps as f64) {
            (self.since, self.count) = (now, 0);
            due = now;
        }
        std::thread::sleep(due.saturating_duration_since(now));
    }
}

/// A fonte `Source::Test`.
fn pattern(video: NativeVideoSource, shared: &Shared) {
    const SOURCE: (u32, u32) = (2560, 1440);
    *shared.size.lock().unwrap() = Some(SOURCE);
    let (start, mut pace) = (Instant::now(), Pace::new());
    while !shared.stop.load(Relaxed) {
        let quality = *shared.quality.lock().unwrap();
        let (width, height) = quality.fit(SOURCE);
        let mut buffer = I420Buffer::new(width, height);
        let shift = (start.elapsed().as_millis() / 4) as usize;
        let (stride, _, _) = buffer.strides();
        let (y, u, v) = buffer.data_mut();
        for (row, line) in y.chunks_mut(stride as usize).enumerate() {
            line.fill(((row + shift) % 256) as u8);
        }
        u.fill(128);
        v.fill(128);
        if !shared.shows() {
            pace.wait(quality.fps);
            continue;
        }
        let frame = VideoFrame {
            rotation: VideoRotation::VideoRotation0,
            timestamp_us: start.elapsed().as_micros() as i64,
            frame_metadata: None,
            buffer,
        };
        video.capture_frame(&frame);
        shared.mirror.offer(frame.buffer);
        pace.wait(quality.fps);
    }
}

/// O laço da thread de captura. Volta com o motivo quando a fonte acaba sozinha.
fn capture(
    source: Source,
    video: NativeVideoSource,
    shared: &Arc<Shared>,
) -> Result<(), &'static str> {
    let kind = match source {
        // O seletor do sistema (portal) só existe no Linux.
        #[cfg(target_os = "linux")]
        Source::Portal => DesktopCaptureSourceType::Generic,
        #[cfg(not(target_os = "linux"))]
        Source::Portal => DesktopCaptureSourceType::Screen,
        Source::Screen(_) => DesktopCaptureSourceType::Screen,
        Source::Window(_) => DesktopCaptureSourceType::Window,
        Source::Test => {
            pattern(video, shared);
            return Ok(());
        }
    };
    let mut options = DesktopCapturerOptions::new(kind);
    options.set_include_cursor(true);
    let mut capturer =
        DesktopCapturer::new(options).ok_or("A captura de tela não funciona neste sistema.")?;
    let chosen = match source {
        Source::Portal | Source::Test => None,
        Source::Screen(id) | Source::Window(id) => Some(
            capturer
                .get_source_list()
                .into_iter()
                .find(|candidate| candidate.id() == id)
                .ok_or("A janela escolhida não existe mais.")?,
        ),
    };
    let start = Instant::now();
    let mut full = I420Buffer::new(1, 1);
    let inner = shared.clone();
    capturer.start_capture(chosen, move |result| {
        let frame = match result {
            Ok(frame) => frame,
            Err(CaptureError::Permanent) => return inner.ended.store(true, Relaxed),
            Err(CaptureError::Temporary) => return,
        };
        let size = (frame.width() as u32, frame.height() as u32);
        *inner.size.lock().unwrap() = Some(size);
        if !inner.shows() {
            return;
        }
        let quality = *inner.quality.lock().unwrap();
        let buffer = shrink(&frame, &mut full, quality.fit(size));
        let frame = VideoFrame {
            rotation: VideoRotation::VideoRotation0,
            timestamp_us: start.elapsed().as_micros() as i64,
            frame_metadata: None,
            buffer,
        };
        video.capture_frame(&frame);
        inner.mirror.offer(frame.buffer);
    });
    let mut pace = Pace::new();
    while !shared.stop.load(Relaxed) {
        if shared.ended.load(Relaxed) {
            return Err(match source {
                Source::Portal => "A transmissão da tela parou.",
                _ => "A janela transmitida fechou.",
            });
        }
        capturer.capture_frame();
        let fps = shared.quality.lock().unwrap().fps;
        pace.wait(fps);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hand_edited_choice_falls_back_to_the_nearest_offered() {
        let sane = |height, fps| Quality { height, fps }.sane();
        assert_eq!(
            sane(1080, 0),
            Quality {
                height: 1080,
                fps: 30
            }
        );
        assert_eq!(
            sane(0, 120),
            Quality {
                height: 720,
                fps: 60
            }
        );
        assert_eq!(
            sane(1440, 60),
            Quality {
                height: 1440,
                fps: 60
            }
        );
    }

    #[test]
    fn fits_the_source_in_the_chosen_box_without_stretching() {
        let q = |height| Quality { height, fps: 60 };
        assert_eq!(q(1080).fit((2560, 1440)), (1920, 1080));
        assert_eq!(q(720).fit((1920, 1080)), (1280, 720));
        // Nunca maior que a fonte.
        assert_eq!(q(1440).fit((1920, 1080)), (1920, 1080));
        // Ultrawide: a largura manda.
        assert_eq!(q(1440).fit((3440, 1440)), (2560, 1070));
        // Janela ímpar: lados pares.
        assert_eq!(q(1080).fit((1001, 701)), (1000, 700));
    }

    #[test]
    fn bitrate_follows_the_table() {
        let mbps = |height, fps| Quality { height, fps }.bitrate() / 1_000_000;
        assert_eq!(
            [
                mbps(720, 30),
                mbps(720, 60),
                mbps(1080, 30),
                mbps(1080, 60),
                mbps(1440, 30),
                mbps(1440, 60)
            ],
            [3, 5, 6, 12, 10, 18]
        );
    }
}
