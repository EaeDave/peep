//! A própria tela vista de dentro: a prévia do bloco "Tua tela" e a miniatura que a lateral de
//! quem está fora da sala mostra. As duas saem do quadro que acabou de ir para a transmissão,
//! reduzidas numa thread à parte para não atrasar a captura.

use std::sync::mpsc::{Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use livekit::webrtc::prelude::{I420Buffer, VideoBuffer as _, VideoFormatType};
use livekit::webrtc::video_frame::native::VideoFrameBufferExt as _;

use super::video::{Picture, Slot};

/// Um quadro da prévia que espera isto sem a janela pegar para a produção até ela pegar (como
/// o Discord): a janela escondida atrás de um jogo não custa prévia.
const STALL: Duration = Duration::from_millis(250);
/// A prévia nunca passa de 720p.
const MAX: (u32, u32) = (1280, 720);
/// A miniatura cabe nisto.
const STILL: (u32, u32) = (320, 180);
/// Uma miniatura nova por minuto; com o quadro ainda preto, tenta logo de novo.
const STILL_EVERY: Duration = Duration::from_secs(60);
const STILL_RETRY: Duration = Duration::from_millis(250);
/// Folga no ritmo da prévia: a 60 fps, o quarto quadro chega um tico antes de 1/15 s.
const SLACK: Duration = Duration::from_millis(5);

/// O bloco "Tua tela" à vista: onde pôr a prévia, em quantos pixels e com quantos quadros por
/// segundo. Tamanho zero pausa.
#[derive(Clone)]
pub(crate) struct Target {
    pub slot: Arc<Slot>,
    pub size: (u32, u32),
    pub fps: u32,
}

/// O que a janela mostra agora da própria tela; `None` sem o bloco à vista.
pub(crate) type Shown = Arc<Mutex<Option<Target>>>;

/// A rota da sala na room-api (`{base}/rooms/{code}`, ou a da miniatura com a identidade) e a
/// chave do servidor.
#[derive(Clone, Debug)]
pub struct Still {
    pub url: String,
    pub secret: String,
}

enum Job {
    Preview(I420Buffer, Target),
    Still(I420Buffer),
}

/// Recebe os quadros da transmissão e decide quais viram prévia ou miniatura. Solto, a thread
/// da prévia acaba e para de mandar miniaturas.
pub(crate) struct Mirror {
    shown: Shown,
    jobs: SyncSender<Job>,
    /// Quando saiu o último quadro da prévia.
    last: Mutex<Option<Instant>>,
    /// Quando tirar a próxima miniatura. `None` sem destino, ou com uma sendo feita.
    due: Arc<Mutex<Option<Instant>>>,
    /// Para onde vão as miniaturas, depois de `send_stills`.
    still: Arc<Mutex<Option<Still>>>,
}

impl Mirror {
    pub fn new(shown: Shown) -> Self {
        let (jobs, inbox) = std::sync::mpsc::sync_channel(1);
        let (due, still) = (Arc::default(), Arc::default());
        let (next, to) = (Arc::clone(&due), Arc::clone(&still));
        std::thread::Builder::new()
            .name("previa-da-tela".into())
            .spawn(move || work(inbox, &to, &next))
            .expect("thread da prévia da tela");
        Self {
            shown,
            jobs,
            last: Mutex::new(None),
            due,
            still,
        }
    }

    /// Passa a mandar miniaturas para `still` (a rota com a identidade de quem transmite): a
    /// primeira com o próximo quadro que não for preto. Só com a tela já publicada, senão a
    /// room-api recusa quem ainda não aparece transmitindo.
    pub fn send_stills(&self, still: Still) {
        *self.still.lock().unwrap() = Some(still);
        *self.due.lock().unwrap() = Some(Instant::now());
    }

    /// Um quadro que acabou de ir para a transmissão. Vai para a thread da prévia quando a
    /// janela ou a miniatura pedem; com ela ocupada, fica para trás.
    pub fn offer(&self, buffer: I420Buffer) {
        let now = Instant::now();
        {
            let mut due = self.due.lock().unwrap();
            if due.is_some_and(|due| now >= due) {
                if self.jobs.try_send(Job::Still(buffer)).is_ok() {
                    *due = None;
                }
                return;
            }
        }
        let Some(target) = self.shown.lock().unwrap().clone() else {
            return;
        };
        if target.size.0 == 0 || target.size.1 == 0 || target.slot.stale(STALL) {
            return;
        }
        let mut last = self.last.lock().unwrap();
        let period = Duration::from_secs_f64(1. / target.fps.max(1) as f64);
        if last.is_some_and(|last| now + SLACK < last + period) {
            return;
        }
        if self.jobs.try_send(Job::Preview(buffer, target)).is_ok() {
            *last = Some(now);
        }
    }
}

/// O maior tamanho de `source` que cabe em `room` e em 720p sem esticar, com lados pares.
fn fit((width, height): (u32, u32), room: (u32, u32)) -> (u32, u32) {
    let scale = (room.0.min(MAX.0) as f64 / width as f64)
        .min(room.1.min(MAX.1) as f64 / height as f64)
        .min(1.);
    let even = |side: u32| ((side as f64 * scale) as u32 & !1).max(2);
    (even(width), even(height))
}

/// `buffer` em `room`, sem copiar quando já cabe.
fn shrink(mut buffer: I420Buffer, room: (u32, u32)) -> I420Buffer {
    let (width, height) = fit((buffer.width(), buffer.height()), room);
    if (width, height) == (buffer.width(), buffer.height()) {
        buffer
    } else {
        buffer.scale(width as i32, height as i32)
    }
}

fn pixels(buffer: &I420Buffer, format: VideoFormatType) -> Vec<u8> {
    let (width, height) = (buffer.width(), buffer.height());
    let mut out = vec![0; (width * height * 4) as usize];
    buffer.to_argb(format, &mut out, width * 4, width as i32, height as i32);
    out
}

/// A tela ainda não desenhou nada: todo o brilho perto do preto.
fn dark(buffer: &I420Buffer) -> bool {
    let (stride, _, _) = buffer.strides();
    let (luma, _, _) = buffer.data();
    luma.chunks(stride as usize)
        .take(buffer.height() as usize)
        .all(|row| row[..buffer.width() as usize].iter().all(|&y| y < 24))
}

fn jpeg(buffer: &I420Buffer) -> Option<Vec<u8>> {
    // ABGR do libyuv é RGBA na memória.
    let rgb: Vec<u8> = pixels(buffer, VideoFormatType::ABGR)
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&[r, g, b, _]| [r, g, b])
        .collect();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80)
        .encode(
            &rgb,
            buffer.width(),
            buffer.height(),
            image::ExtendedColorType::Rgb8,
        )
        .ok()?;
    Some(out)
}

