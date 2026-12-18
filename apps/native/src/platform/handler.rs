//! O sistema abre os links `peep://` no app: o site manda quem clica num link de sala para cá.
//!
//! No Linux, o `peep.desktop` instalado ganha o tipo `x-scheme-handler/peep` e o `%u` no Exec, e
//! vira o padrão desse tipo. No Windows, a chave `peep` do usuário em `Software\Classes`.

/// Registra o app para os links `peep://`. Barato quando já está registrado; um build de
/// desenvolvimento (que não é o instalado) não mexe em nada.
#[cfg(target_os = "linux")]
pub fn register() {
    use std::process::Command;

    let Some(path) = desktop_file(std::env::var_os("XDG_DATA_HOME"), std::env::home_dir()) else {
        return;
    };
    let (Ok(desktop), Ok(exe)) = (std::fs::read_to_string(&path), std::env::current_exe()) else {
        return;
    };
    if !runs(&desktop, &exe, std::env::home_dir().as_deref()) {
        return;
    }
    if let Some(changed) = rewrite(&desktop, &exec_path(&exe.to_string_lossy())) {
        // Grava ao lado e troca: o menu de apps nunca lê o arquivo pela metade.
        let partial = path.with_extension("desktop.novo");
        let written =
            std::fs::write(&partial, changed).and_then(|()| std::fs::rename(&partial, &path));
        if let Err(error) = written {
            log::warn!("links peep://: {error}");
            return;
        }
    }
    const TYPE: &str = "x-scheme-handler/peep";
    let current = Command::new("xdg-mime")
        .args(["query", "default", TYPE])
        .output();
    match current {
        Ok(out) if String::from_utf8_lossy(&out.stdout).trim() == "peep.desktop" => {}
        Ok(_) => {
            let set = Command::new("xdg-mime")
                .args(["default", "peep.desktop", TYPE])
                .status();
            if !set.is_ok_and(|status| status.success()) {
                log::warn!("links peep://: xdg-mime default falhou");
            }
        }
        // Sem xdg-utils o arquivo .desktop já basta para a maioria dos ambientes.
        Err(error) => log::warn!("links peep://: sem xdg-mime ({error})"),
    }
}

/// O `peep.desktop` que o instalador põe em `$XDG_DATA_HOME/applications`.
#[cfg(target_os = "linux")]
fn desktop_file(
    data_home: Option<std::ffi::OsString>,
    home: Option<std::path::PathBuf>,
) -> Option<std::path::PathBuf> {
    use std::path::PathBuf;
    let dir = data_home
        // Vazia ou relativa vale como ausente, como manda a especificação do XDG.
        .filter(|dir| PathBuf::from(dir).is_absolute())
        .map(PathBuf::from)
        .or_else(|| Some(home?.join(".local/share")))?;
    Some(dir.join("applications").join("peep.desktop"))
}

/// O caminho como programa do Exec: sem aspas quando não precisa, porque o `xdg-mime` (e o
/// `xdg-open` que vem dele) não as entende e acharia o app quebrado.
#[cfg(target_os = "linux")]
fn exec_path(path: &str) -> String {
    let plain = path
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"/._-+".contains(&b));
    if plain {
        path.to_owned()
    } else {
        super::autostart::exec_arg(path)
    }
}

/// Se o Exec do `desktop` abre este executável. Um build de desenvolvimento não toma o lugar do
/// app instalado.
#[cfg(target_os = "linux")]
fn runs(desktop: &str, exe: &std::path::Path, home: Option<&std::path::Path>) -> bool {
    use std::path::PathBuf;
    let Some(program) = entry(desktop)
        .find_map(|line| line.strip_prefix("Exec="))
        .and_then(program)
    else {
        return false;
    };
    let same =
        |path: &PathBuf| path.exists() && path.canonicalize().ok() == exe.canonicalize().ok();
    if program.contains('/') {
        return same(&PathBuf::from(&program));
    }
    let on_path = std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join(&program))
            .find(|path| path.is_file())
    });
    // O `Exec=peep` do instalador antigo, com `~/.local/bin` fora do PATH do app.
    let installed = home.map(|home| home.join(".local/bin").join(&program));
    on_path.iter().chain(&installed).any(same)
}

/// As linhas da seção `[Desktop Entry]`.
#[cfg(target_os = "linux")]
fn entry(desktop: &str) -> impl Iterator<Item = &str> {
    desktop
        .lines()
        .skip_while(|line| line.trim() != "[Desktop Entry]")
        .skip(1)
        .take_while(|line| !line.starts_with('['))
}

