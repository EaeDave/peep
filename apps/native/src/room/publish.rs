//! O que eu transmito: a tela (com o som dela) e a câmera.

use std::sync::Arc;

use livekit::options::{
    AudioEncoding, TrackPublishOptions, VideoCodec, VideoEncoderBackend, VideoEncoding,
};
use livekit::prelude::{
    LocalAudioTrack, LocalParticipant, LocalTrack, LocalVideoTrack, Room, TrackSid, TrackSource,
};
use livekit::webrtc::audio_source::native::NativeAudioSource;
use livekit::webrtc::audio_source::{AudioSourceOptions, RtcAudioSource};
use livekit::webrtc::prelude::{RtcVideoSource, VideoResolution};
use livekit::webrtc::rtp_parameters::DegradationPreference;
use livekit::webrtc::video_source::native::NativeVideoSource;
use tokio::sync::mpsc;

use super::camera::Camera;
use super::mirror::{Mirror, Still};
use super::share::{Capture, Quality, Source};
use super::sound::{self, ScreenSound};
use super::{Engine, Share, Sharing};

/// Qual transmissão parou sozinha, com o número de quando começou: um aviso atrasado de uma
/// captura já trocada não derruba a nova.
#[derive(Clone, Copy, Debug)]
pub(super) enum Media {
    Screen(u64),
    /// Só o som da tela: a tela segue sem ele.
    Sound(u64),
    /// A captura de reserva de "Trocar janela ou tela" mandou o primeiro quadro.
    Ready(u64),
    Camera(u64),
}

pub(super) type Stopped = mpsc::UnboundedSender<(Media, String)>;

#[derive(Default)]
pub(super) struct Published {
    screen: Option<Screen>,
    camera: Option<CameraShare>,
    /// Conta capturas iniciadas e avisos de problema.
    count: u64,
}

impl Published {
    fn next(&mut self) -> u64 {
        self.count += 1;
        self.count
    }
}

struct Screen {
    id: u64,
    share: Share,
    /// A mesma fonte segue entre trocas de janela e de qualidade.
    video: NativeVideoSource,
    capture: Capture,
    /// A captura que vai substituir `capture` quando mandar o primeiro quadro. Se o seletor do
    /// sistema for cancelado, ela some e a antiga segue.
    pending: Option<(u64, Capture)>,
    track: LocalVideoTrack,
    sound: Option<Sound>,
    /// A prévia e a miniatura, as mesmas entre trocas de janela.
    mirror: Arc<Mirror>,
}

struct Sound {
    id: u64,
    track: LocalAudioTrack,
    _capture: ScreenSound,
}

struct CameraShare {
    id: u64,
    track: LocalVideoTrack,
    /// A mesma fonte segue quando a pessoa troca de câmera.
    video: NativeVideoSource,
    _capture: Camera,
}

/// VP9 numa camada só com três temporais, teto de bitrate pela escolha, e fps mantidos quando a
/// banda falta (cai a resolução).
fn screen_options(quality: Quality) -> TrackPublishOptions {
    TrackPublishOptions {
        source: TrackSource::Screenshare,
        video_codec: VideoCodec::VP9,
        video_encoder: VideoEncoderBackend::Auto,
        simulcast: false,
        scalability_mode: Some("L1T3".to_owned()),
        video_encoding: Some(VideoEncoding {
            max_bitrate: quality.bitrate(),
            max_framerate: quality.fps as f64,
        }),
        degradation_preference: Some(DegradationPreference::MaintainFramerate),
        ..Default::default()
    }
}

fn stopper(stopped: &Stopped, what: Media) -> impl FnOnce(String) + Send + 'static {
    let stopped = stopped.clone();
    move |why| {
        stopped.send((what, why)).ok();
    }
}

async fn unpublish(local: &LocalParticipant, sid: TrackSid) {
    if let Err(error) = local.unpublish_track(&sid).await {
        log::warn!("tirar trilha da sala: {error}");
    }
}

