import {
  useEffect,
  useRef,
  useState,
  type FormEvent,
  type ReactNode,
} from "react";
import { createRoot } from "react-dom/client";
import {
  groupRooms,
  initials,
  people,
  since,
  type Person,
  type Room,
} from "./logic";

// The session lives only in this tab (sessionStorage): closing it logs out.
const KEY = "peep.adminToken";
type Session = { token: string; apiUrl: string };

function savedSession(): Session | null {
  try {
    const s = JSON.parse(sessionStorage.getItem(KEY) ?? "null");
    return s?.token ? s : null;
  } catch {
    return null;
  }
}

// The API's error texts, as the admin should read them.
const messages: Record<string, string> = {
  "invalid credentials": "Usuário ou senha incorretos",
  "rate limited": "Muitas tentativas, aguarde um minuto",
  "room not found": "Sala não encontrada",
  "participant not found": "Essa pessoa não está mais na sala",
  "room name already in use": "Já existe uma sala com esse nome",
  "room name must be 1-32 characters without control characters":
    "Nome inválido: de 1 a 32 caracteres",
  "livekit unavailable": "Servidor de chamadas indisponível",
};

class Expired extends Error {}

async function request<T>(
  apiUrl: string,
  token: string,
  method: string,
  path: string,
  body?: unknown,
): Promise<T> {
  let res: Response;
  try {
    res = await fetch(apiUrl + path, {
      method,
      headers: {
        ...(token ? { Authorization: `Bearer ${token}` } : {}),
        ...(body ? { "Content-Type": "application/json" } : {}),
      },
      body: body ? JSON.stringify(body) : undefined,
    });
  } catch {
    throw new Error("Sem conexão com a API");
  }
  if (res.ok) return res.status === 204 ? (undefined as T) : res.json();
  if (res.status === 401 && token)
    throw new Expired("Sessão expirada, entre de novo");
  if (res.status === 404 && path === "/admin/login")
    throw new Error("Painel desativado neste servidor");
  const text = await res
    .json()
    .then((j: { error?: string }) => j.error ?? "")
    .catch(() => "");
  throw new Error(
    messages[text] ??
      `Erro do servidor (${res.status})${text ? `: ${text}` : ""}`,
  );
}

const field =
  "w-full rounded-md border border-line bg-deep px-3 py-2 text-[15px] font-normal text-fg outline-none placeholder:text-muted focus:border-action";
const action =
  "rounded-md bg-action px-3.5 py-1.5 text-sm font-semibold text-white hover:bg-action-hover active:bg-action-pressed disabled:opacity-50";
const neutral =
  "rounded-md border border-line px-3.5 py-1.5 text-sm font-semibold hover:bg-hover disabled:opacity-50";
const danger = (armed: boolean) =>
  `rounded-md border px-3.5 py-1.5 text-sm font-semibold whitespace-nowrap disabled:opacity-50 ${armed ? "border-danger bg-danger text-white" : "border-danger text-danger hover:bg-danger/10"}`;

function Header({ onLogout }: { onLogout?: () => void }) {
  return (
    <header className="flex items-center justify-between border-b border-line py-6">
      <p className="text-2xl font-bold tracking-tight">
        peep <span className="text-base font-normal text-muted">admin</span>
      </p>
      {onLogout && (
        <button
          type="button"
          onClick={onLogout}
          className="-mr-2 rounded-md px-2 py-1 text-base hover:bg-hover"
        >
          Sair
        </button>
      )}
    </header>
  );
}

function Alert({ text }: { text: string }) {
  return text ? (
    <p
      role="alert"
      className="mt-4 rounded-md border border-danger/60 bg-danger/10 px-3 py-2 text-sm"
    >
      {text}
    </p>
  ) : null;
}