fn upload(jpeg: Vec<u8>, still: &Still) {
    let request = crate::api::HTTP
        .post(&still.url)
        .bearer_auth(&still.secret)
        .header(reqwest::header::CONTENT_TYPE, "image/jpeg")
        .body(jpeg);
    crate::api::RUNTIME.spawn(async move {
        if let Err(error) = request.send().await.and_then(|r| r.error_for_status()) {
            log::warn!("miniatura da tela: {error}");
        }
    });
}

/// A thread da prévia, até o `Mirror` ser solto.
fn work(inbox: Receiver<Job>, still: &Mutex<Option<Still>>, due: &Mutex<Option<Instant>>) {
    for job in inbox {
        match job {
            Job::Preview(buffer, target) => {
                let buffer = shrink(buffer, target.size);
                target.slot.put(Picture {
                    width: buffer.width(),
                    height: buffer.height(),
                    // ARGB do libyuv é BGRA na memória.
                    bgra: pixels(&buffer, VideoFormatType::ARGB),
                });
            }
            Job::Still(buffer) => {
                let buffer = shrink(buffer, STILL);
                let wait = match (dark(&buffer), still.lock().unwrap().as_ref()) {
                    (false, Some(still)) => {
                        if let Some(jpeg) = jpeg(&buffer) {
                            upload(jpeg, still);
                        }
                        STILL_EVERY
                    }
                    _ => STILL_RETRY,
                };
                *due.lock().unwrap() = Some(Instant::now() + wait);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_fits_the_drawn_tile_and_never_passes_720p() {
        // Bloco da grade com quatro pessoas, numa tela 1440p transmitida em 1080p.
        assert_eq!(fit((1920, 1080), (500, 281)), (498, 280));
        // Palco grande numa tela 4K: no máximo 720p.
        assert_eq!(fit((3840, 2160), (2400, 1350)), (1280, 720));
        // Nunca maior que o que vai na transmissão.
        assert_eq!(fit((1280, 720), (1920, 1080)), (1280, 720));
        // Ultrawide num bloco 16:9: a largura manda.
        assert_eq!(fit((3440, 1440), (640, 360)), (640, 266));
        // A miniatura.
        assert_eq!(fit((2560, 1440), STILL), (320, 180));
    }

    #[test]
    fn a_still_waits_for_the_screen_to_draw_something() {
        let mut buffer = I420Buffer::new(320, 180);
        let (y, u, v) = buffer.data_mut();
        y.fill(16);
        u.fill(128);
        v.fill(128);
        assert!(dark(&buffer));
        buffer.data_mut().0[320 * 90 + 160] = 200;
        assert!(!dark(&buffer));
        let jpeg = jpeg(&buffer).unwrap();
        assert!(jpeg.starts_with(&[0xFF, 0xD8, 0xFF]) && jpeg.len() < 64 << 10);
    }
}