impl Engine {
    pub(super) async fn share(&mut self, room: &Room, share: Share, stopped: &Stopped) {
        let local = room.local_participant();
        let quality = share.quality;
        let Some(mut screen) = self.published.screen.take() else {
            let resolution = VideoResolution {
                width: quality.height * 16 / 9,
                height: quality.height,
            };
            // Sem o modo screencast do WebRTC, que cai para 5 fps quando acha a tela parada.
            let video = NativeVideoSource::new(resolution, false);
            let id = self.published.next();
            let mirror = Arc::new(Mirror::new(self.mirror.clone()));
            let capture = Capture::start(
                share.source,
                quality,
                video.clone(),
                stopper(stopped, Media::Screen(id)),
                None,
                mirror.clone(),
            );
            let track =
                LocalVideoTrack::create_video_track("tela", RtcVideoSource::Native(video.clone()));
            self.state
                .send_modify(|snapshot| snapshot.sharing = Some(Sharing { share, size: None }));
            let published = local
                .publish_track(LocalTrack::Video(track.clone()), screen_options(quality))
                .await;
            if let Err(error) = published {
                log::warn!("publicação da tela: {error}");
                self.state.send_modify(|snapshot| snapshot.sharing = None);
                self.media_error("Não deu para transmitir a tela nesta sala.");
                return;
            }
            if let Some(still) = self.still.clone() {
                mirror.send_stills(Still {
                    url: format!("{}/preview?identity={}", still.url, local.identity()),
                    ..still
                });
            }
            let sound = match share.sound {
                true => self.start_sound(&local, share.source, stopped).await,
                false => None,
            };
            self.published.screen = Some(Screen {
                id,
                share,
                video,
                capture,
                pending: None,
                track,
                sound,
                mirror,
            });
            return;
        };
        // Som que falhou nesta transmissão só tenta de novo quando a pessoa religa, ou quando
        // muda de programa no Windows.
        let mut retry_sound = !screen.share.sound;
        if screen.share.source != share.source {
            screen.id = self.published.next();
            screen.pending = None;
            screen.capture = Capture::start(
                share.source,
                quality,
                screen.video.clone(),
                stopper(stopped, Media::Screen(screen.id)),
                None,
                screen.mirror.clone(),
            );
            // No Windows o som é o do programa da janela: muda junto, e tenta de novo mesmo que
            // tenha falhado com o programa anterior.
            if cfg!(windows) {
                if let Some(sound) = screen.sound.take() {
                    unpublish(&local, sound.track.sid()).await;
                }
                retry_sound = true;
            }
        }
        let old = screen.share.quality;
        let mut share = share;
        if old != quality {
            screen.capture.set_quality(quality);
            if let Some((_, pending)) = &screen.pending {
                pending.set_quality(quality);
            }
            // O SDK não muda o teto de bitrate de uma trilha publicada: vai uma trilha nova do
            // mesmo vídeo e só depois sai a velha, então quem assiste segue no palco.
            let track = LocalVideoTrack::create_video_track(
                "tela",
                RtcVideoSource::Native(screen.video.clone()),
            );
            let published = local
                .publish_track(LocalTrack::Video(track.clone()), screen_options(quality))
                .await;
            match published {
                Ok(_) => {
                    let old = std::mem::replace(&mut screen.track, track);
                    unpublish(&local, old.sid()).await;
                }
                Err(error) => {
                    log::warn!("troca de qualidade da tela: {error}");
                    screen.capture.set_quality(old);
                    if let Some((_, pending)) = &screen.pending {
                        pending.set_quality(old);
                    }
                    share.quality = old;
                    self.media_error("Não deu para trocar a qualidade agora.");
                }
            }
        }
        match (share.sound, screen.sound.take()) {
            (true, None) if retry_sound => {
                screen.sound = self.start_sound(&local, share.source, stopped).await
            }
            (false, Some(sound)) => unpublish(&local, sound.track.sid()).await,
            (_, sound) => screen.sound = sound,
        }
        screen.share = share;
        self.published.screen = Some(screen);
        self.state.send_modify(|snapshot| {
            if let Some(sharing) = &mut snapshot.sharing {
                sharing.share = share;
            }
        });
    }