/// O Exec dividido em programa (como está escrito, com aspas e escapes) e o resto da linha.
/// No arquivo, o escape dentro das aspas vem dobrado: `\\"` é uma aspa do caminho.
#[cfg(target_os = "linux")]
fn split_exec(exec: &str) -> (&str, &str) {
    let exec = exec.trim_start();
    let bytes = exec.as_bytes();
    let end = if bytes.first() == Some(&b'"') {
        let mut at = 1;
        loop {
            match bytes.get(at) {
                None => break exec.len(),
                Some(b'"') => break at + 1,
                // Os caracteres escapados são todos ASCII: o salto não cai no meio de um.
                Some(b'\\') if bytes.get(at + 1) == Some(&b'\\') => at += 3,
                Some(_) => at += 1,
            }
        }
    } else {
        exec.find(char::is_whitespace).unwrap_or(exec.len())
    };
    exec.split_at(end.min(exec.len()))
}

/// O programa do Exec, sem as aspas e os escapes (o inverso de `autostart::exec_arg`).
#[cfg(target_os = "linux")]
fn program(exec: &str) -> Option<String> {
    let exec = split_exec(exec).0.replace("\\\\", "\\");
    let Some(quoted) = exec.strip_prefix('"') else {
        return Some(exec).filter(|exec| !exec.is_empty());
    };
    let mut out = String::new();
    let mut chars = quoted.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.push(chars.next()?),
            '"' => return Some(out),
            c => out.push(c),
        }
    }
    None
}

