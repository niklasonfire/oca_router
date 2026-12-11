import { copyFile } from "node:fs/promises";

await copyFile(
  new URL("../node_modules/preact/LICENSE", import.meta.url),
  new URL("../dist/LICENSE-PREACT.txt", import.meta.url),
);
