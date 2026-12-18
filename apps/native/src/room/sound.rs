//! O som que vai junto com a tela: tudo o que toca no computador menos o próprio Peep, para a sala
//! não ouvir a si mesma de volta.
//!
//! - Linux: uma fonte virtual no PipeWire recebe a saída de cada programa menos a do Peep, ligada
//!   e religada a cada segundo (como o `apps/quickshell/peep-audio.sh`), e o `pw-record` lê dela.
//!   As ferramentas do PipeWire já vêm com ele; ligar a biblioteca direto pediria os cabeçalhos
//!   dela no build.
//! - Windows: WASAPI por processo (Windows 10 2004 ou mais novo): a árvore do programa da janela
//!   escolhida, ou tudo menos o Peep quando é a tela inteira.
//!
//! Tudo roda numa thread própria: `start` volta na hora, e um problema chega por `failed`.

use futures::FutureExt as _;
use livekit::webrtc::audio_frame::AudioFrame;
use livekit::webrtc::audio_source::native::NativeAudioSource;

use super::share::Source;

pub const RATE: u32 = 48_000;
pub const CHANNELS: u32 = 2;
/// 10 ms por quadro, como o WebRTC quer.
const FRAMES: usize = RATE as usize / 100;

/// Captura até ser solta.
pub(crate) struct ScreenSound {
    _capture: imp::Capture,
}

impl ScreenSound {
    /// `failed` é chamado (na thread do som) quando a captura não começa ou para sozinha.
    pub fn start(
        source: Source,
        audio: NativeAudioSource,
        failed: impl FnOnce(String) + Send + 'static,
    ) -> Self {
        Self {
            _capture: imp::Capture::start(source, audio, failed),
        }
    }
}

/// Tira, numa thread de fundo, o que um Peep que caiu deixou no sistema (a fonte virtual do
/// PipeWire). Uma vez, ao abrir.
pub fn clean_leftovers() {
    imp::clean_leftovers();
}

/// Tira já o que a transmissão atual pôs no sistema: o app vai sair sem esperar a thread do som.
pub fn release() {
    imp::release();
}

/// Entrega 10 ms de som intercalado em estéreo. A fila da fonte é zero: não espera nunca.
fn deliver(audio: &NativeAudioSource, samples: &[i16]) {
    let frame = AudioFrame {
        data: samples.into(),
        sample_rate: RATE,
        num_channels: CHANNELS,
        samples_per_channel: (samples.len() / CHANNELS as usize) as u32,
    };
    audio.capture_frame(&frame).now_or_never();
}

