//! Configuração salva em disco: os servidores, o nome de quem usa, os dispositivos e os avisos.
//!
//! O arquivo é o mesmo do app atual (`peep/config.json`), com as mesmas chaves, então quem já usa
//! o Peep abre o app novo conectado. O servidor atual continua em `apiUrl` e `inviteSecret`; os
//! outros ficam em `servers`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::room::Quality;

/// Um servidor da lista.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Server {
    pub api_url: String,
    pub invite_secret: String,
    /// O nome que o `GET /rooms` devolveu da última vez; vazio enquanto não respondeu.
    pub name: String,
}

impl Server {
    /// O nome; sem ele, o endereço.
    pub fn label(&self) -> &str {
        if self.name.is_empty() {
            host(&self.api_url)
        } else {
            &self.name
        }
    }
}

/// Supressão de ruído do microfone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Noise {
    /// Ainda sem modelo que rode bem em tempo real: o botão fica desabilitado.
    Strong,
    Off,
    /// RNNoise. Valor desconhecido no arquivo vale como este.
    #[default]
    #[serde(other)]
    Light,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Config {
    /// O servidor atual.
    pub api_url: String,
    pub invite_secret: String,
    /// Todos os servidores salvos, o atual entre eles.
    pub servers: Vec<Server>,
    /// Como a galera me vê: não há conta, o nome e o emoji ficam só aqui.
    pub name: String,
    /// Vazio sem emoji.
    pub emoji: String,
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
    /// O microfone e a saída de som pelo id do dispositivo; `None` é o padrão do sistema.
    pub mic: Option<String>,
    pub output: Option<String>,
    /// A câmera pelo id; `None` é a primeira do sistema.
    pub camera: Option<String>,
    pub noise: Noise,
    /// Os sons da sala (entrar, sair, compartilhar).
    pub sounds: bool,
    /// Os avisos do sistema com a janela fora de foco.
    pub notifications: bool,
    /// Em tela cheia assistindo, as câmeras das outras pessoas numa coluna num canto.
    pub fullscreen_cameras: bool,
    /// O canto dessa coluna.
    pub cameras_corner: Corner,
    /// O cartão do Peep Music recolhido numa linha, em todas as salas.
    pub music_collapsed: bool,
    /// Até onde as migrações de [`Config::load`] já rodaram neste arquivo.
    pub version: u32,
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

/// Um canto da tela.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    /// Valor desconhecido no arquivo vale como este.
    #[default]
    #[serde(other)]
    BottomRight,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            api_url: String::new(),
            invite_secret: String::new(),
            servers: Vec::new(),
            name: String::new(),
            emoji: String::new(),
            muted: false,
            deafened: false,
            volumes: BTreeMap::new(),
            stream_volumes: BTreeMap::new(),
            silenced: Vec::new(),
            screen_share: ScreenChoice::default(),
            mic: None,
            output: None,
            camera: None,
            noise: Noise::default(),
            sounds: true,
            notifications: true,
            fullscreen_cameras: true,
            cameras_corner: Corner::default(),
            music_collapsed: false,
            version: 0,
            other: serde_json::Map::new(),
        }
    }
}

/// O mesmo servidor, digitado de jeitos diferentes.
pub fn same(a: &str, b: &str) -> bool {
    normalize_url(a).eq_ignore_ascii_case(&normalize_url(b))
}