function Login({
  error,
  onLogin,
}: {
  error: string;
  onLogin: (s: Session) => void;
}) {
  const [apiUrl, setApiUrl] = useState(process.env.PEEP_API_URL ?? "");
  const [user, setUser] = useState("");
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState("");

  async function submit(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    setFailure("");
    const url = apiUrl.trim().replace(/\/+$/, "");
    try {
      const { token } = await request<{ token: string }>(
        url,
        "",
        "POST",
        "/admin/login",
        { user, password },
      );
      onLogin({ token, apiUrl: url });
    } catch (err) {
      setFailure((err as Error).message);
      setBusy(false);
    }
  }

  const label = "grid gap-1.5 text-sm font-semibold text-muted";
  return (
    <form
      onSubmit={submit}
      className="mx-auto mt-12 grid w-full max-w-sm gap-4 rounded-xl border border-line p-6"
    >
      <h1 className="text-xl font-bold">Entrar</h1>
      <label className={label}>
        API
        <input
          className={field}
          type="url"
          required
          value={apiUrl}
          onChange={(e) => setApiUrl(e.target.value)}
          autoComplete="off"
          spellCheck={false}
        />
      </label>
      <label className={label}>
        Usuário
        <input
          className={field}
          required
          value={user}
          onChange={(e) => setUser(e.target.value)}
          autoComplete="username"
        />
      </label>
      <label className={label}>
        Senha
        <input
          className={field}
          type="password"
          required
          value={password}
          onChange={(e) => setPassword(e.target.value)}
          autoComplete="current-password"
        />
      </label>
      <button type="submit" disabled={busy} className={`${action} py-2`}>
        {busy ? "Entrando" : "Entrar"}
      </button>
      <Alert text={failure || error} />
    </form>
  );
}

const icons = {
  mic: "M8 2a2 2 0 0 1 2 2v4a2 2 0 0 1-4 0V4a2 2 0 0 1 2-2zM4.5 8a3.5 3.5 0 0 0 7 0M8 11.5V14",
  micOff:
    "M8 2a2 2 0 0 1 2 2v4a2 2 0 0 1-4 0V4a2 2 0 0 1 2-2zM4.5 8a3.5 3.5 0 0 0 7 0M8 11.5V14M2.5 2.5l11 11",
  camera: "M2 5h8v6H2zM10 7l4-2v6l-4-2",
  screen: "M2 3h12v8H2zM6 14h4M8 11v3",
  plus: "M8 3v10M3 8h10",
};

function Icon({
  d,
  label,
  className,
}: {
  d: string;
  label?: string;
  className: string;
}) {
  return (
    <svg
      viewBox="0 0 16 16"
      width="18"
      height="18"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.6"
      strokeLinecap="round"
      strokeLinejoin="round"
      className={`inline-block ${className}`}
      role={label ? "img" : undefined}
      aria-label={label}
      aria-hidden={label ? undefined : true}
    >
      {label && <title>{label}</title>}
      <path d={d} />
    </svg>
  );
}

function RoomList({
  title,
  rooms,
  selected,
  onSelect,
  children,
}: {
  title: string;
  rooms: Room[];
  selected?: string;
  onSelect: (code: string) => void;
  children?: ReactNode;
}) {
  return (
    <section aria-label={title}>
      <div className="flex h-8 items-center justify-between pr-1">
        <h2 className="text-sm font-semibold text-muted">{title}</h2>
        {children}
      </div>
      <ul className="mt-1 grid gap-1">
        {rooms.map((r) => (
          <li key={r.code}>
            <button
              type="button"
              aria-current={r.code === selected ? "true" : undefined}
              onClick={() => onSelect(r.code)}
              className={`flex w-full items-center gap-3 rounded-lg px-3 py-2 text-left text-[17px] ${r.code === selected ? "bg-hover font-semibold" : "hover:bg-surface"}`}
            >
              <span
                className={`min-w-0 flex-1 truncate ${r.fixed ? "" : "font-mono text-sm"}`}
              >
                {r.fixed ? r.name : r.code}
              </span>
              <span className="text-sm font-normal text-muted">
                {r.people.length}
              </span>
            </button>
          </li>
        ))}
      </ul>
    </section>
  );
}

