//! O microfone e a saída de som de verdade, pelo cpal.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use cpal::traits::{DeviceTrait as _, HostTrait as _, StreamTrait as _};
use cpal::{
    Device, DeviceId, ErrorKind, FromSample, Host, Sample, SampleFormat, SizedSample, Stream,
    StreamConfig,
};
use livekit::webrtc::native::audio_resampler::AudioResampler;

use super::audio::{Audio, FRAME, RATE};
use super::{Lost, Render};

/// Junta o que o microfone entrega (qualquer tamanho de bloco, taxa e número de canais) em
/// quadros de 10 ms mono a 48 kHz.
struct Framer {
    channels: usize,
    rate: u32,
    /// Até 10 ms na taxa do dispositivo, já em mono.
    block: Vec<i16>,
    resampler: Option<AudioResampler>,
}

impl Framer {
    fn new(config: &StreamConfig) -> Self {
        Self {
            channels: config.channels as usize,
            rate: config.sample_rate,
            block: Vec::new(),
            resampler: (config.sample_rate != RATE).then(AudioResampler::default),
        }
    }

    fn feed<T: Sample>(&mut self, data: &[T], mut frame: impl FnMut(&mut [i16]))
    where
        f32: FromSample<T>,
    {
        let size = self.rate / 100;
        for samples in data.chunks_exact(self.channels) {
            let sum: f32 = samples.iter().map(|&sample| f32::from_sample(sample)).sum();
            self.block
                .push(i16::from_sample(sum / self.channels as f32));
            if self.block.len() < size as usize {
                continue;
            }
            match &mut self.resampler {
                Some(resampler) => {
                    let mut resampled = [0; FRAME];
                    resampled.copy_from_slice(resampler.remix_and_resample(
                        &self.block,
                        size,
                        1,
                        self.rate,
                        1,
                        RATE,
                    ));
                    frame(&mut resampled);
                }
                None => frame(&mut self.block),
            }
            self.block.clear();
        }
    }
}

/// Entrega a mistura (quadros de 10 ms mono a 48 kHz) do jeito que a saída de som pede: no
/// tamanho de bloco, na taxa e no número de canais dela.
struct Player {
    channels: usize,
    rate: u32,
    render: Render,
    resampler: Option<AudioResampler>,
    mixed: Vec<i16>,
    /// Já na taxa do dispositivo, esperando o próximo bloco.
    ready: VecDeque<i16>,
}

impl Player {
    fn new(config: &StreamConfig, render: Render) -> Self {
        Self {
            channels: config.channels as usize,
            rate: config.sample_rate,
            render,
            resampler: (config.sample_rate != RATE).then(AudioResampler::default),
            mixed: Vec::new(),
            ready: VecDeque::new(),
        }
    }

    /// Enche um bloco que vai tocar daqui a `delay`.
    fn fill<T: SizedSample + FromSample<i16>>(&mut self, out: &mut [T], delay: Duration) {
        let wanted = out.len() / self.channels;
        let missing = wanted.saturating_sub(self.ready.len());
        if missing > 0 {
            let size = (self.rate / 100) as usize;
            self.mixed.resize(missing.div_ceil(size) * FRAME, 0);
            (self.render)(&mut self.mixed, delay);
            for frame in self.mixed.chunks(FRAME) {
                match &mut self.resampler {
                    Some(resampler) => self.ready.extend(resampler.remix_and_resample(
                        frame,
                        FRAME as u32,
                        1,
                        RATE,
                        1,
                        self.rate,
                    )),
                    None => self.ready.extend(frame),
                }
            }
        }
        for (frame, sample) in out
            .chunks_mut(self.channels)
            .zip(self.ready.drain(..wanted))
        {
            // Mono nas duas primeiras caixas; as outras (som surround) ficam em silêncio.
            let (front, rest) = frame.split_at_mut(self.channels.min(2));
            front.fill(T::from_sample(sample));
            rest.fill(T::EQUILIBRIUM);
        }
    }
}

/// Avisa o motor quando o dispositivo para de vez. Soluço (xrun) e troca de rota o cpal resolve
/// sozinho.
fn watch(mut lost: Lost) -> impl FnMut(cpal::Error) + Send + 'static {
    move |error| match error.kind() {
        ErrorKind::Xrun | ErrorKind::RealtimeDenied | ErrorKind::DeviceChanged => {
            log::debug!("dispositivo de áudio: {error}")
        }
        _ => {
            log::warn!("dispositivo de áudio: {error}");
            lost()
        }
    }
}

