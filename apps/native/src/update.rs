//! Atualização pelo GitHub: procura release nova ao abrir, a cada hora e quando a janela abre
//! pela bandeja; baixa e confere a versão nova sozinho e a deixa ao lado do executável.
//!
//! A troca do executável acontece num clique ([`restart`]), no Sair ([`apply_on_quit`]) ou na
//! próxima abertura ([`apply_on_launch`]), o que vier primeiro.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use minisign_verify::{PublicKey, Signature};
use serde::Deserialize;
use tokio::sync::{Notify, watch};

use crate::api::RUNTIME;

/// A API anônima do GitHub aceita 60 pedidos por hora por IP: um por hora por app sobra.
const EVERY: Duration = Duration::from_secs(60 * 60);
/// Abrir a janela pela bandeja procura de novo, mas não mais que isto.
const MIN_GAP: Duration = Duration::from_secs(10 * 60);
const LATEST: &str = "https://api.github.com/repos/EaeDave/peep/releases/latest";
/// A chave pública minisign das releases. O workflow de release confere as assinaturas com esta
/// linha antes de publicar.
const PUBLIC_KEY: &str = "RWTF6U2hBsVrOitUi7wiWUFw8xWBiM+z0B5Gsbspwvq4/6I2p0CpqhLZ";
const VERSION: &str = env!("CARGO_PKG_VERSION");
/// A versão conferida espera ao lado do executável com este nome até a troca.
const STAGED_PREFIX: &str = ".peep-";
const STAGED_SUFFIX: &str = ".novo";
const PARTIAL_SUFFIX: &str = ".parte";

