//! O app antigo do Windows (Tauri) guardava servidor, chave e nome no localStorage do WebView2,
//! não no `config.json`. Na primeira abertura do app novo, sem arquivo, eles vêm de lá: quem
//! atualizou pelo app antigo abre o novo conectado.
//!
//! O localStorage do Chromium é um LevelDB. Gravações recentes ficam no `.log` sem compressão, em
//! registros `[1][tamanho da chave][chave][tamanho do valor][valor]`; a chave é
//! `_<origem>\0\1<nome>` e o valor começa com 1 (Latin-1) ou 0 (UTF-16). Blocos compactados (`.ldb`
//! com Snappy) não são lidos: aí a pessoa conecta de novo, como num app novo.

use std::path::Path;

const ORIGIN: &str = "_http://tauri.localhost\0\u{1}peep.";

/// Servidor, chave e nome que o app antigo guardou, os que achar.
#[derive(Debug, Default, PartialEq)]
pub struct Found {
    pub api_url: Option<String>,
    pub secret: Option<String>,
    pub name: Option<String>,
}

/// Lê a pasta `leveldb` do localStorage. Arquivos em ordem de nome: o `.log` mais novo por último,
/// e o último valor de cada chave vale.
pub fn read(dir: &Path) -> Found {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|ext| ext == "log" || ext == "ldb")
        })
        .collect();
    files.sort();
    let mut found = Found::default();
    for bytes in files.iter().filter_map(|path| std::fs::read(path).ok()) {
        // Um arquivo mais novo que apaga a chave também vale.
        let newer = |name: &str, old: &mut Option<String>| {
            if let Some(value) = last_value(&bytes, name) {
                *old = value;
            }
        };
        newer("apiUrl", &mut found.api_url);
        newer("secret", &mut found.secret);
        newer("name", &mut found.name);
    }
    found
}

/// O último registro de `peep.<name>` nestes bytes: `None` se não há nenhum, `Some(None)` se ele
/// apaga ou grava vazio.
fn last_value(bytes: &[u8], name: &str) -> Option<Option<String>> {
    let key = format!("{ORIGIN}{name}").into_bytes();
    let mut value = None;
    let mut from = 0;
    while let Some(at) = find(&bytes[from..], &key).map(|at| at + from) {
        from = at + key.len();
        // Antes da chave: o tipo do registro (1 grava, 0 apaga) e o tamanho dela num byte.
        if at < 2 || bytes[at - 1] as usize != key.len() {
            continue;
        }
        if bytes[at - 2] == 0 {
            value = Some(None);
            continue;
        }
        if bytes[at - 2] != 1 {
            continue;
        }
        let Some((length, start)) = varint(&bytes[from..]) else {
            continue;
        };
        let Some(raw) = bytes.get(from + start..from + start + length) else {
            continue;
        };
        value = Some(decode(raw).filter(|text| !text.trim().is_empty()));
    }
    value
}

fn decode(raw: &[u8]) -> Option<String> {
    let (&kind, text) = raw.split_first()?;
    match kind {
        1 => Some(text.iter().map(|&byte| byte as char).collect()),
        0 => {
            let units: Vec<u16> = text
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&pair| u16::from_le_bytes(pair))
                .collect();
            String::from_utf16(&units).ok()
        }
        _ => None,
    }
}

/// Um inteiro em varint do LevelDB e quantos bytes ele ocupou.
fn varint(bytes: &[u8]) -> Option<(usize, usize)> {
    let mut value = 0usize;
    for (index, &byte) in bytes.iter().take(5).enumerate() {
        value |= ((byte & 0x7f) as usize) << (7 * index);
        if byte & 0x80 == 0 {
            return Some((value, index + 1));
        }
    }
    None
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(tag: u8, name: &str, value: Option<&[u8]>) -> Vec<u8> {
        let key = format!("{ORIGIN}{name}").into_bytes();
        let mut out = vec![tag, key.len() as u8];
        out.extend(&key);
        if let Some(value) = value {
            out.push(value.len() as u8);
            out.extend(value);
        }
        out
    }

    #[test]
    fn reads_the_newest_value_of_each_key_in_latin1_and_utf16() {
        let mut log = b"\x00\x01\x02lixo".to_vec();
        log.extend(record(1, "secret", Some(b"\x01velha")));
        log.extend(record(1, "apiUrl", Some(b"\x01https://peep-api.exemplo")));
        log.extend(record(1, "secret", Some(b"\x01nova")));
        let name: Vec<u8> = std::iter::once(0)
            .chain("Léo".encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        log.extend(record(1, "name", Some(&name)));
        let last = |name| last_value(&log, name).flatten();
        assert_eq!(last("secret").as_deref(), Some("nova"));
        assert_eq!(last("apiUrl").as_deref(), Some("https://peep-api.exemplo"));
        assert_eq!(last("name").as_deref(), Some("Léo"));
    }

    #[test]
    fn a_deleted_or_empty_key_counts_as_missing() {
        let mut log = record(1, "secret", Some(b"\x01chave"));
        log.extend(record(0, "secret", None));
        assert_eq!(last_value(&log, "secret"), Some(None));
        assert_eq!(
            last_value(&record(1, "name", Some(b"\x01  ")), "name"),
            Some(None)
        );
        assert_eq!(last_value(b"nada aqui", "secret"), None);
    }
}
