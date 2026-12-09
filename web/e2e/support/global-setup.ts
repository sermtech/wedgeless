// Starts the real server once for the whole run and stops it afterwards. Nothing new is exposed: the band password is
// read from its stdout, the pages come from web/dist.
import { spawn } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { createServer } from "node:net";
import { networkInterfaces, tmpdir } from "node:os";
import { join } from "node:path";
import { makeSongFolder } from "./wav";

// WL_EXE (required: the built wedgeless executable) and WL_DIST (default: web/dist) let a run use a fresh build without
// touching web/dist (which a running server may serve).
const EXE = process.env.WL_EXE;
const DIST = process.env.WL_DIST ?? "dist";
const NEVER = new Set([8842, 8843]);

function freePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const s = createServer();
    s.once("error", reject);
    s.listen(0, "127.0.0.1", () => {
      const port = (s.address() as { port: number }).port;
      s.close(() => (NEVER.has(port) ? freePort().then(resolve, reject) : resolve(port)));
    });
  });
}

export default async function globalSetup(): Promise<() => Promise<void>> {
  if (!EXE) throw new Error("set WL_EXE to the built wedgeless executable (engine: cargo build -p wl-server)");
  const root = mkdtempSync(join(tmpdir(), "wedgeless-e2e-"));
  const dataDir = join(root, "data");
  const library = join(root, "library");
  mkdirSync(dataDir);
  mkdirSync(library);
  const songFolder = makeSongFolder(join(root, "import"));
  const port = await freePort();
  const httpPort = await freePort();
  const child = spawn(EXE, [
    "--data-dir", dataDir, "--library", library, "--port", String(port), "--http-port", String(httpPort),
    "--web-dist", DIST, "--device", "null",
    // the engine's own WebRTC port is 8844, which a live server may hold: any free one here, never a fixed port
    "--rtc-port", "0",
  ], { stdio: ["ignore", "pipe", "pipe"] });
  let out = "";
  child.stdout.on("data", (b: Buffer) => { out += b.toString(); });
  child.stderr.on("data", (b: Buffer) => { out += b.toString(); });
  const exited = new Promise<void>((resolve) => child.once("exit", () => resolve()));

  const deadline = Date.now() + 30_000;
  let password: string | undefined;
  while (!password) {
    if (child.exitCode !== null) throw new Error("wedgeless exited at start:\n" + out);
    if (Date.now() > deadline) { child.kill(); throw new Error("wedgeless did not print a band password in 30 s:\n" + out); }
    password = /band password: (\S+)/.exec(out)?.[1];
    if (!password) await new Promise((r) => setTimeout(r, 100));
  }
  const base = "http://127.0.0.1:" + httpPort;
  for (;;) {
    try { if ((await fetch(base + "/desk")).ok) break; } catch { /* not listening yet */ }
    if (Date.now() > deadline) { child.kill(); throw new Error("the desk page did not answer in 30 s:\n" + out); }
    await new Promise((r) => setTimeout(r, 100));
  }
  // 127.0.0.1 gets the engineer role on its own; the PIN flows need a phone-like origin, the PC's LAN address
  const lan = Object.values(networkInterfaces()).flat().find((a) => a && a.family === "IPv4" && !a.internal)?.address;
  if (!lan) { child.kill(); throw new Error("no LAN IPv4 address on this PC: the leader PIN stories need one"); }
  process.env.WL_LAN_BASE = "http://" + lan + ":" + httpPort;
  process.env.WL_BASE = base;
  process.env.WL_PASSWORD = password;
  process.env.WL_SONG_FOLDER = songFolder;

  return async () => {
    child.kill();
    await exited;
    rmSync(root, { recursive: true, force: true });
  };
}