#[derive(Clone, Debug, PartialEq)]
pub enum UpdateState {
    Idle,
    /// Sem atualização por aqui: a pasta do executável não é da pessoa (gerenciador de pacotes),
    /// não há build para este sistema, ou é um build de desenvolvimento sem servidor de teste.
    Disabled,
    /// Baixando e conferindo esta versão.
    Downloading(String),
    /// Esta versão passou na assinatura e espera ao lado do executável: falta reiniciar.
    Ready(String),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
struct Pending {
    version: String,
    binary: String,
    signature: String,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

static STATE: LazyLock<watch::Sender<UpdateState>> =
    LazyLock::new(|| watch::channel(UpdateState::Idle).0);
/// Acorda a procura antes da hora.
static WAKE: Notify = Notify::const_new();
/// Quando a última procura começou.
static LAST: Mutex<Option<Instant>> = Mutex::new(None);

/// Também baixa o yt-dlp e o Deno do Peep Music: arquivos grandes do GitHub.
pub(crate) static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        // A API do GitHub recusa pedido sem User-Agent.
        .user_agent(concat!("peep/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        // Sem limite total: o binário tem dezenas de MB. Só uma conexão parada desiste.
        .read_timeout(Duration::from_secs(30))
        .build()
        .expect("cliente HTTP não subiu")
});

/// O estado agora e cada mudança dele.
pub fn state() -> watch::Receiver<UpdateState> {
    STATE.subscribe()
}

pub fn current() -> UpdateState {
    STATE.borrow().clone()
}

/// Procura agora, a cada [`EVERY`] e quando pedem ([`check_soon`], [`check_now`]).
pub fn start() {
    // Só em build de desenvolvimento: põe o ícone de pronta na tela sem baixar nada, para prints.
    if cfg!(debug_assertions)
        && let Ok(version) = std::env::var("PEEP_UPDATE_FAKE_READY")
    {
        STATE.send_replace(UpdateState::Ready(version));
        return;
    }
    let Some(source) = source() else {
        STATE.send_replace(UpdateState::Disabled);
        return;
    };
    // Antes do spawn: a janela aberta pela bandeja logo em seguida não procura de novo.
    *LAST.lock().unwrap() = Some(Instant::now());
    RUNTIME.spawn(async move {
        loop {
            check(&source).await;
            tokio::select! {
                () = tokio::time::sleep(EVERY) => {}
                () = WAKE.notified() => {}
            }
        }
    });
}

/// Procura de novo se a última procura foi há mais de [`MIN_GAP`].
pub fn check_soon() {
    if due(*LAST.lock().unwrap(), Instant::now()) {
        WAKE.notify_one();
    }
}

/// Procura de novo agora: a pessoa pediu.
pub fn check_now() {
    WAKE.notify_one();
}

/// Se uma procura pedida em `now` sai, sendo `last` o começo da anterior.
fn due(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|last| now.duration_since(last) >= MIN_GAP)
}

/// Uma rodada: procura, e com versão nova baixa e confere. Falha de rede espera a próxima.
async fn check(source: &Source) {
    if matches!(
        current(),
        UpdateState::Downloading(_) | UpdateState::Ready(_)
    ) {
        return;
    }
    *LAST.lock().unwrap() = Some(Instant::now());
    let pending = match latest(source).await {
        Ok(Some(pending)) => pending,
        Ok(None) => {
            STATE.send_replace(UpdateState::Idle);
            return;
        }
        Err(error) => return log::warn!("atualização: {error:#}"),
    };
    STATE.send_replace(UpdateState::Downloading(pending.version.clone()));
    let next = match download(&pending, &source.key).await {
        Ok(()) => UpdateState::Ready(pending.version),
        Err(error) => {
            log::error!("atualização: {error:#}");
            UpdateState::Failed(format!("{error:#}"))
        }
    };
    STATE.send_replace(next);
}

/// Troca o executável pela versão pronta e reabre o app; `before_exit` roda entre a troca e a
/// abertura. `rejoin` é a sala a que a versão nova volta sozinha (o código, ou o link `peep://`
/// da sala privada). Só volta se deu errado, com o estado em `Failed`.
pub fn restart(rejoin: Option<&str>, before_exit: impl FnOnce()) {
    let error = match swap_in_place() {
        Ok(Some(exe)) => {
            before_exit();
            anyhow::Error::new(relaunch(&exe, false, rejoin)).context("a versão nova não abriu")
        }
        Ok(None) => anyhow::anyhow!("nenhuma versão pronta"),
        Err(error) => error,
    };
    log::error!("atualização: {error:#}");
    STATE.send_replace(UpdateState::Failed(format!("{error:#}")));
}

/// Ninguém clicou em reiniciar: a versão pronta entra ao sair do app.
pub fn apply_on_quit() {
    if let Err(error) = swap_in_place() {
        log::error!("atualização ao sair: {error:#}");
    }
}

/// Uma versão pronta que ficou para trás (o app caiu ou o sistema desligou): entra antes da
/// janela abrir, e o app reabre já nela com os mesmos argumentos.
pub fn apply_on_launch() {
    match swap_in_place() {
        Ok(Some(exe)) => {
            let error = relaunch(&exe, true, None);
            log::error!("atualização ao abrir: a versão nova não abriu: {error}");
        }
        Ok(None) => {}
        Err(error) => log::error!("atualização ao abrir: {error:#}"),
    }
}

/// A sala a que voltar, quando quem abriu este processo foi [`restart`].
pub fn rejoin() -> Option<String> {
    std::env::var(REJOIN).ok().filter(|room| !room.is_empty())
}

/// `peep --atualizar`: o mesmo caminho, pelo terminal e sem abrir a janela. A versão nova abre
/// com os mesmos argumentos, então confere de novo e avisa que já é a mais nova.
pub fn from_terminal() -> ! {
    // O exe do Windows é de janela: sem isto o que ele escreve não aparece no terminal.
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
    let Some(source) = source() else {
        eprintln!(
            "peep: este executável não se atualiza sozinho (pasta sem permissão de escrita, sistema sem build ou build de desenvolvimento)"
        );
        std::process::exit(1);
    };
    let error = match RUNTIME.block_on(latest(&source)) {
        Ok(None) => {
            println!("Peep {VERSION} já é a versão mais nova.");
            std::process::exit(0);
        }
        Ok(Some(pending)) => {
            println!("Atualizando o Peep de {VERSION} para {}…", pending.version);
            match RUNTIME.block_on(download(&pending, &source.key)) {
                Ok(()) => match swap_in_place() {
                    Ok(Some(exe)) => anyhow::Error::new(relaunch(&exe, true, None))
                        .context("a versão nova não abriu"),
                    Ok(None) => anyhow::anyhow!("a versão baixada sumiu"),
                    Err(error) => error,
                },
                Err(error) => error,
            }
        }
        Err(error) => error,
    };
    eprintln!("peep: atualização falhou: {error:#}");
    std::process::exit(1);
}

struct Source {
    url: String,
    key: String,
}

/// De onde vem a release e com que chave ela é conferida; `None` quando este executável não se
/// atualiza.
fn source() -> Option<Source> {
    asset_for(std::env::consts::OS, std::env::consts::ARCH)?;
    let exe = std::env::current_exe().ok()?;
    if !writable(exe.parent()?) {
        return None;
    }
    // Build de desenvolvimento só fala com um servidor de teste, nunca troca o binário de
    // `target/` pela release. Em build de release os dois valores são fixos.
    if cfg!(debug_assertions) {
        return Some(Source {
            url: std::env::var("PEEP_UPDATE_URL").ok()?,
            key: std::env::var("PEEP_UPDATE_KEY").ok()?,
        });
    }
    Some(Source {
        url: LATEST.into(),
        key: PUBLIC_KEY.into(),
    })
}

/// Instalação feita pelo gerenciador de pacotes (`/usr/bin`) não é gravável: quem atualiza é ele.
fn writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".peep-{}.teste", std::process::id()));
    let created = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .is_ok();
    created && std::fs::remove_file(&probe).is_ok()
}

