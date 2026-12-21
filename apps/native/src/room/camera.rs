//! A câmera de quem está na sala: captura a escolhida numa thread e entrega em 720p. Também abre
//! sozinha, sem sala, para a prévia das Configurações.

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
use nokhwa::utils::{
    ApiBackend, CameraFormat, CameraIndex, FrameFormat, RequestedFormat, RequestedFormatType,
};

use super::device::Choice;
use super::share::{Pace, Quality};
use super::video::{Picture, Slot};

/// Onde a janela vê a própria câmera, quando está mostrando.
pub(crate) type Preview = Arc<Mutex<Option<Arc<Slot>>>>;

/// A câmera de teste: um degradê que anda, no lugar de uma câmera de verdade. Só aparece na
/// lista com `PEEP_CAMERA_TESTE=1`, para conferir a prévia e a troca sem acender câmera nenhuma.
const TEST: &str = "teste";

/// Qual câmera abrir, pelo id que `cameras` devolve. `None` (lista vazia) tenta a primeira do
/// sistema mesmo assim.
enum Lens {
    Device(CameraIndex),
    Test,
}

impl Lens {
    fn of(id: Option<&str>) -> Self {
        match id {
            Some(TEST) => Self::Test,
            Some(id) => Self::Device(
                id.parse()
                    .map_or_else(|_| CameraIndex::String(id.to_owned()), CameraIndex::Index),
            ),
            None => Self::Device(CameraIndex::Index(0)),
        }
    }
}

/// A câmera que vale para `id`: ela, se está na lista; senão (nada escolhido, ou a escolhida
/// sumiu) a primeira da lista, que é a que a janela mostra escolhida.
fn chosen(id: Option<&str>) -> Option<String> {
    // A de teste vale sempre: nunca cai numa câmera de verdade.
    if id == Some(TEST) {
        return Some(TEST.to_owned());
    }
    let list = cameras();
    match list.iter().find(|camera| Some(camera.id.as_str()) == id) {
        Some(camera) => Some(camera.id.clone()),
        None => list.into_iter().next().map(|camera| camera.id),
    }
}

/// As câmeras do sistema para escolher. Só lista: nenhuma é aberta (no Linux, os nomes vêm de
/// `/dev` e `/sys`).
pub fn cameras() -> Vec<Choice> {
    // O Media Foundation precisa de COM na thread que lista; numa thread que já tem (a da
    // janela), isto não muda nada.
    #[cfg(windows)]
    let _com = Apartment::enter();
    let mut found: Vec<Choice> = nokhwa::query(ApiBackend::Auto)
        .unwrap_or_else(|error| {
            log::warn!("lista de câmeras: {error}");
            Vec::new()
        })
        .into_iter()
        .filter(|info| captures(info.index()))
        .map(|info| Choice {
            id: info.index().as_string(),
            name: info.human_name(),
        })
        .collect();
    if std::env::var_os("PEEP_CAMERA_TESTE").is_some() {
        found.push(Choice {
            id: TEST.to_owned(),
            name: "Câmera de teste".to_owned(),
        });
    }
    found
}

/// No Linux cada webcam tem um segundo nó só de metadados, que não dá imagem: o de captura é o
/// de índice 0 no `/sys`.
#[cfg(target_os = "linux")]
fn captures(index: &CameraIndex) -> bool {
    let Ok(number) = index.as_index() else {
        return true;
    };
    std::fs::read_to_string(format!("/sys/class/video4linux/video{number}/index"))
        .map_or(true, |index| index.trim() == "0")
}

#[cfg(not(target_os = "linux"))]
fn captures(_: &CameraIndex) -> bool {
    true
}

pub(crate) struct Camera {
    stop: Arc<AtomicBool>,
}

impl Camera {
    /// Abre a câmera `id`; fora da lista (nada escolhido, ou ela sumiu), a primeira. Cada quadro
    /// vai para `video`, se houver, e para a prévia, quando ela mostra. `failed` é chamado (na
    /// thread da câmera) quando ela não abre ou para sozinha.
    pub fn start(
        id: Option<&str>,
        video: Option<NativeVideoSource>,
        preview: Preview,
        failed: impl FnOnce(String) + Send + 'static,
    ) -> Self {
        let id = id.map(str::to_owned);
        let stop = Arc::new(AtomicBool::new(false));
        let inner = stop.clone();
        std::thread::Builder::new()
            .name("camera".into())
            .spawn(move || {
                #[cfg(windows)]
                let _com = Apartment::enter();
                // Lista aqui, numa thread com o COM do jeito que o Media Foundation quer: a do
                // motor da sala pode já ter outro.
                let lens = Lens::of(chosen(id.as_deref()).as_deref());
                if let Err(why) = capture(lens, video.as_ref(), &preview, &inner) {
                    failed(why.to_owned());
                }
            })
            .expect("thread da câmera");
        Self { stop }
    }
}

