// horizon.rccpr.tech, the public site: its release carries no game files, its Worker
// serves only its own objects, and the page packs a player's own prepared folder the way
// tools/web/pack.py does.
import test from "node:test";
import assert from "node:assert/strict";
import { validateRelease, OWN_FILES } from "../release.js";
import { checkManifest, findRoot, prepare, wanted } from "../menu/own-files.ts";
import { publicAsset } from "../src/http.ts";

const sha = (c) => c.repeat(64);
const asset = (c, file, type) => ({ url: `/assets/${sha(c)}/${file}`, sha256: sha(c), size: 1, contentType: type });
const assets = { javascript: asset("a", "horizon-client.js", "text/javascript"), wasm: asset("b", "horizon-client_bg.wasm", "application/wasm") };

test("a public release needs no resources and may not carry them", () => {
  validateRelease({ format: 1, id: sha("c"), edition: OWN_FILES, assets });
  assert.throws(() => validateRelease({ format: 1, id: sha("c"), assets }), /resources/);
  assert.throws(() => validateRelease({ format: 1, id: sha("c"), edition: OWN_FILES,
    assets: { ...assets, resources: asset("d", "horizon-data.bin", "application/octet-stream") } }), /game files/);
});

test("the public Worker serves only its own release's objects", () => {
  const allowed = [assets.javascript.url, assets.wasm.url];
  assert.ok(publicAsset("/", allowed));
  assert.ok(publicAsset("/menu.js", allowed));
  assert.ok(publicAsset(assets.wasm.url, allowed));
  assert.ok(!publicAsset(`/assets/${sha("d")}/horizon-data.bin`, allowed));
});

test("the prepared folder is found below a parent and checked", () => {
  assert.equal(findRoot(["a/b", "26.3/horizon-resources.json", "26.3/x/horizon-resources.json"]), "26.3/");
  assert.equal(findRoot(["horizon-resources.json"]), "");
  assert.equal(findRoot(["x.json"]), undefined);
  assert.equal(checkManifest('{"minecraft":"26.3"}'), undefined);
  assert.match(checkManifest('{"minecraft":"26.2"}'), /26\.2/);
  assert.match(checkManifest('{"minecraft":"26.3","content_profile":"open"}'), /open\.rccpr\.tech/);
  assert.ok(wanted("assets/minecraft/textures/block/stone.png"));
  assert.ok(wanted("classes"));
  for (const path of ["export.log", "classes/A.class", "client-classes/B.class", "sounds/x.ogg", "assets/minecraft/sounds/a.ogg"]) {
    assert.ok(!wanted(path), path);
  }
});

test("a picked folder packs into pack.py's archive format", async () => {
  const file = (path, text) => ({ path, read: async () => new TextEncoder().encode(text).buffer });
  const bytes = new Uint8Array(await prepare([
    file("versions/v1/.local/horizon-client/26.3/horizon-resources.json", '{"minecraft":"26.3"}'),
    file("versions/v1/.local/horizon-client/26.3/b.json", "B"),
    file("versions/v1/.local/horizon-client/26.3/export.log", "no"),
    file("versions/v1/horizon-client", "binary"),
  ], () => {}));
  const view = new DataView(bytes.buffer), records = [];
  for (let at = 0; at < bytes.length;) {
    const n = view.getUint32(at, true); at += 4;
    const name = new TextDecoder().decode(bytes.slice(at, at + n)); at += n;
    const len = view.getUint32(at, true); at += 4;
    records.push([name, new TextDecoder().decode(bytes.slice(at, at + len))]); at += len;
  }
  assert.deepEqual(records, [["b.json", "B"], ["horizon-resources.json", '{"minecraft":"26.3"}']]);
  await assert.rejects(prepare([file("x/horizon-resources.json", '{"minecraft":"1.21"}')], () => {}), /1\.21/);
  await assert.rejects(prepare([file("x/y.json", "{}")], () => {}), /no horizon-resources\.json/);
});
