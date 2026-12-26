import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { checkMaps, checkNative, checkToken, dwarfFile, hasSymbols, mapDigest } from "./sentry.mjs";

function scratch(t) {
  const dir = mkdtempSync(join(tmpdir(), "wellsnap-debug-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}

test("uploads require the configured organization and server, with no credential in errors", () => {
  const url = "https://sentry.io";
  const token = (org, url) => "sntrys_" + Buffer.from(JSON.stringify({ org, url })).toString("base64") + "_fixture";
  checkToken(token("test", url + "/"), "test", url);
  for (const bad of [undefined, "", "personal", "sntrys_invalid_fixture", token("other", url), token("test", "https://other.invalid")]) {
    assert.throws(() => checkToken(bad, "test", url), (error) =>
      error.message.includes("org:ci") && !error.message.includes("fixture"));
  }
});

const arm = { debug_id: "one", arch: "arm64" };
const x64 = { debug_id: "two", arch: "x86_64" };
const executable = { is_usable: true, features: "symtab, unwind", variants: [x64, arm] };
const file = (variant) => ({ is_usable: true, features: "debug", variants: [variant] });

test("both architectures must have their own line tables regardless of slice order", () => {
  assert.deepEqual(checkNative(executable, [file(arm), file(x64)]), ["two", "one"]);
  assert.throws(() => checkNative(executable, [file(arm)]));
  assert.throws(() => checkNative(executable, [file(arm), file(arm)]));
  assert.throws(() => checkNative(executable, [file(arm), { ...file(x64), features: "symtab" }]));
  assert.throws(() => checkNative({ ...executable, features: "debug" }, [file(arm), file(x64)]));
  const windows = { ...executable, variants: [x64] };
  assert.deepEqual(checkNative(windows, [file(x64)]), ["two"]);
  assert.throws(() => checkNative(windows, [file({ ...x64, debug_id: "stale" })]));
});

test("Cargo's macOS dSYM accepts a hashed filename but never guesses between two files", (t) => {
  const dir = scratch(t);
  const hashed = join(dir, "wellsnap-112233aabbcc");
  writeFileSync(hashed, "fixture");
  assert.equal(dwarfFile(dir), hashed);
  writeFileSync(join(dir, "wellsnap"), "fixture");
  assert.throws(() => dwarfFile(dir));
});

test("a retry can reuse both server files, but cannot mix debug IDs", () => {
  const exe = { debugId: "id", data: { features: ["unwind"] } };
  const pdb = { debugId: "id", data: { features: ["debug"] } };
  assert.ok(hasSymbols([pdb, exe], "id"));
  assert.ok(!hasSymbols([exe, { ...pdb, debugId: "other" }], "id"));
  assert.ok(!hasSymbols([pdb], "id"));
});

test("runtime, JS comment, map and packaged file must agree", (t) => {
  const dist = scratch(t);
  const staged = scratch(t);
  const id = "aaaabbbb-cccc-4ddd-8eee-ffff00001111";
  const source = `e._sentryDebugIds[t]="${id}";e._sentryDebugIdIdentifier="sentry-dbid-${id}";\n//# debugId=${id}`;
  const name = "assets/test.js";
  for (const dir of [dist, staged]) {
    mkdirSync(join(dir, "assets"));
    writeFileSync(join(dir, name), source);
  }
  writeFileSync(join(staged, name + ".map"), JSON.stringify({ debug_id: id, mappings: "AAAA", sourcesContent: ["test"] }));
  assert.equal(checkMaps(dist, staged), 1);
  const hash = mapDigest(staged);
  writeFileSync(join(dist, name), "different");
  assert.throws(() => checkMaps(dist, staged));
  for (const dir of [dist, staged]) writeFileSync(join(dir, name), source.replace(id, id.replace("aaaa", "bbbb")));
  assert.notEqual(mapDigest(staged), hash);
  assert.throws(() => checkMaps(dist, staged));
});

if (process.env.WELLSNAP_SENTRY_MAPS) {
  test("Vite staged a matching map for every packaged chunk, with no maps in dist", () => {
    assert.ok(checkMaps("dist", process.env.WELLSNAP_SENTRY_MAPS) > 0);
  });
}
