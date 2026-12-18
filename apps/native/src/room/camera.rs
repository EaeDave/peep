//! A câmera de quem está na sala: captura a padrão do sistema numa thread e entrega em 720p.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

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
    thread: Option<JoinHandle<()>>,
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
        let thread = std::thread::Builder::new()
            .name("camera".into())
            .spawn(move || {
                if let Err(why) = capture(&video, &preview, &inner) {
                    failed(why.to_owned());
                }
            })
            .expect("thread da câmera");
        Self {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        // `frame()` espera o próximo quadro: a thread sai em até um quadro.
        if let Some(thread) = self.thread.take() {
            thread.join().ok();
        }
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
    while !stop.load(Relaxed) {
        let buffer = camera.frame().map_err(|error| {
            log::warn!("câmera: {error}");
            "A câmera parou de responder."
        })?;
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
            continue;
        };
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