function NameForm({
  initial,
  label,
  submit,
  busy,
  onSubmit,
  onCancel,
}: {
  initial: string;
  label: string;
  submit: string;
  busy: boolean;
  onSubmit: (name: string) => void;
  onCancel: () => void;
}) {
  const [name, setName] = useState(initial);
  return (
    <form
      className="flex min-w-0 flex-1 flex-wrap items-center gap-2"
      onSubmit={(e) => {
        e.preventDefault();
        onSubmit(name);
      }}
      onKeyDown={(e) => e.key === "Escape" && onCancel()}
    >
      <input
        autoFocus
        aria-label={label}
        className={`${field} min-w-0 flex-1 basis-40`}
        value={name}
        maxLength={32}
        onChange={(e) => setName(e.target.value)}
      />
      <button type="submit" disabled={busy} className={action}>
        {submit}
      </button>
      <button type="button" onClick={onCancel} className={neutral}>
        Cancelar
      </button>
    </form>
  );
}

function PersonRow({
  person,
  now,
  armed,
  busy,
  onRemove,
}: {
  person: Person;
  now: number;
  armed: boolean;
  busy: boolean;
  onRemove: () => void;
}) {
  const name = person.name || person.identity;
  const joined = since(person.joinedAt, now);
  const on = (yes: boolean) => (yes ? "text-fg" : "text-line");
  return (
    <tr className="border-b border-line">
      <td className="py-3 pr-2 pl-1">
        <div className="flex min-w-0 items-center gap-3">
          <span
            aria-hidden="true"
            className="grid size-7 shrink-0 place-items-center rounded-full bg-hover text-[10px] font-semibold"
          >
            {initials(name)}
          </span>
          <div className="min-w-0">
            <p className="truncate text-[17px] font-semibold">{name}</p>
            <p className="text-sm text-muted sm:hidden">{joined}</p>
          </div>
        </div>
      </td>
      <td className="hidden py-3 text-base text-muted sm:table-cell">
        {joined}
      </td>
      <td className="py-3 text-center">
        <Icon
          d={person.mic ? icons.mic : icons.micOff}
          label={person.mic ? "Microfone ligado" : "Microfone desligado"}
          className={person.mic ? "text-fg" : "text-muted"}
        />
      </td>
      <td className="py-3 text-center">
        <Icon
          d={icons.camera}
          label={person.camera ? "Câmera ligada" : "Câmera desligada"}
          className={on(person.camera)}
        />
      </td>
      <td className="py-3 text-center">
        <Icon
          d={icons.screen}
          label={person.screen ? "Compartilhando a tela" : "Sem tela"}
          className={on(person.screen)}
        />
      </td>
      <td className="py-3 text-right">
        <button
          type="button"
          disabled={busy}
          onClick={onRemove}
          aria-label={armed ? `Confirmar remover ${name}` : `Remover ${name}`}
          className={`rounded-md px-2 py-1 text-base whitespace-nowrap disabled:opacity-50 ${armed ? "bg-danger font-semibold text-white" : "text-danger hover:bg-danger/10"}`}
        >
          {armed ? "Confirmar" : "Remover"}
        </button>
      </td>
    </tr>
  );
}