/// As ligações que faltam do PipeWire, a partir do `pw-dump`: cada saída de som de programa (menos
/// os processos `skip`) para a entrada de `sink`, e a saída de `sink` para o gravador do processo
/// `recorder`. Canal com canal; mono e surround vão para os dois. Com um gerenciador de sessão
/// (WirePlumber) a segunda parte já vem feita.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn missing_links(
    dump: &serde_json::Value,
    sink: &str,
    skip: &[u32],
    recorder: u32,
) -> Vec<(u64, u64)> {
    let empty = Vec::new();
    let objects = dump.as_array().unwrap_or(&empty);
    let of_type = |kind: &'static str| objects.iter().filter(move |object| object["type"] == kind);
    let props = |object: &serde_json::Value| object["info"]["props"].clone();
    let id = |object: &serde_json::Value| object["id"].as_u64();
    // O PipeWire grava números ora como número, ora como texto.
    let number = |value: &serde_json::Value| {
        value
            .as_u64()
            .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
    };
    let Some(target) = of_type("PipeWire:Interface:Node")
        .find(|node| props(node)["node.name"] == sink)
        .and_then(id)
    else {
        return Vec::new();
    };
    // O processo de um nó: o dele, ou o do cliente que o criou. O ALSA do PipeWire (o caminho do
    // cpal, logo o som do próprio Peep) só põe o pid no cliente; sem isto o Peep entrava no som da
    // tela e quem fala se ouvia de volta.
    let pid = |props: &serde_json::Value| {
        number(&props["application.process.id"]).or_else(|| {
            let client = number(&props["client.id"])?;
            of_type("PipeWire:Interface:Client")
                .find(|object| id(object) == Some(client))
                .and_then(|object| number(&object["info"]["props"]["application.process.id"]))
        })
    };
    let streams = |class: &str, keep: &dyn Fn(Option<u64>) -> bool| -> Vec<u64> {
        of_type("PipeWire:Interface:Node")
            .filter(|node| {
                let props = props(node);
                props["media.class"] == class && keep(pid(&props))
            })
            .filter_map(id)
            .collect()
    };
    let programs = streams("Stream/Output/Audio", &|pid| {
        pid.is_none_or(|pid| !skip.contains(&(pid as u32)))
    });
    let recorders = streams("Stream/Input/Audio", &|pid| pid == Some(recorder as u64));
    let linked: Vec<(u64, u64)> = of_type("PipeWire:Interface:Link")
        .filter_map(|link| {
            let info = &link["info"];
            Some((
                info["output-port-id"].as_u64()?,
                info["input-port-id"].as_u64()?,
            ))
        })
        .collect();
    // As portas de `nodes` numa direção, com o canal de cada uma.
    let ports = |nodes: &[u64], direction: &str| -> Vec<(u64, String)> {
        of_type("PipeWire:Interface:Port")
            .filter(|port| {
                let props = props(port);
                number(&props["node.id"]).is_some_and(|node| nodes.contains(&node))
                    && props["port.direction"] == direction
            })
            .filter_map(|port| {
                let channel = props(port)["audio.channel"]
                    .as_str()
                    .unwrap_or("")
                    .to_owned();
                Some((id(port)?, channel))
            })
            .collect()
    };
    let mut missing = Vec::new();
    for (from, to) in [(programs, vec![target]), (vec![target], recorders)] {
        let inputs = ports(&to, "in");
        for (out, channel) in ports(&from, "out") {
            for (input, wanted) in &inputs {
                let fits = *wanted == channel || (channel != "FL" && channel != "FR");
                if fits && !linked.contains(&(out, *input)) {
                    missing.push((out, *input));
                }
            }
        }
    }
    missing
}

#[cfg(target_os = "linux")]
mod imp {
    use std::io::Read as _;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use livekit::webrtc::audio_source::native::NativeAudioSource;

    use super::{CHANNELS, FRAMES, RATE, Source, deliver, missing_links};

    const PREFIX: &str = "peep_tela_";
    /// O tempo de uma ferramenta do PipeWire responder: um servidor travado não segura o som.
    const LIMIT: Duration = Duration::from_secs(3);
    const MISSING: &str = "o som da tela precisa do PipeWire";

    pub struct Capture {
        stop: Arc<AtomicBool>,
    }

    impl Capture {
        pub fn start(
            _: Source,
            audio: NativeAudioSource,
            failed: impl FnOnce(String) + Send + 'static,
        ) -> Self {
            let stop = Arc::new(AtomicBool::new(false));
            let inner = stop.clone();
            std::thread::Builder::new()
                .name("som-da-tela".into())
                .spawn(move || {
                    if let Err(why) = capture(audio, &inner) {
                        failed(why.to_owned());
                    }
                })
                .expect("thread do som da tela");
            Self { stop }
        }
    }

    // Sem esperar a thread: ela pode estar no meio de uma ferramenta do PipeWire (até `LIMIT`),
    // e quem solta é o laço do motor. Ela mata o pw-record e tira a fonte virtual ao sair.
    impl Drop for Capture {
        fn drop(&mut self) {
            self.stop.store(true, Relaxed);
        }
    }

    /// Mata o processo e espera ele sair.
    fn end(child: &mut Child) {
        child.kill().ok();
        child.wait().ok();
    }

