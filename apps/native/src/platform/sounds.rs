//! Os sons da sala, os mesmos do cliente web (apps/web/src/lib/notify.ts).
//!
//! Tocam numa thread própria que abre a saída padrão no primeiro som e a fecha depois de um tempo
//! sem tocar nada. Sem dispositivo de saída fica em silêncio.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait as _, HostTrait as _, StreamTrait as _};
use cpal::{ErrorKind, FromSample, Sample as _, SampleFormat, SizedSample, Stream, StreamConfig};
use futures::channel::oneshot;

/// Volume geral dos sons; os arquivos já vêm normalizados em -20 dB de média.
const VOLUME: f32 = 0.15;
/// A taxa dos sons guardados e do tom sintetizado.
const RATE: u32 = 48_000;
/// Sem som por este tempo, a saída fecha.
const IDLE: Duration = Duration::from_secs(5);
/// De quanto em quanto tempo a thread confere sons travados e a saída parada.
const TICK: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sound {
    SelfJoin,
    Join,
    Leave,
    Share,
    SelfLeave,
}

/// Sons ligados nas Configurações.
static ENABLED: AtomicBool = AtomicBool::new(true);

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

/// Toca `sound` sem esperar.
pub fn play(sound: Sound) {
    start(sound, None);
}

/// Toca `sound` e espera ele acabar, ou desistir de tocar.
pub async fn play_and_wait(sound: Sound) {
    let (done, finished) = oneshot::channel();
    start(sound, Some(done));
    finished.await.ok();
}

fn start(sound: Sound, done: Option<oneshot::Sender<()>>) {
    // Solto, o `done` libera quem espera.
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    static PLAYER: LazyLock<Sender<Voice>> = LazyLock::new(|| {
        let (sender, receiver) = mpsc::channel();
        if let Err(error) = thread::Builder::new()
            .name("peep-sons".into())
            .spawn(move || run(receiver))
        {
            log::error!("os sons não vão tocar: {error}");
        }
        sender
    });
    // Sem a thread a voz volta e se solta aqui, e quem espera segue.
    PLAYER.send(Voice::new(sound.frames(), done)).ok();
}

/// PCM cru, i16 LE, 48 kHz, estéreo intercalado, feito dos .ogg do cliente web com
/// `ffmpeg -i <nome>.ogg -ar 48000 -ac 2 -f s16le <nome>.pcm`: dispensa um decodificador.
/// Os mono (self-join, join) usam `-af "aresample=48000,pan=stereo|c0=c0|c1=c0"`: o `-ac 2`
/// baixaria 3 dB, e o navegador toca mono igual nos dois lados.
macro_rules! pcm {
    ($name:literal) => {
        LazyLock::new(|| {
            decode(include_bytes!(concat!(
                "../../assets/sounds/",
                $name,
                ".pcm"
            )))
        })
    };
}

impl Sound {
    /// Os quadros estéreo a 48 kHz, já no volume geral.
    fn frames(self) -> &'static [[f32; 2]] {
        static SELF_JOIN: LazyLock<Vec<[f32; 2]>> = pcm!("self-join");
        static JOIN: LazyLock<Vec<[f32; 2]>> = pcm!("join");
        static SHARE: LazyLock<Vec<[f32; 2]>> = pcm!("share");
        static SELF_LEAVE: LazyLock<Vec<[f32; 2]>> = pcm!("self-leave");
        static LEAVE: LazyLock<Vec<[f32; 2]>> = LazyLock::new(leave);
        match self {
            Self::SelfJoin => &SELF_JOIN,
            Self::Join => &JOIN,
            Self::Leave => &LEAVE,
            Self::Share => &SHARE,
            Self::SelfLeave => &SELF_LEAVE,
        }
    }
}

fn decode(pcm: &[u8]) -> Vec<[f32; 2]> {
    let channel = |bytes: [u8; 2]| f32::from_sample(i16::from_le_bytes(bytes)) * VOLUME;
    pcm.as_chunks::<4>()
        .0
        .iter()
        .map(|&[l0, l1, r0, r1]| [channel([l0, l1]), channel([r0, r1])])
        .collect()
}

