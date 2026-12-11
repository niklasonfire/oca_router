import assert from "node:assert/strict";
import { test } from "node:test";
import { openOverview, until } from "./browser.mjs";

test("an empty Scan reports no devices", async (t) => {
  const { document, requests } = openOverview(t, [Response.json([]), Response.json([])]);
  const scan = await button(document, "Scan");
  scan.click();
  await until(() => assert.match(document.body.textContent, /No Native Devices found/));
  assert.deepEqual(requests.at(-1), { path: "/scan", method: "POST", authorization: null });
});

async function button(document, label) {
  let target;
  await until(() => {
    target = Array.from(document.querySelectorAll("button")).find((item) => item.textContent.trim() === label);
    assert.ok(target && !target.disabled);
  });
  return target;
}

test("a mixed setup batch reports every outcome and refreshes the overview", async (t) => {
  const candidates = [
    { mac: "02:00:00:00:00:01", model: "Failing amp", address: "192.0.2.1", status: "controllable" },
    { mac: "02:00:00:00:00:02", model: "New amp", address: "192.0.2.2", status: "controllable" },
    { mac: "02:00:00:00:00:03", model: "Existing amp", address: "192.0.2.3", status: "controllable" },
    { mac: "02:00:00:00:00:04", model: "Managed amp", address: "192.0.2.4", status: "not_controllable" },
    { mac: "02:00:00:00:00:05", model: "Unknown model", address: "192.0.2.5", status: "no_device_profile" },
  ];
  const existing = {
    mac: candidates[2].mac, name: "Operator named amp", port: 65000, reachable: true, device_profile: "linus14",
  };
  const added = {
    mac: candidates[1].mac, name: "New Proxy Device", port: 65001, reachable: true, device_profile: "linus14",
  };
  const { document, requests } = openOverview(t, [
    Response.json([existing]),
    Response.json(candidates),
    Response.json({ error: "Native Device refused the Claim" }, { status: 409 }),
    Response.json(added, { status: 201 }),
    Response.json([existing, added]),
  ]);
  (await button(document, "Scan")).click();
  const panel = document.querySelector('[aria-labelledby="scan-heading"]');
  await until(() => {
    assert.match(panel.textContent, /Existing amp.*Already configured/s);
    assert.match(panel.textContent, /Managed amp.*Not controllable/s);
    assert.match(panel.textContent, /Unknown model.*No Device Profile/s);
    assert.equal(panel.querySelectorAll('input[type="checkbox"]').length, 2);
  });
  for (const checkbox of panel.querySelectorAll('input[type="checkbox"]')) checkbox.click();
  (await button(document, "Set up selected")).click();
  await until(() => {
    assert.match(panel.textContent, /Failing amp.*Native Device refused the Claim/s);
    assert.match(panel.textContent, /New amp.*Setup complete/s);
    assert.match(document.querySelector("main table").textContent, /New Proxy Device/);
  });
  assert.deepEqual(requests.map(({ path, method }) => [method, path]), [
    [undefined, "/proxies"],
    ["POST", "/scan"],
    ["POST", "/proxies/" + encodeURIComponent(candidates[0].mac)],
    ["POST", "/proxies/" + encodeURIComponent(candidates[1].mac)],
    [undefined, "/proxies"],
  ]);
});
