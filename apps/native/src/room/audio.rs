//! O áudio de uma sessão, sem dispositivo nem rede: medidor de voz, mistura das vozes dos outros,
//! tom de teste e o processamento de voz do WebRTC.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::time::Duration;

use futures::FutureExt as _;
use livekit::webrtc::audio_frame::AudioFrame;
use livekit::webrtc::audio_source::AudioSourceOptions;
use livekit::webrtc::audio_source::native::NativeAudioSource;
use livekit::webrtc::native::apm::AudioProcessingModule;
use nnnoiseless::DenoiseState;

/// Tudo aqui é mono na taxa do WebRTC.
pub const RATE: u32 = 48_000;
/// 10 ms: o tamanho de quadro que o WebRTC aceita.
pub const FRAME: usize = 480;

/// Daqui para baixo o medidor mostra zero. É até onde o ganho automático do WebRTC deixa o
/// ruído de fundo subir: sala quieta não acende o anel.
const FLOOR_DB: f32 = -45.0;
/// Amplitude a partir da qual o quadro conta como voz: -35 dBFS, o mesmo corte que o servidor
/// usa para dizer quem está falando.
const VOICE: f32 = 0.0178;
/// Voz por mais que este tempo seguido (três quadros) para começar a "falar": um clique de
/// teclado não acende o anel.
const ONSET: f32 = 0.025;
/// Silêncio por este tempo para parar de "falar": as pausas entre palavras não apagam o anel.
const HOLD: f32 = 0.35;
/// O nível sobe em ~30 ms e desce em ~250 ms.
const ATTACK: f32 = 0.03;
const RELEASE: f32 = 0.25;

/// Amplitude linear (0 a 1) na escala do anel: 0 em -45 dBFS ou menos, 1 em 0 dBFS.
pub fn scale(amplitude: f32) -> f32 {
    ((20.0 * amplitude.log10() - FLOOR_DB) / -FLOOR_DB).clamp(0.0, 1.0)
}

/// Leva `level` em direção a `target` depois de `dt` segundos: sobe rápido e desce devagar, para
/// o anel acompanhar a voz sem piscar. Perto de zero vira zero, e o estado para de mudar.
pub fn smooth(level: f32, target: f32, dt: f32) -> f32 {
    let tau = if target > level { ATTACK } else { RELEASE };
    let next = target + (level - target) * (-dt / tau).exp();
    if next < 0.005 { 0.0 } else { next }
}

/// Medidor da própria voz, alimentado a cada quadro publicado.
#[derive(Default)]
pub struct Meter {
    pub level: f32,
    pub speaking: bool,
    loud: f32,
    quiet: f32,
}

impl Meter {
    pub fn push(&mut self, frame: &[i16]) {
        let power: f32 = frame.iter().map(|&s| (s as f32).powi(2)).sum();
        let amplitude = (power / frame.len() as f32).sqrt() / 32768.0;
        let dt = frame.len() as f32 / RATE as f32;
        self.level = smooth(self.level, scale(amplitude), dt);
        if amplitude > VOICE {
            self.loud += dt;
            self.quiet = 0.0;
            self.speaking |= self.loud >= ONSET;
        } else {
            self.loud = 0.0;
            self.quiet += dt;
            self.speaking &= self.quiet < HOLD;
        }
    }
}

/// Seno em -20 dBFS no lugar do microfone.
pub struct Tone {
    step: f32,
    phase: f32,
}

impl Tone {
    pub fn new(hz: f32) -> Self {
        Self {
            step: std::f32::consts::TAU * hz / RATE as f32,
            phase: 0.0,
        }
    }

    pub fn fill(&mut self, frame: &mut [i16]) {
        for sample in frame {
            *sample = (self.phase.sin() * 3276.7) as i16;
            self.phase = (self.phase + self.step) % std::f32::consts::TAU;
        }
    }
}

/// Folga que cada voz guarda além do que a saída pede por vez: cobre o atraso entre quem
/// decodifica (relógio do WebRTC) e quem toca (relógio da placa de som).
const SLACK: usize = 2 * FRAME;
/// Sobra tolerada acima da folga antes de jogar áudio velho fora.
const EXCESS: usize = 6 * FRAME;
/// Onde o limitador começa a agir: abaixo disto a mistura passa intacta.
const KNEE: f32 = 0.8;