/// Alguém saiu: duas notas triangulares descendo, como o notify.ts monta no Web Audio.
fn leave() -> Vec<[f32; 2]> {
    // (frequência, início, duração); cada nota para 20 ms depois da duração.
    const NOTES: [(f32, f32, f32); 2] = [(784.0, 0.0, 0.12), (523.0, 0.1, 0.3)];
    const TAIL: f32 = 0.02;
    let seconds = |at: f32| (at * RATE as f32).round() as usize;
    let mut frames = vec![[0.0; 2]; seconds(0.1 + 0.3 + TAIL)];
    for (frequency, at, duration) in NOTES {
        let start = seconds(at);
        for (n, frame) in frames[start..seconds(at + duration + TAIL)]
            .iter_mut()
            .enumerate()
        {
            let t = n as f32 / RATE as f32;
            let sample = triangle(frequency * t) * envelope(t, duration) * VOLUME;
            frame[0] += sample;
            frame[1] += sample;
        }
    }
    frames
}

/// O ganho de cada nota no notify.ts: rampa linear até 0,6 em 8 ms e rampa exponencial até
/// 0,0001 no fim da duração, onde fica até a nota parar.
fn envelope(t: f32, duration: f32) -> f32 {
    const ATTACK: f32 = 0.008;
    const PEAK: f32 = 0.6;
    const FLOOR: f32 = 0.0001;
    if t < ATTACK {
        PEAK * t / ATTACK
    } else if t < duration {
        PEAK * (FLOOR / PEAK).powf((t - ATTACK) / (duration - ATTACK))
    } else {
        FLOOR
    }
}

/// Onda triangular de pico 1 que começa em zero subindo, como o OscillatorNode.
fn triangle(cycles: f32) -> f32 {
    1.0 - 4.0 * ((cycles + 0.25).fract() - 0.5).abs()
}

/// Um som tocando.
struct Voice {
    frames: &'static [[f32; 2]],
    /// Em quadros de 48 kHz; anda mais ou menos que um por quadro da saída, conforme a taxa dela.
    position: f64,
    /// Solto quando o som acaba ou desiste, e acorda quem espera.
    _done: Option<oneshot::Sender<()>>,
    /// Passado disto a saída travou: a voz desiste para ninguém esperar para sempre.
    deadline: Instant,
}

impl Voice {
    fn new(frames: &'static [[f32; 2]], done: Option<oneshot::Sender<()>>) -> Self {
        let length = Duration::from_secs_f64(frames.len() as f64 / RATE as f64);
        Self {
            frames,
            position: 0.0,
            _done: done,
            deadline: Instant::now() + length + Duration::from_secs(2),
        }
    }

    /// O próximo quadro, interpolado entre os dois vizinhos; `None` no fim.
    fn next(&mut self, step: f64) -> Option<[f32; 2]> {
        let index = self.position as usize;
        let [a, b] = [index, index + 1].map(|at| self.frames.get(at).copied());
        let a = a?;
        let b = b.unwrap_or([0.0; 2]);
        let fraction = (self.position - index as f64) as f32;
        self.position += step;
        Some([0, 1].map(|channel| a[channel] + (b[channel] - a[channel]) * fraction))
    }
}

/// Soma as vozes em `out`, intercalado em `channels` canais, e solta as que acabaram. `step` é
/// quanto a voz anda por quadro: 48 kHz sobre a taxa da saída.
fn mix<T: SizedSample + FromSample<f32>>(
    out: &mut [T],
    channels: usize,
    step: f64,
    voices: &mut Vec<Voice>,
) {
    for frame in out.chunks_mut(channels) {
        let mut sum = [0.0f32; 2];
        for voice in voices.iter_mut() {
            if let Some(sample) = voice.next(step) {
                sum[0] += sample[0];
                sum[1] += sample[1];
            }
        }
        match frame {
            [mono] => *mono = T::from_sample((sum[0] + sum[1]) / 2.0),
            [left, right, rest @ ..] => {
                *left = T::from_sample(sum[0]);
                *right = T::from_sample(sum[1]);
                rest.fill(T::EQUILIBRIUM);
            }
            [] => {}
        }
    }
    voices.retain(|voice| voice.position < voice.frames.len() as f64);
}

