//! O yt-dlp e o Deno do Peep Music. Não vão dentro do executável: o app baixa os dois em segundo
//! plano quando abre (logo depois de instalar ou atualizar, não no primeiro `/play`), confere o
//! SHA-256 publicado na release de cada um antes de gravar (pega download corrompido, não uma
//! release adulterada), e guarda na pasta de dados. O yt-dlp se atualiza
//! sozinho; o Deno fica nesta versão (2.3 ou mais nova: o download do YouTube precisa dele).

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Context as _;
use sha2::{Digest as _, Sha256};

use crate::api::RUNTIME;
use crate::config::Config;
use crate::update::HTTP;

const YTDLP: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download";
const DENO: &str = "https://github.com/denoland/deno/releases/download/v2.9.9";
/// O arquivo da release do Deno para cada sistema e o SHA-256 que o `.sha256sum` oficial dele
/// publica.
const DENO_LINUX: (&str, &str) = (
    "deno-x86_64-unknown-linux-gnu.zip",
    "96d071a7efe3104f3aab665ea4cfd7be8268a9b0e1ecdb4648b0108da91dd909",
);
const DENO_WINDOWS: (&str, &str) = (
    "deno-x86_64-pc-windows-msvc.zip",
    "efdeb5d780faba02b4af2dddaaae6b360c188f97f0e43774df56e0240b7aeade",
);

const EXE: &str = if cfg!(windows) { ".exe" } else { "" };

/// Uma preparação de cada vez.
static BUSY: AtomicBool = AtomicBool::new(false);

pub struct Tools {
    pub ytdlp: PathBuf,
    pub deno: PathBuf,
}

fn dir() -> PathBuf {
    Config::data_dir().join("ferramentas")
}

fn tools() -> Tools {
    let dir = dir();
    Tools {
        ytdlp: dir.join(format!("yt-dlp{EXE}")),
        deno: dir.join(format!("deno{EXE}")),
    }
}

/// Onde as músicas ficam entre o download e o envio.
pub fn downloads() -> PathBuf {
    Config::data_dir().join("musicas")
}

/// Os dois prontos para rodar; `None` enquanto baixam, ou onde não há build deles.
pub fn ready() -> Option<Tools> {
    let tools = tools();
    (tools.ytdlp.is_file() && tools.deno.is_file()).then_some(tools)
}

/// Baixa o que falta e atualiza o yt-dlp, em segundo plano. Roda ao abrir o app, e de novo
/// quando um `/play` não acha as ferramentas.
pub fn prepare() {
    let supported = cfg!(any(windows, target_os = "linux")) && cfg!(target_arch = "x86_64");
    if !supported || BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    RUNTIME.spawn(async {
        // Sobras de um download cortado (saiu da sala, fechou o app). Só roda sem as ferramentas
        // ou ao abrir o app: nenhum download em curso.
        std::fs::remove_dir_all(downloads()).ok();
        if let Err(error) = install().await {
            log::warn!("peep music: ferramentas: {error:#}");
        }
        BUSY.store(false, Ordering::SeqCst);
    });
}

async fn install() -> anyhow::Result<()> {
    let tools = tools();
    std::fs::create_dir_all(dir())?;
    if tools.ytdlp.is_file() {
        super::search::update(&tools.ytdlp).await;
    } else {
        let asset = if cfg!(windows) {
            "yt-dlp.exe"
        } else {
            "yt-dlp_linux"
        };
        let sums = get(&format!("{YTDLP}/SHA2-256SUMS")).await?;
        let expected = sum_of(&String::from_utf8_lossy(&sums), asset)
            .context("a release do yt-dlp não traz o SHA-256")?;
        let binary = get(&format!("{YTDLP}/{asset}")).await?;
        check(&binary, &expected)?;
        place(&tools.ytdlp, &binary)?;
    }
    if !tools.deno.is_file() {
        let (asset, expected) = if cfg!(windows) {
            DENO_WINDOWS
        } else {
            DENO_LINUX
        };
        let zip = get(&format!("{DENO}/{asset}")).await?;
        check(&zip, expected)?;
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zip))?;
        let mut binary = Vec::new();
        archive
            .by_name(&format!("deno{EXE}"))?
            .read_to_end(&mut binary)?;
        place(&tools.deno, &binary)?;
    }
    Ok(())
}

async fn get(url: &str) -> anyhow::Result<Vec<u8>> {
    let response = HTTP.get(url).send().await?.error_for_status()?;
    Ok(response.bytes().await?.to_vec())
}

/// O SHA-256 de `name` num arquivo de somas como o `sha256sum` escreve.
fn sum_of(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        let (sum, file) = (fields.next()?, fields.next()?);
        (file.trim_start_matches('*') == name).then(|| sum.to_ascii_lowercase())
    })
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn check(bytes: &[u8], expected: &str) -> anyhow::Result<()> {
    let found = sha256(bytes);
    anyhow::ensure!(found == expected, "SHA-256 não confere ({found})");
    Ok(())
}

/// Grava ao lado e troca de uma vez: um download pela metade nunca vira o executável.
fn place(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let new = path.with_extension("novo");
    std::fs::write(&new, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::rename(&new, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_official_sum_of_each_file_is_found_and_checked() {
        let sums = "57fb976d662123be366065e364f0f4a8924007c2988c7b1ca3b309201333cc7a  yt-dlp_linux\n4ECF269CF8D492DF9A1E5C8B52658A2B531BB18CB7739045229707FA3D8C76B6 *yt-dlp.exe\n";
        assert_eq!(
            sum_of(sums, "yt-dlp.exe").as_deref(),
            Some("4ecf269cf8d492df9a1e5c8b52658a2b531bb18cb7739045229707fa3d8c76b6")
        );
        assert!(sum_of(sums, "yt-dlp_macos").is_none());
        // O SHA-256 de "abc", do padrão.
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        check(b"abc", abc).unwrap();
        assert!(check(b"abd", abc).is_err());
    }
}