/// O arquivo da release para este sistema; `None` onde não há build.
fn asset_for(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("linux", "x86_64") => Some("peep-linux-x86_64"),
        ("windows", "x86_64") => Some("peep-windows-x86_64.exe"),
        _ => None,
    }
}

/// `X.Y.Z`, com ou sem `v`. Pré-release (`0.3.0-rc.1`) não lê e por isso nunca é oferecida.
fn parse(version: &str) -> Option<(u64, u64, u64)> {
    let mut parts = version.trim_start_matches('v').split('.').map(str::parse);
    let parsed = (
        parts.next()?.ok()?,
        parts.next()?.ok()?,
        parts.next()?.ok()?,
    );
    parts.next().is_none().then_some(parsed)
}

/// A release, se for mais nova que `current` e tiver o binário de `asset` e a assinatura dele.
fn pick(release: &Release, current: &str, asset: &str) -> Option<Pending> {
    let version = release.tag_name.trim_start_matches('v');
    if parse(version)? <= parse(current)? {
        return None;
    }
    let url = |name: &str| {
        release
            .assets
            .iter()
            .find(|candidate| candidate.name == name)
            .map(|found| found.browser_download_url.clone())
    };
    Some(Pending {
        version: version.into(),
        binary: url(asset)?,
        signature: url(&format!("{asset}.minisig"))?,
    })
}

/// Roda no tokio, como as outras funções `async` daqui: o reqwest exige.
async fn latest(source: &Source) -> anyhow::Result<Option<Pending>> {
    let asset = asset_for(std::env::consts::OS, std::env::consts::ARCH).context("sem build")?;
    let response = HTTP.get(&source.url).send().await?.error_for_status()?;
    Ok(pick(&response.json().await?, VERSION, asset))
}

/// A assinatura minisign confere com `key`, e a versão assinada no comentário confiável (coberto
/// pela assinatura) é `version`: uma release velha não passa por nova.
fn verify(binary: &[u8], signature: &str, version: &str, key: &str) -> anyhow::Result<()> {
    let signature = Signature::decode(signature)?;
    PublicKey::from_base64(key)?.verify(binary, &signature, false)?;
    let signed = signature
        .trusted_comment()
        .split('\t')
        .find_map(|field| field.strip_prefix("version:"));
    anyhow::ensure!(
        signed == Some(version),
        "assinatura de outra versão ({signed:?})"
    );
    Ok(())
}

/// Baixa a versão e a deixa conferida ao lado do executável, para [`swap_in_place`].
async fn download(pending: &Pending, key: &str) -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    let dir = exe.parent().context("executável sem pasta")?;
    let get = |url: &str| HTTP.get(url).send();
    let signature = get(&pending.signature).await?.error_for_status()?;
    let signature = signature.text().await?;
    let binary = get(&pending.binary)
        .await?
        .error_for_status()?
        .bytes()
        .await?;
    stage(dir, &pending.version, &binary, &signature, key)?;
    Ok(())
}

/// Guarda `binary` em `dir` como a versão `version` pronta, só se a assinatura confere. A cópia
/// vai inteira para um nome provisório antes: um arquivo pronto nunca está pela metade.
fn stage(
    dir: &Path,
    version: &str,
    binary: &[u8],
    signature: &str,
    key: &str,
) -> anyhow::Result<PathBuf> {
    verify(binary, signature, version, key)?;
    let partial = dir.join(format!("{STAGED_PREFIX}{version}{PARTIAL_SUFFIX}"));
    std::fs::write(&partial, binary)?;
    let ready = dir.join(format!("{STAGED_PREFIX}{version}{STAGED_SUFFIX}"));
    std::fs::rename(&partial, &ready)?;
    Ok(ready)
}

