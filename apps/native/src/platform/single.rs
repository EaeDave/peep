//! Uma instância só: abrir o Peep de novo mostra a janela do que já está rodando.
//!
//! No Linux o dono do nome `app.peep.Peep` no D-Bus de sessão é o app; no Windows, quem cria o
//! pipe `\\.\pipe\peep-<SID do usuário>`. Os dois somem sozinhos quando o processo cai.

use futures::StreamExt as _;
use futures::channel::mpsc::{self, UnboundedReceiver};

/// O que uma abertura nova pede à que já está rodando.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    /// Mostrar a janela. `activation_token` é o XDG_ACTIVATION_TOKEN de quem abriu: com ele o
    /// Wayland deixa a janela pegar o foco. `link` é o `peep://` com que o sistema abriu o app.
    Open {
        activation_token: Option<String>,
        link: Option<String>,
    },
}

impl Message {
    /// O pedido desta abertura.
    fn from_env(link: Option<&str>) -> Self {
        Self::Open {
            activation_token: std::env::var("XDG_ACTIVATION_TOKEN")
                .ok()
                .filter(|token| !token.trim().is_empty()),
            link: link.map(str::to_owned),
        }
    }

    /// O pedido como texto, o argumento do método no D-Bus e o conteúdo do pipe: o token e o
    /// link, um por linha; vazio é nada.
    fn encode(&self) -> String {
        let Self::Open {
            activation_token,
            link,
        } = self;
        let token = activation_token.as_deref().unwrap_or_default();
        match link {
            Some(link) => format!("{token}\n{link}"),
            None => token.to_owned(),
        }
    }

    fn decode(text: &str) -> Self {
        let (token, link) = text.split_once('\n').unwrap_or((text, ""));
        let some = |text: &str| Some(text.trim().to_owned()).filter(|text| !text.is_empty());
        Self::Open {
            activation_token: some(token),
            link: some(link),
        }
    }
}

pub enum Claim {
    /// Este processo é o app. As aberturas seguintes chegam por aqui.
    First(Incoming),
    /// Outro processo já é o app e recebeu o pedido de abrir.
    Second,
}

pub struct Incoming {
    messages: UnboundedReceiver<Message>,
    /// Enquanto vive, o nome no D-Bus é deste processo.
    #[cfg(target_os = "linux")]
    _bus: Option<zbus::Connection>,
}

impl Incoming {
    pub async fn next(&mut self) -> Option<Message> {
        self.messages.next().await
    }
}

#[cfg(target_os = "linux")]
const PATH: &str = "/app/peep/Peep";

/// Fica com a instância, ou entrega o pedido de abrir (com o `link`) à que já existe. Sem D-Bus
/// de sessão o app roda sem essa garantia.
#[cfg(target_os = "linux")]
pub fn claim(link: Option<&str>) -> Claim {
    use futures::executor::block_on;

    let (sender, messages) = mpsc::unbounded();
    let owned = block_on(async {
        // Sem isto o zbus pede o nome tomando-o de quem já tem e deixando tomar: a segunda
        // abertura roubaria o nome da primeira em vez de receber NameTaken.
        zbus::connection::Builder::session()?
            .allow_name_replacements(false)
            .replace_existing_names(false)
            .name(super::APP_ID)?
            .serve_at(PATH, Instance(sender))?
            .build()
            .await
    });
    match owned {
        Ok(bus) => Claim::First(Incoming {
            messages,
            _bus: Some(bus),
        }),
        Err(zbus::Error::NameTaken) => {
            let message = Message::from_env(link);
            let delivered = block_on(async {
                zbus::Connection::session()
                    .await?
                    .call_method(
                        Some(super::APP_ID),
                        PATH,
                        Some(super::APP_ID),
                        "Open",
                        &message.encode(),
                    )
                    .await
            });
            if let Err(error) = delivered {
                log::error!("o Peep já está aberto, mas não respondeu: {error}");
            }
            Claim::Second
        }
        Err(error) => {
            log::warn!("sem instância única (D-Bus de sessão): {error}");
            Claim::First(Incoming {
                messages,
                _bus: None,
            })
        }
    }
}