    /// Recomeça a captura da mesma fonte: no Wayland, o seletor do sistema aparece de novo. A
    /// transmissão segue com a captura antiga até a nova mandar o primeiro quadro.
    pub(super) fn repick(&mut self, stopped: &Stopped) {
        let id = self.published.next();
        let Some(screen) = &mut self.published.screen else {
            return;
        };
        let ready = stopper(stopped, Media::Ready(id));
        let capture = Capture::start(
            screen.share.source,
            screen.share.quality,
            screen.video.clone(),
            stopper(stopped, Media::Screen(id)),
            Some(Box::new(move || ready(String::new()))),
            screen.mirror.clone(),
        );
        screen.pending = Some((id, capture));
    }

    /// Começa o som da tela sem esperar a captura: se ela não vingar, o aviso chega por `stopped`
    /// e a tela segue sem som.
    async fn start_sound(
        &mut self,
        local: &LocalParticipant,
        source: Source,
        stopped: &Stopped,
    ) -> Option<Sound> {
        let options = AudioSourceOptions {
            echo_cancellation: false,
            noise_suppression: false,
            auto_gain_control: false,
        };
        let audio = NativeAudioSource::new(options, sound::RATE, sound::CHANNELS, 0);
        let id = self.published.next();
        let capture = ScreenSound::start(source, audio.clone(), stopper(stopped, Media::Sound(id)));
        let track =
            LocalAudioTrack::create_audio_track("som-da-tela", RtcAudioSource::Native(audio));
        let options = TrackPublishOptions {
            source: TrackSource::ScreenshareAudio,
            // Música e jogo: sem cortar silêncios e com mais bits que a voz.
            dtx: false,
            red: false,
            audio_encoding: Some(AudioEncoding {
                max_bitrate: 128_000,
            }),
            ..Default::default()
        };
        match local
            .publish_track(LocalTrack::Audio(track.clone()), options)
            .await
        {
            Ok(_) => Some(Sound {
                id,
                track,
                _capture: capture,
            }),
            Err(error) => {
                log::warn!("publicação do som da tela: {error}");
                self.media_error("Não deu para transmitir o som da tela.");
                None
            }
        }
    }

    pub(super) async fn stop_share(&mut self, room: &Room) {
        self.state.send_modify(|snapshot| snapshot.sharing = None);
        let Some(screen) = self.published.screen.take() else {
            return;
        };
        let local = room.local_participant();
        unpublish(&local, screen.track.sid()).await;
        if let Some(sound) = screen.sound {
            unpublish(&local, sound.track.sid()).await;
        }
    }

    async fn stop_camera(&mut self, room: &Room) {
        self.state.send_modify(|snapshot| snapshot.camera = false);
        if let Some(CameraShare {
            track, _capture, ..
        }) = self.published.camera.take()
        {
            // A câmera para antes: a prévia das Configurações pode querer o dispositivo já.
            drop(_capture);
            unpublish(&room.local_participant(), track.sid()).await;
        }
    }

