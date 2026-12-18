//! Configuração salva em disco: o servidor e o nome de quem usa.
//!
//! O arquivo é o mesmo do app atual (`peep/config.json`), com as mesmas chaves, então quem já usa
//! o Peep abre o app novo conectado.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::room::Quality;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Config {
    pub api_url: String,
    pub invite_secret: String,
    pub name: String,
    /// Microfone fechado ao entrar numa sala.
    pub muted: bool,
    /// Som desligado ao entrar numa sala.
    pub deafened: bool,
    /// Volume de cada pessoa aqui, de 0 a 2, pelo nome: a identidade muda a cada entrada.
    pub volumes: BTreeMap<String, f32>,
    /// O mesmo para o som da tela que cada pessoa transmite.
    pub stream_volumes: BTreeMap<String, f32>,
    /// Quem está silenciado só para mim, na voz e no som da tela. Os volumes escolhidos ficam
    /// guardados.
    pub silenced: Vec<String>,
    /// A última escolha do painel de compartilhar tela.
    pub screen_share: ScreenChoice,
    /// Chaves que este app não usa (o app atual grava `webUrl`): voltam para o arquivo como vieram.
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScreenChoice {
    #[serde(flatten)]
    pub quality: Quality,
    pub sound: bool,
}

impl Default for ScreenChoice {
    fn default() -> Self {
        Self {
            quality: Quality::default(),
            sound: true,
        }
    }
}

impl Config {
    pub fn path() -> PathBuf {
        #[cfg(windows)]
        let dir = PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default());
        #[cfg(not(windows))]
        let dir = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|dir| !dir.is_empty()) // vazia vale como ausente
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::home_dir().unwrap_or_default().join(".config"));
        dir.join("peep").join("config.json")
    }

    /// Arquivo ausente ou ilegível vira configuração vazia: o app abre em Conectar a um servidor.
    pub fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // Grava ao lado e troca: uma queda no meio não deixa o arquivo pela metade.
        let partial = path.with_extension("json.novo");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600); // guarda a chave do servidor
        std::io::Write::write_all(
            &mut options.open(&partial)?,
            &serde_json::to_vec_pretty(self)?,
        )?;
        std::fs::rename(partial, path)
    }

    pub fn ready(&self) -> bool {
        !self.api_url.is_empty() && !self.invite_secret.is_empty() && !self.name.is_empty()
    }

    /// O endereço sem o protocolo, para mostrar.
    pub fn host(&self) -> &str {
        self.api_url
            .split_once("://")
            .map_or(&self.api_url, |(_, host)| host)
    }
}

/// Aceita `peep.exemplo.com` e devolve `https://peep.exemplo.com`. Quem digita `http://` (servidor
/// local) fica com ele.
pub fn normalize_url(typed: &str) -> String {
    let typed = typed.trim().trim_end_matches('/');
    if typed.is_empty() || typed.contains("://") {
        typed.to_string()
    } else {
        format!("https://{typed}")
    }
}

impl Config {
    /// O volume com que a voz de `name` (ou o som da tela, com `stream`) deve tocar aqui: 0 se
    /// estiver silenciado para mim.
    pub fn volume_of(&self, name: &str, stream: bool) -> f32 {
        let volumes = if stream {
            &self.stream_volumes
        } else {
            &self.volumes
        };
        if self.silenced.iter().any(|silenced| silenced == name) {
            0.
        } else {
            // Arquivo editado à mão não pode pedir volume fora da faixa ao motor.
            volumes
                .get(name)
                .copied()
                .filter(|volume| volume.is_finite())
                .map_or(1., |volume| volume.clamp(0., 2.))
        }
    }
}