/// Várias vozes somadas, ou uma em 200%, passam do máximo: dobra o excesso para dentro em vez de
/// cortar seco, que estala.
fn limit(sample: f32) -> f32 {
    let over = sample.abs() - KNEE;
    if over <= 0.0 {
        return sample;
    }
    (KNEE + (1.0 - KNEE) * (over / (1.0 - KNEE)).tanh()).copysign(sample)
}

/// O nível que o Peep Music busca, em RMS: -28 dBFS. Uma voz fica perto de -24 medida em
/// segundos (as pausas entram na conta), e música contínua no mesmo RMS soa mais alta.
const LEVEL_TARGET: f32 = 0.04;
/// Quanto o equilíbrio sobe uma música baixa, no máximo: 4× (+12 dB).
const LEVEL_MAX_GAIN: f32 = 4.0;
/// Abaixo de -50 dBFS é silêncio entre músicas ou fim de faixa: o ganho fica como estava, em vez
/// de subir o chiado.
const LEVEL_GATE: f32 = 0.003_16;
/// A média de potência sobe em ~0,3 s (música mais alta baixa logo) e desce em ~3 s (trecho
/// quieto sobe devagar, sem bombear).
const LEVEL_ATTACK: f32 = 0.3;
const LEVEL_WINDOW: f32 = 3.0;
/// Silêncio (ou nada chegando) por este tempo é troca de música: a próxima é medida do zero, em
/// vez de herdar o ganho da anterior e subir devagar.
const LEVEL_RESET: f32 = 1.0;

/// O equilíbrio de volume do Peep Music: puxa o RMS da música para [`LEVEL_TARGET`].
struct Leveler {
    /// Média dos quadrados, na escala de -1 a 1; zero antes do primeiro som.
    power: f32,
    gain: f32,
    /// Há quanto tempo só vem silêncio.
    quiet: f32,
    /// Quanto falta do primeiro segundo depois de medir do zero: nele a média segue a música
    /// rápido para os dois lados, e um primeiro bloco fora do normal não fica pesando.
    settle: f32,
}

impl Leveler {
    fn new() -> Self {
        Self {
            power: 0.0,
            gain: 1.0,
            quiet: 0.0,
            settle: 0.0,
        }
    }

    /// Conta `seconds` de silêncio ou de fila vazia. O ganho fica como estava.
    fn hush(&mut self, seconds: f32) {
        self.quiet += seconds;
        if self.quiet >= LEVEL_RESET {
            self.power = 0.0;
        }
    }

    /// Conta `seconds` de áudio com potência média `power` e devolve o ganho novo.
    fn update(&mut self, power: f32, seconds: f32) -> f32 {
        if power < LEVEL_GATE * LEVEL_GATE {
            self.hush(seconds);
            return self.gain;
        }
        self.quiet = 0.0;
        self.power = if self.power == 0.0 {
            self.settle = LEVEL_RESET;
            power
        } else {
            let tau = if power > self.power || self.settle > 0.0 {
                LEVEL_ATTACK
            } else {
                LEVEL_WINDOW
            };
            self.settle -= seconds;
            power + (self.power - power) * (-seconds / tau).exp()
        };
        self.gain = (LEVEL_TARGET / self.power.sqrt()).min(LEVEL_MAX_GAIN);
        self.gain
    }
}

struct Voice {
    identity: String,
    /// Som de tela transmitida, que tem volume próprio.
    stream: bool,
    volume: f32,
    /// Só no Peep Music.
    level: Option<Leveler>,
    queue: VecDeque<i16>,
    /// Falso enquanto a fila enche até a folga, no começo e depois de secar.
    playing: bool,
}

/// Junta as vozes dos outros, e o som das telas assistidas, no que vai para a saída de som.
#[derive(Default)]
pub struct Mixer {
    /// Por trilha de áudio.
    voices: HashMap<String, Voice>,
    deafened: bool,
    /// Quanto a saída pediu da última vez.
    burst: usize,
    sum: Vec<f32>,
}

impl Mixer {
    pub fn add(&mut self, track: String, identity: String, stream: bool, volume: f32) {
        let voice = Voice {
            level: (identity == super::MUSIC_IDENTITY).then(Leveler::new),
            identity,
            stream,
            volume,
            queue: VecDeque::new(),
            playing: false,
        };
        self.voices.insert(track, voice);
    }

    pub fn remove(&mut self, track: &str) {
        self.voices.remove(track);
    }

