import assert from "node:assert/strict";
import { test } from "node:test";
import { openOverview, until } from "./browser.mjs";

const first = {
  mac: "02:22:00:00:00:11", name: "Monitor amp", port: 65000, reachable: true, device_profile: "LINUS14",
};
const second = {
  mac: "02:22:00:00:00:12", name: "Monitor amp", port: 65001, reachable: true, device_profile: "LINUS14",
};

test("removal identifies the chosen MAC and refreshes the surviving device", async (t) => {
  const { document, requests } = openOverview(t, [
    Response.json([first, second]),
    Response.json(second),
    Response.json([first]),
  ]);
  let row;
  await until(() => {
    row = [...document.querySelectorAll("main tbody tr")].find((item) => item.textContent.includes(second.mac));
    assert.ok(row?.querySelector("button"));
  });
  assert.match(row.querySelector("button").getAttribute("aria-label"), new RegExp(second.mac));
  row.querySelector("button").click();
  await until(() => assert.match(row.textContent, /Remove Monitor amp \(02:22:00:00:00:12\)\?/));
  assert.equal(requests.length, 1);
  [...row.querySelectorAll("button")].find((button) => button.textContent === "Cancel").click();
  await until(() => assert.equal(row.querySelectorAll("button").length, 1));
  assert.equal(requests.length, 1);
  row.querySelector("button").click();
  await until(() => assert.equal(row.querySelectorAll("button").length, 2));
  [...row.querySelectorAll("button")].find((button) => button.textContent === "Confirm removal").click();

  await until(() => {
    assert.match(document.querySelector('[role="status"]').textContent, /Removed Monitor amp \(02:22:00:00:00:12\)/);
    assert.deepEqual([...document.querySelectorAll("main tbody th")].map((cell) => cell.textContent), [first.mac]);
  });
  assert.deepEqual(requests.map(({ path, method }) => [method, path]), [
    [undefined, "/proxies"],
    ["DELETE", "/proxies/" + encodeURIComponent(second.mac)],
    [undefined, "/proxies"],
  ]);
});

test("failed removal identifies the device, displays the reason, and keeps its row", async (t) => {
  const { document } = openOverview(t, [
    Response.json([first]),
    Response.json({ error: "Could not save Gateway configuration" }, { status: 500 }),
  ]);
  let row;
  await until(() => {
    row = document.querySelector("main tbody tr");
    assert.ok(row);
  });
  row.querySelector("button").click();
  await until(() => assert.equal(row.querySelectorAll("button").length, 2));
  [...row.querySelectorAll("button")].find((button) => button.textContent === "Confirm removal").click();
  await until(() => {
    assert.match(document.querySelector('[role="alert"]').textContent, /02:22:00:00:00:11.*Could not save Gateway configuration/);
    assert.ok(document.querySelector("main tbody tr"));
  });
});
