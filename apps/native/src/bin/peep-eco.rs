//! Conferência manual do motor da sala (PEEP-23) contra um servidor de verdade, sem fazer som.
//!
//! `peep-eco`: duas sessões na mesma sala. A Ana publica um tom de 440 Hz e a Bia confere o que
//! chega: a mistura que tocaria no alto-falante vai para a medição no lugar da saída de som.
//!
//! `peep-eco real`: uma sessão sozinha com o microfone e a saída de som de verdade. Sozinha na
//! sala ela não toca nada. Confere que os dispositivos abrem e fecham, e mede processador e
//! memória com a sessão parada.
//!
//! O servidor vem de `PEEP_API` e `PEEP_SECRET`; sem eles, o servidor de teste local.

// Só o `RUNTIME` e o `HTTP` interessam aqui.
#[allow(dead_code)]
#[path = "../api.rs"]
mod api;
// Sem `allow`: este teste usa o motor inteiro, então código morto nele aparece aqui.
#[path = "../room.rs"]
mod room;

use std::collections::HashMap;
use std::fmt::Display;
use std::time::Duration;

use anyhow::{Context as _, Result};
use room::{Join, Link, Lost, Member, MicSource, Options, Render, Session, Snapshot};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot, watch};

/// Quanto cada passo pode demorar. O servidor leva até uns 2 s para avisar quem está falando.
const LIMIT: Duration = Duration::from_secs(10);
const RATE: f32 = 48_000.0;

struct Checks {
    failed: u32,
}

impl Checks {
    fn check(&mut self, name: &str, ok: bool, detail: impl Display) {
        println!("{} {name}: {detail}", if ok { "ok    " } else { "FALHOU" });
        self.failed += !ok as u32;
    }
}

async fn post(path: &str, body: Value) -> Result<Value> {
    let env = |key, default: &str| std::env::var(key).unwrap_or_else(|_| default.to_owned());
    let base = env("PEEP_API", "http://127.0.0.1:8097");
    let response = api::HTTP
        .post(format!("{}{path}", base.trim_end_matches('/')))
        .bearer_auth(env("PEEP_SECRET", "teste-local"))
        .json(&body)
        .send()
        .await
        .with_context(|| format!("sem resposta da room-api em {base}"))?
        .error_for_status()?;
    Ok(response.json().await?)
}

async fn create_room() -> Result<String> {
    let room = post("/rooms", json!({ "name": "peep-eco" })).await?;
    Ok(room["code"].as_str().context("sala sem código")?.to_owned())
}

async fn join(code: &str, name: &str) -> Result<Join> {
    let join = post(&format!("/rooms/{code}/join"), json!({ "name": name })).await?;
    let text = |key: &str| {
        let value = join[key].as_str().context("entrada incompleta")?;
        Ok::<_, anyhow::Error>(value.to_owned())
    };
    Ok(Join {
        url: text("url")?,
        token: text("token")?,
    })
}

/// O que o teste tem de uma sessão que toca pelo `tap`.
struct Ear {
    /// A mistura, em quadros de 10 ms.
    heard: mpsc::UnboundedReceiver<Vec<i16>>,
    /// O aviso de "a saída parou", para o teste disparar.
    lost: mpsc::UnboundedReceiver<Lost>,
}

/// O que o motor chama para abrir a saída de som.
type Play = Box<dyn FnOnce(Render, Lost) -> Result<Box<dyn Send>, String> + Send>;

/// No lugar da saída de som: puxa a mistura no ritmo de um alto-falante e entrega ao `Ear`.
fn tap() -> (Play, Ear) {
    let (hearing, heard) = mpsc::unbounded_channel();
    let (losing, lost) = mpsc::unbounded_channel();
    let play = move |mut render: Render, lost: Lost| {
        losing.send(lost).ok();
        // O motor solta o `stop` quando a saída fecha, e a tarefa para junto.
        let (stop, mut stopped) = oneshot::channel::<()>();
        api::RUNTIME.spawn(async move {
            let mut beat = tokio::time::interval(Duration::from_millis(10));
            loop {
                tokio::select! {
                    _ = &mut stopped => break,
                    _ = beat.tick() => {
                        let mut frame = vec![0; 480];
                        render(&mut frame, Duration::ZERO);
                        hearing.send(frame).ok();
                    }
                }
            }
        });
        Ok(Box::new(stop) as Box<dyn Send>)
    };
    (Box::new(play), Ear { heard, lost })
}

