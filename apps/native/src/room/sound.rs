//! O som que vai junto com a tela: tudo o que toca no computador menos o próprio Peep, para a sala
//! não ouvir a si mesma de volta.
//!
//! - Linux: uma fonte virtual no PipeWire recebe a saída de cada programa menos a do Peep, ligada
//!   e religada a cada segundo (como o `apps/quickshell/peep-audio.sh`), e o `pw-record` lê dela.
//!   As ferramentas do PipeWire já vêm com ele; ligar a biblioteca direto pediria os cabeçalhos
//!   dela no build.
//! - Windows: WASAPI por processo (Windows 10 2004 ou mais novo): a árvore do programa da janela
//!   escolhida, ou tudo menos o Peep quando é a tela inteira.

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
    pub fn start(source: Source, audio: NativeAudioSource) -> Result<Self, String> {
        imp::Capture::start(source, audio).map(|capture| Self { _capture: capture })
    }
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
/// os processos `skip`) para a entrada de `sink` no mesmo canal; mono e surround vão para os dois.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn missing_links(dump: &serde_json::Value, sink: &str, skip: &[u32]) -> Vec<(u64, u64)> {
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
    let streams: Vec<u64> = of_type("PipeWire:Interface:Node")
        .filter(|node| {
            let props = props(node);
            props["media.class"] == "Stream/Output/Audio"
                && number(&props["application.process.id"])
                    .is_none_or(|pid| !skip.contains(&(pid as u32)))
        })
        .filter_map(id)
        .collect();
    let linked: Vec<(u64, u64)> = of_type("PipeWire:Interface:Link")
        .filter_map(|link| {
            let info = &link["info"];
            Some((
                info["output-port-id"].as_u64()?,
                info["input-port-id"].as_u64()?,
            ))
        })
        .collect();
    let ports: Vec<&serde_json::Value> = of_type("PipeWire:Interface:Port").collect();
    let inputs: Vec<(u64, String)> = ports
        .iter()
        .filter(|port| {
            let props = props(port);
            number(&props["node.id"]) == Some(target) && props["port.direction"] == "in"
        })
        .filter_map(|port| Some((id(port)?, props(port)["audio.channel"].as_str()?.to_owned())))
        .collect();
    let mut missing = Vec::new();
    for port in &ports {
        let props = props(port);
        let from_stream = number(&props["node.id"]).is_some_and(|node| streams.contains(&node));
        let (Some(out), true) = (id(port), from_stream && props["port.direction"] == "out") else {
            continue;
        };
        let channel = props["audio.channel"].as_str().unwrap_or("");
        for (input, wanted) in &inputs {
            let fits = wanted == channel || (channel != "FL" && channel != "FR");
            if fits && !linked.contains(&(out, *input)) {
                missing.push((out, *input));
            }
        }
    }
    missing
}

#[cfg(target_os = "linux")]
mod imp {
    use std::io::Read as _;
    use std::process::{Child, Command, Stdio};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    use std::thread::JoinHandle;
    use std::time::Duration;

    use livekit::webrtc::audio_source::native::NativeAudioSource;

    use super::{CHANNELS, FRAMES, RATE, Source, deliver, missing_links};

    const PREFIX: &str = "peep_tela_";

    pub struct Capture {
        module: String,
        record: Child,
        stop: Arc<AtomicBool>,
        threads: Vec<JoinHandle<()>>,
    }

