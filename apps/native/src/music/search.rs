//! O yt-dlp rodando: busca, dados de um link, download e atualização. Tudo no tokio, com o
//! processo morto se quem espera desistir.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;

use serde::Deserialize;

use super::tools::{self, Tools};
use super::{Failure, Track, valid_id};

fn command(ytdlp: &Path) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(ytdlp);
    // A configuração do yt-dlp de quem usa o PC não muda o que o app pede.
    command
        .arg("--no-config")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // Num grupo próprio: ao sair, o app mata o yt-dlp e o Deno que ele abriu de uma vez.
    #[cfg(unix)]
    command.process_group(0);
    // Sem isto o Windows abre um terminal a cada busca.
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Os yt-dlp rodando agora, pelo pid.
static RUNNING: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// Tira o pid de [`RUNNING`] quando o yt-dlp termina; se quem espera desistiu antes, mata o
/// yt-dlp e o Deno dele.
struct Running {
    pid: Option<u32>,
    done: bool,
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(pid) = self.pid {
            RUNNING.lock().unwrap().retain(|running| *running != pid);
            if !self.done {
                kill(pid);
            }
        }
    }
}

/// Mata os yt-dlp rodando e o Deno de cada um. Ao sair do app: o runtime tokio nunca é solto, e o
/// `kill_on_drop` só vale quando a tarefa cai.
pub fn stop_all() {
    for pid in RUNNING.lock().unwrap().drain(..) {
        kill(pid);
    }
}

/// Mata o yt-dlp `pid` e o que ele abriu.
fn kill(pid: u32) {
    #[cfg(unix)]
    // SAFETY: só manda um sinal ao grupo que o yt-dlp abriu (`process_group(0)`).
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        std::process::Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .ok();
    }
}

/// Roda e devolve a saída; a falha já vem classificada pelo que o yt-dlp escreveu.
async fn run(mut command: tokio::process::Command) -> Result<Vec<u8>, Failure> {
    let opened = |error: std::io::Error| {
        // Antivírus apagou ou bloqueou o executável, por exemplo.
        log::warn!("peep music: yt-dlp não abriu: {error}");
        Failure::Broken
    };
    let child = command.spawn().map_err(opened)?;
    let pid = child.id();
    RUNNING.lock().unwrap().extend(pid);
    let mut running = Running { pid, done: false };
    let output = child.wait_with_output().await.map_err(opened)?;
    running.done = true;
    if output.status.success() {
        return Ok(output.stdout);
    }
    let error = String::from_utf8_lossy(&output.stderr);
    log::warn!("peep music: yt-dlp: {}", error.trim());
    Err(classify(&error))
}

fn url(id: &str) -> String {
    format!("https://www.youtube.com/watch?v={id}")
}

fn runtime(tools: &Tools) -> String {
    format!("deno:{}", tools.deno.display())
}

/// `yt-dlp -U`: o executável avulso se troca pela versão nova, conferida por ele mesmo.
pub async fn update(ytdlp: &Path) {
    let mut update = command(ytdlp);
    update.arg("-U");
    if let Err(failure) = run(update).await {
        log::warn!("peep music: yt-dlp não atualizou: {failure:?}");
    }
}

/// Os 5 primeiros resultados da busca, sem ao vivo. Não precisa do Deno.
pub async fn search(ytdlp: PathBuf, query: String) -> Result<Vec<Track>, Failure> {
    let mut search = command(&ytdlp);
    search
        .args(["--flat-playlist", "-J", "--"])
        .arg(format!("ytsearch5:{query}"));
    tracks(&run(search).await?)
}

/// Os dados do vídeo de um link colado.
pub async fn info(tools: Tools, id: String) -> Result<Track, Failure> {
    let mut info = command(&tools.ytdlp);
    info.args([
        "-J",
        "--no-playlist",
        "--skip-download",
        "--ignore-no-formats-error",
        "--js-runtimes",
    ])
    .arg(runtime(&tools))
    .arg("--")
    .arg(url(&id));
    let entry: Entry = serde_json::from_slice(&run(info).await?).map_err(|_| Failure::Broken)?;
    if entry.live() {
        return Err(Failure::Restricted("Transmissão ao vivo não entra"));
    }
    entry.track().ok_or(Failure::Broken)
}

/// Baixa o áudio (WebM Opus, como o serviço aceita). Um download cortado continua de onde parou.
pub async fn download(tools: &Tools, id: &str) -> Result<PathBuf, Failure> {
    let dir = tools::downloads();
    std::fs::create_dir_all(&dir).map_err(|_| Failure::Broken)?;
    let file = dir.join(format!("{id}.webm"));
    // O yt-dlp só dá este nome ao terminar: o arquivo já está inteiro.
    if file.is_file() {
        return Ok(file);
    }
    let mut download = command(&tools.ytdlp);
    let runtime = runtime(tools);
    download
        .args([
            "-f",
            "251/250/249",
            "--no-playlist",
            "--no-progress",
            "--no-warnings",
            "--socket-timeout",
            "10",
            "--retries",
            "1",
            "--fragment-retries",
            "1",
            "--js-runtimes",
        ])
        .arg(runtime)
        .arg("-o")
        .arg(&file)
        .arg("--")
        .arg(url(id));
    run(download).await?;
    if file.is_file() {
        Ok(file)
    } else {
        Err(Failure::Broken)
    }
}

