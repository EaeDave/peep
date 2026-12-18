export type Platform = "linux" | "windows";

export const platformOf = (userAgent: string): Platform =>
  /Windows/i.test(userAgent) ? "windows" : "linux";

/** The installer command for this site; the Linux script also learns the API address. */
export function installCommand(
  platform: Platform,
  origin: string,
  apiUrl: string,
): string {
  if (platform === "windows") return `irm ${origin}/install.ps1 | iex`;
  const api = apiUrl ? ` --api-url '${apiUrl.replaceAll("'", "'\\''")}'` : "";
  return `curl -fsSL ${origin}/install.sh | bash -s -- --web-url '${origin}'${api}`;
}

export type Person = {
  identity: string;
  name: string;
  joinedAt: string;
  mic: boolean;
  camera: boolean;
  screen: boolean;
};

export type Room = {
  code: string;
  name: string;
  fixed: boolean;
  createdAt: string;
  people: Person[];
};

export const groupRooms = (rooms: Room[]) => ({
  fixed: rooms.filter((r) => r.fixed),
  temporary: rooms.filter((r) => !r.fixed),
});

export function since(iso: string, now: number): string {
  const s = Math.max(0, Math.floor((now - Date.parse(iso)) / 1000));
  if (s < 60) return "agora";
  const m = Math.floor(s / 60);
  if (m < 60) return `há ${m} min`;
  return m % 60 ? `há ${Math.floor(m / 60)} h ${m % 60} min` : `há ${m / 60} h`;
}

export const people = (n: number) => `${n} ${n === 1 ? "pessoa" : "pessoas"}`;

export const initials = (name: string) =>
  [...name.trim()].slice(0, 2).join("").toLocaleUpperCase("pt-BR");
