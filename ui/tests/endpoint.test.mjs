import assert from "node:assert/strict";
import { test } from "node:test";
import { openOverview, until } from "./browser.mjs";

function choose(window, form, name, value) {
  const field = form.elements.namedItem(name);
  field.value = value;
  field.dispatchEvent(new window.Event("change", { bubbles: true }));
}

async function setupForm(document) {
  let form;
  await until(() => {
    form = document.querySelector('form[aria-labelledby="endpoint-heading"]');
    assert.ok(form && !form.querySelector("fieldset").disabled);
  });
  return form;
}

test("Endpoint setup by CODA uses automatic Device Profile selection", async (t) => {
  const added = {
    mac: "02:22:00:00:00:02", name: "Side fill", port: 65000, reachable: true, device_profile: "LINUS14",
  };
  const { document, requests } = openOverview(t, [
    Response.json([]), Response.json(added, { status: 201 }), Response.json([added]),
  ]);
  const form = await setupForm(document);
  form.elements.namedItem("endpoint").value = "rack.example:3000";
  form.elements.namedItem("name").value = "Side fill";
  form.requestSubmit();
  await until(() => assert.match(document.querySelector("main table").textContent, /Side fill/));
  assert.deepEqual(requests[1], {
    path: "/proxies",
    authorization: null,
    method: "POST",
    body: { adapter: "coda-legacy", endpoint: "rack.example:3000", name: "Side fill", settings: {} },
  });
});

test("SQ and SQ+ Endpoint setup use explicit Profiles and the appropriate Adapter settings", async (t) => {
  const added = {
    mac: "02:22:00:00:00:06", name: "Monitor console", port: 65004, reachable: true, device_profile: "SQ+",
    profile_warning: "The Adapter cannot verify the selected SQ Device Profile.",
  };
  const { window, document, requests } = openOverview(t, [
    Response.json([]),
    Response.json({ error: "Could not identify the Native Device MAC" }, { status: 502 }),
    Response.json(added, { status: 201 }),
    Response.json([added]),
  ]);
  const form = await setupForm(document);
  choose(window, form, "adapter", "allenheath-sq");
  await until(() => {
    assert.match(form.textContent, /NRPN Fader Law to Linear Taper/);
    assert.ok(form.elements.namedItem("profile").required);
  });
  form.elements.namedItem("endpoint").value = "192.0.2.31:51325";
  assert.equal(form.checkValidity(), false);
  choose(window, form, "profile", "SQ");
  await until(() => assert.ok(form.elements.namedItem("firmware")));
  form.elements.namedItem("midi_channel").value = "2";
  choose(window, form, "firmware", "1.6");
  form.requestSubmit();
  await until(() => assert.match(form.querySelector('[role="alert"]').textContent, /Could not identify the Native Device MAC/));
  assert.deepEqual(requests[1].body, {
    adapter: "allenheath-sq", endpoint: "192.0.2.31:51325", profile: "SQ", settings: { midi_channel: 2, firmware: "1.6" },
  });

  choose(window, form, "profile", "SQ+");
  await until(() => assert.equal(form.elements.namedItem("firmware"), null));
  form.requestSubmit();
  await until(() => {
    assert.match(form.querySelector('[role="status"]').textContent, /cannot verify the selected SQ Device Profile/);
    assert.match(document.querySelector("main table").textContent, /Monitor console/);
  });
  assert.deepEqual(requests[2].body, {
    adapter: "allenheath-sq", endpoint: "192.0.2.31:51325", profile: "SQ+", settings: { midi_channel: 2 },
  });
});