/// Apaga o arquivo e o pedaço baixado de uma música.
pub fn forget(id: &str) {
    let dir = tools::downloads();
    for name in [format!("{id}.webm"), format!("{id}.webm.part")] {
        std::fs::remove_file(dir.join(name)).ok();
    }
}

#[derive(Deserialize)]
struct Entry {
    #[serde(default)]
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    uploader: Option<String>,
    /// Segundos; sem ele, é ao vivo ou ainda vai estrear.
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default)]
    live_status: Option<String>,
    #[serde(default)]
    is_live: Option<bool>,
}

impl Entry {
    fn live(&self) -> bool {
        self.is_live == Some(true)
            || matches!(self.live_status.as_deref(), Some("is_live" | "is_upcoming"))
    }

    fn track(self) -> Option<Track> {
        let duration = self.duration.filter(|seconds| *seconds > 0.)?;
        (!self.live() && valid_id(&self.id)).then(|| Track {
            channel: self.channel.or(self.uploader).unwrap_or_default(),
            id: self.id,
            title: self.title,
            duration_ms: (duration * 1000.).round() as u64,
        })
    }
}

/// Os resultados de `ytsearch5:` com `-J`.
fn tracks(json: &[u8]) -> Result<Vec<Track>, Failure> {
    #[derive(Deserialize)]
    struct Found {
        #[serde(default)]
        entries: Vec<Entry>,
    }
    serde_json::from_slice::<Found>(json)
        .map(|found| found.entries.into_iter().filter_map(Entry::track).collect())
        .map_err(|_| Failure::Broken)
}

/// O que o erro do yt-dlp quer dizer para quem pediu.
fn classify(error: &str) -> Failure {
    let error = error.to_lowercase();
    const RESTRICTED: [(&str, &str); 9] = [
        ("private video", "Vídeo privado"),
        ("members-only", "Vídeo só para membros do canal"),
        ("join this channel", "Vídeo só para membros do canal"),
        ("confirm your age", "Vídeo com restrição de idade"),
        ("in your country", "Vídeo bloqueado no seu país"),
        ("not a bot", "O YouTube pediu login neste PC"),
        ("has been removed", "Vídeo removido"),
        ("video unavailable", "Vídeo indisponível"),
        (
            "account associated with this video has been terminated",
            "Vídeo removido",
        ),
    ];
    if let Some((_, why)) = RESTRICTED.iter().find(|(text, _)| error.contains(text)) {
        return Failure::Restricted(why);
    }
    // 403 do YouTube é assinatura que o yt-dlp desatualizado não resolve, não a rede.
    const OFFLINE: [&str; 10] = [
        "timed out",
        "name resolution",
        "getaddrinfo",
        "unreachable",
        "connection reset",
        "connection refused",
        "connection aborted",
        "urlopen error",
        "remote end closed",
        "incompleteread",
    ];
    if !error.contains("http error 403") && OFFLINE.iter().any(|text| error.contains(text)) {
        Failure::Offline
    } else {
        Failure::Broken
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_results_leave_out_live_and_keep_long_ones() {
        let json = br#"{"entries":[
            {"id":"dQw4w9WgXcQ","title":"Lua","channel":"Ana Castela","duration":182.5},
            {"id":"aaaaaaaaaaa","title":"Radio 24h","channel":"X","duration":null,"live_status":"is_live"},
            {"id":"bbbbbbbbbbb","title":"Show inteiro","uploader":"Y","duration":3600},
            {"id":"../etc/pass","title":"x","duration":10}
        ]}"#;
        let found = tracks(json).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].duration_ms, 182_500);
        assert_eq!(found[0].channel, "Ana Castela");
        assert_eq!(found[1].channel, "Y");
        assert!(found[1].too_long());
        assert_eq!(tracks(b"lixo"), Err(Failure::Broken));
    }

    #[test]
    fn errors_are_told_apart_by_what_yt_dlp_wrote() {
        assert_eq!(
            classify("ERROR: [youtube] x: Private video. Sign in if you've been granted access"),
            Failure::Restricted("Vídeo privado")
        );
        assert_eq!(
            classify(
                "ERROR: [youtube] x: The uploader has not made this video available in your country"
            ),
            Failure::Restricted("Vídeo bloqueado no seu país")
        );
        assert_eq!(
            classify(
                "ERROR: Unable to download webpage: <urlopen error [Errno -3] Temporary failure in name resolution>"
            ),
            Failure::Offline
        );
        assert_eq!(
            classify("ERROR: unable to download video data: HTTP Error 403: Forbidden"),
            Failure::Broken
        );
        assert_eq!(
            classify("ERROR: Signature extraction failed"),
            Failure::Broken
        );
    }
}