    /// Roda `program` e devolve a saída dele, se terminar bem em até `LIMIT`.
    fn run(program: &str, args: &[&str]) -> Option<String> {
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut stdout = child.stdout.take()?;
        // Lida ao lado: uma saída grande (o pw-dump) enche o cano e travaria a espera.
        let output = std::thread::spawn(move || {
            let mut text = String::new();
            stdout.read_to_string(&mut text).ok();
            text
        });
        let deadline = Instant::now() + LIMIT;
        let ok = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.success(),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                _ => {
                    log::warn!("{program} não respondeu em {LIMIT:?}");
                    end(&mut child);
                    break false;
                }
            }
        };
        let text = output.join().unwrap_or_default();
        ok.then_some(text)
    }

    /// Fontes que sobraram de um Peep que caiu sem limpar.
    fn sweep() {
        let Some(modules) = run("pactl", &["list", "short", "modules"]) else {
            return;
        };
        for line in modules.lines() {
            let Some(pid) = line
                .split_once(&format!("sink_name={PREFIX}"))
                .and_then(|(_, rest)| rest.split(|c: char| !c.is_ascii_digit()).next())
            else {
                continue;
            };
            if !std::path::Path::new(&format!("/proc/{pid}")).exists()
                && let Some(module) = line.split_whitespace().next()
            {
                run("pactl", &["unload-module", module]);
            }
        }
    }

    /// A fonte virtual carregada agora, para `release` tirar quando o app sai.
    static LOADED: Mutex<Option<String>> = Mutex::new(None);

    pub fn clean_leftovers() {
        std::thread::Builder::new()
            .name("som-da-tela-limpeza".into())
            .spawn(sweep)
            .ok();
    }

    pub fn release() {
        if let Some(module) = LOADED.lock().unwrap().take() {
            run("pactl", &["unload-module", &module]);
        }
    }

    /// Tira a fonte virtual do PipeWire ao sair, por onde for.
    struct Module(String);

    impl Module {
        fn new(id: String) -> Self {
            *LOADED.lock().unwrap() = Some(id.clone());
            Self(id)
        }
    }

    impl Drop for Module {
        fn drop(&mut self) {
            let mut loaded = LOADED.lock().unwrap();
            // Já tirada por `release`.
            if loaded.as_ref() != Some(&self.0) {
                return;
            }
            *loaded = None;
            drop(loaded);
            run("pactl", &["unload-module", &self.0]);
        }
    }

    struct Recorder(Child);

    impl Drop for Recorder {
        fn drop(&mut self) {
            end(&mut self.0);
        }
    }

    /// Do começo ao fim da captura, até `stop`. Volta com o motivo quando não dá.
    fn capture(audio: NativeAudioSource, stop: &AtomicBool) -> Result<(), &'static str> {
        let sink = format!("{PREFIX}{}", std::process::id());
        let module = run(
            "pactl",
            &[
                "load-module",
                "module-null-sink",
                &format!("sink_name={sink}"),
                "media.class=Audio/Source/Virtual",
                "channel_map=front-left,front-right",
                // O pactl só aceita ASCII aqui.
                "device.description=\"Peep: som da tela\"",
            ],
        )
        .ok_or(MISSING)?;
        let _module = Module::new(module.trim().to_owned());
        let mut record = Command::new("pw-record")
            .args(["--raw", "--target", &sink, "--rate", &RATE.to_string()])
            .args(["--channels", &CHANNELS.to_string(), "--format", "s16", "-"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| MISSING)?;
        let mut pcm = record.stdout.take().ok_or(MISSING)?;
        let recorder = record.id();
        let mut record = Recorder(record);
        let reader = std::thread::Builder::new()
            .name("som-da-tela-leitura".into())
            .spawn(move || {
                let mut bytes = vec![0; FRAMES * CHANNELS as usize * 2];
                // Acaba quando o pw-record sai (é morto ao soltar a captura).
                while pcm.read_exact(&mut bytes).is_ok() {
                    let samples: Vec<i16> = bytes
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|pair| i16::from_le_bytes(*pair))
                        .collect();
                    deliver(&audio, &samples);
                }
            })
            .map_err(|_| MISSING)?;
        let skip = [std::process::id()];
        // Voltas seguidas em que o PipeWire não deixou ler ou ligar: sem ligação o som sai mudo.
        let mut failures = 0;
        while !stop.load(Relaxed) {
            if !matches!(record.0.try_wait(), Ok(None)) {
                return Err("o gravador do PipeWire parou");
            }
            let dump: Option<serde_json::Value> =
                run("pw-dump", &[]).and_then(|text| serde_json::from_str(&text).ok());
            let mut ok = dump.is_some();
            for (out, input) in missing_links(&dump.unwrap_or_default(), &sink, &skip, recorder) {
                ok &= run("pw-link", &[&out.to_string(), &input.to_string()]).is_some();
            }
            failures = if ok { 0 } else { failures + 1 };
            if failures >= 5 {
                return Err("o PipeWire não responde");
            }
            // Dorme em passos curtos para sair logo ao soltar.
            for _ in 0..10 {
                if stop.load(Relaxed) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        drop(record);
        reader.join().ok();
        Ok(())
    }
}

