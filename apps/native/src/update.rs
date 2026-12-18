//! Atualização pelo GitHub: procura release nova ao abrir e a cada 5 h, e troca o executável
//! quando a pessoa pede.
//!
//! Quem chama [`install`] é a interface, e nunca com uma sala aberta: no fim o app fecha e abre a
//! versão nova com os mesmos argumentos.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use anyhow::Context as _;
use minisign_verify::{PublicKey, Signature};
use serde::Deserialize;
use tokio::sync::watch;

use crate::api::RUNTIME;

const EVERY: Duration = Duration::from_secs(5 * 60 * 60);
const LATEST: &str = "https://api.github.com/repos/EaeDave/peep/releases/latest";
/// A chave do updater do app antigo (`tauri.conf.json`): a release continua assinada por ela, e o
/// workflow de release confere as assinaturas com esta linha antes de publicar.
const PUBLIC_KEY: &str = "RWTF6U2hBsVrOitUi7wiWUFw8xWBiM+z0B5Gsbspwvq4/6I2p0CpqhLZ";
const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug, PartialEq)]
pub enum UpdateState {
    Idle,
    /// Sem atualização por aqui: a pasta do executável não é da pessoa (gerenciador de pacotes),
    /// não há build para este sistema, ou é um build de desenvolvimento sem servidor de teste.
    Disabled,
    Available(String),
    Downloading,
    /// O executável já foi trocado e o app está reabrindo.
    Ready,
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
static PENDING: Mutex<Option<Pending>> = Mutex::new(None);

static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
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

/// Procura agora e a cada 5 h.
pub fn start() {
    let Some(source) = source() else {
        STATE.send_replace(UpdateState::Disabled);
        return;
    };
    RUNTIME.spawn(async move {
        loop {
            if !matches!(current(), UpdateState::Downloading | UpdateState::Ready) {
                match latest(&source).await {
                    // Um clique em Atualizar durante a consulta já baixa: não volta a oferecer.
                    Ok(Some(pending)) => {
                        STATE.send_if_modified(|state| {
                            let idle =
                                !matches!(state, UpdateState::Downloading | UpdateState::Ready);
                            if idle {
                                *state = UpdateState::Available(pending.version.clone());
                                *PENDING.lock().unwrap() = Some(pending);
                            }
                            idle
                        });
                    }
                    Ok(None) => {}
                    Err(error) => log::warn!("atualização: {error:#}"),
                }
            }
            tokio::time::sleep(EVERY).await;
        }
    });
}

/// Baixa a versão encontrada, troca o executável e reabre o app. Só fora de sala.
pub fn install() {
    let Some(pending) = PENDING.lock().unwrap().clone() else {
        return;
    };
    let Some(source) = source() else {
        return;
    };
    let started = STATE.send_if_modified(|state| {
        let busy = matches!(state, UpdateState::Downloading | UpdateState::Ready);
        if !busy {
            *state = UpdateState::Downloading;
        }
        !busy
    });
    if !started {
        return;
    }
    RUNTIME.spawn(async move {
        let error = match apply(&pending, &source.key).await {
            Ok(exe) => {
                STATE.send_replace(UpdateState::Ready);
                anyhow::Error::new(relaunch(&exe)).context("a versão nova não abriu")
            }
            Err(error) => error,
        };
        log::error!("atualização: {error:#}");
        STATE.send_replace(UpdateState::Failed(format!("{error:#}")));
    });
}

/// `peep --atualizar`: o mesmo caminho do botão, pelo terminal e sem abrir a janela. A versão
/// nova abre com os mesmos argumentos, então confere de novo e avisa que já é a mais nova.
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
            match RUNTIME.block_on(apply(&pending, &source.key)) {
                Ok(exe) => anyhow::Error::new(relaunch(&exe)).context("a versão nova não abriu"),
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

/// Baixa, confere e troca o executável. Devolve o caminho dele para reabrir.
async fn apply(pending: &Pending, key: &str) -> anyhow::Result<PathBuf> {
    // Depois da troca o caminho do processo aponta para o arquivo velho.
    let exe = std::env::current_exe()?;
    let get = |url: &str| HTTP.get(url).send();
    let signature = get(&pending.signature).await?.error_for_status()?;
    let signature = signature.text().await?;
    let binary = get(&pending.binary)
        .await?
        .error_for_status()?
        .bytes()
        .await?;
    verify(&binary, &signature, &pending.version, key)?;
    let new = exe.with_file_name(format!(".peep-{}.novo", pending.version));
    std::fs::write(&new, &binary)?;
    let replaced = self_replace::self_replace(&new);
    std::fs::remove_file(&new).ok();
    replaced.context("o executável não foi trocado")?;
    Ok(exe)
}

/// Abre `exe` com os mesmos argumentos e fecha este processo. Só volta se não abriu.
/// Marca a versão nova aberta por `relaunch`, que espera esta sair para ser o app.
pub const RELAUNCHED: &str = "PEEP_ATUALIZADO";

fn relaunch(exe: &Path) -> std::io::Error {
    let child = Command::new(exe)
        // Quem clicou em Atualizar quer a janela de volta, mesmo se o app subiu na bandeja.
        .args(
            std::env::args_os()
                .skip(1)
                .filter(|arg| arg != "--background"),
        )
        .env(RELAUNCHED, "1")
        .spawn();
    match child {
        Ok(_) => std::process::exit(0),
        Err(error) => error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gerada com `tauri signer generate` (chave descartável) e assinada com
    /// `tauri signer sign --app-version 0.2.1`, como o workflow de release assina.
    const TEST_KEY: &str = "RWSL8MnDZ33t5SnJFjDKAK+BsyqukHFC27WsDBCKlWZ2Mgzj5OAFq3Vo";
    const SIGNED: &[u8] = b"peep fixture\n";
    const SIGNATURE: &str = "untrusted comment: signature from tauri secret key
RUSL8MnDZ33t5U4Z6yiCXjzgSdEboNC9xa6UOuICbWmLvCglFppxXc79OG1mmsJrEg8wjMo+muRdJGt5zRM/TyPKC5F1354ziwo=
trusted comment: timestamp:1797594593\tfile:fixture.bin\tversion:0.2.1
zCc9OuyF54h/D9yLqxBPKOaBBqk6kIP0Rk10HAX9Uh3ULXARHgFNdEg0l0q5fgqBTZjZU6vOXyv/aBQntDdACQ==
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
}