/// O endereço sem o protocolo, para mostrar.
pub fn host(url: &str) -> &str {
    url.split_once("://").map_or(url, |(_, host)| host)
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

    /// A pasta de dados do app: o yt-dlp e o Deno do Peep Music, e as músicas antes do envio.
    pub fn data_dir() -> PathBuf {
        #[cfg(windows)]
        let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default());
        #[cfg(not(windows))]
        let dir = std::env::var_os("XDG_DATA_HOME")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                std::env::home_dir()
                    .unwrap_or_default()
                    .join(".local")
                    .join("share")
            });
        dir.join("peep")
    }

    /// Arquivo ausente ou ilegível vira configuração vazia: o app abre em Conectar a um servidor.
    /// O arquivo de antes, de um servidor só, ganha a lista com ele.
    pub fn load(path: &Path) -> Self {
        let mut config: Self = std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        config.remember_current();
        config.migrate();
        config
    }

    /// Ajustes que rodam uma vez por arquivo.
    fn migrate(&mut self) {
        if self.version < 1 {
            // Antes do equilíbrio do Peep Music, a música só ficava suportável quase no zero; com
            // ele, esse volume quase não se ouve. Zero é mudo de propósito e fica.
            if let Some(volume) = self.volumes.get_mut(crate::music::MUSIC_NAME)
                && *volume > 0.
                && *volume < 0.1
            {
                *volume = 1.;
            }
            self.version = 1;
        }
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

    /// Há um servidor para consultar. O nome a primeira abertura pede à parte.
    pub fn ready(&self) -> bool {
        !self.api_url.is_empty() && !self.invite_secret.is_empty()
    }

    /// O endereço sem o protocolo, para mostrar.
    pub fn host(&self) -> &str {
        host(&self.api_url)
    }

    /// Põe o servidor atual na lista, ou atualiza a chave dele lá.
    pub fn remember_current(&mut self) {
        if self.api_url.is_empty() {
            return;
        }
        let (url, key) = (self.api_url.clone(), self.invite_secret.clone());
        self.add_server(url, key, "");
    }

    /// Guarda um servidor com o nome que ele deu a si mesmo (vazio mantém o que havia). O mesmo
    /// endereço não entra duas vezes: fica a chave nova.
    pub fn add_server(&mut self, api_url: String, invite_secret: String, name: &str) {
        // O atual com chave nova: a que vale para as consultas troca junto.
        if same(&api_url, &self.api_url) {
            self.invite_secret = invite_secret.clone();
        }
        let saved = match self.servers.iter().position(|s| same(&s.api_url, &api_url)) {
            Some(index) => &mut self.servers[index],
            None => {
                self.servers.push(Server {
                    api_url,
                    ..Server::default()
                });
                self.servers.last_mut().expect("acabou de entrar")
            }
        };
        saved.invite_secret = invite_secret;
        if !name.is_empty() {
            saved.name = name.to_string();
        }
    }

    /// Torna atual o servidor `api_url` da lista. Devolve se trocou.
    pub fn switch_server(&mut self, api_url: &str) -> bool {
        if same(api_url, &self.api_url) {
            return false;
        }
        let Some(saved) = self.servers.iter().find(|s| same(&s.api_url, api_url)) else {
            return false;
        };
        self.api_url = saved.api_url.clone();
        self.invite_secret = saved.invite_secret.clone();
        true
    }

    /// Tira o servidor da lista. O atual fica: sem ele o app não teria onde estar.
    pub fn remove_server(&mut self, api_url: &str) {
        if self.is_current(api_url) {
            return;
        }
        // O `webUrl` é do primeiro servidor (`site_of`): o próximo da lista não o herda.
        if self
            .servers
            .first()
            .is_some_and(|s| same(&s.api_url, api_url))
        {
            self.other.remove("webUrl");
        }
        self.servers.retain(|s| !same(&s.api_url, api_url));
    }

    pub fn is_current(&self, api_url: &str) -> bool {
        same(api_url, &self.api_url)
    }

    /// O site onde abre o link de uma sala do servidor `api_url`: o `webUrl` que o instalador
    /// gravou, se for o servidor dele; senão a origem da API.
    pub fn site_of(&self, api_url: &str) -> String {
        // shortcut: o instalador grava um `webUrl` só, junto com o primeiro servidor da lista;
        // guardar o site de cada servidor quando a room-api passar a dizer o dela.
        let installed = self
            .servers
            .first()
            .is_some_and(|first| same(&first.api_url, api_url));
        match self.other.get("webUrl").and_then(serde_json::Value::as_str) {
            Some(web) if installed && !web.is_empty() => web.trim_end_matches('/').to_owned(),
            _ => crate::link::origin(api_url).to_owned(),
        }
    }

    /// O servidor salvo cujo site é `site`: o link do site não diz a room-api.
    pub fn api_of_site(&self, site: &str) -> Option<String> {
        self.servers
            .iter()
            .find(|saved| same(&self.site_of(&saved.api_url), site))
            .map(|saved| saved.api_url.clone())
    }

    /// Guarda o nome que o servidor atual deu a si mesmo. Devolve se mudou.
    pub fn name_current(&mut self, name: &str) -> bool {
        let current = self.api_url.clone();
        match self.servers.iter_mut().find(|s| same(&s.api_url, &current)) {
            Some(saved) if saved.name != name => {
                saved.name = name.to_string();
                true
            }
            _ => false,
        }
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
        if self.silenced.iter().any(|silenced| silenced == name) {
            0.
        } else {
            self.chosen_volume(name, stream)
        }
    }

    /// O volume escolhido para `name`, de 0 a 2, mesmo silenciado: o que os controles mostram.
    /// Quem nunca foi ajustado, o Peep Music também, toca em 100%: o mixer já leva a música ao
    /// nível das vozes.
    pub fn chosen_volume(&self, name: &str, stream: bool) -> f32 {
        let volumes = if stream {
            &self.stream_volumes
        } else {
            &self.volumes
        };
        // Arquivo editado à mão não pode pedir volume fora da faixa ao motor.
        volumes
            .get(name)
            .copied()
            .filter(|volume| volume.is_finite())
            .map_or(1., |volume| volume.clamp(0., 2.))
    }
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
    fn silenced_person_plays_at_zero_and_keeps_the_chosen_volume() {
        let mut config = Config::default();
        assert_eq!(config.volume_of("Ana", false), 1.);
        // O bot começa em 100%, já equilibrado pelo mixer.
        assert_eq!(config.volume_of(crate::music::MUSIC_NAME, false), 1.);
        config.volumes.insert("Ana".into(), 0.4);
        config.stream_volumes.insert("Ana".into(), 1.5);
        assert_eq!(config.volume_of("Ana", false), 0.4);
        assert_eq!(config.volume_of("Ana", true), 1.5);
        config.volumes.insert("Léo".into(), 9.);
        assert_eq!(config.volume_of("Léo", false), 2.);
        config.silenced.push("Ana".into());
        assert_eq!(config.volume_of("Ana", false), 0.);
        assert_eq!(config.volume_of("Ana", true), 0.);
        assert_eq!(config.chosen_volume("Ana", false), 0.4);
    }

    #[test]
    fn collapsed_music_card_is_saved_and_old_files_open_it_expanded() {
        let config: Config = serde_json::from_str(r#"{"name":"Davi"}"#).unwrap();
        assert!(!config.music_collapsed);
        let config = Config {
            music_collapsed: true,
            ..config
        };
        let saved = serde_json::to_value(&config).unwrap();
        assert_eq!(saved["musicCollapsed"], true);
        let loaded: Config = serde_json::from_value(saved).unwrap();
        assert!(loaded.music_collapsed);
    }

    #[test]
    fn a_music_volume_saved_near_zero_before_leveling_goes_back_to_full_once() {
        let mut config: Config =
            serde_json::from_str(r#"{"volumes":{"Peep Music":0.01,"Ana":0.05}}"#).unwrap();
        config.migrate();
        assert_eq!(config.volumes[crate::music::MUSIC_NAME], 1.);
        assert_eq!(config.volumes["Ana"], 0.05, "gente não muda");
        // Escolhido baixo depois do equilíbrio, fica.
        config.volumes.insert(crate::music::MUSIC_NAME.into(), 0.05);
        let mut saved: Config =
            serde_json::from_value(serde_json::to_value(&config).unwrap()).unwrap();
        saved.migrate();
        assert_eq!(saved.volumes[crate::music::MUSIC_NAME], 0.05);
        // Acima de 10%, já era uma escolha.
        let mut config: Config = serde_json::from_str(r#"{"volumes":{"Peep Music":0.3}}"#).unwrap();
        config.migrate();
        assert_eq!(config.volumes[crate::music::MUSIC_NAME], 0.3);
        let mut config: Config = serde_json::from_str(r#"{"volumes":{"Peep Music":0}}"#).unwrap();
        config.migrate();
        assert_eq!(config.volumes[crate::music::MUSIC_NAME], 0.);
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
        assert!(config.servers.is_empty());
        assert!(config.sounds && config.notifications);
        assert_eq!(config.noise, Noise::Light);
    }

    #[test]
    fn the_old_single_server_file_becomes_a_list_keeping_volumes_and_name() {
        let dir = std::env::temp_dir().join(format!("peep-migra-{}", std::process::id()));
        let path = dir.join("config.json");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            &path,
            r#"{"apiUrl":"https://a.b","inviteSecret":"s","name":"Davi","muted":true,"volumes":{"Ana":0.4},"silenced":["Léo"],"webUrl":"https://w"}"#,
        )
        .unwrap();

        let config = Config::load(&path);
        assert_eq!(
            config.servers,
            [Server {
                api_url: "https://a.b".into(),
                invite_secret: "s".into(),
                name: String::new(),
            }]
        );
        assert!(config.ready() && config.muted);
        assert_eq!(config.name, "Davi");
        assert_eq!(config.volumes["Ana"], 0.4);
        assert_eq!(config.silenced, ["Léo"]);
        assert!(config.sounds && config.notifications);
        assert_eq!((config.mic.as_deref(), config.noise), (None, Noise::Light));
        // Arquivo de antes da coluna de câmeras: ligada, no canto de baixo à direita.
        assert!(config.fullscreen_cameras);
        assert_eq!(config.cameras_corner, Corner::BottomRight);

        config.save(&path).unwrap();
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        // O app atual segue lendo o servidor de onde sempre leu.
        assert_eq!(saved["apiUrl"], "https://a.b");
        assert_eq!(saved["inviteSecret"], "s");
        assert_eq!(saved["webUrl"], "https://w");
        assert_eq!(Config::load(&path), config);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_site_is_the_installed_web_url_or_the_api_origin() {
        let mut config: Config = serde_json::from_str(
            r#"{"apiUrl":"https://api.a.b","inviteSecret":"s","webUrl":"https://a.b/"}"#,
        )
        .unwrap();
        config.remember_current();
        config.add_server("http://127.0.0.1:8097/".into(), "2".into(), "");
        assert_eq!(config.site_of("https://api.a.b"), "https://a.b");
        assert_eq!(
            config.site_of("http://127.0.0.1:8097"),
            "http://127.0.0.1:8097"
        );
        assert_eq!(config.site_of("https://x.y/api"), "https://x.y");
        assert_eq!(
            config.api_of_site("https://A.B").as_deref(),
            Some("https://api.a.b")
        );
        assert_eq!(
            config.api_of_site("http://127.0.0.1:8097").as_deref(),
            Some("http://127.0.0.1:8097/")
        );
        assert_eq!(config.api_of_site("https://outro.site"), None);

        // Sem o servidor do instalador, o site dele não passa para o próximo da lista.
        config.switch_server("http://127.0.0.1:8097/");
        config.remove_server("https://api.a.b");
        assert_eq!(
            config.site_of("http://127.0.0.1:8097"),
            "http://127.0.0.1:8097"
        );
        assert_eq!(config.api_of_site("https://a.b"), None);
    }

    #[test]
    fn unknown_noise_value_falls_back_to_light() {
        let config: Config = serde_json::from_str(r#"{"noise":"maxima","name":"Davi"}"#).unwrap();
        assert_eq!((config.noise, config.name.as_str()), (Noise::Light, "Davi"));
        let config: Config = serde_json::from_str(r#"{"noise":"off"}"#).unwrap();
        assert_eq!(config.noise, Noise::Off);
    }

    #[test]
    fn unknown_corner_falls_back_to_bottom_right() {
        let config: Config = serde_json::from_str(r#"{"camerasCorner":"topLeft"}"#).unwrap();
        assert_eq!(config.cameras_corner, Corner::TopLeft);
        let config: Config = serde_json::from_str(r#"{"camerasCorner":"meio"}"#).unwrap();
        assert_eq!(config.cameras_corner, Corner::BottomRight);
    }

    #[test]
    fn servers_are_added_switched_and_removed_without_repeating_an_address() {
        let mut config = Config {
            api_url: "https://a.b".into(),
            invite_secret: "1".into(),
            ..Config::default()
        };
        config.remember_current();
        config.add_server("http://127.0.0.1:8097".into(), "2".into(), "");
        // O mesmo endereço, digitado de outro jeito: atualiza a chave em vez de repetir.
        config.add_server("HTTPS://A.B/".into(), "3".into(), "Turma");
        assert_eq!(config.servers[0].label(), "Turma");
        // O atual com chave nova: a que vale para as consultas troca junto.
        assert_eq!(config.invite_secret, "3");
        config.add_server("a.b".into(), "3".into(), "");
        assert_eq!(
            config.servers[0].label(),
            "Turma",
            "sem nome, fica o que havia"
        );
        let saved = |config: &Config| -> Vec<(String, String)> {
            let pairs = config.servers.iter();
            pairs
                .map(|s| (s.api_url.clone(), s.invite_secret.clone()))
                .collect()
        };
        assert_eq!(
            saved(&config),
            [
                ("https://a.b".into(), "3".into()),
                ("http://127.0.0.1:8097".into(), "2".into())
            ]
        );

        assert!(config.switch_server("http://127.0.0.1:8097"));
        assert_eq!(
            (config.api_url.as_str(), config.invite_secret.as_str()),
            ("http://127.0.0.1:8097", "2")
        );
        assert!(
            !config.switch_server("http://127.0.0.1:8097"),
            "já é o atual"
        );
        assert!(!config.switch_server("https://nao.salvo"));

        assert_eq!(config.servers[1].label(), "127.0.0.1:8097");
        assert!(config.name_current("Galera"));
        assert!(!config.name_current("Galera"));
        assert_eq!(config.servers[1].label(), "Galera");

        // O atual não sai da lista; os outros saem.
        config.remove_server("http://127.0.0.1:8097");
        assert_eq!(config.servers.len(), 2);
        config.remove_server("a.b");
        assert_eq!(
            saved(&config),
            [("http://127.0.0.1:8097".into(), "2".into())]
        );
    }
}
