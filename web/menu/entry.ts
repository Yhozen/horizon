// Boots the menu on a page whose <html data-edition> names its site ("horizon", "public" or "open").
import { Runtime } from "foldkit";
import { Flags, Model, init, readFlags, subscriptions, update, view } from "./main.ts";

import { pickFolder } from "./own-files.ts";

const named = document.documentElement.dataset.edition;
const edition = named === "open" || named === "public" ? named : "horizon";
Runtime.run(Runtime.makeApplication({
  Model, Flags, init, update, view, subscriptions,
  container: document.getElementById("menu"),
}), { flags: readFlags(edition) });

// Right click places blocks: the browser's context menu must not open over the game
// (it would also end the pointer lock).
document.getElementById("horizon")?.addEventListener("contextmenu", (event) => event.preventDefault());

// The public site's folder picker opens from the click itself: browsers only open
// pickers during a user gesture, which a Foldkit command may run after.
document.addEventListener("click", (event) => {
  if ((event.target as Element | null)?.closest?.("#pick-files")) pickFolder();
});
