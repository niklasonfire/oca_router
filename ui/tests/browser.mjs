import { readFile } from "node:fs/promises";
import { setTimeout } from "node:timers/promises";
import { JSDOM } from "jsdom";

const entry = new URL("../dist/index.html", import.meta.url);
const html = await readFile(entry, "utf8");
const script = await readFile(new URL(html.match(/<script[^>]+src="([^"]+)"/)[1], entry), "utf8");

export function openOverview(t, responses) {
  const dom = new JSDOM(html, { runScripts: "outside-only", url: "http://127.0.0.1:8080/ui/" });
  t.after(() => dom.window.close());
  const requests = [];
  dom.window.fetch = async (path, init) => {
    requests.push({
      path,
      authorization: init.headers.get("Authorization"),
      ...(init.method && { method: init.method }),
      ...(init.body && { body: JSON.parse(init.body) }),
    });
    return responses.shift();
  };
  dom.window.eval(script);
  return { window: dom.window, document: dom.window.document, requests };
}

export async function until(assertion) {
  for (let attempt = 0; attempt < 30; attempt++) {
    try {
      assertion();
      return;
    } catch (error) {
      if (attempt === 29) throw error;
      await setTimeout(20);
    }
  }
}

