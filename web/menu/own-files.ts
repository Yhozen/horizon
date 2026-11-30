// horizon.rccpr.tech, the public site: each player brings their own game files. The
// Horizon launcher prepares them from the player's own Minecraft: Java Edition 26.3
// (horizon-prepare); the player picks that folder here. The files are read in this tab,
// packed into the same archive the private site downloads (tools/web/pack.py's format),
// and kept in this browser's Cache Storage for the next visit. Nothing is uploaded.

/** The Minecraft version the game's resources must be prepared from. */
export const MINECRAFT = "26.3";
const MANIFEST = "horizon-resources.json";
const CACHE = "horizon-own-files-v1";
const KEY = "/__horizon_own_files__";

/** What the menu shows about the files. */
export interface FilesSummary { readonly files: number; readonly bytes: number }

export type PickEvent =
  | { readonly _tag: "Reading"; readonly done: number; readonly total: number }
  | { readonly _tag: "Ready"; readonly summary: FilesSummary }
  | { readonly _tag: "Rejected"; readonly error: string };

/** One file of the picked folder, by its path below the folder the player chose. */
export interface Entry { readonly path: string; read(): Promise<ArrayBuffer> }

/** Top-level folders the game doesn't read in the browser (pack.py's SKIP_DIRS). */
const SKIP_DIRS = new Set(["classes", "client-classes", "logs", "sounds"]);

/** The prepared resources' folder among the picked paths: the shallowest that holds
 * horizon-resources.json, so picking a parent (the launcher's version folder) works too. */
export function findRoot(paths: readonly string[]): string | undefined {
  let best: string | undefined;
  for (const path of paths) {
    if (path !== MANIFEST && !path.endsWith(`/${MANIFEST}`)) continue;
    const root = path.slice(0, path.length - MANIFEST.length);
    if (best === undefined || root.split("/").length < best.split("/").length) best = root;
  }
  return best;
}

/** Whether a path below the root goes in the archive (pack.py's rules). */
export function wanted(rel: string): boolean {
  if (rel.endsWith(".log")) return false;
  const top = rel.split("/")[0];
  if (rel.includes("/") && SKIP_DIRS.has(top)) return false;
  return !rel.startsWith("assets/minecraft/sounds/");
}

/** Why these prepared resources can't run here, or undefined when they can. */
export function checkManifest(text: string): string | undefined {
  let manifest: { minecraft?: unknown; content_profile?: unknown };
  try { manifest = JSON.parse(text); } catch { return `${MANIFEST} in that folder can't be read.`; }
  if (manifest.content_profile !== undefined && manifest.content_profile !== "vanilla") {
    return "That folder holds Horizon Open's bundle, not files prepared from Minecraft. Play it on open.rccpr.tech instead.";
  }
  if (manifest.minecraft !== MINECRAFT) {
    return `That folder was prepared from Minecraft ${String(manifest.minecraft ?? "(unknown)")}; this game needs ${MINECRAFT}.`;
  }
  return undefined;
}

/** The archive: repeated u32 path length, UTF-8 path, u32 data length, data (little endian). */
export async function packEntries(entries: readonly Entry[], progress: (done: number) => void = () => {}): Promise<ArrayBuffer> {
  const encoder = new TextEncoder();
  const parts: Uint8Array[] = [];
  let size = 0;
  for (const [index, entry] of entries.entries()) {
    const name = encoder.encode(entry.path), data = new Uint8Array(await entry.read());
    const head = new DataView(new ArrayBuffer(4));
    head.setUint32(0, name.length, true);
    const length = new DataView(new ArrayBuffer(4));
    length.setUint32(0, data.length, true);
    parts.push(new Uint8Array(head.buffer), name, new Uint8Array(length.buffer), data);
    size += 8 + name.length + data.length;
    if (index % 200 === 0) progress(index);
  }
  const out = new Uint8Array(size);
  let at = 0;
  for (const part of parts) { out.set(part, at); at += part.length; }
  return out.buffer;
}

/** From every picked file (paths relative to the picked folder) to the archive's entries. */
export async function prepare(all: readonly Entry[], progress: (event: PickEvent) => void): Promise<ArrayBuffer> {
  const root = findRoot(all.map((e) => e.path));
  if (root === undefined) throw new Error(`That folder has no ${MANIFEST}. Choose the "${MINECRAFT}" folder the Horizon launcher prepared (see "Your game files").`);
  const manifest = all.find((e) => e.path === root + MANIFEST)!;
  const problem = checkManifest(new TextDecoder().decode(await manifest.read()));
  if (problem) throw new Error(problem);
  const entries = all.filter((e) => e.path.startsWith(root))
    .map((e) => ({ path: e.path.slice(root.length), read: e.read }))
    .filter((e) => wanted(e.path))
    .sort((a, b) => (a.path < b.path ? -1 : a.path > b.path ? 1 : 0));
  return packEntries(entries, (done) => progress({ _tag: "Reading", done, total: entries.length }));
}

// THE BROWSER SIDE

