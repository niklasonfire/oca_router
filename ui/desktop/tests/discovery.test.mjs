import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { setTimeout } from "node:timers/promises";
import { test } from "node:test";
import { JSDOM } from "jsdom";

const entry = new URL("../dist/index.html", import.meta.url);
const html = await readFile(entry, "utf8");
const script = await readFile(new URL(html.match(/<script[^>]+src="([^"]+)"/)[1], entry), "utf8");

const rack = { id: "0123456789abcdef0123456789abcdef", name: "Monitor rack" };
const oldAddress = "192.0.2.31:8081";
const newAddress = "192.0.2.51:8081";

async function until(assertion) {
  for (let attempt = 0; attempt < 50; attempt++) {
    try {
      return assertion();
    } catch (error) {
      if (attempt === 49) throw error;
      await setTimeout(20);
    }
  }
}

function openDesktop(t, invoke, storage) {
  const dom = new JSDOM(html, { runScripts: "outside-only", url: "http://tauri.localhost" });
  t.after(() => dom.window.close());
  Object.defineProperty(dom.window, "localStorage", {
    value: { getItem: (key) => storage.get(key) ?? null, setItem: (key, value) => storage.set(key, value) },
  });
  dom.window.__TAURI_INTERNALS__ = { invoke };
  dom.window.eval(script);
  return dom;
}

function clickAddress(document, address) {
  const button = [...document.querySelectorAll("button")].find((item) => item.textContent.trim() === address);
  assert.ok(button);
  button.click();
}

test("a remembered server follows its discovered address and only authenticated status confirms it stopped", async (t) => {
  const storage = new Map();
  const invocations = [];
  let discovery = [{ ...rack, addresses: [oldAddress] }];
  let unreachable = true;

  async function invoke(command, args) {
    invocations.push({ command, args: { ...args } });
    switch (command) {
      case "gateway_selection": return null;
      case "discover_gateway_servers": return discovery;
      case "connect_management":
        if (args.address === newAddress && unreachable) throw "Could not reach the Gateway management service.";
        return {
          id: 1, address: args.address, controlAddress: null, managed: true,
          managerStatus: { status: "stopped", identity: rack }, error: null,
        };
      case "management_settings": return null;
      default: throw new Error(`Unexpected IPC command: ${command}`);
    }
  }

  const first = openDesktop(t, invoke, storage);
  const oldDoc = first.window.document;
  await until(() => assert.match(oldDoc.body.textContent, /Monitor rack/));
  clickAddress(oldDoc, oldAddress);
  await until(() => assert.equal(oldDoc.querySelector("#gateway-address").value, oldAddress));
  const oldInput = oldDoc.querySelector("#gateway-token");
  oldInput.value = "integration-token";
  oldInput.form.requestSubmit();

  await until(() => assert.match(oldDoc.body.textContent, /Stopped · Management service is available/));
  assert.deepEqual(invocations.find((call) => call.command === "connect_management").args, {
    address: oldAddress,
    token: "integration-token",
    expectedIdentity: rack.id,
  });
  assert.match(JSON.stringify([...storage.values()]), /Monitor rack/);
  assert.doesNotMatch(JSON.stringify([...storage.values()]), /integration-token/);
  first.window.close();

  discovery = [{ ...rack, addresses: [newAddress] }];
  const moved = openDesktop(t, invoke, storage);
  const doc = moved.window.document;
  await until(() => {
    assert.match(doc.body.textContent, new RegExp(newAddress));
    assert.equal(doc.querySelectorAll(".gateway-servers li").length, 1);
    assert.doesNotMatch(doc.body.textContent, new RegExp(oldAddress));
  });
  assert.doesNotMatch(doc.body.textContent, /Stopped/);
  assert.equal(invocations.filter((call) => call.command === "connect_management").length, 1);
  clickAddress(doc, newAddress);
  await until(() => assert.equal(doc.querySelector("#gateway-address").value, newAddress));
  const token = doc.querySelector("#gateway-token");
  assert.equal(token.value, "");
  token.value = "integration-token";
  token.form.requestSubmit();

  await until(() => assert.match(doc.body.textContent, /Could not reach the Gateway management service/));
  assert.doesNotMatch(doc.body.textContent, /Stopped/);
  assert.equal(doc.querySelector("#gateway-address").value, newAddress);
  unreachable = false;
  token.form.requestSubmit();
  await until(() => assert.match(doc.body.textContent, /Stopped · Management service is available/));
  assert.match(JSON.stringify([...storage.values()]), new RegExp(newAddress));
  assert.doesNotMatch(JSON.stringify([...storage.values()]), new RegExp(oldAddress));
  assert.doesNotMatch(JSON.stringify([...storage.values()]), /integration-token/);
  moved.window.close();

  discovery = [];
  const offline = openDesktop(t, invoke, storage);
  await until(() => {
    assert.match(offline.window.document.body.textContent, /Not discovered/);
    assert.match(offline.window.document.body.textContent, new RegExp(newAddress));
    assert.ok(offline.window.document.querySelector("#gateway-address"));
  });
});
