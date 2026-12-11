import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { setTimeout } from "node:timers/promises";
import { test } from "node:test";
import { JSDOM } from "jsdom";

const entry = new URL("../dist/index.html", import.meta.url);
const html = await readFile(entry, "utf8");
const script = await readFile(new URL(html.match(/<script[^>]+src="([^"]+)"/)[1], entry), "utf8");

async function openOverview(t, responses) {
  const dom = new JSDOM(html, { runScripts: "outside-only", url: "http://127.0.0.1:8080/ui/" });
  t.after(() => dom.window.close());
  const requests = [];
  dom.window.fetch = async (path, init) => {
    requests.push({ path, authorization: init.headers.get("Authorization") });
    return responses.shift();
  };
  dom.window.eval(script);
  return { window: dom.window, document: dom.window.document, requests };
}

async function until(assertion) {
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

test("an empty Gateway shows an empty device overview", async (t) => {
  const { document, requests } = await openOverview(t, [Response.json([])]);
  await until(() => assert.match(document.body.textContent, /No Native Devices configured/));
  assert.deepEqual(requests, [{ path: "/proxies", authorization: null }]);
});

test("Native Device reachability and Proxy Device presentation are independent", async (t) => {
  const { document } = await openOverview(t, [Response.json([
    {
      mac: "02:00:00:00:00:01",
      name: "Main left",
      port: 65000,
      reachable: false,
      device_profile: "linus14",
    },
    {
      mac: "02:00:00:00:00:02",
      name: "Main right",
      port: 65001,
      reachable: true,
      device_profile: "linus14",
      error: "Port is in use",
    },
  ])]);

  await until(() => {
    const rows = [...document.querySelectorAll("tbody tr")];
    assert.equal(rows.length, 2);
    assert.deepEqual([...rows[0].cells].map((cell) => cell.textContent),
      ["02:00:00:00:00:01", "linus14", "Offline", "Main left", "Presented", "65000"]);
    assert.deepEqual([...rows[1].cells].map((cell) => cell.textContent),
      ["02:00:00:00:00:02", "linus14", "Reachable", "Main right", "Not presentedPort is in use", "65001"]);
  });
});

test("the local WebUI retries bearer authentication without storing the token", async (t) => {
  const { window, document, requests } = await openOverview(t, [
    new Response(null, { status: 401 }),
    Response.json([]),
  ]);
  await until(() => assert.ok(document.querySelector('input[type="password"]')));
  document.querySelector('input[type="password"]').value = "local-test-token";
  document.querySelector("form").dispatchEvent(new window.Event("submit", { bubbles: true, cancelable: true }));
  await until(() => assert.match(document.body.textContent, /No Native Devices configured/));
  assert.deepEqual(requests, [
    { path: "/proxies", authorization: null },
    { path: "/proxies", authorization: "Bearer local-test-token" },
  ]);
  assert.equal(window.location.href, "http://127.0.0.1:8080/ui/");
  assert.equal(window.localStorage.length, 0);
  assert.equal(window.sessionStorage.length, 0);
});
