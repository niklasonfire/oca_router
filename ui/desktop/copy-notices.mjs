import { copyFile } from "node:fs/promises";

await Promise.all([
  ["../node_modules/preact/LICENSE", "LICENSE-PREACT.txt"],
  ["./node_modules/@tauri-apps/api/LICENSE-MIT", "LICENSE-TAURI.txt"],
].map(([source, destination]) => copyFile(
  new URL(source, import.meta.url),
  new URL(`./dist/${destination}`, import.meta.url),
)));