/// O que o dispositivo usa por padrão, se der para converter de e para os quadros do WebRTC.
fn usable(
    config: cpal::SupportedStreamConfig,
) -> Result<(StreamConfig, SampleFormat), cpal::Error> {
    let format = config.sample_format();
    let config = config.config();
    // O conversor de taxa do WebRTC trabalha em blocos de 10 ms: a taxa precisa fechar em 100.
    if !config.sample_rate.is_multiple_of(100) || config.channels == 0 {
        return Err(cpal::Error::with_message(
            ErrorKind::UnsupportedConfig,
            format!("configuração {config:?} sem suporte"),
        ));
    }
    Ok((config, format))
}

fn unsupported(format: SampleFormat) -> cpal::Error {
    cpal::Error::with_message(
        ErrorKind::UnsupportedConfig,
        format!("formato {format} sem suporte"),
    )
}

/// O que recebe o microfone: `open` diz se ele quer quadros (fechado, nem converte: o que o
/// microfone capta morre ali) e `sink` recebe cada quadro de 10 ms com o tempo desde a captura.
pub trait Sink: Send + 'static {
    fn open(&self) -> bool;
    fn frame(&mut self, frame: &mut [i16], delay: Duration);
}

fn input<T>(
    device: &Device,
    config: StreamConfig,
    mut sink: impl Sink,
    lost: Lost,
) -> Result<Stream, cpal::Error>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let mut framer = Framer::new(&config);
    device.build_input_stream(
        config,
        move |data: &[T], info: &cpal::InputCallbackInfo| {
            let timestamp = info.timestamp();
            let delay = timestamp.callback.duration_since(timestamp.capture);
            if sink.open() {
                framer.feed(data, |frame| sink.frame(frame, delay));
            }
        },
        watch(lost),
        None,
    )
}

fn output<T>(
    device: &Device,
    config: StreamConfig,
    render: Render,
    lost: Lost,
) -> Result<Stream, cpal::Error>
where
    T: SizedSample + FromSample<i16>,
{
    let mut player = Player::new(&config, render);
    device.build_output_stream(
        config,
        move |out: &mut [T], info: &cpal::OutputCallbackInfo| {
            let timestamp = info.timestamp();
            player.fill(out, timestamp.playback.duration_since(timestamp.callback));
        },
        watch(lost),
        None,
    )
}

/// O dispositivo `id` (como `inputs` e `outputs` devolvem); sem ele, ou se ele sumiu, o padrão
/// do sistema.
fn pick(host: &Host, id: Option<&str>, default: Option<Device>) -> Option<Device> {
    id.and_then(|id| id.parse::<DeviceId>().ok())
        .and_then(|id| host.device_by_id(&id))
        .or(default)
}

fn open_input(id: Option<&str>, sink: impl Sink, lost: Lost) -> Result<Stream, cpal::Error> {
    let host = cpal::default_host();
    let device =
        pick(&host, id, host.default_input_device()).ok_or(ErrorKind::DeviceNotAvailable)?;
    let (config, format) = usable(device.default_input_config()?)?;
    let stream = match format {
        SampleFormat::F32 => input::<f32>(&device, config, sink, lost),
        SampleFormat::I16 => input::<i16>(&device, config, sink, lost),
        SampleFormat::I32 => input::<i32>(&device, config, sink, lost),
        other => Err(unsupported(other)),
    }?;
    stream.play()?;
    Ok(stream)
}

fn open_output(id: Option<&str>, render: Render, lost: Lost) -> Result<Stream, cpal::Error> {
    let host = cpal::default_host();
    let device =
        pick(&host, id, host.default_output_device()).ok_or(ErrorKind::DeviceNotAvailable)?;
    let (config, format) = usable(device.default_output_config()?)?;
    let stream = match format {
        SampleFormat::F32 => output::<f32>(&device, config, render, lost),
        SampleFormat::I16 => output::<i16>(&device, config, render, lost),
        SampleFormat::I32 => output::<i32>(&device, config, render, lost),
        other => Err(unsupported(other)),
    }?;
    stream.play()?;
    Ok(stream)
}