/// O Media Foundation, que lê a câmera no Windows, só roda numa thread com COM iniciado.
///
/// Do mesmo jeito que o nokhwa inicia (thread única): ele desliga o Media Foundation quando a
/// última câmera fecha e, na próxima, inicia de novo na thread que abre. Numa thread multithread
/// esse início falha (`RPC_E_CHANGED_MODE`), e a câmera só voltava reabrindo o app.
#[cfg(windows)]
struct Apartment(bool);

#[cfg(windows)]
impl Apartment {
    fn enter() -> Self {
        use windows::Win32::System::Com::{
            COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx,
        };
        // `S_FALSE` (já iniciado nesta thread) também pede o `CoUninitialize`.
        Self(
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }
                .is_ok(),
        )
    }
}

#[cfg(windows)]
impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

// Sem esperar a thread: quem solta é o laço da sala, e um dispositivo travado em `frame()` não
// pode travar a sala. Ela sai sozinha no próximo quadro e fecha a câmera.
impl Drop for Camera {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

/// A câmera aberta só para a prévia, fora da sala. Solta, fecha.
pub struct CameraPreview {
    slot: Arc<Slot>,
    failed: Arc<Mutex<Option<String>>>,
    _camera: Camera,
}

impl CameraPreview {
    pub fn open(id: Option<&str>) -> Self {
        let slot = Arc::new(Slot::default());
        let failed = Arc::new(Mutex::new(None));
        let report = failed.clone();
        let camera = Camera::start(
            id,
            None,
            Arc::new(Mutex::new(Some(slot.clone()))),
            move |why| *report.lock().unwrap() = Some(why),
        );
        Self {
            slot,
            failed,
            _camera: camera,
        }
    }

    /// O quadro mais novo, assim que houver um que ainda não foi pego.
    pub async fn next(&self) -> Picture {
        self.slot.take().await
    }

    /// Por que a câmera não abriu ou parou, em palavras de quem usa.
    pub fn failed(&self) -> Option<String> {
        self.failed.lock().unwrap().clone()
    }
}

/// O próximo quadro em I420; `None` para um quadro corrompido, que só se perde.
type Next<'a> = Box<dyn FnMut() -> Result<Option<I420Buffer>, &'static str> + 'a>;

fn capture(
    lens: Lens,
    video: Option<&NativeVideoSource>,
    preview: &Preview,
    stop: &AtomicBool,
) -> Result<(), &'static str> {
    let start = Instant::now();
    let mut next: Next = match lens {
        Lens::Test => {
            let mut pace = Pace::new();
            Box::new(move || {
                pace.wait(30);
                Ok(Some(pattern(start)))
            })
        }
        Lens::Device(index) => device(index, stop)?,
    };
    while !stop.load(Relaxed) {
        let Some(mut full) = next()? else {
            continue;
        };
        let (width, height) = (full.width(), full.height());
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
        // Todos os quadros: a própria imagem a meia velocidade parece travada. O slot guarda só o
        // mais novo, então um desenho atrasado não acumula.
        if let Some(slot) = preview.lock().unwrap().clone() {
            let (width, height) = (buffer.width(), buffer.height());
            let mut bgra = vec![0; (width * height * 4) as usize];
            buffer.to_argb(
                VideoFormatType::ARGB,
                &mut bgra,
                width * 4,
                width as i32,
                height as i32,
            );
            // Espelhada, como num espelho: só a própria imagem; quem assiste recebe sem espelho.
            mirror(&mut bgra, width);
            slot.put(Picture {
                width,
                height,
                bgra,
            });
        }
        if let Some(video) = video {
            video.capture_frame(&VideoFrame {
                rotation: VideoRotation::VideoRotation0,
                timestamp_us: start.elapsed().as_micros() as i64,
                frame_metadata: None,
                buffer,
            });
        }
    }
    Ok(())
}

/// Inverte cada linha de pixels BGRA da esquerda para a direita.
fn mirror(bgra: &mut [u8], width: u32) {
    for row in bgra.chunks_exact_mut(width as usize * 4) {
        row.as_chunks_mut::<4>().0.reverse();
    }
}

