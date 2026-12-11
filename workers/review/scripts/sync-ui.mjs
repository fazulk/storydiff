import { cpSync, mkdirSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, "..");
const uiDir = resolve(root, "../../crates/storydiff-server/ui");
const publicDir = resolve(root, "public");
const assetsDir = resolve(publicDir, "assets");

mkdirSync(assetsDir, { recursive: true });
cpSync(resolve(uiDir, "index.html"), resolve(publicDir, "index.html"));
cpSync(resolve(uiDir, "app.css"), resolve(assetsDir, "app.css"));
cpSync(resolve(uiDir, "app.js"), resolve(assetsDir, "app.js"));
console.log("Synced storydiff-server UI into workers/review/public");