/// O motivo, em palavras de quem usa, de `what` não ter aberto.
fn explain(what: &str, none: &str, error: cpal::Error) -> String {
    log::warn!("{what}: {error}");
    match error.kind() {
        ErrorKind::DeviceNotAvailable => none.to_owned(),
        ErrorKind::DeviceBusy => format!("Outro programa está usando {what}."),
        _ => format!("Não deu para abrir {what}."),
    }
}

/// Abre o microfone `id` (`None` é o padrão), que passa a mandar os quadros para `sink`. Soltar
/// o que volta fecha o microfone.
pub fn listen(id: Option<&str>, sink: impl Sink, lost: Lost) -> Result<Stream, String> {
    open_input(id, sink, lost)
        .map_err(|error| explain("o microfone", "Nenhum microfone encontrado.", error))
}

/// Abre o microfone `id` para a sessão: o que ele capta vai para `audio`.
pub fn capture(id: Option<&str>, audio: Arc<Audio>, lost: Lost) -> Result<Stream, String> {
    listen(id, audio, lost)
}

impl Sink for Arc<Audio> {
    fn open(&self) -> bool {
        self.is_open()
    }

    fn frame(&mut self, frame: &mut [i16], delay: Duration) {
        self.capture(frame, delay);
    }
}

/// Abre a saída de som `id` (`None` é a padrão), que passa a puxar a mistura de `render`.
/// Soltar o que volta fecha a saída.
pub fn play(id: Option<&str>, render: Render, lost: Lost) -> Result<Box<dyn Send>, String> {
    match open_output(id, render, lost) {
        Ok(stream) => Ok(Box::new(stream)),
        Err(error) => Err(explain(
            "a saída de som",
            "Nenhuma saída de som encontrada.",
            error,
        )),
    }
}

/// Um microfone ou saída de som para escolher.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    /// Guardado na configuração e passado a `capture` e `play`.
    pub id: String,
    pub name: String,
}

/// Os microfones (`input`) ou as saídas de som, sem o padrão do sistema, que a janela mostra à
/// parte. Só lista: nenhum dispositivo é aberto.
pub fn devices(input: bool) -> Vec<Choice> {
    let host = cpal::default_host();
    let default = match input {
        true => host.default_input_device(),
        false => host.default_output_device(),
    }
    .and_then(|device| device.id().ok());
    let Ok(devices) = host.devices() else {
        return Vec::new();
    };
    let found = devices
        .filter(|device| match input {
            true => device.supports_input(),
            false => device.supports_output(),
        })
        .filter_map(|device| {
            let id = device.id().ok()?;
            let about = device.description().ok()?;
            let detail = about.extended().nth(1).map(str::to_owned);
            (Some(&id) != default.as_ref())
                .then(|| (id.to_string(), about.name().to_owned(), detail))
        })
        .collect();
    named(found)
}