/// Um degradê em 1280 × 720 que desce com o tempo.
fn pattern(start: Instant) -> I420Buffer {
    let mut buffer = I420Buffer::new(1280, 720);
    let shift = (start.elapsed().as_millis() / 8) as usize;
    let (stride, _, _) = buffer.strides();
    let (y, u, v) = buffer.data_mut();
    for (row, line) in y.chunks_mut(stride as usize).enumerate() {
        line.fill(((row + shift) % 256) as u8);
    }
    u.fill(160);
    v.fill(100);
    buffer
}

/// Abre a câmera de verdade e devolve como ler os quadros dela.
fn device(index: CameraIndex, stop: &AtomicBool) -> Result<Next<'static>, &'static str> {
    // A câmera que acabou de soltar o dispositivo (a da sala ou a prévia) fecha na thread dela,
    // até um quadro depois: tenta por um segundo antes de desistir.
    let mut tries = 0;
    let mut camera = loop {
        match open(index.clone()) {
            Ok(camera) => break camera,
            Err(error) if tries < 10 && !stop.load(Relaxed) => {
                log::debug!("câmera: {error}");
                tries += 1;
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(error) => {
                log::warn!("câmera: {error}");
                return Err(why_not(
                    &error.to_string(),
                    "Não deu para abrir a câmera. Os detalhes ficam no peep.log.",
                ));
            }
        }
    };
    // Quadros seguidos que não vieram ou não abriram: um engasgo passa, uma câmera muda não.
    let mut failures = 0;
    // No Windows a câmera só liga no primeiro quadro: "em uso por outro app" chega aqui.
    let mut last = String::new();
    Ok(Box::new(move || {
        if failures >= 30 {
            return Err(why_not(&last, "A câmera parou de responder."));
        }
        let buffer = match camera.frame() {
            Ok(buffer) => buffer,
            Err(error) => {
                log::warn!("câmera: {error}");
                last = error.to_string();
                failures += 1;
                std::thread::sleep(Duration::from_millis(30));
                return Ok(None);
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
            return Ok(None);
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
        Ok(Some(full))
    }))
}

/// O motivo, em palavras de quem usa, pelo erro do sistema; sem um conhecido, `otherwise`. O erro
/// inteiro vai para o log.
fn why_not(error: &str, otherwise: &'static str) -> &'static str {
    let error = error.to_lowercase();
    let has = |codes: &[&str]| codes.iter().any(|code| error.contains(code));
    // Media Foundation: em uso (falha ao iniciar, tomada por outro app); Linux: EBUSY.
    if has(&["0xc00d3704", "0xc00d3ea3", "resource busy"]) {
        "A câmera está em uso por outro app."
    } else if has(&["0x80070005", "permission denied"]) {
        "O sistema não deixou o Peep usar a câmera. Confira a privacidade da câmera."
    } else if has(&["0xc00d3ea2", "no device", "no such device", "no such file"]) {
        "A câmera não está mais conectada."
    } else {
        otherwise
    }
}

fn open(index: CameraIndex) -> Result<nokhwa::Camera, nokhwa::NokhwaError> {
    // MJPEG 720p30 casado contra a lista completa da webcam. O `Closest` do nokhwa falha sem MJPEG
    // ou sem 1280x720 exato (fps filtrado pela resolução pedida): aí abre em qualquer formato e
    // escolhe aqui. A lista do Windows só traz os dois primeiros tipos, por isso não vem antes.
    let wanted = CameraFormat::new_from(1280, 720, FrameFormat::MJPEG, 30);
    let closest = RequestedFormat::new::<RgbAFormat>(RequestedFormatType::Closest(wanted));
    let mut camera = match nokhwa::Camera::new(index.clone(), closest) {
        Ok(camera) => camera,
        Err(error) => {
            log::info!("câmera: sem MJPEG 720p ({error}), escolhendo outro formato");
            let any = RequestedFormat::new::<RgbAFormat>(RequestedFormatType::None);
            let mut camera = nokhwa::Camera::new(index, any)?;
            // Lista que falha (V4L com fps que não responde): fica o formato que abriu.
            let formats = camera.compatible_camera_formats().unwrap_or_default();
            if let Some(best) = best_format(&formats) {
                let exact = RequestedFormatType::Exact(best);
                // Formato que a webcam recusa: fica o que já abriu.
                if let Err(error) =
                    camera.set_camera_requset(RequestedFormat::new::<RgbAFormat>(exact))
                {
                    log::warn!("câmera: {best:?} recusado ({error})");
                }
            }
            camera
        }
    };
    camera.open_stream()?;
    Ok(camera)
}

/// O formato mais perto de 720p a 30 fps, preferindo MJPEG: em YUYV quase toda webcam USB cai
/// para 10 fps.
fn best_format(formats: &[CameraFormat]) -> Option<CameraFormat> {
    const ORDER: [FrameFormat; 5] = [
        FrameFormat::MJPEG,
        FrameFormat::NV12,
        FrameFormat::YUYV,
        FrameFormat::RAWRGB,
        FrameFormat::RAWBGR,
    ];
    formats
        .iter()
        .filter_map(|format| {
            let rank = ORDER.iter().position(|f| *f == format.format())?;
            let (w, h) = (format.width() as i64, format.height() as i64);
            let distance = (w - 1280).pow(2) + (h - 720).pow(2);
            let fps = (format.frame_rate() as i64 - 30).abs();
            Some(((rank, distance, fps), *format))
        })
        .min_by_key(|(key, _)| *key)
        .map(|(_, format)| format)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_camera_opens_in_the_closest_format_it_has() {
        let format = |w, h, frame, fps| CameraFormat::new_from(w, h, frame, fps);
        let pick = |formats: &[CameraFormat]| best_format(formats).unwrap();

        // Sem MJPEG (a webcam do Jonathas): o NV12 mais perto de 720p a 30 fps.
        let no_mjpeg = [
            format(640, 480, FrameFormat::YUYV, 30),
            format(1280, 720, FrameFormat::NV12, 15),
            format(1280, 720, FrameFormat::NV12, 30),
            format(1920, 1080, FrameFormat::NV12, 30),
        ];
        assert_eq!(pick(&no_mjpeg), format(1280, 720, FrameFormat::NV12, 30));

        // MJPEG sem 720p exato ainda ganha do YUYV em 720p.
        let no_720 = [
            format(1280, 720, FrameFormat::YUYV, 10),
            format(640, 480, FrameFormat::MJPEG, 30),
            format(1920, 1080, FrameFormat::MJPEG, 30),
        ];
        assert_eq!(pick(&no_720), format(640, 480, FrameFormat::MJPEG, 30));

        // Formato que o decodificador não lê fica de fora.
        assert_eq!(
            best_format(&[format(1280, 720, FrameFormat::GRAY, 30)]),
            None
        );
    }

    #[test]
    fn a_camera_that_does_not_open_says_why() {
        let why = |error| why_not(error, "outro");
        let busy = "Could not read frame: Hardware MFT failed to start streaming (0xC00D3704)";
        assert_eq!(why(busy), "A câmera está em uso por outro app.");
        assert!(why("Acesso negado. (0x80070005)").contains("privacidade"));
        assert!(why("Device or resource busy (os error 16)").contains("em uso"));
        assert!(why("Could not open device 1: No device").contains("conectada"));
        assert_eq!(why("anything else"), "outro");
    }

    /// O nokhwa desliga o Media Foundation quando a última câmera fecha. Antes, a thread da
    /// câmera (multithread) não conseguia ligá-lo de novo e listar devolvia erro até reabrir o app.
    #[cfg(windows)]
    #[test]
    fn media_foundation_starts_again_after_the_last_camera_closes() {
        let list = || {
            std::thread::spawn(|| {
                let _com = Apartment::enter();
                nokhwa::query(ApiBackend::MediaFoundation).map(|list| list.len())
            })
            .join()
            .unwrap()
        };
        list().unwrap();
        nokhwa_bindings_windows::wmf::de_initialize_mf().unwrap();
        list().unwrap();
    }

    #[test]
    fn camera_ids_pick_a_device_the_first_one_or_the_test_pattern() {
        assert!(matches!(
            Lens::of(None),
            Lens::Device(CameraIndex::Index(0))
        ));
        assert!(matches!(
            Lens::of(Some("2")),
            Lens::Device(CameraIndex::Index(2))
        ));
        assert!(matches!(Lens::of(Some(TEST)), Lens::Test));
        assert!(matches!(
            Lens::of(Some("{guid}")),
            Lens::Device(CameraIndex::String(_))
        ));
    }

    #[test]
    fn my_own_picture_is_mirrored_left_to_right() {
        // 3 × 2 pixels; cada pixel tem os 4 bytes iguais ao seu número.
        let mut bgra: Vec<u8> = [1, 2, 3, 4, 5, 6].iter().flat_map(|p| [*p; 4]).collect();
        mirror(&mut bgra, 3);
        let pixels: Vec<u8> = bgra.chunks(4).map(|pixel| pixel[0]).collect();
        assert_eq!(pixels, [3, 2, 1, 6, 5, 4]);
    }
}