    pub fn set_volume(&mut self, identity: &str, stream: bool, volume: f32) {
        for voice in self.voices.values_mut() {
            if voice.identity == identity && voice.stream == stream {
                voice.volume = volume;
            }
        }
    }

    pub fn set_deafened(&mut self, deafened: bool) {
        self.deafened = deafened;
        // Ao religar o som, o que ficou na fila já é passado.
        for voice in self.voices.values_mut() {
            voice.queue.clear();
            voice.playing = false;
        }
    }

    /// Áudio decodificado de uma trilha.
    pub fn push(&mut self, track: &str, samples: &[i16]) {
        if self.deafened {
            return;
        }
        let Some(voice) = self.voices.get_mut(track) else {
            return;
        };
        voice.queue.extend(samples);
        let target = self.burst + SLACK;
        // A saída parou ou atrasou: fica só o áudio novo, senão a conversa segue atrasada para
        // sempre.
        if voice.queue.len() > target + EXCESS {
            voice.queue.drain(..voice.queue.len() - target);
        }
    }

    /// Enche `out` com a soma das vozes, cada uma no seu volume; o Peep Music antes passa pelo
    /// equilíbrio.
    pub fn mix(&mut self, out: &mut [i16]) {
        self.burst = out.len();
        self.sum.clear();
        self.sum.resize(out.len(), 0.0);
        for voice in self.voices.values_mut() {
            if !voice.playing && voice.queue.len() < out.len() + SLACK {
                // Um soluço da rede dura milissegundos; fila vazia por um segundo é fim de música.
                if let Some(level) = &mut voice.level {
                    level.hush(out.len() as f32 / RATE as f32);
                }
                continue;
            }
            let take = out.len().min(voice.queue.len());
            let (from, to) = match &mut voice.level {
                Some(level) => {
                    let from = level.gain;
                    let power = voice
                        .queue
                        .range(..take)
                        .map(|&sample| (sample as f32 / 32768.0).powi(2))
                        .sum::<f32>()
                        / take.max(1) as f32;
                    let to = level.update(power, take as f32 / RATE as f32);
                    (from * voice.volume, to * voice.volume)
                }
                None => (voice.volume, voice.volume),
            };
            // O ganho muda aos poucos dentro do bloco: um salto estalaria.
            let step = (to - from) / take.max(1) as f32;
            let samples = voice.queue.drain(..take).enumerate();
            for (sum, (index, sample)) in self.sum.iter_mut().zip(samples) {
                *sum += sample as f32 * (from + step * (index + 1) as f32);
            }
            voice.playing = take == out.len();
        }
        for (out, sum) in out.iter_mut().zip(&self.sum) {
            *out = (limit(sum / 32768.0) * 32767.0) as i16;
        }
    }
}

