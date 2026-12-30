// Puts the roll CLI into resources/bin/<arch>/ for electron-builder, for each architecture named
// (`node scripts/stage-cli.ts arm64 x64`; this machine's without any). It's the released CLI that
// package.json's `rollCli` names, checked against its release's SHA256SUMS, and with
// ROLL_VERIFY=1 its build provenance too (`gh`, logged in). ROLL_BIN packages your own build
// instead. Packaging without the CLI would ship an app that can't run agents, so any failure here
// fails the build.
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { chmodSync, copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const REPO = "roll-sh/roll";
const windows = process.platform === "win32";
const exe = windows ? "roll.exe" : "roll";
const bin = fileURLToPath(new URL("../resources/bin/", import.meta.url));
const { rollCli } = JSON.parse(readFileSync(new URL("../package.json", import.meta.url), "utf8")) as { rollCli: string };

const CPU: Record<string, string> = { arm64: "aarch64", x64: "x86_64" };
const OS: Partial<Record<NodeJS.Platform, string>> = { darwin: "apple-darwin", linux: "unknown-linux-gnu", win32: "pc-windows-msvc" };

const archs = process.argv.slice(2);
if (archs.length === 0) archs.push(process.arch);

async function download(name: string): Promise<Buffer> {
  const url = `https://github.com/${REPO}/releases/download/cli-v${rollCli}/${name}`;
  const res = await fetch(url);
  if (!res.ok) throw new Error(`${url}: ${res.status}`);
  return Buffer.from(await res.arrayBuffer());
}

async function released(arch: string, sums: string, work: string): Promise<string> {
  if (!CPU[arch] || !OS[process.platform]) throw new Error(`no roll CLI for ${process.platform} ${arch}`);
  const asset = `roll-${CPU[arch]}-${OS[process.platform]}.${windows ? "zip" : "tar.gz"}`;
  const want = sums.split("\n").find((l) => l.endsWith(`  ${asset}`))?.split(" ")[0];
  const data = await download(asset);
  if (!want || createHash("sha256").update(data).digest("hex") !== want) throw new Error(`${asset} isn't what cli-v${rollCli}'s SHA256SUMS lists`);
  const dir = join(work, arch);
  mkdirSync(dir);
  const archive = join(dir, asset);
  writeFileSync(archive, data);
  if (process.env.ROLL_VERIFY === "1") {
    const signer = ["--signer-workflow", `${REPO}/.github/workflows/release-cli.yml`, "--source-ref", `refs/tags/cli-v${rollCli}`];
    execFileSync("gh", ["attestation", "verify", archive, "--repo", REPO, ...signer, "--deny-self-hosted-runners"], { stdio: "inherit" });
  }
  // Windows' own tar reads zips; Git's, which may be first in PATH, doesn't.
  const tar = windows ? join(process.env.SystemRoot ?? "C:\\Windows", "System32", "tar.exe") : "tar";
  execFileSync(tar, ["-xf", archive, "-C", dir, exe]);
  return join(dir, exe);
}

const own = process.env.ROLL_BIN;
if (own && (archs.length > 1 || archs[0] !== process.arch)) throw new Error("ROLL_BIN is one binary, for this machine's architecture only");

rmSync(bin, { recursive: true, force: true });
const work = mkdtempSync(join(tmpdir(), "roll-cli-"));
try {
  const sums = own ? "" : (await download("SHA256SUMS")).toString("utf8");
  for (const arch of archs) {
    const from = own ?? (await released(arch, sums, work));
    const to = join(bin, arch, exe);
    mkdirSync(join(bin, arch), { recursive: true });
    copyFileSync(from, to);
    chmodSync(to, 0o755);
    console.log(`staged ${own ?? `cli-v${rollCli}`} -> ${to}`);
  }
} finally {
  rmSync(work, { recursive: true, force: true });
}