/// Dá a cada dispositivo um nome que só ele tem: o ALSA lista o mesmo cartão por vários caminhos,
/// todos com o mesmo nome. Repetido, o nome ganha a segunda linha da descrição, ou o id.
fn named(found: Vec<(String, String, Option<String>)>) -> Vec<Choice> {
    let repeated = |name: &str| found.iter().filter(|(_, other, _)| other == name).count() > 1;
    found
        .iter()
        .map(|(id, name, detail)| Choice {
            id: id.clone(),
            name: match (repeated(name), detail) {
                (false, _) => name.clone(),
                (true, Some(detail)) => format!("{name} ({detail})"),
                (true, None) => format!("{name} ({id})"),
            },
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(channels: u16, sample_rate: u32) -> StreamConfig {
        StreamConfig {
            channels,
            sample_rate,
            buffer_size: cpal::BufferSize::Default,
        }
    }

    /// Um seno de 1 kHz com pico em 8000, um segundo de `rate` amostras, a partir de `start`.
    fn sine(rate: u32, start: u32) -> impl Iterator<Item = i16> {
        (start..start + rate).map(move |n| {
            let angle = n as f32 * std::f32::consts::TAU * 1000.0 / rate as f32;
            (angle.sin() * 8000.0) as i16
        })
    }

    /// Confere que o meio segundo final de `second` ainda é o seno de 1 kHz, inteiro: a
    /// frequência certa e nenhum salto na emenda dos blocos de 10 ms. O começo fica de fora
    /// porque o filtro do conversor leva uns milissegundos para encher.
    fn assert_clean_sine(second: &[i16], rate: u32) {
        assert_eq!(second.len(), rate as usize);
        let tail = &second[second.len() / 2..];
        let cycles = tail.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
        assert!((499..=501).contains(&cycles), "{cycles} ciclos em 0,5 s");
        let peak = tail.iter().max().unwrap();
        assert!((7600..=8400).contains(peak), "pico {peak}");
        // O seno anda no máximo 8000 × 2π × 1000 / taxa por amostra.
        let limit = (8000.0 * std::f32::consts::TAU * 1000.0 / rate as f32 * 1.1) as i32;
        let step = tail.windows(2).map(|w| (w[1] as i32 - w[0] as i32).abs());
        assert!(step.max().unwrap() <= limit, "salto entre amostras");
    }

    #[test]
    fn repeated_device_names_get_told_apart() {
        let found = vec![
            ("alsa:mica".into(), "Mic A".into(), None),
            (
                "alsa:front:CARD=X".into(),
                "Placa".into(),
                Some("Frente".into()),
            ),
            ("alsa:hw:CARD=X".into(), "Placa".into(), None),
        ];
        let names: Vec<_> = named(found).into_iter().map(|choice| choice.name).collect();
        assert_eq!(names, ["Mic A", "Placa (Frente)", "Placa (alsa:hw:CARD=X)"]);
    }

    #[test]
    fn framer_downmixes_and_cuts_10_ms_frames_from_any_block_size() {
        let mut framer = Framer::new(&config(2, RATE));
        // Esquerda em +0,5 e direita em -0,25: o mono é a média, 0,125.
        let block: Vec<f32> = (0..700).flat_map(|_| [0.5, -0.25]).collect();
        let mut frames = Vec::new();
        for _ in 0..3 {
            framer.feed(&block, |frame| frames.push(frame.to_vec()));
        }
        assert_eq!(frames.len(), 4, "2100 amostras dão 4 quadros e sobra");
        assert!(frames.iter().all(|frame| frame.len() == FRAME));
        assert!(frames.iter().flatten().all(|&sample| sample == 4096));
    }

    #[test]
    fn framer_resamples_a_44100_hz_microphone_to_48_khz() {
        let mut framer = Framer::new(&config(1, 44_100));
        let second: Vec<i16> = sine(44_100, 0).collect();
        let mut heard = Vec::new();
        // Em blocos de 1024, como a placa de som entrega.
        for block in second.chunks(1024) {
            framer.feed(block, |frame| heard.extend_from_slice(frame));
        }
        assert_clean_sine(&heard, RATE);
    }

    #[test]
    fn player_feeds_any_block_size_and_keeps_surround_channels_silent() {
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let render: Render = Box::new({
            let asked = asked.clone();
            move |out, _| {
                asked.lock().unwrap().push(out.len());
                out.fill(8192);
            }
        });
        let mut player = Player::new(&config(6, RATE), render);
        for frames in [1024, 1024, 100, 2000] {
            let mut out = vec![1.0f32; frames * 6];
            player.fill(&mut out, Duration::ZERO);
            for frame in out.chunks(6) {
                assert_eq!(frame, [0.25, 0.25, 0.0, 0.0, 0.0, 0.0]);
            }
        }
        // Só puxa quadros inteiros, e só o que falta: 1440 cobrem 1024 e sobram 416.
        assert_eq!(*asked.lock().unwrap(), [1440, 960, 1920]);
    }

    #[test]
    fn player_resamples_the_mix_for_a_44100_hz_output() {
        let mut start = 0;
        let render: Render = Box::new(move |out, _| {
            for (sample, value) in out.iter_mut().zip(sine(RATE, start)) {
                *sample = value;
            }
            start += out.len() as u32;
        });
        let mut player = Player::new(&config(2, 44_100), render);
        let mut second = Vec::new();
        for _ in 0..100 {
            let mut out = [0i16; 441 * 2];
            player.fill(&mut out, Duration::ZERO);
            second.extend(out.chunks(2).map(|frame| {
                assert_eq!(frame[0], frame[1]);
                frame[0]
            }));
        }
        assert_clean_sine(&second, 44_100);
    }
}
