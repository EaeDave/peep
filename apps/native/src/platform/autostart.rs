//! Iniciar com o sistema: o app sobe já na bandeja (`--background`).

use std::io;
#[cfg(target_os = "linux")]
use std::{
    env,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

/// Se o app está marcado para iniciar com o sistema.
#[cfg(target_os = "linux")]
pub fn enabled() -> bool {
    entry().is_some_and(|path| path.exists())
}

/// Marca ou desmarca o app para iniciar com o sistema, apontando para este executável.
#[cfg(target_os = "linux")]
pub fn set(on: bool) -> io::Result<()> {
    let path = entry().ok_or(io::ErrorKind::NotFound)?;
    if on {
        write(&path, &env::current_exe()?.to_string_lossy())
    } else {
        remove(&path)
    }
}

#[cfg(target_os = "linux")]
fn write(path: &Path, exe: &str) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(path, desktop_entry(exe))
}

#[cfg(target_os = "linux")]
fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// O arquivo do início automático do XDG.
#[cfg(target_os = "linux")]
fn entry() -> Option<PathBuf> {
    entry_in(env::var_os("XDG_CONFIG_HOME"), env::home_dir())
}

#[cfg(target_os = "linux")]
fn entry_in(config_home: Option<OsString>, home: Option<PathBuf>) -> Option<PathBuf> {
    let dir = config_home
        // Vazia ou relativa vale como ausente, como manda a especificação do XDG.
        .filter(|dir| PathBuf::from(dir).is_absolute())
        .map(PathBuf::from)
        .or_else(|| Some(home?.join(".config")))?;
    Some(dir.join("autostart").join("peep.desktop"))
}

#[cfg(target_os = "linux")]
fn desktop_entry(exe: &str) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=Peep\nExec={} --background\n\
         X-GNOME-Autostart-enabled=true\n",
        exec_arg(exe)
    )
}

/// `path` como argumento do Exec. A especificação aplica dois escapes, o do argumento entre aspas
/// e o dos valores de texto, por isso uma barra invertida vira quatro.
#[cfg(target_os = "linux")]
pub(super) fn exec_arg(path: &str) -> String {
    let mut quoted = String::from("\"");
    for c in path.chars() {
        match c {
            '"' | '`' | '$' | '\\' => quoted.extend(['\\', c]),
            '%' => quoted.push_str("%%"),
            _ => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted.replace('\\', "\\\\")
}

#[cfg(windows)]
const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// Se o app está marcado para iniciar com o sistema.
#[cfg(windows)]
pub fn enabled() -> bool {
    windows_registry::CURRENT_USER
        .open(RUN)
        .and_then(|key| key.get_string("Peep"))
        .is_ok()
}

/// Marca ou desmarca o app para iniciar com o sistema, apontando para este executável.
#[cfg(windows)]
pub fn set(on: bool) -> io::Result<()> {
    use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;

    let key = windows_registry::CURRENT_USER.create(RUN)?;
    if on {
        let exe = std::env::current_exe()?;
        key.set_string("Peep", format!("\"{}\" --background", exe.display()))?;
        return Ok(());
    }
    match key.remove_value("Peep") {
        Err(error) if error.code() == ERROR_FILE_NOT_FOUND.to_hresult() => Ok(()),
        result => Ok(result?),
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn entry_lives_in_xdg_config_home_or_in_the_home_config() {
        let home = Some(PathBuf::from("/home/ana"));
        assert_eq!(
            entry_in(Some("/tmp/conf".into()), home.clone()),
            Some(PathBuf::from("/tmp/conf/autostart/peep.desktop"))
        );
        assert_eq!(
            entry_in(Some("".into()), home.clone()),
            Some(PathBuf::from("/home/ana/.config/autostart/peep.desktop"))
        );
        assert_eq!(
            entry_in(Some("conf".into()), home.clone()),
            Some(PathBuf::from("/home/ana/.config/autostart/peep.desktop"))
        );
        assert_eq!(
            entry_in(None, home),
            Some(PathBuf::from("/home/ana/.config/autostart/peep.desktop"))
        );
        assert_eq!(entry_in(None, None), None);
    }

    #[test]
    fn entry_starts_this_executable_in_the_background() {
        assert_eq!(
            desktop_entry("/home/ana/.local/bin/peep"),
            "[Desktop Entry]\nType=Application\nName=Peep\n\
             Exec=\"/home/ana/.local/bin/peep\" --background\n\
             X-GNOME-Autostart-enabled=true\n"
        );
    }

    #[test]
    fn exec_quotes_spaces_and_escapes_twice() {
        assert_eq!(exec_arg("/opt/meus apps/peep"), "\"/opt/meus apps/peep\"");
        // Exemplos da própria especificação: `\` vira `\\\\` e `$` vira `\\$`.
        assert_eq!(exec_arg(r"/a\b$c"), r#""/a\\\\b\\$c""#);
        assert_eq!(exec_arg("/100%/peep"), "\"/100%%/peep\"");
    }

    #[test]
    fn toggling_writes_and_removes_the_entry() {
        // Um XDG_CONFIG_HOME só deste teste, sem mexer no ambiente do processo de testes.
        let config = env::temp_dir().join(format!("peep-autostart-{}", std::process::id()));
        let path = entry_in(Some(config.clone().into()), None).unwrap();
        write(&path, "/usr/bin/peep").unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            desktop_entry("/usr/bin/peep")
        );
        remove(&path).unwrap();
        assert!(!path.exists());
        // Desmarcar o que já está desmarcado não é erro.
        remove(&path).unwrap();
        fs::remove_dir_all(config).unwrap();
    }
}