/// Aceita o código como a pessoa digita (`kj7 29f`, `KJ729F`) e devolve `KJ7-29F`. Mesma regra
/// da room-api.
pub fn normalize_code(typed: &str) -> Option<String> {
    const ALPHABET: &str = "ABCDEFGHJKMNPQRSTUVWXYZ23456789";
    // Só ASCII: `ß` maiúsculo vira `SS` e daria outro código.
    let code: String = typed
        .chars()
        .filter(|c| !matches!(c, ' ' | '-'))
        .map(|c| c.to_ascii_uppercase())
        .collect();
    (code.len() == 6 && code.chars().all(|c| ALPHABET.contains(c)))
        .then(|| format!("{}-{}", &code[..3], &code[3..]))
}

/// A chave do servidor vai em toda requisição: sem TLS, só para servidor na própria máquina.
pub fn sends_key_in_clear(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let host = rest.split(['/', '?']).next().unwrap_or_default();
    let host = match host.rsplit_once(':') {
        Some((host, port)) if port.bytes().all(|digit| digit.is_ascii_digit()) => host,
        _ => host,
    };
    !matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_code_is_accepted_as_typed() {
        assert_eq!(normalize_code("kj7 29f").as_deref(), Some("KJ7-29F"));
        assert_eq!(normalize_code("KJ7-29F").as_deref(), Some("KJ7-29F"));
        assert_eq!(normalize_code("KJ729"), None);
        assert_eq!(normalize_code("KJ7-29O"), None); // O não está no alfabeto
        assert_eq!(normalize_code("áb7-29f"), None);
        assert_eq!(normalize_code("ß729F"), None);
    }

    #[test]
    fn silenced_person_plays_at_zero_and_keeps_the_chosen_volume() {
        let mut config = Config::default();
        assert_eq!(config.volume_of("Ana", false), 1.);
        config.volumes.insert("Ana".into(), 0.4);
        config.stream_volumes.insert("Ana".into(), 1.5);
        assert_eq!(config.volume_of("Ana", false), 0.4);
        assert_eq!(config.volume_of("Ana", true), 1.5);
        config.volumes.insert("Léo".into(), 9.);
        assert_eq!(config.volume_of("Léo", false), 2.);
        config.silenced.push("Ana".into());
        assert_eq!(config.volume_of("Ana", false), 0.);
        assert_eq!(config.volume_of("Ana", true), 0.);
        assert_eq!(config.volumes["Ana"], 0.4);
    }

    #[test]
    fn plain_http_is_only_for_this_machine() {
        assert!(!sends_key_in_clear("https://peep.exemplo.com"));
        assert!(!sends_key_in_clear("http://127.0.0.1:8080"));
        assert!(!sends_key_in_clear("http://localhost"));
        assert!(!sends_key_in_clear("http://[::1]:8080/"));
        assert!(sends_key_in_clear("http://peep.exemplo.com"));
        assert!(sends_key_in_clear("http://192.168.0.10:8080"));
        assert!(sends_key_in_clear("http://localhost.exemplo.com"));
    }

    #[test]
    fn address_gets_https_unless_a_protocol_was_typed() {
        assert_eq!(
            normalize_url(" peep.exemplo.com/ "),
            "https://peep.exemplo.com"
        );
        assert_eq!(
            normalize_url("http://127.0.0.1:8080"),
            "http://127.0.0.1:8080"
        );
        assert_eq!(normalize_url("  "), "");
    }

    #[test]
    fn saving_keeps_the_keys_of_the_current_app() {
        let dir = std::env::temp_dir().join(format!("peep-config-{}", std::process::id()));
        let path = dir.join("config.json");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            &path,
            r#"{"apiUrl":"https://a.b","inviteSecret":"s","name":"Davi","webUrl":"https://w"}"#,
        )
        .unwrap();

        let mut config = Config::load(&path);
        assert!(config.ready());
        assert_eq!(config.host(), "a.b");
        config.name = "Ana".into();
        config.save(&path).unwrap();

        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["name"], "Ana");
        assert_eq!(saved["webUrl"], "https://w");
        assert_eq!(Config::load(&path), config);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn missing_file_is_an_empty_config() {
        let config = Config::load(Path::new("/nao/existe/config.json"));
        assert!(!config.ready());
    }
}