/// A versão pronta em `dir` mais nova que `current`. As outras prontas saem.
// shortcut: um `.parte` de download interrompido fica na pasta até baixar a mesma versão de
// novo; limpar aqui apagaria o de um download em curso.
fn staged(dir: &Path, current: &str) -> Option<(String, PathBuf)> {
    let mut found: Vec<(String, PathBuf)> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let version = name
                .strip_prefix(STAGED_PREFIX)?
                .strip_suffix(STAGED_SUFFIX)?
                .to_owned();
            Some((version, entry.path()))
        })
        .collect();
    found.sort_by_key(|(version, _)| parse(version));
    let newest = found.pop()?;
    for (_, old) in found {
        std::fs::remove_file(old).ok();
    }
    let newer = parse(&newest.0).is_some_and(|version| Some(version) > parse(current));
    if !newer {
        std::fs::remove_file(&newest.1).ok();
        return None;
    }
    Some(newest)
}

/// Troca o executável com `replace` pela versão pronta em `dir`, que sai de lá. Devolve a
/// versão que entrou; `None` sem versão pronta.
fn swap_staged(
    dir: &Path,
    current: &str,
    replace: impl FnOnce(&Path) -> std::io::Result<()>,
) -> anyhow::Result<Option<String>> {
    let Some((version, path)) = staged(dir, current) else {
        return Ok(None);
    };
    // Se a troca falhar, a versão pronta fica para a próxima tentativa.
    replace(&path).context("o executável não foi trocado")?;
    std::fs::remove_file(&path).ok();
    Ok(Some(version))
}

/// Troca o executável deste processo pela versão pronta. Devolve o caminho dele para reabrir.
fn swap_in_place() -> anyhow::Result<Option<PathBuf>> {
    // Depois da troca o caminho do processo aponta para o arquivo velho.
    let exe = std::env::current_exe()?;
    let dir = exe.parent().context("executável sem pasta")?;
    // No Windows o exe em uso não sai: o self_replace deixa a troca para quando ele fechar.
    let swapped = swap_staged(dir, VERSION, |new| self_replace::self_replace(new))?;
    Ok(swapped.map(|_| exe))
}

/// Marca a versão nova aberta por `relaunch`, que espera esta sair para ser o app.
pub const RELAUNCHED: &str = "PEEP_ATUALIZADO";
/// A sala a que a versão nova volta sozinha, levada por `relaunch`.
const REJOIN: &str = "PEEP_VOLTAR_SALA";

