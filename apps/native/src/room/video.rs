//! O vídeo que chega: a tela ou a câmera de alguém, convertida para BGRA fora da thread da janela.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use livekit::prelude::{RemoteVideoTrack, TrackSource};
use livekit::track::VideoQuality;
use livekit::webrtc::prelude::VideoFormatType;
use livekit::webrtc::video_stream::native::NativeVideoStream;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

/// Qual vídeo de uma pessoa.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Feed {
    Screen,
    Camera,
}

impl Feed {
    pub(crate) fn of(source: TrackSource) -> Option<Self> {
        match source {
            TrackSource::Screenshare => Some(Self::Screen),
            TrackSource::Camera => Some(Self::Camera),
            _ => None,
        }
    }
}

/// Um quadro pronto para desenhar.
pub struct Picture {
    pub width: u32,
    pub height: u32,
    /// BGRA, linha após linha, sem sobra no fim da linha.
    pub bgra: Vec<u8>,
}

/// Onde o decodificador deixa o quadro mais novo para a janela. Quadro que a janela não pegou a
/// tempo é trocado pelo seguinte: nada se acumula.
#[derive(Default)]
pub(crate) struct Slot {
    /// O quadro, e desde quando há um esperando a janela pegar.
    latest: Mutex<Option<(Picture, Instant)>>,
    ready: Notify,
    /// Quadros convertidos desde o começo, para a medição.
    pub decoded: AtomicU64,
}

impl Slot {
    pub fn put(&self, picture: Picture) {
        {
            let mut latest = self.latest.lock().unwrap();
            let since = latest.take().map_or_else(Instant::now, |(_, since)| since);
            *latest = Some((picture, since));
        }
        self.decoded.fetch_add(1, Relaxed);
        self.ready.notify_one();
    }

    pub async fn take(&self) -> Picture {
        loop {
            if let Some(picture) = self.latest() {
                return picture;
            }
            self.ready.notified().await;
        }
    }

    /// O quadro que está esperando, se houver.
    pub fn latest(&self) -> Option<Picture> {
        self.latest
            .lock()
            .unwrap()
            .take()
            .map(|(picture, _)| picture)
    }

    /// Volta quando chega um quadro (ou já chegou um depois da última espera).
    #[allow(dead_code)] // só a janela usa
    pub async fn arrived(&self) {
        self.ready.notified().await;
    }

    /// Há um quadro esperando faz `after` sem ninguém pegar.
    pub fn stale(&self, after: Duration) -> bool {
        self.latest
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|(_, since)| since.elapsed() >= after)
    }
}

/// Decodifica uma trilha de vídeo até ser solto. O fluxo do WebRTC guarda só o quadro mais novo
/// enquanto o anterior converte.
pub(crate) struct Decoder(JoinHandle<()>);

impl Decoder {
    pub fn new(track: &RemoteVideoTrack, slot: Arc<Slot>) -> Self {
        let mut stream = NativeVideoStream::new(track.rtc_track());
        Self(tokio::spawn(async move {
            while let Some(frame) = stream.next().await {
                let (width, height) = (frame.buffer.width(), frame.buffer.height());
                // Uns milissegundos de processador por quadro: o tokio passa as outras tarefas
                // desta thread (as vozes) para outra enquanto isso.
                let bgra = tokio::task::block_in_place(|| {
                    let mut bgra = vec![0; (width * height * 4) as usize];
                    // ARGB do libyuv é BGRA na memória.
                    frame.buffer.to_argb(
                        VideoFormatType::ARGB,
                        &mut bgra,
                        width * 4,
                        width as i32,
                        height as i32,
                    );
                    bgra
                });
                slot.put(Picture {
                    width,
                    height,
                    bgra,
                });
            }
        }))
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A camada do simulcast que basta para desenhar `drawn` pixels de um vídeo de `full` pixels: a
/// menor que não precisa esticar. As camadas do LiveKit têm um quarto e metade do tamanho cheio.
pub(crate) fn quality(drawn: (u32, u32), full: (u32, u32)) -> VideoQuality {
    let ratio = |drawn: u32, full: u32| drawn as f32 / full.max(1) as f32;
    let ratio = ratio(drawn.0, full.0).max(ratio(drawn.1, full.1));
    if ratio <= 0.25 {
        VideoQuality::Low
    } else if ratio <= 0.5 {
        VideoQuality::Medium
    } else {
        VideoQuality::High
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_smallest_layer_that_needs_no_stretching() {
        let camera = (1280, 720);
        // Bloco da faixa embaixo do palco.
        assert_eq!(quality((130, 73), camera), VideoQuality::Low);
        assert_eq!(quality((320, 180), camera), VideoQuality::Low);
        // Bloco da grade com quatro pessoas.
        assert_eq!(quality((500, 281), camera), VideoQuality::Medium);
        assert_eq!(quality((640, 360), camera), VideoQuality::Medium);
        assert_eq!(quality((641, 360), camera), VideoQuality::High);
        // Uma tela larga num bloco alto: vale o lado que mais pede.
        assert_eq!(quality((200, 400), (1920, 1080)), VideoQuality::Medium);
        // Tamanho cheio ainda desconhecido: a melhor.
        assert_eq!(quality((100, 100), (0, 0)), VideoQuality::High);
    }
}
