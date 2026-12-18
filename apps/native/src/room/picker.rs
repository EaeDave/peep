//! O painel de escolha da tela: as resoluções oferecidas e, fora do Wayland, a lista de janelas e
//! telas com miniatura.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use livekit::webrtc::desktop_capturer::{
    CaptureSource, DesktopCaptureSourceType, DesktopCapturer, DesktopCapturerOptions,
};
use livekit::webrtc::prelude::{I420Buffer, VideoBuffer as _, VideoFormatType};
use livekit::webrtc::video_frame::native::VideoFrameBufferExt as _;

use super::share::{Quality, Source, shrink};
use super::video::Picture;

/// As resoluções oferecidas, pela altura.
pub const HEIGHTS: [u32; 3] = [720, 1080, 1440];
pub const RATES: [u32; 2] = [30, 60];

/// Uma resolução vale quando a de baixo já reduziria a fonte: acima disso só repetiria os pixels.
pub fn allowed(height: u32, source: Option<(u32, u32)>) -> bool {
    let Some(source) = source else {
        return true;
    };
    let below = HEIGHTS.iter().rev().find(|&&below| below < height);
    below.is_none_or(|&below| {
        Quality {
            height: below,
            fps: 30,
        }
        .fit(source)
            != source
    })
}

/// O Wayland não deixa listar telas e janelas: quem escolhe é o seletor do sistema.
pub fn portal() -> bool {
    cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_some()
}

/// Uma tela ou janela que dá para transmitir, para o painel de escolha.
pub struct Candidate {
    pub source: Source,
    pub title: String,
    pub size: (u32, u32),
    pub thumbnail: Picture,
}

/// As janelas e as telas, cada uma com uma miniatura. Demora (um quadro de cada): fora da janela.
pub fn candidates() -> Vec<Candidate> {
    let (mut found, mut screens) = (Vec::new(), 0);
    for kind in [
        DesktopCaptureSourceType::Window,
        DesktopCaptureSourceType::Screen,
    ] {
        let Some(lister) = DesktopCapturer::new(DesktopCapturerOptions::new(kind)) else {
            continue;
        };
        for source in lister.get_source_list() {
            let (id, title) = (source.id(), source.title());
            let screen = matches!(kind, DesktopCaptureSourceType::Screen);
            if !screen && title.trim().is_empty() {
                continue;
            }
            let Some((size, thumbnail)) = snapshot(kind, source) else {
                continue;
            };
            let (source, title) = if screen {
                screens += 1;
                (Source::Screen(id), format!("Tela {screens}"))
            } else {
                (Source::Window(id), title)
            };
            found.push(Candidate {
                source,
                title,
                size,
                thumbnail,
            });
        }
    }
    found
}

/// Um quadro de `source` reduzido a miniatura, e o tamanho cheio dele.
fn snapshot(
    kind: DesktopCaptureSourceType,
    source: CaptureSource,
) -> Option<((u32, u32), Picture)> {
    let mut capturer = DesktopCapturer::new(DesktopCapturerOptions::new(kind))?;
    let got = Arc::new(Mutex::new(None));
    let put = got.clone();
    capturer.start_capture(Some(source), move |result| {
        if let Ok(frame) = result {
            let size = (frame.width() as u32, frame.height() as u32);
            let mut full = I420Buffer::new(1, 1);
            let thumbnail = Quality {
                height: 180,
                fps: 30,
            };
            let small = shrink(&frame, &mut full, thumbnail.fit(size));
            let (width, height) = (small.width(), small.height());
            let mut bgra = vec![0; (width * height * 4) as usize];
            // ARGB do libyuv é BGRA na memória.
            small.to_argb(
                VideoFormatType::ARGB,
                &mut bgra,
                width * 4,
                width as i32,
                height as i32,
            );
            *put.lock().unwrap() = Some((
                size,
                Picture {
                    width,
                    height,
                    bgra,
                },
            ));
        }
    });
    // A primeira captura às vezes volta vazia enquanto o sistema prepara a janela.
    for _ in 0..10 {
        capturer.capture_frame();
        if let Some(found) = got.lock().unwrap().take() {
            return Some(found);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offers_only_resolutions_that_add_pixels() {
        let full_hd = Some((1920, 1080));
        assert!(allowed(720, full_hd));
        assert!(allowed(1080, full_hd));
        assert!(!allowed(1440, full_hd));
        // Janela de 1280x1000: 1080p ainda tem mais pixels que 720p.
        assert!(allowed(1080, Some((1280, 1000))));
        assert!(!allowed(1440, Some((1280, 1000))));
        assert!(allowed(720, Some((640, 480))));
        assert!(!allowed(1080, Some((640, 480))));
        // Fonte ainda desconhecida (Wayland antes do seletor): tudo vale.
        assert!(allowed(1440, None));
    }
}