    pub(super) async fn set_camera(&mut self, room: &Room, on: bool, stopped: &Stopped) {
        if !on {
            return self.stop_camera(room).await;
        }
        if self.published.camera.is_some() {
            return;
        }
        let local = room.local_participant();
        self.state.send_modify(|snapshot| snapshot.camera = true);
        let video = NativeVideoSource::new(
            VideoResolution {
                width: 1280,
                height: 720,
            },
            false,
        );
        let id = self.published.next();
        let capture = Camera::start(
            self.camera.as_deref(),
            Some(video.clone()),
            self.preview.clone(),
            stopper(stopped, Media::Camera(id)),
        );
        let track =
            LocalVideoTrack::create_video_track("camera", RtcVideoSource::Native(video.clone()));
        // 720p a 30 fps com as camadas menores do simulcast para os blocos pequenos.
        let options = TrackPublishOptions {
            source: TrackSource::Camera,
            simulcast: true,
            video_encoding: Some(VideoEncoding {
                max_bitrate: 1_700_000,
                max_framerate: 30.,
            }),
            ..Default::default()
        };
        match local
            .publish_track(LocalTrack::Video(track.clone()), options)
            .await
        {
            Ok(_) => {
                self.published.camera = Some(CameraShare {
                    id,
                    track,
                    video,
                    _capture: capture,
                })
            }
            Err(error) => {
                log::warn!("publicação da câmera: {error}");
                self.state.send_modify(|snapshot| snapshot.camera = false);
                self.media_error("Não deu para ligar a câmera nesta sala.");
            }
        }
    }

    /// Troca a câmera (`None` é a primeira do sistema). Ligada, a transmissão segue com a nova.
    pub(super) fn choose_camera(&mut self, id: Option<String>, stopped: &Stopped) {
        self.camera = id;
        let Some(CameraShare {
            track,
            video,
            _capture,
            ..
        }) = self.published.camera.take()
        else {
            return;
        };
        // Fecha antes de abrir: escolher a mesma câmera de novo a encontraria ocupada.
        drop(_capture);
        let id = self.published.next();
        let capture = Camera::start(
            self.camera.as_deref(),
            Some(video.clone()),
            self.preview.clone(),
            stopper(stopped, Media::Camera(id)),
        );
        self.published.camera = Some(CameraShare {
            id,
            track,
            video,
            _capture: capture,
        });
    }

    /// Uma captura parou sozinha: sai da sala também, com o aviso. Sem o som, a tela segue.
    pub(super) async fn media_stopped(&mut self, room: &Room, what: Media, why: String) {
        let screen = self.published.screen.as_ref();
        let screen_id = screen.map(|screen| screen.id);
        let sound_id = screen.and_then(|screen| screen.sound.as_ref().map(|sound| sound.id));
        let pending_id = screen.and_then(|screen| screen.pending.as_ref().map(|(id, _)| *id));
        match what {
            Media::Screen(id) if screen_id == Some(id) => {
                self.stop_share(room).await;
                self.media_error(why);
            }
            // Seletor cancelado ou janela nova que não abriu: segue a antiga.
            Media::Screen(id) if pending_id == Some(id) => {
                if let Some(screen) = &mut self.published.screen {
                    screen.pending = None;
                }
            }
            Media::Ready(id) if pending_id == Some(id) => {
                if let Some(screen) = &mut self.published.screen
                    && let Some((id, capture)) = screen.pending.take()
                {
                    capture.activate();
                    screen.id = id;
                    screen.capture = capture;
                }
            }
            Media::Sound(id) if sound_id == Some(id) => {
                let sound = self.published.screen.as_mut().and_then(|s| s.sound.take());
                if let Some(sound) = sound {
                    unpublish(&room.local_participant(), sound.track.sid()).await;
                }
                self.media_error(format!("A tela segue sem som: {why}."));
            }
            Media::Camera(id) if self.published.camera.as_ref().is_some_and(|c| c.id == id) => {
                self.stop_camera(room).await;
                self.media_error(why);
            }
            _ => {}
        }
    }

    /// Passa ao `Snapshot` o tamanho da fonte, que só se sabe depois do primeiro quadro.
    pub(super) fn sync_source_size(&self) {
        let Some(screen) = &self.published.screen else {
            return;
        };
        let size = screen.capture.size();
        self.state
            .send_if_modified(|snapshot| match &mut snapshot.sharing {
                Some(sharing) if sharing.size != size => {
                    sharing.size = size;
                    true
                }
                _ => false,
            });
    }

    fn media_error(&mut self, why: impl Into<String>) {
        let count = self.published.next();
        let why = why.into();
        self.state
            .send_modify(|snapshot| snapshot.media_error = Some((count, why)));
    }
}
