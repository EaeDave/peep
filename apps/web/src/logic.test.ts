import { expect, test } from "bun:test";
import {
  groupRooms,
  initials,
  installCommand,
  platformOf,
  since,
  type Room,
} from "./logic";

test("install command per system", () => {
  expect(installCommand("linux", "https://peep.dev", "")).toBe(
    "curl -fsSL https://peep.dev/install.sh | bash -s -- --web-url 'https://peep.dev'",
  );
  expect(
    installCommand("linux", "https://peep.dev", "https://api.dev/it's"),
  ).toBe(
    "curl -fsSL https://peep.dev/install.sh | bash -s -- --web-url 'https://peep.dev' --api-url 'https://api.dev/it'\\''s'",
  );
  expect(installCommand("windows", "https://peep.dev", "https://api.dev")).toBe(
    "irm https://peep.dev/install.ps1 | iex",
  );
  expect(
    platformOf("Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/150"),
  ).toBe("windows");
  expect(platformOf("Mozilla/5.0 (X11; Linux x86_64) Chrome/150")).toBe(
    "linux",
  );
});

test("relative join time", () => {
  const now = Date.parse("2026-12-18T12:00:00Z");
  const at = (s: number) => new Date(now - s * 1000).toISOString();
  expect(since(at(59), now)).toBe("agora");
  expect(since(at(-5), now)).toBe("agora");
  expect(since(at(60), now)).toBe("há 1 min");
  expect(since(at(40 * 60 + 30), now)).toBe("há 40 min");
  expect(since(at(2 * 3600), now)).toBe("há 2 h");
  expect(since(at(3600 + 5 * 60), now)).toBe("há 1 h 5 min");
});

test("rooms split into fixed and temporary, order kept", () => {
  const room = (code: string, fixed: boolean): Room => ({
    code,
    name: "",
    fixed,
    createdAt: "",
    people: [],
  });
  const { fixed, temporary } = groupRooms([
    room("AAA-AAA", true),
    room("BBB-BBB", false),
    room("CCC-CCC", true),
    room("DDD-DDD", false),
  ]);
  expect(fixed.map((r) => r.code)).toEqual(["AAA-AAA", "CCC-CCC"]);
  expect(temporary.map((r) => r.code)).toEqual(["BBB-BBB", "DDD-DDD"]);
});

test("initials keep accents and whole characters", () => {
  expect(initials(" léo ")).toBe("LÉ");
  expect(initials("😀ana")).toBe("😀A");
});
