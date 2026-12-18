//! O que o chat sabe sem tela nem rede: mensagens, pacotes da sala, agrupamento, links e hora.

use std::ops::Range;
use std::time::Instant;

use gpui_kit::SharedString;
use serde::{Deserialize, Deserializer};

/// Limites da room-api (`apps/api/internal/chat/chat.go`).
pub const MAX_TEXT: usize = 2000;
pub const MAX_FILE: u64 = 100 << 20;

/// O tópico em que cada pessoa avisa que está digitando; nunca é guardado.
pub const TYPING_TOPIC: &str = "typing";

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct File {
    pub id: String,
    pub name: SharedString,
    #[serde(rename = "type")]
    pub mime: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Message {
    pub id: i64,
    pub author: SharedString,
    pub identity: String,
    #[serde(default)]
    pub text: SharedString,
    #[serde(default)]
    pub file: Option<File>,
    /// Milissegundos desde 1970.
    #[serde(deserialize_with = "millis")]
    pub at: i64,
    /// Quando chegou pela sala, de outra pessoa: só essa entra com movimento.
    #[serde(skip)]
    pub arrived: Option<Instant>,
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum Packet {
    Message(Message),
    Typing {
        on: bool,
        name: SharedString,
        identity: String,
    },
}

/// Lê um pacote de dados da sala; o que não é do chat volta `None`.
pub fn parse(payload: &[u8]) -> Option<Packet> {
    let packet = serde_json::from_slice(payload).ok()?;
    // O id do arquivo vira caminho de URL, e um pacote pode vir de qualquer pessoa da sala.
    if let Packet::Message(Message {
        file: Some(file), ..
    }) = &packet
        && !file.id.bytes().all(|byte| byte.is_ascii_alphanumeric())
    {
        return None;
    }
    Some(packet)
}

/// O aviso de "digitando" que sai daqui, no formato que o `parse` do outro lado lê.
pub fn typing_payload(on: bool, name: &str, identity: &str) -> Vec<u8> {
    serde_json::json!({ "on": on, "name": name, "identity": identity })
        .to_string()
        .into_bytes()
}

/// O que o servidor já confirmou, mais antigo primeiro e sem repetir id.
#[derive(Default)]
pub struct Log {
    pub messages: Vec<Message>,
    /// Mensagens de outras pessoas que chegaram com o painel fechado.
    pub unread: usize,
    visible: bool,
}

impl Log {
    /// Guarda a mensagem na ordem do id e devolve onde ela entrou; repetida não entra. `live` é a
    /// que chegou pela sala: o histórico e a resposta do próprio envio não contam como não lidas.
    pub fn insert(&mut self, message: Message, live: bool, me: &str) -> Option<usize> {
        let at = self
            .messages
            .binary_search_by_key(&message.id, |known| known.id)
            .err()?;
        if live && !self.visible && message.identity != me {
            self.unread += 1;
        }
        self.messages.insert(at, message);
        Some(at)
    }

    pub fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
        if visible {
            self.unread = 0;
        }
    }
}

/// Mensagens seguidas da mesma pessoa em menos de 5 minutos dividem um cabeçalho, como no web.
/// Cada lado é (identidade, hora em ms).
pub fn grouped(previous: (&str, i64), next: (&str, i64)) -> bool {
    // Fora de ordem (o servidor grava na ordem em que recebe) começa grupo novo, com a hora.
    previous.0 == next.0 && (0..5 * 60_000).contains(&(next.1 - previous.1))
}

/// Os trechos de `text` que são endereços http(s), em bytes. Só esses esquemas: o texto vem de
/// outra pessoa e o clique abre o que estiver ali.
pub fn links(text: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(start) = ["https://", "http://"]
        .iter()
        .filter_map(|scheme| text[from..].find(scheme))
        .min()
        .map(|at| at + from)
    {
        let rest = &text[start..];
        let mut url = &rest[..rest.find(char::is_whitespace).unwrap_or(rest.len())];
        from = start + url.len();
        // Pontuação colada no fim é da frase, não do endereço; o parêntese só sai se sobra.
        loop {
            let mut trimmed = url.trim_end_matches(['.', ',', ';', ':', '!', '?', '"', '\'']);
            if trimmed.ends_with(')') && trimmed.matches(')').count() > trimmed.matches('(').count()
            {
                trimmed = &trimmed[..trimmed.len() - 1];
            }
            if trimmed.len() == url.len() {
                break;
            }
            url = trimmed;
        }
        let glued = text[..start]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric);
        if !glued && !url.ends_with("://") {
            found.push(start..start + url.len());
        }
    }
    found
}

pub fn typing_label(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => format!("{one} está digitando…"),
        [one, other] => format!("{one} e {other} estão digitando…"),
        _ => "Várias pessoas estão digitando…".into(),
    }
}

/// O tipo que o servidor aceita para um arquivo com este nome; os outros ele recusa.
pub fn mime_for(name: &str) -> Option<&'static str> {
    let extension = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        _ => return None,
    })
}

