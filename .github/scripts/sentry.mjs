import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { readFileSync, readdirSync } from "node:fs";
import { join, relative, sep } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

const release = "wellsnap@" + JSON.parse(readFileSync(new URL("../../package.json", import.meta.url), "utf8")).version;

// sentry-cli gives an org token's embedded organization and URL precedence over the environment.
// Check both before using the token. Never include a token or decoded payload in an error.
export function checkToken(token, org, url) {
  let payload;
  try {
    const [prefix, data, secret, ...extra] = token.split("_");
    if (prefix === "sntrys" && secret && !extra.length) {
      payload = JSON.parse(Buffer.from(data, "base64").toString("utf8"));
    }
  } catch {
    // All invalid inputs get the same diagnostic below.
  }
  const server = payload?.url || "https://sentry.io";
  if (!org || payload?.org !== org || typeof server !== "string" || server.replace(/\/$/, "") !== url.replace(/\/$/, "")) {
    throw new Error("Set SENTRY_AUTH_TOKEN to an org:ci token for the configured Sentry organization and server.");
  }
}

// Verify the exact files Tauri embeds, including dynamically imported chunks.
export function checkMaps(dist, staged) {
  const files = readdirSync(dist, { recursive: true });
  const scripts = files.filter((name) => name.endsWith(".js"));
  if (!scripts.length || files.some((name) => name.endsWith(".map"))) throw new Error("Invalid frontend bundle");
  const expected = new Set(scripts.flatMap((name) => [name, name + ".map"]));
  for (const file of readdirSync(staged, { recursive: true, withFileTypes: true })) {
    if (file.isDirectory()) continue;
    if (!file.isFile() || !expected.has(relative(staged, join(file.parentPath, file.name)))) {
      throw new Error("Unexpected Sentry file");
    }
  }
  for (const name of scripts) {
    if (!name.startsWith("assets" + sep)) throw new Error(`Unexpected script path: ${name}`);
    const source = readFileSync(join(dist, name), "utf8");
    const map = JSON.parse(readFileSync(join(staged, name + ".map"), "utf8"));
    const id = source.match(/\/\/# debugId=([0-9a-f-]{36})\s*$/)?.[1];
    const runtimeId = source.match(/_sentryDebugIds\[[^\]]+\]\s*=\s*["'`]([0-9a-f-]{36})["'`]/)?.[1];
    if (!id || runtimeId !== id || !source.includes("sentry-dbid-" + id) ||
        source !== readFileSync(join(staged, name), "utf8") || id !== map.debug_id ||
        (map.debugId && map.debugId !== id) || !map.mappings || !map.sourcesContent?.length) {
      throw new Error(`Invalid Sentry artifacts for ${name}`);
    }
  }
  return scripts.length;
}

// Print only the digest. A later build of the tag can prove it reproduced both the JS and the maps.
export function mapDigest(staged) {
  const hash = createHash("sha256");
  for (const name of readdirSync(staged, { recursive: true }).filter((f) => f.endsWith(".js") || f.endsWith(".map")).sort()) {
    hash.update(name.replaceAll("\\", "/") + "\0");
    hash.update(createHash("sha256").update(readFileSync(join(staged, name))).digest());
  }
  return hash.digest("hex");
}

// An executable supplies unwind information. Only its matching PDB or dSYM supplies file and line numbers.
export function checkNative(binary, companions) {
  const usable = (file, feature) => file.is_usable && file.features.split(/,\s*/).includes(feature);
  if (!usable(binary, "unwind") || !companions.every((file) => usable(file, "debug"))) {
    throw new Error("Missing native unwind information or debug line tables");
  }
  const ids = binary.variants.map((v) => v.debug_id);
  const debug = companions.flatMap((file) => file.variants);
  if (!ids.length || ids.length !== companions.length || new Set(ids).size !== ids.length ||
      !binary.variants.every((v) => v.debug_id && debug.some((d) => d.arch === v.arch && d.debug_id === v.debug_id))) {
    throw new Error("The native debug files do not match every architecture in the executable");
  }
  return ids;
}

// Cargo may keep the build hash on the DWARF filename inside the unversioned .dSYM directory.
export function dwarfFile(dir) {
  const files = readdirSync(dir, { withFileTypes: true })
    .filter((entry) => entry.isFile() && /^wellsnap(?:-[a-f0-9]+)?$/i.test(entry.name));
  if (files.length !== 1) throw new Error(`Expected one WellSnap DWARF file in ${dir}`);
  return join(dir, files[0].name);
}

function sentry(...args) {
  const cli = join(process.env.RUNNER_TEMP, "sentry-cli/node_modules/@sentry/cli/bin/sentry-cli");
  return execFileSync(process.execPath, [cli, ...args], { encoding: "utf8", stdio: ["ignore", "pipe", "inherit"] });
}

// A retry may upload nothing. Check Sentry's inventory for both files, including those from previous attempts.
export function hasSymbols(files, id) {
  const features = files.filter((file) => file.debugId === id).flatMap((file) => file.data?.features ?? []);
  return features.includes("unwind") && features.includes("debug");
}

async function verifySymbols(id) {
  const { SENTRY_ORG, SENTRY_PROJECT, SENTRY_AUTH_TOKEN, SENTRY_URL } = process.env;
  const path = `/api/0/projects/${encodeURIComponent(SENTRY_ORG)}/${encodeURIComponent(SENTRY_PROJECT)}/files/dsyms/`;
  const url = new URL(path, SENTRY_URL || "https://sentry.io");
  url.searchParams.set("debug_id", id);
  for (let attempt = 0; attempt < 5; attempt++) {
    if (attempt) await delay(2000 * attempt);
    let response;
    try {
      response = await fetch(url, {
        headers: { Authorization: `Bearer ${SENTRY_AUTH_TOKEN}` },
        redirect: "error",
        signal: AbortSignal.timeout(15000),
      });
    } catch {
      if (attempt === 4) throw new Error("Cannot reach Sentry to verify debug files");
      continue;
    }
    if (response.status === 429 || response.status >= 500) continue;
    if (!response.ok) throw new Error(`Sentry debug file lookup failed (HTTP ${response.status})`);
    if (hasSymbols(await response.json(), id)) return;
  }
  throw new Error(`Sentry did not confirm both unwind and debug data for ${id}`);
}

async function upload() {
  const mac = process.env.RUNNER_OS === "macOS";
  const dist = mac ? "macos-universal" : "windows-x64";
  const maps = process.env.WELLSNAP_SENTRY_MAPS;
  const count = checkMaps("dist", maps);
  const target = "src-tauri/target";
  const binary = mac
    ? `${target}/universal-apple-darwin/release/bundle/macos/WellSnap.app/Contents/MacOS/WellSnap`
    : `${target}/release/wellsnap.exe`;
  const companions = mac
    ? ["aarch64", "x86_64"].map((arch) =>
        dwarfFile(`${target}/${arch}-apple-darwin/release/wellsnap.dSYM/Contents/Resources/DWARF`))
    : [`${target}/release/wellsnap.pdb`];
  const inspect = (file) => JSON.parse(sentry("debug-files", "check", "--json", file));
  const ids = checkNative(inspect(binary), companions.map(inspect));
  console.log(`${release} ${dist}: ${count} JS maps and ${ids.length} native debug files verified`);
  sentry("releases", "new", release);
  sentry("sourcemaps", "upload", "--release", release, "--dist", dist, "--url-prefix", "app:///assets",
    "--validate", "--strict", "--wait", join(maps, "assets"));
  sentry("debug-files", "upload", "--include-sources", "--wait", binary, ...companions);
  for (const id of ids) await verifySymbols(id);
  console.log(`Sentry processed ${dist} artifacts for ${release}`);
}

if (import.meta.main && process.argv[2] === "verify-js") {
  const staged = process.env.WELLSNAP_SENTRY_MAPS;
  const count = checkMaps("dist", staged);
  console.log(`${release} verified ${count} JS maps. Bundle SHA-256 ${mapDigest(staged)}`);
} else if (import.meta.main) {
  const env = process.env;
  checkToken(env.SENTRY_AUTH_TOKEN, env.SENTRY_ORG, env.SENTRY_URL || "https://sentry.io");
  switch (process.argv[2]) {
    case "preflight":
      sentry("releases", "list", "--raw");
      break;
    case "upload":
      await upload();
      break;
    case "finalize":
      sentry("releases", "finalize", release);
      break;
    default:
      throw new Error("Expected preflight, upload or finalize");
  }
}