/// Espera o estado passar em `test`.
async fn until(
    snapshot: &mut watch::Receiver<Snapshot>,
    test: impl FnMut(&Snapshot) -> bool,
) -> bool {
    let found = tokio::time::timeout(LIMIT, snapshot.wait_for(test)).await;
    found.is_ok_and(|found| found.is_ok())
}

fn named<'a>(snapshot: &'a Snapshot, name: &str) -> Option<&'a Member> {
    snapshot.members.iter().find(|member| member.name == name)
}

/// Os próximos `seconds` do que a saída tocaria, sem o que já ficou para trás.
async fn listen(heard: &mut mpsc::UnboundedReceiver<Vec<i16>>, seconds: f32) -> Vec<i16> {
    while heard.try_recv().is_ok() {}
    let mut samples = Vec::new();
    while samples.len() < (seconds * RATE) as usize {
        match heard.recv().await {
            Some(frame) => samples.extend(frame),
            None => break,
        }
    }
    samples
}

fn dbfs(samples: &[i16]) -> f32 {
    let power: f64 = samples.iter().map(|&s| (s as f64).powi(2)).sum();
    (10.0 * (power / samples.len().max(1) as f64 / 32768f64.powi(2)).log10()).max(-120.0) as f32
}

/// A frequência mais forte entre 100 e 2000 Hz, de 2 em 2 Hz (Goertzel).
fn peak(samples: &[i16]) -> f32 {
    let power = |hz: f32| {
        let coefficient = 2.0 * (std::f64::consts::TAU * hz as f64 / RATE as f64).cos();
        let (mut last, mut before) = (0.0, 0.0);
        for &sample in samples {
            (last, before) = (sample as f64 + coefficient * last - before, last);
        }
        last * last + before * before - coefficient * last * before
    };
    let strongest = (50..=1000)
        .map(|step| step as f32 * 2.0)
        .map(|hz| (power(hz), hz))
        .max_by(|a, b| a.0.total_cmp(&b.0));
    strongest.map_or(0.0, |(_, hz)| hz)
}

/// As threads do processo, por id. `None` onde não há `/proc`.
fn threads() -> Option<HashMap<String, String>> {
    let tasks = std::fs::read_dir("/proc/self/task").ok()?;
    let named = tasks.flatten().map(|task| {
        let name = std::fs::read_to_string(task.path().join("comm")).unwrap_or_default();
        (
            task.file_name().to_string_lossy().into_owned(),
            name.trim().to_owned(),
        )
    });
    Some(named.collect())
}

