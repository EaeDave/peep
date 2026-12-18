//! Um vídeo da sala na janela: o quadro mais novo que o motor converteu, pronto para `img`.

use std::rc::Rc;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use gpui_kit::{Context, Pixels, RenderImage, Size, Task, Window};

use super::Peep;
use crate::room::{Feed, Picture, Session, Watch};

/// `PEEP_FPS=1` escreve no terminal, a cada segundo, quantos quadros de cada vídeo chegaram
/// convertidos e quantos foram desenhados.
static METER: LazyLock<bool> = LazyLock::new(|| std::env::var_os("PEEP_FPS").is_some());

pub(super) struct Video {
    /// Soltar cancela a assinatura. A tarefa que espera os quadros tem a outra cópia.
    watch: Rc<Watch>,
    frames: Frames,
    _feed: Task<()>,
}

/// Os quadros de um vídeo a caminho da tela, e as texturas que eles ocupam.
#[derive(Default)]
pub(super) struct Frames {
    /// O quadro que chegou por último.
    latest: Option<Arc<RenderImage>>,
    /// O que o último desenho usou, e o de antes, que a placa de vídeo pode ainda estar lendo.
    shown: Option<Arc<RenderImage>>,
    previous: Option<Arc<RenderImage>>,
    drawn: u64,
}

impl Frames {
    /// Um quadro BGRA que chegou. `None` se ele não fecha com o tamanho.
    pub(super) fn push(&mut self, picture: Picture) -> Option<()> {
        let pixels = image::RgbaImage::from_raw(picture.width, picture.height, picture.bgra)?;
        self.latest = Some(Arc::new(RenderImage::new([image::Frame::new(pixels)])));
        Some(())
    }

    /// Passa o quadro mais novo para este desenho. O GPUI guarda a textura de cada imagem até
    /// mandarem soltar: solta a de dois desenhos atrás, que já saiu da tela.
    pub(super) fn present(&mut self, window: &mut Window) {
        let Some(latest) = &self.latest else {
            return;
        };
        if self
            .shown
            .as_ref()
            .is_some_and(|shown| shown.id == latest.id)
        {
            return;
        }
        if let Some(old) = self.previous.take() {
            window.drop_image(old).ok();
        }
        self.previous = self.shown.replace(latest.clone());
        self.drawn += 1;
    }

    pub(super) fn image(&self) -> Option<Arc<RenderImage>> {
        self.shown.clone()
    }

    /// Solta as texturas de um vídeo que saiu da janela.
    pub(super) fn release(self, window: &mut Window) {
        for image in [self.previous, self.shown].into_iter().flatten() {
            window.drop_image(image).ok();
        }
    }
}

impl Video {
    pub(super) fn new(session: &Session, key: (String, Feed), cx: &mut Context<Peep>) -> Self {
        let watch = Rc::new(session.watch(&key.0, key.1));
        let frames = watch.clone();
        let feed = cx.spawn(async move |this, cx| {
            let mut mark = (Instant::now(), frames.decoded(), 0);
            loop {
                let picture = frames.next().await;
                let alive = this.update(cx, |this, cx| {
                    let Some(video) = this.video_mut(&key) else {
                        return;
                    };
                    if video.frames.push(picture).is_none() {
                        return;
                    }
                    cx.notify();
                    if *METER && mark.0.elapsed() >= Duration::from_secs(1) {
                        let seconds = mark.0.elapsed().as_secs_f64();
                        let decoded = frames.decoded();
                        eprintln!(
                            "vídeo {} {:?}: {:.1} fps convertidos, {:.1} fps desenhados",
                            key.0,
                            key.1,
                            (decoded - mark.1) as f64 / seconds,
                            (video.frames.drawn - mark.2) as f64 / seconds,
                        );
                        mark = (Instant::now(), decoded, video.frames.drawn);
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        Self {
            watch,
            frames: Frames::default(),
            _feed: feed,
        }
    }

    /// O tamanho em que o vídeo aparece: o motor escolhe a camada pelos pixels de tela.
    pub(super) fn set_size(&self, size: Size<Pixels>, window: &Window) {
        let size = size.scale(window.scale_factor());
        self.watch
            .set_size(size.width.as_f32() as u32, size.height.as_f32() as u32);
    }

    pub(super) fn present(&mut self, window: &mut Window) {
        self.frames.present(window);
    }

    pub(super) fn image(&self) -> Option<Arc<RenderImage>> {
        self.frames.image()
    }

    /// Solta as texturas de um vídeo que saiu da janela.
    pub(super) fn release(self, window: &mut Window) {
        self.frames.release(window);
    }
}
