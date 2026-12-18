import tailwind from "bun-plugin-tailwind";
import { cp, rm } from "node:fs/promises";

await rm("build", { recursive: true, force: true });
await Bun.build({
  entrypoints: ["src/index.html", "src/admin.html"],
  outdir: "build",
  plugins: [tailwind],
  minify: true,
  splitting: true,
  // Absolute, so /r/<code> (served index.html) still finds the assets.
  publicPath: "/",
  // Copied from static/ below; bundled, the fonts would be inlined as base64.
  external: ["/fonts/*"],
  define: {
    "process.env.NODE_ENV": '"production"',
    // Public, non-secret: the API base URL baked into the static build.
    "process.env.PEEP_API_URL": JSON.stringify(process.env.PEEP_API_URL ?? ""),
  },
});
await cp("static", "build", { recursive: true });