/// A thread dos sons: abre a saída quando chega um som e a fecha parada.
fn run(receiver: Receiver<Voice>) {
    let voices = Arc::new(Mutex::new(Vec::new()));
    let lock = || voices.lock().unwrap_or_else(PoisonError::into_inner);
    let mut output: Option<Stream> = None;
    let mut idle_since = Instant::now();
    loop {
        let received = if output.is_some() {
            receiver.recv_timeout(TICK)
        } else {
            receiver.recv().map_err(|_| RecvTimeoutError::Disconnected)
        };
        match received {
            Ok(voice) => {
                if output.is_none() {
                    output = open(voices.clone()).map_err(warn_once).ok();
                }
                // Sem saída a voz se solta aqui mesmo: silêncio, e quem espera segue.
                if output.is_some() {
                    lock().push(voice);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        let now = Instant::now();
        let silent = {
            let mut playing = lock();
            playing.retain(|voice| voice.deadline > now);
            playing.is_empty()
        };
        if !silent {
            idle_since = now;
        } else if now - idle_since >= IDLE {
            // Fora da trava: fechar a saída espera a última chamada dela, que também trava.
            output = None;
        }
    }
}

/// Avisa uma vez só que não há como tocar; depois disso fica em silêncio.
fn warn_once(error: cpal::Error) {
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::Relaxed) {
        log::warn!("os sons da sala não vão tocar: {error}");
    }
}

/// Abre a saída de som padrão como ela vier, puxando as vozes de `voices`.
fn open(voices: Arc<Mutex<Vec<Voice>>>) -> Result<Stream, cpal::Error> {
    let device = cpal::default_host()
        .default_output_device()
        .ok_or(ErrorKind::DeviceNotAvailable)?;
    let supported = device.default_output_config()?;
    let config = supported.config();
    let stream = match supported.sample_format() {
        SampleFormat::F32 => output::<f32>(&device, config, voices),
        SampleFormat::I16 => output::<i16>(&device, config, voices),
        SampleFormat::I32 => output::<i32>(&device, config, voices),
        other => Err(cpal::Error::with_message(
            ErrorKind::UnsupportedConfig,
            format!("formato {other} sem suporte"),
        )),
    }?;
    stream.play()?;
    Ok(stream)
}

fn output<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: StreamConfig,
    voices: Arc<Mutex<Vec<Voice>>>,
) -> Result<Stream, cpal::Error> {
    let channels = usize::from(config.channels);
    let step = f64::from(RATE) / f64::from(config.sample_rate);
    device.build_output_stream(
        config,
        move |out: &mut [T], _: &cpal::OutputCallbackInfo| {
            let mut voices = voices.lock().unwrap_or_else(PoisonError::into_inner);
            mix(out, channels, step, &mut voices);
        },
        |error| log::debug!("saída dos sons: {error}"),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// O que a saída recebe de `sound` a `rate` Hz em estéreo, até o som acabar.
    fn render(sound: Sound, rate: u32) -> Vec<f32> {
        let mut voices = vec![Voice::new(sound.frames(), None)];
        let mut out = Vec::new();
        let mut block = [0.0f32; 2 * 256];
        while !voices.is_empty() {
            mix(
                &mut block,
                2,
                f64::from(RATE) / f64::from(rate),
                &mut voices,
            );
            out.extend_from_slice(&block);
        }
        out
    }

    fn peak(samples: &[f32]) -> f32 {
        samples
            .iter()
            .fold(0.0, |peak, sample| peak.max(sample.abs()))
    }

    #[test]
    fn leave_is_two_notes_in_420_ms_peaking_at_the_attack() {
        let frames = leave();
        assert_eq!(frames.len(), 20_160);
        let samples: Vec<f32> = frames.iter().flatten().copied().collect();
        // 0,6 no fim do ataque de 8 ms, vezes o volume geral.
        let peak = peak(&samples);
        assert!((0.085..=0.6 * VOLUME).contains(&peak), "pico {peak}");
        // A segunda nota começa em 100 ms e a primeira já está quase muda.
        let at = |seconds: f32| frames[(seconds * RATE as f32) as usize][0].abs();
        assert!(at(0.099) < 0.001);
        assert!(at(0.105) > 0.01);
        // E termina no piso da rampa, sem estalo.
        assert!(frames.last().unwrap()[0].abs() <= 0.0001 * VOLUME);
    }

    #[test]
    fn files_play_at_the_master_volume() {
        assert_eq!(decode(&[0, 0x80, 0x00, 0x40]), [[-VOLUME, VOLUME / 2.0]]);
        for sound in [Sound::SelfJoin, Sound::Join, Sound::Share, Sound::SelfLeave] {
            let peak = peak(sound.frames().as_flattened());
            assert!(peak > 0.01 && peak <= VOLUME, "{sound:?}: pico {peak}");
        }
    }

    #[test]
    fn mixing_follows_the_output_rate_and_channels() {
        let frames = Sound::Join.frames();
        assert_eq!(
            render(Sound::Join, RATE).len().div_ceil(512),
            frames.len().div_ceil(256)
        );
        // A 44,1 kHz o som dura o mesmo tempo, em menos quadros.
        let slower = render(Sound::Join, 44_100).len() / 2;
        let expected = frames.len() * 44_100 / RATE as usize;
        assert!(slower.abs_diff(expected) <= 256, "{slower} quadros");
        // Mono é a média dos dois lados; o terceiro canal em diante fica mudo.
        let mut voices = vec![Voice::new(frames, None)];
        let mut mono = [0.0f32; 64];
        mix(&mut mono, 1, 1.0, &mut voices);
        assert_eq!(mono[40], (frames[40][0] + frames[40][1]) / 2.0);
        let mut voices = vec![Voice::new(frames, None)];
        let mut surround = [1.0f32; 3 * 64];
        mix(&mut surround, 3, 1.0, &mut voices);
        assert_eq!(
            surround[3 * 40..3 * 40 + 3],
            [frames[40][0], frames[40][1], 0.0]
        );
    }

    #[test]
    fn a_voice_lets_its_waiter_go_when_it_ends() {
        let (done, mut finished) = oneshot::channel();
        let mut voices = vec![Voice::new(Sound::Leave.frames(), Some(done))];
        let mut out = [0.0f32; 2 * 1024];
        mix(&mut out, 2, 1.0, &mut voices);
        assert_eq!(finished.try_recv(), Ok(None));
        while !voices.is_empty() {
            mix(&mut out, 2, 1.0, &mut voices);
        }
        assert!(finished.try_recv().is_err());
    }

    /// Grava cada som como a saída o recebe em `/tmp/peep-sons/`, para ouvir e medir sem tocar
    /// no dispositivo: `cargo test --bin peep writes_wavs -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn writes_wavs() {
        let dir = std::path::Path::new("/tmp/peep-sons");
        std::fs::create_dir_all(dir).unwrap();
        for (sound, name) in [
            (Sound::SelfJoin, "self-join"),
            (Sound::Join, "join"),
            (Sound::Leave, "leave"),
            (Sound::Share, "share"),
            (Sound::SelfLeave, "self-leave"),
        ] {
            let samples = render(sound, RATE);
            let data: Vec<u8> = samples
                .iter()
                .flat_map(|sample| i16::from_sample(*sample).to_le_bytes())
                .collect();
            let mut wav = Vec::new();
            wav.extend_from_slice(b"RIFF");
            wav.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
            wav.extend_from_slice(b"WAVEfmt ");
            wav.extend_from_slice(&16u32.to_le_bytes());
            wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
            wav.extend_from_slice(&2u16.to_le_bytes());
            wav.extend_from_slice(&RATE.to_le_bytes());
            wav.extend_from_slice(&(RATE * 4).to_le_bytes());
            wav.extend_from_slice(&4u16.to_le_bytes());
            wav.extend_from_slice(&16u16.to_le_bytes());
            wav.extend_from_slice(b"data");
            wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
            wav.extend_from_slice(&data);
            std::fs::write(dir.join(format!("{name}.wav")), wav).unwrap();
            let frames = sound.frames();
            println!(
                "{name}: {:.3} s, pico {:.4} ({:.1} dBFS)",
                frames.len() as f32 / RATE as f32,
                peak(&samples),
                20.0 * peak(&samples).log10()
            );
        }
    }
}