type DirectoryHandle = {
  readonly kind: "directory"; readonly name: string;
  values(): AsyncIterable<DirectoryHandle | { readonly kind: "file"; readonly name: string; getFile(): Promise<File> }>;
};

/** Folders under which no prepared resources can be: skipped while looking for them. */
const DEEP = new Set(["assets", "worldgen", "data", "classes", "client-classes", "saves", "logs",
  "shaderpacks", "resourcepacks", "node_modules", ".git"]);

/** Every file of a picked folder (File System Access API), below the prepared root only
 * once it is found, so a parent folder isn't read whole. */
async function walk(handle: DirectoryHandle): Promise<Entry[]> {
  // First find the folder holding the manifest, breadth first, a few levels down.
  let level: [DirectoryHandle, string][] = [[handle, ""]];
  for (let depth = 0; depth < 7 && level.length; depth++) {
    const next: [DirectoryHandle, string][] = [];
    for (const [dir, prefix] of level) {
      for await (const child of dir.values()) {
        if (child.kind === "file" && child.name === MANIFEST) return collect(dir, prefix);
        if (child.kind === "directory" && !DEEP.has(child.name)) next.push([child, `${prefix}${child.name}/`]);
      }
    }
    level = next;
  }
  return [];
}

async function collect(dir: DirectoryHandle, prefix: string): Promise<Entry[]> {
  const out: Entry[] = [];
  const visit = async (d: DirectoryHandle, path: string) => {
    for await (const child of d.values()) {
      if (child.kind === "directory") {
        if (path === "" && SKIP_DIRS.has(child.name)) continue;
        await visit(child, `${path}${child.name}/`);
      } else {
        const file = child;
        out.push({ path: `${prefix}${path}${file.name}`, read: async () => (await file.getFile()).arrayBuffer() });
      }
    }
  };
  await visit(dir, "");
  return out;
}

/** The files of an <input webkitdirectory> pick, without the picked folder's own name. */
function fromInput(files: FileList): Entry[] {
  return Array.from(files, (file) => {
    const path = (file as File & { webkitRelativePath: string }).webkitRelativePath || file.name;
    return { path: path.slice(path.indexOf("/") + 1), read: () => file.arrayBuffer() };
  });
}

let archive: ArrayBuffer | undefined;

/** Opens the folder picker. Call it from the click itself: browsers only open pickers
 * during a user gesture. Progress and the result come as `horizon-own-files` events. */
export function pickFolder() {
  const emit = (detail: PickEvent) => window.dispatchEvent(new CustomEvent("horizon-own-files", { detail }));
  const run = async (entries: Promise<Entry[]>) => {
    try {
      const all = await entries;
      if (!all.length) throw new Error(`No ${MANIFEST} found in that folder. Choose the "${MINECRAFT}" folder the Horizon launcher prepared.`);
      emit({ _tag: "Reading", done: 0, total: all.length });
      const bytes = await prepare(all, emit);
      archive = bytes;
      const summary = { files: all.length, bytes: bytes.byteLength };
      await save(bytes, summary).catch((error: unknown) => console.warn("Your files couldn't be kept for next time", error));
      emit({ _tag: "Ready", summary });
    } catch (error) {
      if ((error as Error)?.name === "AbortError") return;
      emit({ _tag: "Rejected", error: String((error as Error)?.message ?? error) });
    }
  };
  const picker = (globalThis as { showDirectoryPicker?: (options: object) => Promise<DirectoryHandle> }).showDirectoryPicker;
  if (picker) {
    void run(picker({ id: "horizon-files", mode: "read" }).then(walk));
    return;
  }
  const input = document.createElement("input");
  input.type = "file";
  input.setAttribute("webkitdirectory", "");
  input.addEventListener("change", () => { if (input.files?.length) void run(Promise.resolve(fromInput(input.files))); }, { once: true });
  input.click();
}

async function save(bytes: ArrayBuffer, summary: FilesSummary) {
  const cache = await caches.open(CACHE);
  await cache.put(new URL(KEY, location.origin).href, new Response(bytes, { headers: {
    "Content-Type": "application/octet-stream", "X-Horizon-Files": JSON.stringify(summary) } }));
}

/** The files kept from an earlier visit, if any. */
export async function savedSummary(): Promise<FilesSummary | undefined> {
  try {
    const hit = await (await caches.open(CACHE)).match(new URL(KEY, location.origin).href);
    const header = hit?.headers.get("X-Horizon-Files");
    await hit?.body?.cancel();
    return header ? JSON.parse(header) as FilesSummary : undefined;
  } catch { return undefined; }
}

/** The archive to start the game with: this visit's pick, else the kept one. */
export async function ownArchive(): Promise<ArrayBuffer> {
  if (archive) return archive;
  const hit = await (await caches.open(CACHE)).match(new URL(KEY, location.origin).href).catch(() => undefined);
  if (!hit) throw new Error("Choose your game files first.");
  return hit.arrayBuffer();
}

/** Forgets the kept files (the menu's "Forget my files"). */
export async function forget() {
  archive = undefined;
  try { await (await caches.open(CACHE)).delete(new URL(KEY, location.origin).href); } catch {}
}