/// Confere que a sessão solta fecha com `Closed(None)` e não deixa thread para trás.
async fn closes(checks: &mut Checks, session: Session, before: Option<HashMap<String, String>>) {
    let mut snapshot = session.snapshot();
    drop(session);
    let closed = until(&mut snapshot, |snapshot| {
        snapshot.link == Link::Closed(None)
    })
    .await;
    checks.check("soltar a sessão fecha a sala", closed, "Closed(None)");
    let Some(before) = before else {
        println!("        threads: sem /proc neste sistema, não conferido");
        return;
    };
    let mut left = Vec::new();
    for _ in 0..50 {
        left = threads()
            .unwrap_or_default()
            .into_iter()
            // Duas não são da sessão, são do processo: as do tokio, que ele cria e aposenta
            // sozinho, e a que o driver da NVIDIA deixa quando o WebRTC sonda o decodificador
            // de vídeo (uma só, por mais salas que se abram).
            .filter(|(id, _)| !before.contains_key(id))
            .filter(|(_, name)| !name.starts_with("tokio-") && !name.starts_with("cuda"))
            .map(|(_, name)| name)
            .collect();
        if left.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    left.sort();
    let detail = match left.is_empty() {
        true => "nenhuma".to_owned(),
        false => left.join(", "),
    };
    checks.check("threads que sobraram da sessão", left.is_empty(), detail);
}

async fn echo(checks: &mut Checks) -> Result<()> {
    let code = create_room().await?;
    let before = threads();
    let options = |muted, hz| Options {
        muted,
        deafened: false,
        mic: MicSource::Tone(hz),
        volumes: HashMap::new(),
    };
    let ana = Session::start(join(&code, "Ana").await?, options(false, 440.0), tap().0);
    let mut ana_state = ana.snapshot();
    let connected = until(&mut ana_state, |s| s.link == Link::Connected).await;
    checks.check("Ana entra na sala", connected, &code);

    let (play, mut ear) = tap();
    let bia = Session::start(join(&code, "Bia").await?, options(true, 880.0), play);
    let mut state = bia.snapshot();
    let seen = until(&mut state, |s| {
        let ana = named(s, "Ana");
        s.link == Link::Connected && ana.is_some_and(|ana| ana.mic && !ana.camera && !ana.screen)
    })
    .await;
    let names = |state: &watch::Receiver<Snapshot>| -> Vec<String> {
        let members = &state.borrow().members;
        members.iter().map(|member| member.name.clone()).collect()
    };
    checks.check(
        "Bia vê a Ana com o microfone aberto",
        seen && names(&state) == ["Bia", "Ana"] && state.borrow().members[0].me,
        format!("lista {:?}", names(&state)),
    );
    let Some(ana_id) = named(&state.borrow(), "Ana").map(|ana| ana.identity.clone()) else {
        return Ok(());
    };
    let quiet = named(&state.borrow(), "Bia").is_some_and(|bia| !bia.mic && !bia.speaking);
    checks.check(
        "Bia entra muda",
        quiet && state.borrow().muted,
        "mic: false",
    );

    let inbox = bia.data();
    checks.check(
        "data() entrega o receptor uma vez só",
        inbox.is_some() && bia.data().is_none(),
        "Some, depois None",
    );
    let message = json!({ "name": "Ana", "identity": ana_id, "text": "eco de teste" });
    post(&format!("/rooms/{code}/messages"), message).await?;
    let received = match inbox {
        Some(mut inbox) => tokio::time::timeout(LIMIT, inbox.recv())
            .await
            .ok()
            .flatten(),
        None => None,
    };
    let text = received
        .as_ref()
        .map(|data| String::from_utf8_lossy(&data.payload));
    checks.check(
        "a mensagem do chat chega pela sala",
        received
            .as_ref()
            .is_some_and(|data| data.topic.as_deref() == Some("chat"))
            && text
                .as_ref()
                .is_some_and(|text| text.contains("eco de teste")),
        match &received {
            Some(data) => format!(
                "de {:?}, tópico {:?}, {} bytes",
                data.from,
                data.topic,
                data.payload.len()
            ),
            None => "nada chegou".to_owned(),
        },
    );

    let bia_id = state.borrow().members[0].identity.clone();
    // Só quem a Ana já conhece chega com remetente.
    let known = until(&mut ana_state, |s| named(s, "Bia").is_some()).await;
    let mut ana_inbox = ana.data();
    bia.publish(b"digitando".to_vec(), Some("typing".to_owned()));
    // A mensagem do chat de antes também chegou à Ana e está na fila.
    let typing = async {
        let inbox = ana_inbox.as_mut()?;
        while let Some(data) = inbox.recv().await {
            if data.topic.as_deref() == Some("typing") {
                return Some(data);
            }
        }
        None
    };
    let received = tokio::time::timeout(LIMIT, typing).await.ok().flatten();
    checks.check(
        "a Ana recebe o que a Bia publica",
        known
            && received.as_ref().is_some_and(|data| {
                data.from.as_deref() == Some(bia_id.as_str())
                    && data.topic.as_deref() == Some("typing")
                    && data.payload == b"digitando"
            }),
        match &received {
            Some(data) => format!("de {:?}, tópico {:?}", data.from, data.topic),
            None => "nada chegou".to_owned(),
        },
    );

    let speaking = until(&mut state, |s| {
        named(s, "Ana").is_some_and(|ana| ana.speaking && ana.level > 0.0)
    })
    .await;
    let level = named(&state.borrow(), "Ana").map_or(0.0, |ana| ana.level);
    checks.check(
        "Bia vê a Ana falando",
        speaking,
        format!("nível {level:.2}"),
    );
    let talking = until(&mut ana_state, |s| {
        s.members.first().is_some_and(|me| me.speaking)
    })
    .await;
    let level = ana_state
        .borrow()
        .members
        .first()
        .map_or(0.0, |me| me.level);
    checks.check("Ana se vê falando", talking, format!("nível {level:.2}"));

    let tone = listen(&mut ear.heard, 1.0).await;
    let (hz, normal) = (peak(&tone), dbfs(&tone));
    checks.check(
        "o som que chega à Bia é o tom de 440 Hz",
        (hz - 440.0).abs() <= 4.0 && (-30.0..-17.0).contains(&normal),
        format!("pico em {hz:.0} Hz, {normal:.1} dBFS"),
    );

    bia.set_volume(&ana_id, 0.0);
    let zeroed = until(&mut state, |s| {
        named(s, "Ana").is_some_and(|ana| ana.volume == 0.0)
    })
    .await;
    let level = dbfs(&listen(&mut ear.heard, 0.5).await);
    checks.check(
        "volume 0 cala a Ana para a Bia",
        zeroed && level < -60.0,
        format!("{level:.1} dBFS"),
    );
    bia.set_volume(&ana_id, 2.0);
    let doubled = until(&mut state, |s| {
        named(s, "Ana").is_some_and(|ana| ana.volume == 2.0)
    })
    .await;
    let level = dbfs(&listen(&mut ear.heard, 0.5).await);
    checks.check(
        "volume 2 dobra a Ana para a Bia",
        doubled && (4.5..7.5).contains(&(level - normal)),
        format!("{level:.1} dBFS, {:+.1} dB", level - normal),
    );
    bia.set_volume(&ana_id, 1.0);

    ana.set_deafened(true);
    let closed = until(&mut state, |s| named(s, "Ana").is_some_and(|ana| !ana.mic)).await;
    let kept = until(&mut ana_state, |s| s.deafened && !s.muted).await;
    checks.check(
        "Ana desliga o som e o microfone fecha junto",
        closed && kept,
        "mic: false, muted segue false",
    );
    ana.set_deafened(false);
    let reopened = until(&mut state, |s| named(s, "Ana").is_some_and(|ana| ana.mic)).await;
    checks.check(
        "Ana religa o som e o microfone volta",
        reopened,
        "mic: true",
    );

    ana.set_muted(true);
    let muted = until(&mut state, |s| named(s, "Ana").is_some_and(|ana| !ana.mic)).await;
    // O que já estava a caminho ainda toca por um instante.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let level = dbfs(&listen(&mut ear.heard, 0.5).await);
    checks.check(
        "Ana fica muda: a Bia vê e não ouve mais",
        muted && level < -60.0,
        format!("mic: false, {level:.1} dBFS"),
    );
    let silent = until(&mut state, |s| {
        named(s, "Ana").is_some_and(|ana| !ana.speaking)
    })
    .await;
    checks.check("Bia deixa de ver a Ana falando", silent, "speaking: false");

    drop(ana);
    let left = until(&mut state, |s| s.members.len() == 1).await;
    let closed = until(&mut ana_state, |s| s.link == Link::Closed(None)).await;
    checks.check(
        "Ana sai e some da lista da Bia",
        left && closed,
        format!("lista {:?}", names(&state)),
    );

    if let Some(mut lost) = ear.lost.recv().await {
        lost();
    }
    let reported = until(&mut state, |s| s.output_error.is_some()).await;
    // O motor fecha a saída que parou: a mistura deixa de ser puxada.
    let stopped = tokio::time::timeout(LIMIT, async { while ear.heard.recv().await.is_some() {} });
    let stopped = stopped.await.is_ok();
    checks.check(
        "a saída de som da Bia para: a sessão avisa e segue na sala",
        reported && stopped && state.borrow().link == Link::Connected,
        format!(
            "{:?}",
            state
                .borrow()
                .output_error
                .as_deref()
                .unwrap_or("sem aviso")
        ),
    );

    let refused = Join {
        token: "recusado".to_owned(),
        ..join(&code, "Caio").await?
    };
    let caio = Session::start(refused, options(false, 440.0), tap().0);
    let mut refused = caio.snapshot();
    let closed = until(&mut refused, |s| matches!(s.link, Link::Closed(Some(_)))).await;
    checks.check(
        "entrada com token recusado fecha com o motivo",
        closed,
        format!("{:?}", refused.borrow().link),
    );

    let mut dora =
        Session::start(join(&code, "Dora").await?, options(false, 440.0), tap().0).snapshot();
    let closed = until(&mut dora, |s| s.link == Link::Closed(None)).await;
    checks.check(
        "sair no meio da entrada fecha sem motivo",
        closed,
        "Closed(None)",
    );

    closes(checks, bia, before).await;
    Ok(())
}

/// O processo ao longo de `seconds` com a sessão parada: processador (em % de um núcleo),
/// memória, e o que o medidor do microfone mostrou nesse tempo.
async fn idle(state: &watch::Receiver<Snapshot>, seconds: u32) -> String {
    let pid = sysinfo::get_current_pid().expect("pid do próprio processo");
    let kind = sysinfo::ProcessRefreshKind::new().with_cpu().with_memory();
    let mut system = sysinfo::System::new();
    // Todos os processos: no Linux o sysinfo só calcula o uso de CPU nessa varredura.
    system.refresh_processes_specifics(sysinfo::ProcessesToUpdate::All, kind);
    let (mut peak, mut speaking) = (0f32, 0);
    let ticks = seconds * 20;
    for _ in 0..ticks {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if let Some(me) = state.borrow().members.first() {
            peak = peak.max(me.level);
            speaking += me.speaking as u32;
        }
    }
    system.refresh_processes_specifics(sysinfo::ProcessesToUpdate::All, kind);
    let process = system.process(pid).expect("o próprio processo");
    format!(
        "{:.1}% de um núcleo, {:.0} MiB, nível máximo do microfone {peak:.2}, falando em {}% do tempo",
        process.cpu_usage(),
        process.memory() as f64 / 1_048_576.0,
        speaking * 100 / ticks,
    )
}

async fn alone(checks: &mut Checks) -> Result<()> {
    let code = create_room().await?;
    let before = threads();
    let options = Options {
        muted: false,
        deafened: false,
        mic: MicSource::Default,
        volumes: HashMap::new(),
    };
    let session = Session::join(join(&code, "Sozinho").await?, options);
    let mut state = session.snapshot();
    let published = until(&mut state, |s| {
        s.mic_error.is_some() || s.members.first().is_some_and(|me| me.mic)
    })
    .await;
    let errors = |s: &Snapshot| format!("{:?}", s.mic_error.as_deref().unwrap_or("sem erro"));
    checks.check(
        "o microfone abre e é publicado",
        published && state.borrow().mic_error.is_none(),
        errors(&state.borrow()),
    );
    checks.check(
        "a saída de som abre",
        state.borrow().output_error.is_none(),
        format!(
            "{:?}",
            state.borrow().output_error.as_deref().unwrap_or("sem erro")
        ),
    );

    println!(
        "        parada com o microfone aberto, 10 s: {}",
        idle(&state, 10).await
    );
    session.set_muted(true);
    let muted = until(&mut state, |s| s.members.first().is_some_and(|me| !me.mic)).await;
    checks.check("o microfone fecha no mudo", muted, "mic: false");
    println!("        parada e muda, 10 s: {}", idle(&state, 10).await);

    closes(checks, session, before).await;
    Ok(())
}

/// `peep-eco gente CÓDIGO Nome...`: põe estas pessoas na sala com um tom no lugar do microfone,
/// falando e calando em turnos, para conferir a janela. Sai com Ctrl+C.
async fn people(code: &str, names: &[String]) -> Result<()> {
    let mut sessions = Vec::new();
    for (turn, name) in names.iter().enumerate() {
        let options = Options {
            muted: false,
            deafened: false,
            mic: MicSource::Tone(330.0 + 110.0 * turn as f32),
            volumes: HashMap::new(),
        };
        sessions.push(Session::start(join(code, name).await?, options, tap().0));
    }
    println!("gente na sala {code}: {}", names.join(", "));
    let mut round = 0usize;
    loop {
        for (turn, session) in sessions.iter().enumerate() {
            session.set_muted(!(round + turn).is_multiple_of(3));
        }
        round += 1;
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("gente") && args.len() > 2 {
        if let Err(error) = api::RUNTIME.block_on(people(&args[1], &args[2..])) {
            eprintln!("erro: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    let real = args.first().map(String::as_str) == Some("real");
    let mut checks = Checks { failed: 0 };
    let ran = api::RUNTIME.block_on(async {
        match real {
            true => alone(&mut checks).await,
            false => echo(&mut checks).await,
        }
    });
    if let Err(error) = ran {
        checks.check("o teste roda até o fim", false, format!("{error:#}"));
    }
    std::process::exit(checks.failed.min(1) as i32);
}
