//! A câmera de quem está na sala: captura a padrão do sistema numa thread e entrega em 720p.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use livekit::webrtc::native::yuv_helper;
use livekit::webrtc::prelude::{
    I420Buffer, VideoBuffer as _, VideoFormatType, VideoFrame, VideoRotation,
};
use livekit::webrtc::video_frame::native::VideoFrameBufferExt as _;
use livekit::webrtc::video_source::native::NativeVideoSource;
use nokhwa::pixel_format::RgbAFormat;
use nokhwa::utils::{CameraFormat, CameraIndex, FrameFormat, RequestedFormat, RequestedFormatType};

use super::share::Quality;
use super::video::{Picture, Slot};

/// Onde a janela vê a própria câmera, quando está mostrando.
pub(crate) type Preview = Arc<Mutex<Option<Arc<Slot>>>>;

pub(crate) struct Camera {
    stop: Arc<AtomicBool>,
}

impl Camera {
    /// `failed` é chamado (na thread da câmera) quando ela não abre ou para sozinha.
    pub fn start(
        video: NativeVideoSource,
        preview: Preview,
        failed: impl FnOnce(String) + Send + 'static,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let inner = stop.clone();
        std::thread::Builder::new()
            .name("camera".into())
            .spawn(move || {
                if let Err(why) = capture(&video, &preview, &inner) {
                    failed(why.to_owned());
                }
            })
            .expect("thread da câmera");
        Self { stop }
    }
}

// Sem esperar a thread: quem solta é o laço da sala, e um dispositivo travado em `frame()` não
// pode travar a sala. Ela sai sozinha no próximo quadro e fecha a câmera.
impl Drop for Camera {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

fn capture(
    video: &NativeVideoSource,
    preview: &Preview,
    stop: &AtomicBool,
) -> Result<(), &'static str> {
    const CLOSED: &str = "Não deu para abrir a câmera.";
    // 720p a 30 fps em MJPEG, ou o mais perto disso: em YUYV quase toda webcam USB cai para 10 fps.
    let wanted = CameraFormat::new_from(1280, 720, FrameFormat::MJPEG, 30);
    let format = RequestedFormat::new::<RgbAFormat>(RequestedFormatType::Closest(wanted));
    let mut camera = nokhwa::Camera::new(CameraIndex::Index(0), format).map_err(|error| {
        log::warn!("câmera: {error}");
        CLOSED
    })?;
    camera.open_stream().map_err(|error| {
        log::warn!("câmera: {error}");
        CLOSED
    })?;
    let start = Instant::now();
    let mut shown = 0u64;
    // Quadros seguidos que não vieram ou não abriram: um engasgo passa, uma câmera muda não.
    let mut failures = 0;
    while !stop.load(Relaxed) {
        if failures >= 30 {
            return Err("A câmera parou de responder.");
        }
        let buffer = match camera.frame() {
            Ok(buffer) => buffer,
            Err(error) => {
                log::warn!("câmera: {error}");
                failures += 1;
                std::thread::sleep(Duration::from_millis(30));
                continue;
            }
        };
        let rgba = match buffer.source_frame_format() {
            FrameFormat::MJPEG => {
                image::load_from_memory_with_format(buffer.buffer(), image::ImageFormat::Jpeg)
                    .map(|image| image.into_rgba8())
                    .ok()
            }
            _ => buffer.decode_image::<RgbAFormat>().ok(),
        };
        // Um quadro corrompido no meio da transmissão só se perde.
        let Some(rgba) = rgba else {
            failures += 1;
            continue;
        };
        failures = 0;
        let (width, height) = rgba.dimensions();
        let mut full = I420Buffer::new(width, height);
        let (sy, su, sv) = full.strides();
        let (y, u, v) = full.data_mut();
        // RGBA na memória é o ABGR do libyuv.
        yuv_helper::abgr_to_i420(
            &rgba,
            width * 4,
            y,
            sy,
            u,
            su,
            v,
            sv,
            width as i32,
            height as i32,
        );
        let (fit_width, fit_height) = Quality {
            height: 720,
            fps: 30,
        }
        .fit((width, height));
        let buffer = if (fit_width, fit_height) == (width, height) {
            full
        } else {
            full.scale(fit_width as i32, fit_height as i32)
        };
        if let Some(slot) = preview.lock().unwrap().clone() {
            shown += 1;
            // Metade dos quadros basta para a própria imagem no bloco.
            if shown.is_multiple_of(2) {
                let (width, height) = (buffer.width(), buffer.height());
                let mut bgra = vec![0; (width * height * 4) as usize];
                buffer.to_argb(
                    VideoFormatType::ARGB,
                    &mut bgra,
                    width * 4,
                    width as i32,
                    height as i32,
                );
                slot.put(Picture {
                    width,
                    height,
                    bgra,
                });
            }
        }
        video.capture_frame(&VideoFrame {
            rotation: VideoRotation::VideoRotation0,
            timestamp_us: start.elapsed().as_micros() as i64,
            frame_metadata: None,
            buffer,
        });
    }
    Ok(())
}