pub fn size_label(bytes: u64) -> String {
    if bytes < 1 << 20 {
        format!("{} KB", bytes.div_ceil(1024))
    } else {
        format!("{:.1} MB", bytes as f64 / (1 << 20) as f64)
    }
}

/// A hora local de `at` (ms desde 1970), como "14:05".
pub fn clock(at: i64) -> String {
    let (hour, minute) = local_time(at.div_euclid(1000));
    format!("{hour:02}:{minute:02}")
}

#[cfg(unix)]
fn local_time(seconds: i64) -> (i32, i32) {
    let seconds = seconds as libc::time_t;
    // SAFETY: `tm` é só números, e o `localtime_r` escreve nele sem guardar o ponteiro.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&seconds, &mut tm);
        tm
    };
    (tm.tm_hour, tm.tm_min)
}

#[cfg(windows)]
fn local_time(seconds: i64) -> (i32, i32) {
    /// O `struct tm` do CRT do Windows.
    #[repr(C)]
    #[derive(Default)]
    struct Tm {
        sec: i32,
        min: i32,
        hour: i32,
        mday: i32,
        mon: i32,
        year: i32,
        wday: i32,
        yday: i32,
        isdst: i32,
    }
    unsafe extern "C" {
        fn _localtime64_s(tm: *mut Tm, time: *const i64) -> i32;
    }
    let mut tm = Tm::default();
    // SAFETY: os dois ponteiros valem durante a chamada, que só escreve em `tm`.
    unsafe { _localtime64_s(&mut tm, &seconds) };
    (tm.hour, tm.min)
}

/// A hora do servidor (RFC 3339, como o Go escreve) em ms desde 1970.
fn parse_at(text: &str) -> Option<i64> {
    let number = |range: Range<usize>| text.get(range)?.parse::<i64>().ok();
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    let rest = text.get(19..)?;
    let (fraction, zone) = rest.split_at(rest.find(['Z', '+', '-'])?);
    let millis = match fraction.strip_prefix('.') {
        Some(digits) => digits
            .bytes()
            .chain(std::iter::repeat(b'0'))
            .take(3)
            .try_fold(0, |millis, digit| {
                digit
                    .is_ascii_digit()
                    .then(|| millis * 10 + i64::from(digit - b'0'))
            })?,
        None if fraction.is_empty() => 0,
        None => return None,
    };
    let offset = if zone == "Z" {
        0
    } else {
        let minutes = number(20 + fraction.len()..22 + fraction.len())? * 60
            + number(23 + fraction.len()..25 + fraction.len())?;
        if zone.starts_with('-') {
            -minutes
        } else {
            minutes
        }
    };
    // Dias desde 1970 pelo calendário gregoriano (algoritmo de Howard Hinnant).
    let year = if month <= 2 { year - 1 } else { year };
    let (era, year_of_era) = (year.div_euclid(400), year.rem_euclid(400));
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    Some(((days * 24 + hour) * 60 + minute - offset) * 60_000 + second * 1000 + millis)
}