#[cfg(target_os = "linux")]
struct Instance(mpsc::UnboundedSender<Message>);

#[cfg(target_os = "linux")]
#[zbus::interface(name = "app.peep.Peep")]
impl Instance {
    fn open(&self, activation_token: String) {
        self.0
            .unbounded_send(Message::decode(&activation_token))
            .ok();
    }
}

/// Fica com a instância, ou entrega o pedido de abrir (com o `link`) à que já existe. Se o pipe
/// não sai por outro motivo, o app roda sem essa garantia.
#[cfg(windows)]
pub fn claim(link: Option<&str>) -> Claim {
    let (sender, messages) = mpsc::unbounded();
    match pipe::serve(sender) {
        Ok(()) => Claim::First(Incoming { messages }),
        Err(error) if error.raw_os_error() == Some(pipe::TAKEN) => {
            if let Err(error) = pipe::deliver(&Message::from_env(link)) {
                log::error!("o Peep já está aberto, mas não respondeu: {error}");
            }
            Claim::Second
        }
        Err(error) => {
            log::warn!("sem instância única (pipe): {error}");
            Claim::First(Incoming { messages })
        }
    }
}

#[cfg(windows)]
mod pipe {
    use std::fs::{File, OpenOptions};
    use std::io::{self, Read as _, Write as _};
    use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};

    use futures::channel::mpsc::UnboundedSender;
    use windows::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, HANDLE, HLOCAL, LocalFree,
    };
    use windows::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows::Win32::Security::{
        GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
        TokenUser,
    };
    use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_INBOUND};
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
        PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, WaitNamedPipeW,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
    use windows::core::{HSTRING, PWSTR};

    use super::Message;

    /// O erro de criar a primeira instância de um pipe que já existe.
    pub const TAKEN: i32 = ERROR_ACCESS_DENIED.0 as i32;

    /// Maior pedido aceito: um token de ativação e um link cabem com folga.
    const LIMIT: u64 = 4096;

    /// O nome do pipe do usuário `sid`. O SID, e não o nome, para não cruzar com outra conta.
    fn name(sid: &str) -> String {
        format!(r"\\.\pipe\peep-{sid}")
    }

    fn user_sid() -> windows::core::Result<String> {
        // SAFETY: cada ponteiro aponta para memória viva durante a chamada; `buffer` é de u64
        // para o TOKEN_USER ficar alinhado, e a string do SID é solta com LocalFree.
        unsafe {
            let mut token = HANDLE::default();
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
            // Fecha o token no fim.
            let _owned = OwnedHandle::from_raw_handle(token.0);
            let mut size = 0;
            // A primeira chamada só informa o tamanho e por isso falha.
            let _ = GetTokenInformation(token, TokenUser, None, 0, &mut size);
            let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
            GetTokenInformation(
                token,
                TokenUser,
                Some(buffer.as_mut_ptr().cast()),
                size,
                &mut size,
            )?;
            let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
            let mut text = PWSTR::null();
            ConvertSidToStringSidW(user.User.Sid, &mut text)?;
            let sid = text.to_string();
            LocalFree(Some(HLOCAL(text.0.cast())));
            Ok(sid?)
        }
    }

    /// Acesso só para o usuário deste processo, sem herdar permissões.
    struct Descriptor(PSECURITY_DESCRIPTOR);

    // SAFETY: é um bloco do LocalAlloc que ninguém mais usa; pode ser solto em outra thread.
    unsafe impl Send for Descriptor {}

    impl Descriptor {
        fn for_user(sid: &str) -> windows::core::Result<Self> {
            let mut descriptor = PSECURITY_DESCRIPTOR::default();
            // SAFETY: `descriptor` recebe um bloco que o Drop solta.
            unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    &HSTRING::from(format!("D:P(A;;GA;;;{sid})")),
                    SDDL_REVISION_1,
                    &mut descriptor,
                    None,
                )?
            };
            Ok(Self(descriptor))
        }
    }

    impl Drop for Descriptor {
        fn drop(&mut self) {
            // SAFETY: o bloco veio do LocalAlloc e só este Drop o solta.
            unsafe { LocalFree(Some(HLOCAL(self.0.0))) };
        }
    }

    fn create(name: &HSTRING, descriptor: &Descriptor, first: bool) -> io::Result<OwnedHandle> {
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0.0,
            bInheritHandle: false.into(),
        };
        let open_mode = if first {
            PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            PIPE_ACCESS_INBOUND
        };
        // SAFETY: `name` e `attributes` vivem durante a chamada.
        let handle = unsafe {
            CreateNamedPipeW(
                name,
                open_mode,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                0,
                LIMIT as u32,
                0,
                Some(&raw const attributes),
            )
        };
        if handle.is_invalid() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: o handle acabou de ser criado e passa a ter um dono só.
        Ok(unsafe { OwnedHandle::from_raw_handle(handle.0) })
    }

    /// Cria o pipe e o atende numa thread. Falha com `TAKEN` se outro processo já o criou.
    pub fn serve(messages: UnboundedSender<Message>) -> io::Result<()> {
        let sid = user_sid()?;
        let name = HSTRING::from(name(&sid));
        let descriptor = Descriptor::for_user(&sid)?;
        let mut current = create(&name, &descriptor, true)?;
        std::thread::Builder::new()
            .name("peep-instancia".into())
            .spawn(move || {
                loop {
                    // SAFETY: `current` é um pipe vivo deste processo.
                    let connected =
                        unsafe { ConnectNamedPipe(HANDLE(current.as_raw_handle()), None) };
                    if let Err(error) = connected
                        && error.code() != ERROR_PIPE_CONNECTED.to_hresult()
                    {
                        log::error!("pipe da instância única parou: {error}");
                        return;
                    }
                    // A próxima instância nasce antes de ler esta: o nome nunca fica livre.
                    let next = match create(&name, &descriptor, false) {
                        Ok(next) => next,
                        Err(error) => {
                            log::error!("pipe da instância única parou: {error}");
                            return;
                        }
                    };
                    let mut text = String::new();
                    if File::from(current)
                        .take(LIMIT)
                        .read_to_string(&mut text)
                        .is_ok()
                        && messages.unbounded_send(Message::decode(&text)).is_err()
                    {
                        return;
                    }
                    current = next;
                }
            })?;
        Ok(())
    }

    /// Entrega `message` ao processo que criou o pipe.
    pub fn deliver(message: &Message) -> io::Result<()> {
        let name = name(&user_sid()?);
        let open = || OpenOptions::new().write(true).open(&name);
        let mut pipe = match open() {
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) => {
                // Todas as instâncias ocupadas: espera uma ficar livre.
                // SAFETY: o nome vive durante a chamada.
                let _ = unsafe { WaitNamedPipeW(&HSTRING::from(&name), 2000) };
                open()?
            }
            result => result?,
        };
        // Quem foi aberto agora tem o direito de ir para a frente; passa para a primeira cópia,
        // senão o Windows só pisca o botão na barra.
        // SAFETY: sem ponteiros; falhar só deixa a janela sem vir para a frente.
        let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
        pipe.write_all(message.encode().as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_message_carries_the_activation_token_and_the_link_or_nothing() {
        let open = |token: Option<&str>, link: Option<&str>| Message::Open {
            activation_token: token.map(str::to_owned),
            link: link.map(str::to_owned),
        };
        let token = open(Some("kwin-42_TIME1234"), None);
        assert_eq!(token.encode(), "kwin-42_TIME1234");
        assert_eq!(Message::decode(&token.encode()), token);
        let none = open(None, None);
        assert_eq!(none.encode(), "");
        assert_eq!(Message::decode(""), none);
        // Um token vazio ou só de espaço não é token.
        assert_eq!(Message::decode(" \n"), none);
        let link = open(None, Some("peep://s/abc?api=x"));
        assert_eq!(Message::decode(&link.encode()), link);
        let both = open(Some("t"), Some("peep://s/abc?api=x"));
        assert_eq!(Message::decode(&both.encode()), both);
    }
}