function Panel({
  session,
  onExpired,
}: {
  session: Session;
  onExpired: (message: string) => void;
}) {
  const [rooms, setRooms] = useState<Room[] | null>(null);
  const [listError, setListError] = useState("");
  const [error, setError] = useState("");
  const [selected, setSelected] = useState("");
  const [pending, setPending] = useState(""); // armed destructive action, confirmed by a second click
  const [editing, setEditing] = useState<"" | "new" | "rename">("");
  const [busy, setBusy] = useState(false);
  const [now, setNow] = useState(Date.now);
  const [reload, setReload] = useState(0);
  const busyRef = useRef(false);

  const api = <T,>(method: string, path: string, body?: unknown) =>
    request<T>(session.apiUrl, session.token, method, path, body);

  useEffect(() => {
    let live = true;
    const load = async () => {
      if (busyRef.current) return;
      try {
        const { rooms } = await api<{ rooms: Room[] }>("GET", "/admin/rooms");
        if (!live) return;
        setRooms(rooms);
        setNow(Date.now());
        setListError("");
      } catch (err) {
        if (!live) return;
        if (err instanceof Expired) onExpired(err.message);
        else setListError((err as Error).message);
      }
    };
    void load();
    const id = setInterval(load, 5000);
    return () => {
      live = false;
      clearInterval(id);
    };
    // oxlint-disable-next-line react-hooks/exhaustive-deps -- reload on a new session or after an action only
  }, [session, reload]);

  async function run(work: () => Promise<void>) {
    busyRef.current = true;
    setBusy(true);
    setError("");
    setPending("");
    try {
      await work();
    } catch (err) {
      if (err instanceof Expired) return onExpired(err.message);
      setError((err as Error).message);
    } finally {
      busyRef.current = false;
      setBusy(false);
      setReload((n) => n + 1);
    }
  }

  const room = rooms?.find((r) => r.code === selected) ?? rooms?.[0];
  const { fixed, temporary } = groupRooms(rooms ?? []);
  const path = room && `/admin/rooms/${encodeURIComponent(room.code)}`;

  // Opening or closing a form starts over: no armed button, no old error.
  function edit(mode: typeof editing) {
    setEditing(mode);
    setPending("");
    setError("");
  }

  function select(code: string) {
    setSelected(code);
    setPending("");
    if (editing === "rename") setEditing("");
  }

  // First click arms, the second one (on the same button) runs it.
  function armOrRun(id: string, work: () => Promise<void>) {
    if (pending !== id) return setPending(id);
    void run(work);
  }

  return (
    <>
      <Alert text={listError} />
      <Alert text={error} />
      <div className="grid flex-1 md:grid-cols-[17rem_minmax(0,1fr)]">
        <nav
          aria-label="Salas"
          className="grid content-start gap-6 border-line py-6 md:border-r md:pr-3"
        >
          <RoomList
            title="Fixas"
            rooms={fixed}
            selected={room?.code}
            onSelect={select}
          >
            <button
              type="button"
              aria-label="Nova sala fixa"
              aria-expanded={editing === "new"}
              onClick={() => edit(editing === "new" ? "" : "new")}
              className="grid size-8 place-items-center rounded-md text-muted hover:bg-hover hover:text-fg"
            >
              <Icon d={icons.plus} className="" />
            </button>
          </RoomList>
          {editing === "new" && (
            <NameForm
              initial=""
              label="Nome da sala fixa"
              submit="Criar"
              busy={busy}
              onCancel={() => edit("")}
              onSubmit={(name) =>
                run(async () => {
                  const { code } = await api<{ code: string }>(
                    "POST",
                    "/admin/rooms",
                    { name },
                  );
                  setSelected(code);
                  setEditing("");
                })
              }
            />
          )}
          <RoomList
            title="Temporárias"
            rooms={temporary}
            selected={room?.code}
            onSelect={select}
          />
        </nav>

        <main className="min-w-0 py-6 md:pl-8">
          {!rooms ? (
            <p className="text-muted">{listError ? "" : "Carregando"}</p>
          ) : !room ? (
            <p className="text-muted">Nenhuma sala</p>
          ) : (
            <>
              <div className="flex flex-wrap items-center gap-x-5 gap-y-3">
                {editing === "rename" ? (
                  <NameForm
                    initial={room.name}
                    label="Novo nome da sala"
                    submit="Salvar"
                    busy={busy}
                    onCancel={() => edit("")}
                    onSubmit={(name) =>
                      run(async () => {
                        await api("PATCH", path!, { name });
                        setEditing("");
                      })
                    }
                  />
                ) : (
                  <div className="flex min-w-0 flex-1 items-baseline gap-4">
                    <h1
                      className={`truncate font-bold tracking-tight ${room.fixed ? "text-[32px]" : "font-mono text-2xl"}`}
                    >
                      {room.fixed ? room.name : room.code}
                    </h1>
                    <p className="shrink-0 text-lg text-muted">
                      {people(room.people.length)}
                    </p>
                  </div>
                )}
                <div className="flex flex-wrap gap-2">
                  {room.fixed && editing !== "rename" && (
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => edit("rename")}
                      className={neutral}
                    >
                      Renomear
                    </button>
                  )}
                  {room.fixed && (
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() =>
                        armOrRun(`delete:${room.code}`, () =>
                          api("DELETE", path!),
                        )
                      }
                      className={danger(pending === `delete:${room.code}`)}
                    >
                      {pending === `delete:${room.code}`
                        ? "Confirmar apagar"
                        : "Apagar sala"}
                    </button>
                  )}
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() =>
                      armOrRun(`close:${room.code}`, () =>
                        api("POST", `${path}/close`),
                      )
                    }
                    className={danger(pending === `close:${room.code}`)}
                  >
                    {pending === `close:${room.code}`
                      ? "Confirmar encerrar"
                      : "Encerrar sala"}
                  </button>
                </div>
              </div>

              <table className="mt-5 w-full border-collapse">
                <thead>
                  <tr className="border-b border-line text-left text-sm font-semibold text-muted">
                    <th className="py-2 pl-1 font-semibold">Nome</th>
                    <th className="hidden w-[22%] py-2 font-semibold sm:table-cell">
                      Entrou
                    </th>
                    <th className="w-12 py-2 text-center font-semibold sm:w-20">
                      Mic
                    </th>
                    <th className="w-14 py-2 text-center font-semibold sm:w-20">
                      Câmera
                    </th>
                    <th className="w-12 py-2 text-center font-semibold sm:w-20">
                      Tela
                    </th>
                    <th className="w-24 py-2 sm:w-36">
                      <span className="sr-only">Remover</span>
                    </th>
                  </tr>
                </thead>
                <tbody>
                  {room.people.map((p) => (
                    <PersonRow
                      key={p.identity}
                      person={p}
                      now={now}
                      busy={busy}
                      armed={pending === `kick:${room.code}:${p.identity}`}
                      onRemove={() =>
                        armOrRun(`kick:${room.code}:${p.identity}`, () =>
                          api("POST", `${path}/kick`, {
                            identity: p.identity,
                          }),
                        )
                      }
                    />
                  ))}
                  {!room.people.length && (
                    <tr>
                      <td colSpan={6} className="py-4 pl-1 text-muted">
                        Ninguém na sala
                      </td>
                    </tr>
                  )}
                </tbody>
              </table>
            </>
          )}
        </main>
      </div>
    </>
  );
}

function App() {
  const [session, setSession] = useState(savedSession);
  const [error, setError] = useState("");

  function logout(message = "") {
    sessionStorage.removeItem(KEY);
    setSession(null);
    setError(message);
  }

  return (
    <div className="mx-auto flex min-h-dvh max-w-7xl flex-col px-4 sm:px-10 lg:px-14">
      <Header onLogout={session ? () => logout() : undefined} />
      {session ? (
        <Panel session={session} onExpired={logout} />
      ) : (
        <Login
          error={error}
          onLogin={(s) => {
            sessionStorage.setItem(KEY, JSON.stringify(s));
            setError("");
            setSession(s);
          }}
        />
      )}
    </div>
  );
}

createRoot(document.getElementById("root")!).render(<App />);