fn millis<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    let text = String::deserialize(deserializer)?;
    parse_at(&text).ok_or_else(|| serde::de::Error::custom("hora inválida"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(id: i64, identity: &str) -> Message {
        Message {
            id,
            author: identity.into(),
            identity: identity.into(),
            text: "oi".into(),
            file: None,
            at: 0,
            arrived: None,
        }
    }

    #[test]
    fn server_time_becomes_milliseconds() {
        assert_eq!(parse_at("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_at("2026-12-18T12:34:56.789012345Z"),
            Some(1_797_597_296_789)
        );
        assert_eq!(parse_at("2024-02-29T23:59:59.5Z"), Some(1_709_251_199_500));
        // O mesmo instante escrito em outro fuso.
        assert_eq!(
            parse_at("2026-12-18T09:34:56-03:00"),
            parse_at("2026-12-18T12:34:56Z")
        );
        assert_eq!(parse_at("ontem"), None);
        assert_eq!(parse_at("2026-12-18T12:34:56"), None);
    }

    #[test]
    fn room_packets_are_told_apart() {
        let chat = br#"{"id":7,"author":"Dudu","identity":"d1","text":"oi","file":{"id":"0a1b","name":"foto.png","type":"image/png","size":2048},"at":"2026-12-18T12:34:56.5Z"}"#;
        let Some(Packet::Message(message)) = parse(chat) else {
            panic!("mensagem não foi lida");
        };
        assert_eq!((message.id, message.text.as_ref()), (7, "oi"));
        assert_eq!(message.at, 1_797_597_296_500);
        assert_eq!(message.file.unwrap().mime, "image/png");

        // Só arquivo: o servidor omite o texto.
        let only_text_missing = br#"{"id":8,"author":"Dudu","identity":"d1","file":{"id":"0a1b","name":"v.mp4","type":"video/mp4","size":1},"at":"2026-12-18T12:34:56Z"}"#;
        assert!(matches!(parse(only_text_missing), Some(Packet::Message(m)) if m.text.is_empty()));

        assert_eq!(
            parse(&typing_payload(true, "Léo", "l1")),
            Some(Packet::Typing {
                on: true,
                name: "Léo".into(),
                identity: "l1".into()
            })
        );
    }

    #[test]
    fn packets_that_are_not_chat_are_ignored() {
        assert_eq!(parse(b""), None);
        assert_eq!(parse(b"\xff\xfe"), None);
        assert_eq!(parse(br#"{"kind":"stats","fps":60}"#), None);
        assert_eq!(parse(br#"[1,2,3]"#), None);
        // Mensagem sem hora legível.
        assert_eq!(
            parse(br#"{"id":1,"author":"a","identity":"a","text":"x","at":"agora"}"#),
            None
        );
        // Id de arquivo que sairia do caminho /files/{id}.
        assert_eq!(
            parse(
                br#"{"id":1,"author":"a","identity":"a","file":{"id":"../rooms","name":"x.png","type":"image/png","size":1},"at":"2026-12-18T12:34:56Z"}"#
            ),
            None
        );
    }

    #[test]
    fn log_keeps_id_order_and_drops_repeats() {
        let mut log = Log::default();
        assert_eq!(log.insert(message(5, "a"), false, "eu"), Some(0));
        assert_eq!(log.insert(message(9, "a"), false, "eu"), Some(1));
        // O histórico recarregado traz uma que a sala não entregou.
        assert_eq!(log.insert(message(7, "a"), false, "eu"), Some(1));
        assert_eq!(log.insert(message(7, "a"), true, "eu"), None);
        let ids: Vec<_> = log.messages.iter().map(|m| m.id).collect();
        assert_eq!(ids, [5, 7, 9]);
    }

    #[test]
    fn unread_counts_what_others_sent_while_hidden() {
        let mut log = Log::default();
        log.insert(message(1, "ana"), false, "eu");
        assert_eq!(log.unread, 0, "histórico não é novidade");
        log.insert(message(2, "ana"), true, "eu");
        log.insert(message(3, "eu"), true, "eu");
        log.insert(message(2, "ana"), true, "eu");
        assert_eq!(log.unread, 1, "a minha e a repetida não contam");

        log.set_visible(true);
        assert_eq!(log.unread, 0);
        log.insert(message(4, "ana"), true, "eu");
        assert_eq!(log.unread, 0, "com o painel aberto já foi vista");

        log.set_visible(false);
        log.insert(message(5, "ana"), true, "eu");
        assert_eq!(log.unread, 1);
    }

    #[test]
    fn same_author_within_five_minutes_shares_the_header() {
        let minute = 60_000;
        assert!(grouped(("ana", 0), ("ana", 5 * minute - 1)));
        assert!(!grouped(("ana", 0), ("ana", 5 * minute)));
        assert!(!grouped(("ana", 0), ("léo", minute)));
        assert!(!grouped(("ana", minute), ("ana", 0)));
    }

    #[test]
    fn links_are_found_without_the_sentence_punctuation() {
        let found = |text: &'static str| -> Vec<&'static str> {
            links(text).into_iter().map(|range| &text[range]).collect()
        };
        assert_eq!(
            found("olha https://peep.dev/a?b=1, e http://x.io."),
            ["https://peep.dev/a?b=1", "http://x.io"]
        );
        assert_eq!(
            found("(https://pt.wikipedia.org/wiki/Rush_(banda))"),
            ["https://pt.wikipedia.org/wiki/Rush_(banda)"]
        );
        assert_eq!(found("é: https://ação.com/ção!"), ["https://ação.com/ção"]);
        assert_eq!(found("linha\nhttps://a.b\nfim"), ["https://a.b"]);
        assert!(found("sem link, nem file:///etc/passwd nem javascript:alert(1)").is_empty());
        assert!(found("https:// xhttps://colado.com").is_empty());
    }

    #[test]
    fn typing_names_one_two_or_many() {
        assert_eq!(typing_label(&[]), "");
        assert_eq!(typing_label(&["Ana"]), "Ana está digitando…");
        assert_eq!(typing_label(&["Ana", "Léo"]), "Ana e Léo estão digitando…");
        assert_eq!(
            typing_label(&["Ana", "Léo", "Bia"]),
            "Várias pessoas estão digitando…"
        );
    }

    #[test]
    fn only_images_and_videos_have_a_type_to_send() {
        assert_eq!(mime_for("Foto.JPG"), Some("image/jpeg"));
        assert_eq!(mime_for("clipe.final.mov"), Some("video/quicktime"));
        assert_eq!(mime_for("notas.txt"), None);
        assert_eq!(mime_for("png"), None);
        assert_eq!(size_label(1), "1 KB");
        assert_eq!(size_label(2048), "2 KB");
        assert_eq!(size_label(5 << 19), "2.5 MB");
    }
}
