// horizon.rccpr.tech, the public site: no sign-in, and no game files. The page, the WASM
// game, the open bundle (for the shared world) and the bundled shader pack; each player
// picks their own prepared Minecraft files in the page (web/menu/own-files.ts), which
// never leave their browser. It shares the private site's bucket, so it serves only the
// objects its own release names: never the private resource archive.
import { connect } from "cloudflare:sockets";
import { failure, publicAsset } from "./http.ts";
import { route, type Worlds } from "./open-route.ts";
import { bridgeWebSocket } from "./multiplayer.ts";
import { openExternalMinecraftPort } from "./multiplayer-port.ts";
import { assets, shell } from "../.build/public/shell.ts";

interface Env {
  BUCKET: R2Bucket;
  /** The shared Horizon world (open.rccpr.tech's `SharedWorld` entrypoint). */
  SHARED_WORLD?: Fetcher;
  /** The Java server Java Edition players join too (`host:port`). */
  MINECRAFT_SERVER?: string;
}

export default {
  fetch(request: Request, env: Env, ctx: Pick<ExecutionContext, "waitUntil">) {
    const url = new URL(request.url);
    if (!publicAsset(url.pathname, assets)) return failure("Not found", 404);
    const shared = env.SHARED_WORLD, server = env.MINECRAFT_SERVER;
    const worlds: Worlds = {
      ...(shared && { shared: () => shared.fetch(new Request("https://shared-world.internal/connect",
        { headers: { Upgrade: "websocket" } })) }),
      ...(server && { survival: async () => bridgeWebSocket(() => openExternalMinecraftPort(server, connect),
        (task) => ctx.waitUntil(task)) }),
    };
    return route(request, env.BUCKET, shell, worlds);
  },
};
