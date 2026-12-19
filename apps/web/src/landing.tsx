import { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import {
  deepLink,
  installCommand,
  platformOf,
  roomLink,
  type Platform,
} from "./logic";

const repo = "https://github.com/EaeDave/peep";
const origin = window.location.origin;

function Install() {
  const [platform, setPlatform] = useState<Platform>(() =>
    platformOf(navigator.userAgent),
  );
  const [copy, setCopy] = useState<"" | "done" | "failed">("");
  const command = installCommand(
    platform,
    origin,
    process.env.PEEP_API_URL ?? "",
  );

  function choose(p: Platform) {
    setPlatform(p);
    setCopy("");
  }

  async function copyCommand() {
    try {
      await navigator.clipboard.writeText(command);
      setCopy("done");
      setTimeout(() => setCopy((c) => (c === "done" ? "" : c)), 2000);
    } catch {
      setCopy("failed");
    }
  }

  return (
    <section
      aria-label="Instalar"
      className="mt-10 rounded-xl border border-line p-4 sm:px-5"
    >
      <div className="flex items-center gap-1">
        <div role="group" aria-label="Sistema" className="flex gap-1">
          {(["linux", "windows"] as const).map((p) => (
            <button
              key={p}
              type="button"
              aria-pressed={platform === p}
              onClick={() => choose(p)}
              className={`rounded-md px-2 py-1.5 text-[15px] ${platform === p ? "font-semibold text-fg" : "text-muted hover:text-fg"}`}
            >
              <span
                className={`border-b-2 pb-1 ${platform === p ? "border-action" : "border-transparent"}`}
              >
                {p === "linux" ? "Linux" : "Windows"}
              </span>
            </button>
          ))}
        </div>
        <a
          href={platform === "linux" ? "/install.sh" : "/install.ps1"}
          target="_blank"
          rel="noreferrer"
          className="ml-auto rounded-md px-1 py-1.5 text-sm text-muted hover:text-fg"
        >
          Ver script
        </a>
      </div>
      <div className="mt-3 flex flex-col items-start gap-3 rounded-lg bg-surface p-3 pl-4 sm:flex-row">
        <code className="min-w-0 self-stretch py-1 font-mono sm:flex-1 sm:self-center text-[13px] leading-6 wrap-anywhere">
          {command}
        </code>
        <button
          type="button"
          onClick={copyCommand}
          className="shrink-0 rounded-md bg-action px-3.5 py-1.5 text-sm font-semibold text-white hover:bg-action-hover active:bg-action-pressed"
        >
          {copy === "done" ? "Copiado" : "Copiar"}
        </button>
      </div>
      <p aria-live="polite" className="text-sm text-danger empty:hidden">
        {copy === "failed" ? "Não foi possível copiar" : ""}
      </p>
    </section>
  );
}

function Landing() {
  const link = "rounded-md text-muted hover:text-fg";
  return (
    <div className="mx-auto flex min-h-dvh max-w-7xl flex-col px-5 sm:px-10 lg:px-14">
      <header className="flex items-center justify-between py-9">
        <span className="text-[28px] font-bold tracking-tight">peep</span>
        <a href={repo} className={`${link} text-lg`}>
          GitHub
        </a>
      </header>
      <main className="grid flex-1 items-center gap-12 py-8 lg:grid-cols-[minmax(0,5fr)_minmax(0,6fr)] lg:gap-14">
        <div>
          <h1 className="text-[40px] leading-[1.15] font-bold tracking-tight sm:text-[52px]">
            Tela e câmera
            <br />
            com a galera.
          </h1>
          <p className="mt-4 text-lg text-muted sm:text-xl">
            1080p a 60 fps, com som. No seu servidor.
          </p>
          <Install />
        </div>
        <img
          src="/app.png"
          width={1280}
          height={720}
          alt="O app do Peep com as salas Jogatina e Trabalho"
          className="w-full rounded-xl border border-line"
        />
      </main>
      <footer className="mt-10 flex gap-7 border-t border-line py-6 text-base">
        <a href={`${repo}/blob/main/LICENSE`} className={link}>
          MIT
        </a>
        <a href={`${repo}/tree/main/infra`} className={link}>
          Hospedar o seu
        </a>
      </footer>
    </div>
  );
}

function RoomInvite({ link }: { link: string }) {
  const href = deepLink(link, process.env.PEEP_API_URL ?? "", origin);
  useEffect(() => {
    document.title = "Convite · Peep";
    // A hidden iframe tries the app without leaving the page (unknown schemes show an error page).
    const frame = document.createElement("iframe");
    frame.style.display = "none";
    frame.src = href;
    document.body.append(frame);
    return () => frame.remove();
  }, [href]);
  return (
    <div className="mx-auto flex min-h-dvh max-w-3xl flex-col px-5 sm:px-10">
      <header className="py-9">
        <a href="/" className="text-[28px] font-bold tracking-tight">
          peep
        </a>
      </header>
      <main className="flex-1 py-8">
        <h1 className="text-[40px] leading-[1.15] font-bold tracking-tight">
          Convite para uma sala
        </h1>
        <a
          href={href}
          className="mt-8 inline-block rounded-md bg-action px-5 py-2.5 text-lg font-semibold text-white hover:bg-action-hover active:bg-action-pressed"
        >
          Abrir no Peep
        </a>
        <Install />
        <p className="mt-3 text-sm text-muted">
          Depois de instalar e conectar com a chave do servidor, clique em Abrir
          no Peep
        </p>
      </main>
    </div>
  );
}

const link = roomLink(window.location.pathname);
createRoot(document.getElementById("root")!).render(
  link ? <RoomInvite link={link} /> : <Landing />,
);
