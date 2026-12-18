//! O link de uma sala privada, nas duas formas: a do site (`{site}/s/{link}`), que a pessoa
//! compartilha, e a que o site abre no app (`peep://s/{link}?api=...&web=...`).

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoomLink {
    /// O segredo da sala, que vai em `POST {api}/invites/{link}/join`.
    pub link: String,
    /// A room-api; o link do site não diz qual é.
    pub api: Option<String>,
    /// O site: a origem do link do site, ou o `web` do link do app.
    pub web: Option<String>,
}

/// Lê um link colado ou recebido do sistema; `None` se não é link de sala.
pub fn parse(text: &str) -> Option<RoomLink> {
    let text = text.trim();
    if let Some(rest) = text.strip_prefix("peep://s/") {
        let (link, query) = rest.split_once('?').unwrap_or((rest, ""));
        let (mut api, mut web) = (None, None);
        for pair in query.split('&').filter(|pair| !pair.is_empty()) {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let slot = match key {
                "api" => &mut api,
                "web" => &mut web,
                _ => continue,
            };
            *slot = Some(base(&decode(value)?)?.to_owned());
        }
        let link = valid(link.trim_end_matches('/'))?;
        return Some(RoomLink { link, api, web });
    }
    let origin = origin(text);
    if !(origin.starts_with("https://") || origin.starts_with("http://")) {
        return None;
    }
    let path = text[origin.len()..].split(['?', '#']).next()?;
    let link = valid(path.strip_prefix("/s/")?.trim_end_matches('/'))?;
    Some(RoomLink {
        link,
        api: None,
        web: Some(origin.to_owned()),
    })
}

/// O link do site, o que se compartilha.
pub fn web(site: &str, link: &str) -> String {
    format!("{}/s/{link}", site.trim_end_matches('/'))
}

/// `https://host:porta` de um endereço, sem caminho.
pub fn origin(url: &str) -> &str {
    let start = url.find("://").map_or(0, |at| at + 3);
    let end = url[start..]
        .find(['/', '?', '#'])
        .map_or(url.len(), |at| start + at);
    &url[..end]
}

/// Um endereço http(s) sem a barra do fim.
fn base(url: &str) -> Option<&str> {
    let url = url.trim_end_matches('/');
    let host = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    (!host.is_empty() && !url.contains(char::is_whitespace)).then_some(url)
}

/// O formato do contrato: `[A-Za-z0-9_-]{22,64}`.
fn valid(link: &str) -> Option<String> {
    let ok = (22..=64).contains(&link.len())
        && link
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    ok.then(|| link.to_owned())
}

/// Tira o `%XX` de um parâmetro da URL.
fn decode(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.bytes();
    while let Some(byte) = rest.next() {
        bytes.push(match byte {
            b'%' => {
                let hex = [rest.next()?, rest.next()?];
                u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?
            }
            b'+' => b' ',
            byte => byte,
        });
    }
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINK: &str = "Qm9vYXNhbGFwcml2YWRhX2xpbmtfMTIz";

    #[test]
    fn the_app_link_carries_the_api_and_the_site() {
        let found = parse(&format!(
            "peep://s/{LINK}?api=https%3A%2F%2Fpeep-api.exemplo.com%2F&web=https%3a%2f%2fpeep.exemplo.com"
        ))
        .unwrap();
        assert_eq!(
            found,
            RoomLink {
                link: LINK.into(),
                api: Some("https://peep-api.exemplo.com".into()),
                web: Some("https://peep.exemplo.com".into()),
            }
        );
        // Sem `web` (o site antigo), e com a barra que alguns navegadores põem antes do `?`.
        let found = parse(&format!(
            "peep://s/{LINK}/?api=http%3A%2F%2F127.0.0.1%3A8097"
        ))
        .unwrap();
        assert_eq!(found.api.as_deref(), Some("http://127.0.0.1:8097"));
        assert_eq!(found.web, None);
    }

    #[test]
    fn the_site_link_says_only_the_site() {
        let found = parse(&format!(" https://peep.exemplo.com/s/{LINK}/ \n")).unwrap();
        assert_eq!(found.link, LINK);
        assert_eq!(found.api, None);
        assert_eq!(found.web.as_deref(), Some("https://peep.exemplo.com"));
        let local = parse(&format!("http://localhost:5173/s/{LINK}?x=1#y")).unwrap();
        assert_eq!(local.web.as_deref(), Some("http://localhost:5173"));
        assert_eq!(
            web("https://peep.exemplo.com/", LINK),
            format!("https://peep.exemplo.com/s/{LINK}")
        );
    }

    #[test]
    fn anything_else_is_not_a_room_link() {
        for bad in [
            "",
            "KJ7-29F",
            "peep://s/curto?api=https%3A%2F%2Fa.b",
            &format!("peep://s/{LINK}!?api=https%3A%2F%2Fa.b"),
            &format!("peep://s/{LINK}?api=ftp%3A%2F%2Fa.b"),
            &format!("peep://s/{LINK}?api=https%3A%2F%2F"),
            &format!("peep://s/{LINK}?api=%ZZ"),
            &format!("peep://s/{LINK}?api=https%3A%2F%2Fa.b%20c"),
            &format!("peep://x/{LINK}"),
            &format!("https://peep.exemplo.com/x/{LINK}"),
            &format!("https://peep.exemplo.com/s/{LINK}/mais"),
            &format!("ftp://peep.exemplo.com/s/{LINK}"),
            &format!("peep.exemplo.com/s/{LINK}"),
            &format!("https://peep.exemplo.com/s/{}", "a".repeat(65)),
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn origin_drops_the_path() {
        assert_eq!(origin("https://a.b:8080/api/x"), "https://a.b:8080");
        assert_eq!(origin("http://a.b?x"), "http://a.b");
        assert_eq!(origin("https://a.b"), "https://a.b");
    }
}