/// O `desktop` com o Exec abrindo `exec` e terminando em `%u` (os outros argumentos ficam), e o
/// tipo dos links; `None` quando já está assim.
#[cfg(target_os = "linux")]
fn rewrite(desktop: &str, exec: &str) -> Option<String> {
    const TYPE: &str = "x-scheme-handler/peep;";
    let mut out = String::with_capacity(desktop.len() + 64);
    let (mut inside, mut typed) = (false, false);
    for line in desktop.lines() {
        if line.starts_with('[') {
            if inside && !typed {
                out.push_str(&format!("MimeType={TYPE}\n"));
                typed = true;
            }
            inside = line.trim() == "[Desktop Entry]";
        }
        if inside && let Some(old) = line.strip_prefix("Exec=") {
            let rest = split_exec(old).1.replace("%U", "%u");
            let url = rest.split_whitespace().any(|arg| arg == "%u");
            out.push_str(&format!(
                "Exec={exec}{rest}{}\n",
                if url { "" } else { " %u" }
            ));
        } else if inside && let Some(types) = line.strip_prefix("MimeType=") {
            typed = true;
            out.push_str(line);
            if !types.split(';').any(|kind| kind == &TYPE[..TYPE.len() - 1]) {
                if !types.is_empty() && !types.ends_with(';') {
                    out.push(';');
                }
                out.push_str(TYPE);
            }
            out.push('\n');
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    if inside && !typed {
        out.push_str(&format!("MimeType={TYPE}\n"));
    }
    (out != desktop).then_some(out)
}

/// Registra o app para os links `peep://` na conta do usuário, sem administrador.
#[cfg(windows)]
pub fn register() {
    // Um build de desenvolvimento não toma o lugar do app instalado.
    if cfg!(debug_assertions) {
        return;
    }
    if let Err(error) = write_keys() {
        log::warn!("links peep://: {error}");
    }
}

#[cfg(windows)]
fn write_keys() -> std::io::Result<()> {
    let exe = std::env::current_exe()?;
    let wanted = format!("\"{}\" \"%1\"", exe.display());
    let classes = windows_registry::CURRENT_USER.create(r"Software\Classes\peep")?;
    let command = classes.create(r"shell\open\command")?;
    if command
        .get_string("")
        .is_ok_and(|current| current == wanted)
    {
        return Ok(());
    }
    classes.set_string("", "URL:Peep")?;
    classes.set_string("URL Protocol", "")?;
    command.set_string("", &wanted)?;
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    const SHIPPED: &str = "[Desktop Entry]\nType=Application\nName=Peep\nExec=peep\nIcon=peep\n\
                           Terminal=false\nCategories=Network;AudioVideo;Chat;\n";

    #[test]
    fn the_desktop_file_gets_the_link_type_and_the_url_once() {
        let exec = "\"/home/ana/.local/bin/peep\"";
        let changed = rewrite(SHIPPED, exec).unwrap();
        assert_eq!(
            changed,
            "[Desktop Entry]\nType=Application\nName=Peep\n\
             Exec=\"/home/ana/.local/bin/peep\" %u\nIcon=peep\nTerminal=false\n\
             Categories=Network;AudioVideo;Chat;\nMimeType=x-scheme-handler/peep;\n"
        );
        // Já registrado: nada a gravar.
        assert_eq!(rewrite(&changed, exec), None);
        // Outro caminho (o app mudou de lugar): só o Exec troca, o tipo não repete.
        let moved = rewrite(&changed, "/opt/peep").unwrap();
        assert!(moved.contains("Exec=/opt/peep %u\n"));
        assert_eq!(moved.matches("x-scheme-handler/peep").count(), 1);
    }

    #[test]
    fn other_types_and_sections_are_kept() {
        let desktop = "[Desktop Entry]\nExec=peep %U\nMimeType=text/plain\n\
                       [Desktop Action Nova]\nExec=peep --nova\n";
        let changed = rewrite(desktop, "peep").unwrap();
        assert_eq!(
            changed,
            "[Desktop Entry]\nExec=peep %u\nMimeType=text/plain;x-scheme-handler/peep;\n\
             [Desktop Action Nova]\nExec=peep --nova\n"
        );
        assert_eq!(rewrite(&changed, "peep"), None);
        // O que a pessoa pôs no Exec fica; só o programa e o `%u` do fim mudam.
        let edited = "[Desktop Entry]\nExec=\"/opt/meus apps/peep\" --background\n";
        let changed = rewrite(edited, "/usr/bin/peep").unwrap();
        assert!(
            changed.contains("Exec=/usr/bin/peep --background %u\n"),
            "{changed}"
        );
        assert_eq!(rewrite(&changed, "/usr/bin/peep"), None);
        // Sem tipo, ele entra no fim da seção principal, antes da próxima.
        let changed = rewrite(
            "[Desktop Entry]\nExec=peep\n[Desktop Action Nova]\n",
            "peep",
        );
        assert_eq!(
            changed.as_deref(),
            Some(
                "[Desktop Entry]\nExec=peep %u\nMimeType=x-scheme-handler/peep;\n\
                 [Desktop Action Nova]\n"
            )
        );
    }

    #[test]
    fn exec_quotes_the_path_only_when_it_must() {
        assert_eq!(
            exec_path("/home/ana/.local/bin/peep"),
            "/home/ana/.local/bin/peep"
        );
        assert_eq!(exec_path("/opt/meus apps/peep"), "\"/opt/meus apps/peep\"");
    }

    #[test]
    fn exec_program_is_read_back_from_quotes_and_escapes() {
        assert_eq!(program("peep %u").as_deref(), Some("peep"));
        assert_eq!(
            program(&super::super::autostart::exec_arg("/opt/meus apps/pe$ep")).as_deref(),
            Some("/opt/meus apps/pe$ep")
        );
        assert_eq!(program("\"/a/b\" %u").as_deref(), Some("/a/b"));
        assert_eq!(program("\"/a/b"), None);
        assert_eq!(program("\"/a b\" --x %u").as_deref(), Some("/a b"));
        assert_eq!(split_exec(r#""/a \\" b" %u"#), (r#""/a \\" b""#, " %u"));
        assert_eq!(
            program(&super::super::autostart::exec_arg("/a \"b\"")).as_deref(),
            Some("/a \"b\"")
        );
        assert_eq!(split_exec("peep"), ("peep", ""));
    }

    #[test]
    fn only_the_installed_executable_registers() {
        let dir = std::env::temp_dir().join(format!("peep-handler-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("peep");
        std::fs::write(&exe, "").unwrap();
        let desktop = format!("[Desktop Entry]\nExec=\"{}\" %u\n", exe.display());
        assert!(runs(&desktop, &exe, None));
        assert!(!runs(&desktop, &dir.join("outro"), None));
        assert!(!runs("[Desktop Entry]\nExec=/nao/existe\n", &exe, None));
        // `Exec=peep` sem caminho vale para o `~/.local/bin/peep`, mesmo fora do PATH.
        let bin = dir.join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let installed = bin.join("peep-handler-teste");
        std::fs::write(&installed, "").unwrap();
        let bare = "[Desktop Entry]\nExec=peep-handler-teste\n";
        assert!(runs(bare, &installed, Some(&dir)));
        assert!(!runs(bare, &exe, Some(&dir)));
        assert!(!runs(bare, &installed, None));
        assert_eq!(
            desktop_file(Some("/tmp/dados".into()), None),
            Some("/tmp/dados/applications/peep.desktop".into())
        );
        assert_eq!(
            desktop_file(Some("".into()), Some("/home/ana".into())),
            Some("/home/ana/.local/share/applications/peep.desktop".into())
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