#[cfg(windows)]
mod imp {
    // O WASAPI não deixa nada no sistema.
    pub fn clean_leftovers() {}
    pub fn release() {}

    use std::collections::VecDeque;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    use std::thread::JoinHandle;

    use livekit::webrtc::audio_source::native::NativeAudioSource;
    use wasapi::{AudioClient, Direction, SampleType, StreamMode, WaveFormat, initialize_mta};

    use super::{CHANNELS, FRAMES, RATE, Source, deliver};

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
    }

    pub struct Capture {
        running: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    /// O processo e se é para incluir a árvore dele: o programa da janela, ou tudo menos o Peep.
    fn target(source: Source) -> (u32, bool) {
        let me = std::process::id();
        if let Source::Window(hwnd) = source {
            let mut pid = 0u32;
            // SAFETY: só lê o dono de uma janela; uma janela que já fechou devolve 0.
            unsafe { GetWindowThreadProcessId(hwnd as isize, &mut pid) };
            if pid != 0 && pid != me {
                return (pid, true);
            }
        }
        (me, false)
    }

    impl Capture {
        pub fn start(
            source: Source,
            audio: NativeAudioSource,
            failed: impl FnOnce(String) + Send + 'static,
        ) -> Self {
            let (pid, tree) = target(source);
            let running = Arc::new(AtomicBool::new(true));
            let inner = running.clone();
            let thread = std::thread::Builder::new()
                .name("som-da-tela".into())
                .spawn(move || {
                    if let Err(why) = capture(pid, tree, &audio, &inner) {
                        failed(why);
                    }
                })
                .expect("thread do som da tela");
            Self {
                running,
                thread: Some(thread),
            }
        }
    }

    fn capture(
        pid: u32,
        tree: bool,
        audio: &NativeAudioSource,
        running: &AtomicBool,
    ) -> Result<(), String> {
        let error = |error: wasapi::WasapiError| error.to_string();
        initialize_mta().ok().map_err(|error| error.to_string())?;
        let format = WaveFormat::new(
            32,
            32,
            SampleType::Float,
            RATE as usize,
            CHANNELS as usize,
            None,
        );
        let chunk = format.get_blockalign() as usize * FRAMES;
        let mut client = AudioClient::new_application_loopback_client(pid, tree)
            .map_err(|_| "o som da tela precisa do Windows 10 2004 ou mais novo".to_owned())?;
        let mode = StreamMode::EventsShared {
            autoconvert: true,
            buffer_duration_hns: 0,
        };
        client
            .initialize_client(&format, Direction::Capture, mode, None)
            .map_err(error)?;
        let event = client.set_get_eventhandle().map_err(error)?;
        let reader = client.get_audiocaptureclient().map_err(error)?;
        client.start_stream().map_err(error)?;
        let mut queue = VecDeque::<u8>::new();
        let mut samples = Vec::with_capacity(FRAMES * CHANNELS as usize);
        while running.load(Relaxed) {
            // Com o programa calado, o WASAPI não avisa nada: o tempo limite deixa conferir a saída.
            if event.wait_for_event(100).is_err() {
                continue;
            }
            while reader.get_next_packet_size().map_err(error)?.unwrap_or(0) > 0 {
                reader
                    .read_from_device_to_deque(&mut queue)
                    .map_err(error)?;
            }
            while queue.len() >= chunk {
                let bytes: Vec<u8> = queue.drain(..chunk).collect();
                samples.clear();
                samples.extend(bytes.as_chunks::<4>().0.iter().map(|bytes| {
                    (f32::from_le_bytes(*bytes).clamp(-1., 1.) * i16::MAX as f32) as i16
                }));
                deliver(audio, &samples);
            }
        }
        client.stop_stream().map_err(error)
    }

    impl Drop for Capture {
        fn drop(&mut self) {
            self.running.store(false, Relaxed);
            if let Some(thread) = self.thread.take() {
                thread.join().ok();
            }
        }
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod imp {
    use livekit::webrtc::audio_source::native::NativeAudioSource;

    use super::Source;

    pub fn clean_leftovers() {}
    pub fn release() {}

    pub struct Capture;

    impl Capture {
        pub fn start(
            _: Source,
            _: NativeAudioSource,
            failed: impl FnOnce(String) + Send + 'static,
        ) -> Self {
            failed("o som da tela não funciona neste sistema".to_owned());
            Self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn port(id: u64, node: u64, direction: &str, channel: &str) -> serde_json::Value {
        json!({ "id": id, "type": "PipeWire:Interface:Port", "info": { "props": {
            "node.id": node, "port.direction": direction, "audio.channel": channel } } })
    }

    #[test]
    fn links_every_program_except_peep_to_the_screen_source_and_it_to_the_recorder() {
        let dump = json!([
            { "id": 10, "type": "PipeWire:Interface:Node", "info": { "props": {
                "node.name": "peep_tela_7", "media.class": "Audio/Source/Virtual" } } },
            // O jogo, em estéreo, e o próprio Peep (pid 7), que não pode entrar.
            { "id": 20, "type": "PipeWire:Interface:Node", "info": { "props": {
                "media.class": "Stream/Output/Audio", "application.process.id": "500" } } },
            { "id": 30, "type": "PipeWire:Interface:Node", "info": { "props": {
                "media.class": "Stream/Output/Audio", "application.process.id": 7 } } },
            // O som do Peep pelo ALSA do PipeWire: o nó sem pid, o cliente com.
            { "id": 35, "type": "PipeWire:Interface:Node", "info": { "props": {
                "media.class": "Stream/Output/Audio", "node.name": "alsa_playback.peep",
                "client.id": 70 } } },
            { "id": 70, "type": "PipeWire:Interface:Client", "info": { "props": {
                "application.process.id": 7 } } },
            // Um vídeo em mono.
            { "id": 40, "type": "PipeWire:Interface:Node", "info": { "props": {
                "media.class": "Stream/Output/Audio", "application.process.id": 600 } } },
            // O pw-record do Peep (pid 8) e o microfone do Peep, que não recebe nada.
            { "id": 50, "type": "PipeWire:Interface:Node", "info": { "props": {
                "media.class": "Stream/Input/Audio", "application.process.id": 8 } } },
            { "id": 60, "type": "PipeWire:Interface:Node", "info": { "props": {
                "media.class": "Stream/Input/Audio", "application.process.id": 7 } } },
            port(11, 10, "in", "FL"), port(12, 10, "in", "FR"),
            port(13, 10, "out", "FL"), port(14, 10, "out", "FR"),
            port(21, 20, "out", "FL"), port(22, 20, "out", "FR"),
            port(31, 30, "out", "FL"), port(32, 30, "out", "FR"),
            port(36, 35, "out", "FL"), port(37, 35, "out", "FR"),
            port(41, 40, "out", "MONO"),
            port(51, 50, "in", "FL"), port(52, 50, "in", "FR"),
            port(61, 60, "in", "MONO"),
            // FL do jogo e FR da fonte para o gravador já estão ligados.
            { "id": 90, "type": "PipeWire:Interface:Link", "info": {
                "output-port-id": 21, "input-port-id": 11 } },
            { "id": 91, "type": "PipeWire:Interface:Link", "info": {
                "output-port-id": 14, "input-port-id": 52 } },
        ]);
        assert_eq!(
            missing_links(&dump, "peep_tela_7", &[7], 8),
            [(22, 12), (41, 11), (41, 12), (13, 51)]
        );
        assert!(missing_links(&dump, "outra", &[7], 8).is_empty());
    }
}