    fn run(program: &str, args: &[&str]) -> Option<String> {
        let output = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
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

    impl Capture {
        pub fn start(_: Source, audio: NativeAudioSource) -> Result<Self, String> {
            const MISSING: &str = "O som da tela precisa do PipeWire.";
            sweep();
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
            .ok_or(MISSING)?
            .trim()
            .to_owned();
            let unload = || {
                run("pactl", &["unload-module", &module]);
            };
            let record = Command::new("pw-record")
                .args(["--target", &sink, "--rate", &RATE.to_string()])
                .args(["--channels", &CHANNELS.to_string(), "--format", "s16", "-"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn();
            let mut record = match record {
                Ok(record) => record,
                Err(_) => {
                    unload();
                    return Err(MISSING.to_owned());
                }
            };
            let stop = Arc::new(AtomicBool::new(false));
            let mut threads = Vec::new();
            let mut pcm = record.stdout.take().expect("saída do pw-record");
            threads.push(
                std::thread::Builder::new()
                    .name("som-da-tela".into())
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
                    .expect("thread do som da tela"),
            );
            let running = stop.clone();
            let skip = vec![std::process::id()];
            threads.push(
                std::thread::Builder::new()
                    .name("som-da-tela-ligacoes".into())
                    .spawn(move || {
                        while !running.load(Relaxed) {
                            let dump = run("pw-dump", &[])
                                .and_then(|text| serde_json::from_str(&text).ok())
                                .unwrap_or_default();
                            for (out, input) in missing_links(&dump, &sink, &skip) {
                                run("pw-link", &[&out.to_string(), &input.to_string()]);
                            }
                            // Dorme em passos curtos para sair logo ao soltar.
                            for _ in 0..10 {
                                if running.load(Relaxed) {
                                    break;
                                }
                                std::thread::sleep(Duration::from_millis(100));
                            }
                        }
                    })
                    .expect("thread das ligações do som da tela"),
            );
            Ok(Self {
                module,
                record,
                stop,
                threads,
            })
        }
    }

    impl Drop for Capture {
        fn drop(&mut self) {
            self.stop.store(true, Relaxed);
            self.record.kill().ok();
            self.record.wait().ok();
            for thread in self.threads.drain(..) {
                thread.join().ok();
            }
            run("pactl", &["unload-module", &self.module]);
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::collections::VecDeque;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    use std::sync::mpsc;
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
        pub fn start(source: Source, audio: NativeAudioSource) -> Result<Self, String> {
            let (pid, tree) = target(source);
            let running = Arc::new(AtomicBool::new(true));
            let (ready, started) = mpsc::channel();
            let inner = running.clone();
            let thread = std::thread::Builder::new()
                .name("som-da-tela".into())
                .spawn(move || {
                    if let Err(why) = capture(pid, tree, &audio, &inner, &ready) {
                        ready.send(Err(why)).ok();
                    }
                })
                .map_err(|error| error.to_string())?;
            started
                .recv()
                .map_err(|_| "A captura do som da tela parou.".to_owned())??;
            Ok(Self {
                running,
                thread: Some(thread),
            })
        }
    }

    fn capture(
        pid: u32,
        tree: bool,
        audio: &NativeAudioSource,
        running: &AtomicBool,
        ready: &mpsc::Sender<Result<(), String>>,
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
            .map_err(|_| "O som da tela precisa do Windows 10 2004 ou mais novo.".to_owned())?;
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
        ready.send(Ok(())).ok();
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

    pub struct Capture;

    impl Capture {
        pub fn start(_: Source, _: NativeAudioSource) -> Result<Self, String> {
            Err("O som da tela não funciona neste sistema.".to_owned())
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
    fn links_every_program_except_peep_to_the_screen_source() {
        let dump = json!([
            { "id": 10, "type": "PipeWire:Interface:Node", "info": { "props": {
                "node.name": "peep_tela_7", "media.class": "Audio/Source/Virtual" } } },
            // O jogo, em estéreo, e o próprio Peep (pid 7), que não pode entrar.
            { "id": 20, "type": "PipeWire:Interface:Node", "info": { "props": {
                "media.class": "Stream/Output/Audio", "application.process.id": "500" } } },
            { "id": 30, "type": "PipeWire:Interface:Node", "info": { "props": {
                "media.class": "Stream/Output/Audio", "application.process.id": 7 } } },
            // Um vídeo em mono.
            { "id": 40, "type": "PipeWire:Interface:Node", "info": { "props": {
                "media.class": "Stream/Output/Audio", "application.process.id": 600 } } },
            port(11, 10, "in", "FL"), port(12, 10, "in", "FR"),
            port(21, 20, "out", "FL"), port(22, 20, "out", "FR"),
            port(31, 30, "out", "FL"), port(32, 30, "out", "FR"),
            port(41, 40, "out", "MONO"),
            // FL do jogo já está ligado.
            { "id": 90, "type": "PipeWire:Interface:Link", "info": {
                "output-port-id": 21, "input-port-id": 11 } },
        ]);
        assert_eq!(
            missing_links(&dump, "peep_tela_7", &[7]),
            [(22, 12), (41, 11), (41, 12)]
        );
        assert!(missing_links(&dump, "outra", &[7]).is_empty());
    }
}