/// Abre `exe` com os mesmos argumentos e fecha este processo. Só volta se não abriu. Sem
/// `keep_background` a janela volta, mesmo se o app subiu na bandeja: quem clicou quer vê-la.
fn relaunch(exe: &Path, keep_background: bool, rejoin: Option<&str>) -> std::io::Error {
    let mut command = Command::new(exe);
    command
        .args(
            std::env::args_os()
                .skip(1)
                .filter(|arg| keep_background || arg != "--background"),
        )
        .env(RELAUNCHED, "1");
    match rejoin {
        Some(room) => command.env(REJOIN, room),
        // Senão a sala de um reinício anterior passaria adiante.
        None => command.env_remove(REJOIN),
    };
    match command.spawn() {
        Ok(_) => std::process::exit(0),
        Err(error) => error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Chave descartável, assinada com `minisign -S -t` como o workflow de release assina.
    const TEST_KEY: &str = "RWRBX3bXVO6l8FmzP/NkKddsZiX83F3df9PsGeq+sC/XczLAl66xL9Dr";
    const SIGNED: &[u8] = b"peep fixture\n";
    const SIGNATURE: &str = "untrusted comment: signature from minisign secret key
RURBX3bXVO6l8ODoyK9Mn/NYY5Zbdd5oSR4snfEkNUumNycsSBNqccsNnc80A84bnPvks0PdFtqHSl7V/mx3+IfPWhCtUczDqgU=
trusted comment: timestamp:1797689838\tfile:fixture.bin\tversion:0.2.1
XbfmccZxQ34XTdXiP3dg2jbWz1omHEdhUxSalZOFS4/BBcQ4vBkF5E0Jm+20DO2YfWMmPvHwaNeIg5zFtNewAA==
";

    #[test]
    fn only_a_newer_stable_version_is_an_update() {
        assert_eq!(parse("v0.2.10"), Some((0, 2, 10)));
        assert!(parse("0.2.10") > parse("0.2.9"));
        assert!(parse("1.0.0") > parse("0.99.99"));
        assert_eq!(parse("0.3.0-rc.1"), None);
        assert_eq!(parse("0.3"), None);
        assert_eq!(parse("0.3.0.1"), None);
    }

    #[test]
    fn each_system_downloads_its_own_binary() {
        assert_eq!(asset_for("linux", "x86_64"), Some("peep-linux-x86_64"));
        assert_eq!(
            asset_for("windows", "x86_64"),
            Some("peep-windows-x86_64.exe")
        );
        assert_eq!(asset_for("linux", "aarch64"), None);
        assert_eq!(asset_for("macos", "x86_64"), None);
    }

    #[test]
    fn reads_the_github_release_and_picks_the_binary_and_its_signature() {
        let json = r#"{"tag_name":"v0.2.1","name":"Peep v0.2.1","prerelease":false,"assets":[
            {"name":"peep-linux-x86_64","browser_download_url":"https://github.com/EaeDave/peep/releases/download/v0.2.1/peep-linux-x86_64","size":1},
            {"name":"peep-linux-x86_64.minisig","browser_download_url":"https://github.com/EaeDave/peep/releases/download/v0.2.1/peep-linux-x86_64.minisig","size":1},
            {"name":"peep-windows-x86_64.exe","browser_download_url":"https://github.com/EaeDave/peep/releases/download/v0.2.1/peep-windows-x86_64.exe","size":1}]}"#;
        let release: Release = serde_json::from_str(json).unwrap();
        let found = pick(&release, "0.2.0", "peep-linux-x86_64").unwrap();
        assert_eq!(found.version, "0.2.1");
        assert!(found.binary.ends_with("/v0.2.1/peep-linux-x86_64"));
        assert!(
            found
                .signature
                .ends_with("/v0.2.1/peep-linux-x86_64.minisig")
        );

        assert_eq!(pick(&release, "0.2.1", "peep-linux-x86_64"), None);
        assert_eq!(pick(&release, "0.3.0", "peep-linux-x86_64"), None);
        // Sem a assinatura ao lado, a release não serve.
        assert_eq!(pick(&release, "0.2.0", "peep-windows-x86_64.exe"), None);
    }

    #[test]
    fn only_a_signature_of_the_announced_version_from_the_key_passes() {
        verify(SIGNED, SIGNATURE, "0.2.1", TEST_KEY).unwrap();
        assert!(verify(b"peep fixture!\n", SIGNATURE, "0.2.1", TEST_KEY).is_err());
        assert!(verify(SIGNED, SIGNATURE, "0.2.2", TEST_KEY).is_err());
        assert!(verify(SIGNED, SIGNATURE, "0.2.1", PUBLIC_KEY).is_err());
    }

    /// Uma pasta vazia só deste teste, no lugar da pasta do executável.
    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("peep-update-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_version_is_ready_only_after_its_signature_passes() {
        let dir = folder("assinatura");
        assert!(stage(&dir, "0.2.1", b"peep adulterado\n", SIGNATURE, TEST_KEY).is_err());
        assert_eq!(staged(&dir, "0.2.0"), None);

        let ready = stage(&dir, "0.2.1", SIGNED, SIGNATURE, TEST_KEY).unwrap();
        assert_eq!(staged(&dir, "0.2.0"), Some(("0.2.1".into(), ready)));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn quitting_swaps_in_the_ready_version_once() {
        let dir = folder("sair");
        let exe = dir.join("peep");
        std::fs::write(&exe, b"velho").unwrap();
        stage(&dir, "0.2.1", SIGNED, SIGNATURE, TEST_KEY).unwrap();
        let swap = || swap_staged(&dir, "0.2.0", |new| std::fs::copy(new, &exe).map(drop));

        assert_eq!(swap().unwrap(), Some("0.2.1".into()));
        assert_eq!(std::fs::read(&exe).unwrap(), SIGNED);
        assert_eq!(swap().unwrap(), None);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_failed_swap_keeps_the_ready_version() {
        let dir = folder("falha");
        stage(&dir, "0.2.1", SIGNED, SIGNATURE, TEST_KEY).unwrap();
        assert!(swap_staged(&dir, "0.2.0", |_| Err(std::io::Error::other("ocupado"))).is_err());
        assert!(staged(&dir, "0.2.0").is_some());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_ready_version_not_newer_than_this_one_is_dropped() {
        let dir = folder("velha");
        let ready = stage(&dir, "0.2.1", SIGNED, SIGNATURE, TEST_KEY).unwrap();
        assert_eq!(staged(&dir, "0.2.1"), None);
        assert!(!ready.exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn checks_every_hour_and_opening_from_the_tray_waits_ten_minutes() {
        assert_eq!(EVERY, Duration::from_secs(3600));
        let last = Instant::now();
        assert!(due(None, last));
        assert!(!due(Some(last), last + Duration::from_secs(9 * 60)));
        assert!(due(Some(last), last + Duration::from_secs(10 * 60)));
    }
}