/// Supressão de ruído "Leve": a rede do RNNoise, que trabalha em quadros de 10 ms a 48 kHz, com
/// as amostras em f32 na escala do i16.
pub struct Denoise(Box<DenoiseState<'static>>);

impl Default for Denoise {
    fn default() -> Self {
        Self(DenoiseState::new())
    }
}

impl Denoise {
    pub fn process(&mut self, frame: &mut [i16]) {
        let mut input = [0.0; FRAME];
        let mut output = [0.0; FRAME];
        for (input, &sample) in input.iter_mut().zip(&*frame) {
            *input = sample as f32;
        }
        self.0.process_frame(&mut output, &input);
        for (sample, &output) in frame.iter_mut().zip(&output) {
            *sample = output.clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        }
    }
}

/// O áudio de uma sessão, dividido entre o motor e as threads do microfone e da saída de som.
pub struct Audio {
    pub mixer: Mutex<Mixer>,
    /// Cancelamento de eco, supressão de ruído, ganho automático e filtro de graves do WebRTC.
    /// O `AudioSourceOptions` da fonte não faz isso: o WebRTC só trata o áudio que ele mesmo
    /// capta, e aqui quem capta é o app. `None` com o tom de teste, que não tem o que tratar.
    apm: Option<Mutex<AudioProcessingModule>>,
    /// `Some` com a supressão "Leve" ligada. Vem antes do processamento do WebRTC.
    denoise: Mutex<Option<Denoise>>,
    source: NativeAudioSource,
    /// Microfone aberto: nem mudo, nem com o som desligado, nem sem dispositivo.
    open: AtomicBool,
    meter: Mutex<Meter>,
    /// Em quantos ms o que acabou de ser misturado sai no alto-falante.
    playout_delay: AtomicU32,
}

impl Audio {
    pub fn new(processed: bool) -> Self {
        Self {
            mixer: Mutex::default(),
            apm: processed.then(|| Mutex::new(AudioProcessingModule::new(true, true, true, true))),
            denoise: Mutex::default(),
            // Fila zero: cada quadro vai direto para o codificador, no ritmo do microfone.
            source: NativeAudioSource::new(AudioSourceOptions::default(), RATE, 1, 0),
            open: AtomicBool::new(false),
            meter: Mutex::default(),
            playout_delay: AtomicU32::new(0),
        }
    }

    pub fn source(&self) -> NativeAudioSource {
        self.source.clone()
    }

    pub fn is_open(&self) -> bool {
        self.open.load(Relaxed)
    }

    /// Liga ou desliga a supressão de ruído "Leve", valendo já no próximo quadro.
    pub fn set_denoise(&self, on: bool) {
        // Criado e solto fora da trava: a thread do microfone não espera por isso.
        let fresh = on.then(Denoise::default);
        let _old = std::mem::replace(&mut *self.denoise.lock().unwrap(), fresh);
    }

    pub fn set_open(&self, open: bool) {
        if open && !self.is_open() {
            *self.meter.lock().unwrap() = Meter::default();
        }
        self.open.store(open, Relaxed);
    }

    /// Nível e "falando" da própria voz.
    pub fn voice(&self) -> (f32, bool) {
        if !self.open.load(Relaxed) {
            return (0.0, false);
        }
        let meter = self.meter.lock().unwrap();
        (meter.level, meter.speaking)
    }

    /// Um quadro de 10 ms captado há `delay`: trata, mede e publica. Microfone fechado descarta.
    pub fn capture(&self, frame: &mut [i16], delay: Duration) {
        if !self.open.load(Relaxed) {
            return;
        }
        if let Some(denoise) = &mut *self.denoise.lock().unwrap() {
            denoise.process(frame);
        }
        if let Some(apm) = &self.apm {
            let mut apm = apm.lock().unwrap();
            let delay = delay.as_millis() as u32 + self.playout_delay.load(Relaxed);
            // Os dois só falham com atraso fora da faixa (que o WebRTC ajusta sozinho) ou quadro
            // de tamanho errado, que `FRAME` não deixa acontecer.
            apm.set_stream_delay_ms(delay as i32).ok();
            apm.process_stream(frame, RATE as i32, 1).ok();
        }
        self.meter.lock().unwrap().push(frame);
        let frame = AudioFrame {
            data: (&*frame).into(),
            sample_rate: RATE,
            num_channels: 1,
            samples_per_channel: frame.len() as u32,
        };
        // Com fila zero a fonte entrega o quadro na hora: este futuro nunca fica esperando.
        self.source.capture_frame(&frame).now_or_never();
    }

    /// Enche `out` (múltiplo de 10 ms) com a mistura que sai no alto-falante daqui a `delay`.
    pub fn render(&self, out: &mut [i16], delay: Duration) {
        self.mixer.lock().unwrap().mix(out);
        if let Some(apm) = &self.apm
            && self.open.load(Relaxed)
        {
            self.playout_delay.store(delay.as_millis() as u32, Relaxed);
            // O cancelador de eco precisa ouvir o que toca para tirar isso do microfone.
            apm.lock()
                .unwrap()
                .process_reverse_stream(out, RATE as i32, 1)
                .ok();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn voice(mixer: &mut Mixer, track: &str, volume: f32) {
        mixer.add(track.into(), format!("pessoa-{track}"), false, volume);
    }

    /// Empurra `frames` quadros de 10 ms com o valor `sample`.
    fn feed(mixer: &mut Mixer, track: &str, sample: i16, frames: usize) {
        for _ in 0..frames {
            mixer.push(track, &[sample; FRAME]);
        }
    }

    fn mixed(mixer: &mut Mixer) -> [i16; FRAME] {
        let mut out = [0; FRAME];
        mixer.mix(&mut out);
        out
    }

    #[test]
    fn light_noise_suppression_quiets_a_steady_hum() {
        // Zumbido de ventilador: ruído de um gerador fixo (o teste dá sempre o mesmo), com os
        // agudos cortados.
        let (mut seed, mut low) = (1u32, 0f32);
        let mut hum = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            low = 0.97 * low + 0.03 * ((seed >> 16) as i16 / 8) as f32;
            (low * 4.0) as i16
        };
        let mut denoise = Denoise::default();
        let (mut before, mut after) = (0f64, 0f64);
        for index in 0..200 {
            let mut frame: [i16; FRAME] = std::array::from_fn(|_| hum());
            let power = |frame: &[i16]| frame.iter().map(|&s| (s as f64).powi(2)).sum::<f64>();
            let input = power(&frame);
            denoise.process(&mut frame);
            // A rede leva um tempo para aprender o ruído: só o último segundo conta.
            if index >= 100 {
                before += input;
                after += power(&frame);
            }
        }
        let quieter = 10.0 * (before / after).log10();
        assert!(quieter > 20.0, "só {quieter:.1} dB mais baixo");
    }

    #[test]
    fn mixes_each_voice_at_its_own_volume() {
        let mut mixer = Mixer::default();
        voice(&mut mixer, "a", 0.5);
        voice(&mut mixer, "b", 2.0);
        feed(&mut mixer, "a", 4000, 3);
        feed(&mut mixer, "b", 1000, 3);
        // 4000 × 0,5 + 1000 × 2, menos um de arredondamento.
        assert!(
            mixed(&mut mixer)
                .iter()
                .all(|&s| (3998..=4000).contains(&s))
        );

        mixer.set_volume("pessoa-a", false, 0.0);
        assert!(
            mixed(&mut mixer)
                .iter()
                .all(|&s| (1998..=2000).contains(&s))
        );
    }

    #[test]
    fn screen_sound_has_its_own_volume() {
        let mut mixer = Mixer::default();
        mixer.add("voz".into(), "ana".into(), false, 1.0);
        mixer.add("tela".into(), "ana".into(), true, 1.0);
        mixer.set_volume("ana", true, 0.5);
        feed(&mut mixer, "voz", 1000, 3);
        feed(&mut mixer, "tela", 1000, 3);
        assert!(mixed(&mut mixer).iter().all(|&s| s == 1499));

        mixer.set_volume("ana", false, 0.0);
        feed(&mut mixer, "voz", 1000, 3);
        feed(&mut mixer, "tela", 1000, 3);
        assert!(mixed(&mut mixer).iter().all(|&s| s == 499));
    }

    /// RMS em dBFS do que o mixer tira de uma música em seno de `amplitude` por `seconds`.
    fn music_level(mixer: &mut Mixer, phase: &mut f32, amplitude: f32, seconds: usize) -> f32 {
        let mut power = 0f64;
        let frames = seconds * 100;
        for _ in 0..frames {
            let frame: [i16; FRAME] = std::array::from_fn(|_| {
                *phase =
                    (*phase + std::f32::consts::TAU * 440.0 / RATE as f32) % std::f32::consts::TAU;
                (phase.sin() * amplitude * 32767.0) as i16
            });
            mixer.push("musica", &frame);
            power = mixed(mixer)
                .iter()
                .map(|&s| (s as f64 / 32768.0).powi(2))
                .sum::<f64>()
                / FRAME as f64;
        }
        10.0 * power.log10() as f32
    }

    #[test]
    fn music_is_pulled_to_the_target_level_loud_or_quiet() {
        let mut mixer = Mixer::default();
        mixer.add(
            "musica".into(),
            crate::room::MUSIC_IDENTITY.into(),
            false,
            1.0,
        );
        let target = 20.0 * LEVEL_TARGET.log10();
        let mut phase = 0.0;
        // Pré-carga: a voz só toca com a folga cheia.
        feed(&mut mixer, "musica", 0, 3);

        // -9 dBFS: alto, desce logo.
        let loud = music_level(&mut mixer, &mut phase, 0.5, 5);
        assert!((loud - target).abs() < 1.0, "alta saiu em {loud:.1} dB");
        // -37 dBFS: sobe devagar, mas chega.
        let soon = music_level(&mut mixer, &mut phase, 0.02, 1);
        assert!(soon < target - 3.0, "subiu rápido demais: {soon:.1} dB");
        let quiet = music_level(&mut mixer, &mut phase, 0.02, 30);
        assert!((quiet - target).abs() < 1.0, "baixa saiu em {quiet:.1} dB");
        // E a alta de novo desce em menos de um segundo.
        let back = music_level(&mut mixer, &mut phase, 0.5, 1);
        assert!(back < target + 3.0, "desceu devagar: {back:.1} dB");

        // O volume da pessoa vale por cima do equilíbrio.
        mixer.set_volume(crate::room::MUSIC_IDENTITY, false, 0.5);
        let half = music_level(&mut mixer, &mut phase, 0.5, 1);
        assert!(
            (half - (target - 6.0)).abs() < 1.0,
            "a 50% saiu em {half:.1} dB"
        );
    }

    #[test]
    fn the_next_song_after_a_pause_is_measured_from_scratch() {
        let target = 20.0 * LEVEL_TARGET.log10();
        // A pausa vem como silêncio, ou como nada chegando.
        for drained in [false, true] {
            let mut mixer = Mixer::default();
            mixer.add(
                "musica".into(),
                crate::room::MUSIC_IDENTITY.into(),
                false,
                1.0,
            );
            let mut phase = 0.0;
            feed(&mut mixer, "musica", 0, 3);
            music_level(&mut mixer, &mut phase, 0.5, 5);
            // 1,5 s de pausa.
            for _ in 0..150 {
                if !drained {
                    mixer.push("musica", &[0; FRAME]);
                }
                mixed(&mut mixer);
            }
            // Sem recomeçar, a baixa levaria uns 10 s para subir; recomeçando, chega logo.
            let quiet = music_level(&mut mixer, &mut phase, 0.02, 1);
            assert!(
                (quiet - target).abs() < 1.0,
                "baixa saiu em {quiet:.1} dB (fila vazia: {drained})"
            );
        }
    }

    #[test]
    fn a_louder_first_block_after_a_pause_does_not_hold_the_gain_down() {
        let quiet = 0.02f32.powi(2);
        let mut level = Leveler::new();
        // Recomeço com um primeiro bloco 6 dB acima do resto da música.
        level.update(quiet * 4.0, 0.01);
        for _ in 0..100 {
            level.update(quiet, 0.01);
        }
        let steady = LEVEL_TARGET / quiet.sqrt();
        let off = 20.0 * (steady / level.gain).log10();
        assert!(off < 1.0, "{off:.1} dB abaixo depois de 1 s");
    }

    #[test]
    fn silence_and_near_silence_never_get_more_than_the_cap() {
        let mut level = Leveler::new();
        for _ in 0..1000 {
            assert_eq!(level.update(0.0, 0.01), 1.0);
        }
        // -45 dBFS passa do portão, mas o ganho para no teto.
        let power = 0.0056f32.powi(2);
        for _ in 0..1000 {
            let gain = level.update(power, 0.01);
            assert!(gain.is_finite() && gain <= LEVEL_MAX_GAIN);
        }
        assert_eq!(level.gain, LEVEL_MAX_GAIN);
    }

    #[test]
    fn limiter_leaves_normal_levels_alone_and_never_clips() {
        assert_eq!(limit(0.5), 0.5);
        assert_eq!(limit(-KNEE), -KNEE);
        let mut last = KNEE;
        for step in 1..=400 {
            let sample = limit(KNEE + step as f32 * 0.01);
            assert!(sample >= last && sample <= 1.0);
            assert_eq!(limit(-(KNEE + step as f32 * 0.01)), -sample);
            last = sample;
        }

        // Duas vozes no máximo, em 200%: a soma seria quatro vezes o que cabe.
        let mut mixer = Mixer::default();
        voice(&mut mixer, "a", 2.0);
        voice(&mut mixer, "b", 2.0);
        feed(&mut mixer, "a", i16::MAX, 3);
        feed(&mut mixer, "b", i16::MAX, 3);
        assert!(mixed(&mut mixer).iter().all(|&s| s > 32000));
    }

    #[test]
    fn voice_waits_for_the_slack_and_refills_after_running_dry() {
        let mut mixer = Mixer::default();
        voice(&mut mixer, "a", 1.0);
        feed(&mut mixer, "a", 1000, 2);
        assert_eq!(mixed(&mut mixer), [0; FRAME], "ainda enchendo a folga");

        feed(&mut mixer, "a", 1000, 1);
        assert!(mixed(&mut mixer).iter().all(|&s| s == 999));
        assert!(mixed(&mut mixer).iter().all(|&s| s == 999));
        assert!(mixed(&mut mixer).iter().all(|&s| s == 999));
        assert_eq!(mixed(&mut mixer), [0; FRAME], "secou");

        feed(&mut mixer, "a", 1000, 1);
        assert_eq!(
            mixed(&mut mixer),
            [0; FRAME],
            "um quadro só não volta a tocar"
        );
        feed(&mut mixer, "a", 1000, 2);
        assert!(mixed(&mut mixer).iter().all(|&s| s == 999));
    }

    #[test]
    fn stalled_output_keeps_only_recent_audio() {
        let mut mixer = Mixer::default();
        voice(&mut mixer, "a", 1.0);
        mixed(&mut mixer);
        // Dez segundos sem ninguém tocar: cada quadro leva o seu número.
        for frame in 0..1000 {
            mixer.push("a", &[frame; FRAME]);
        }
        let queued = mixer.voices["a"].queue.len();
        assert!(queued <= FRAME + SLACK + EXCESS, "fila com {queued}");
        // A saída voltou: o primeiro quadro que toca é dos últimos 100 ms.
        assert!(mixed(&mut mixer)[0] >= 990);
    }

    #[test]
    fn deafened_mixer_is_silent_and_forgets_what_was_queued() {
        let mut mixer = Mixer::default();
        voice(&mut mixer, "a", 1.0);
        feed(&mut mixer, "a", 1000, 3);
        mixer.set_deafened(true);
        feed(&mut mixer, "a", 1000, 3);
        assert_eq!(mixed(&mut mixer), [0; FRAME]);

        mixer.set_deafened(false);
        assert_eq!(mixed(&mut mixer), [0; FRAME], "nada do que chegou antes");
        feed(&mut mixer, "a", 2000, 3);
        assert!(mixed(&mut mixer).iter().all(|&s| s == 1999));
    }

    #[test]
    fn level_rises_fast_and_falls_slowly() {
        let mut level = 0.0;
        for _ in 0..5 {
            level = smooth(level, 0.8, 0.01);
        }
        assert!(level > 0.6, "50 ms subindo: {level}");

        for _ in 0..5 {
            level = smooth(level, 0.0, 0.01);
        }
        assert!(level > 0.45, "50 ms descendo: {level}");

        for _ in 0..200 {
            level = smooth(level, 0.0, 0.01);
        }
        assert_eq!(level, 0.0, "depois de 2 s em silêncio");
        // Um passo grande (o tique de 50 ms dos outros) não passa do alvo.
        assert!(smooth(0.0, 0.8, 0.05) < 0.8);
    }

    #[test]
    fn scale_maps_decibels_to_the_ring() {
        assert_eq!(scale(0.0), 0.0);
        assert_eq!(scale(0.005), 0.0);
        assert!((scale(0.1) - 25.0 / 45.0).abs() < 0.001);
        assert_eq!(scale(1.0), 1.0);
    }

    #[test]
    fn speaking_needs_sustained_voice_and_survives_short_pauses() {
        let mut tone = Tone::new(440.0);
        let mut loud = [0; FRAME];
        tone.fill(&mut loud);
        let hiss = [300; FRAME]; // -41 dBFS: ruído de fundo alto, ainda abaixo da voz
        let mut meter = Meter::default();

        // Um estalo de 20 ms não é voz.
        meter.push(&loud);
        meter.push(&loud);
        assert!(!meter.speaking);
        meter.push(&hiss);
        meter.push(&loud);
        assert!(!meter.speaking);

        meter.push(&loud);
        meter.push(&loud);
        assert!(meter.speaking, "30 ms seguidos");
        assert!(meter.level > 0.3);

        // Pausa de 300 ms entre palavras: segue falando.
        for _ in 0..30 {
            meter.push(&hiss);
        }
        assert!(meter.speaking);
        for _ in 0..10 {
            meter.push(&hiss);
        }
        assert!(!meter.speaking, "400 ms de silêncio");

        // Chiado constante nunca acende.
        let mut meter = Meter::default();
        for _ in 0..200 {
            meter.push(&hiss);
        }
        assert!(!meter.speaking);
    }

    #[test]
    fn tone_is_a_sine_at_the_asked_pitch_near_minus_20_dbfs() {
        let mut tone = Tone::new(440.0);
        let mut second = vec![0; RATE as usize];
        // Em quadros, como no motor: a fase continua de um para o outro.
        for frame in second.chunks_mut(FRAME) {
            tone.fill(frame);
        }
        let rising = second.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
        assert!((439..=441).contains(&rising), "{rising} ciclos em 1 s");
        let peak = second.iter().map(|s| s.unsigned_abs()).max().unwrap();
        assert!((3270..=3277).contains(&peak), "pico {peak}");
    }
}
