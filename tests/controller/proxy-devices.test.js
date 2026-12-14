// SPDX-FileCopyrightText: 2026 Niklas (niklasonfire)
// SPDX-License-Identifier: GPL-2.0-only

import assert from 'node:assert/strict';
import { execFile, spawn } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { once } from 'node:events';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';
import { test } from 'node:test';
import { RemoteDevice, TCPConnection } from 'aes70';
import { OcaNotificationDeliveryMode } from 'aes70/src/types/OcaNotificationDeliveryMode.js';
import { OcaMuteState } from 'aes70/src/types/OcaMuteState.js';
import multicastDns from 'multicast-dns';

const exec = promisify(execFile);
const target = fileURLToPath(new URL('../../target/', import.meta.url));
const bin = (name) => join(target, 'debug', name);
const serviceType = '_oca._tcp.local';
const loopback = '127.0.0.1';
const sparsePolls = ['active_poll_interval_ms: 60000', 'idle_poll_interval_ms: 60000'];

function observeLines(input) {
  const output = createInterface({ input });
  const lines = [];
  output.on('line', (line) => lines.push(line));
  return {
    lines,
    async waitFor(predicate) {
      const signal = AbortSignal.timeout(5_000);
      while (!predicate(lines)) await once(output, 'line', { signal });
    },
  };
}

async function start(t, program, args, readyPrefix, { stdin = 'ignore', log = false } = {}) {
  const child = spawn(bin(program), args, { stdio: [stdin, 'pipe', log ? 'pipe' : 'inherit'] });
  const logs = log ? observeLines(child.stderr) : null;
  const exited = once(child, 'close');
  t.after(async () => {
    child.kill();
    await exited;
  });
  const output = createInterface({ input: child.stdout });
  const [line] = await Promise.race([
    once(output, 'line', { signal: AbortSignal.timeout(10_000) }),
    exited.then(([code]) => {
      throw new Error(`${program} exited with code ${code} before reporting its address`);
    }),
  ]);
  assert.ok(line.startsWith(readyPrefix), line);
  return { address: line.slice(readyPrefix.length), child, exited, output, logs };
}

async function browse(t) {
  const browser = multicastDns({ bind: '0.0.0.0', interface: loopback });
  t.after(() => promisify(browser.destroy.bind(browser))());
  const packets = [];
  browser.on('response', (packet, sender) => {
    if (sender.address === loopback) packets.push([...packet.answers, ...packet.additionals]);
  });
  await once(browser, 'ready', { signal: AbortSignal.timeout(5_000) });
  const query = () => new Promise((resolve, reject) => {
    browser.query(serviceType, 'PTR', (error) => error ? reject(error) : resolve());
  });
  return {
    packets,
    async find(name, gatewayName, since = 0) {
      const fullname = `${name}.${serviceType}`;
      for (let attempt = 0; attempt < 20; attempt++) {
        await query();
        const records = packets.slice(since).flat().filter(({ ttl }) => ttl > 0);
        const ptr = records.some(
          (r) => r.type === 'PTR' && r.name === serviceType && r.data === fullname,
        );
        const srv = records.find((r) => r.type === 'SRV' && r.name === fullname);
        const txt = records.find((r) => r.type === 'TXT' && r.name === fullname
          && r.data.some((value) => String(value) === `proxy=${gatewayName}`));
        const address = srv && records.find((r) => r.type === 'A' && r.name === srv.data.target);
        if (ptr && srv && txt && address) {
          return { host: address.data, port: srv.data.port };
        }
        await delay(250);
      }
      assert.fail(`DNS-SD did not resolve ${fullname} with proxy=${gatewayName}`);
    },
    async assertAbsent(prefix, controlName, since) {
      const beforeQueries = packets.length;
      for (let attempt = 0; attempt < 8; attempt++) {
        await query();
        await delay(250);
      }
      const isService = (r) => r.type === 'PTR' && r.name === serviceType;
      assert.ok(packets.slice(beforeQueries).flat().some((r) =>
        isService(r) && r.ttl > 0 && r.data === `${controlName}.${serviceType}`
      ), `bounded DNS-SD browse did not see its positive control ${controlName}`);
      assert.ok(!packets.slice(since).flat().some((r) =>
        isService(r) && r.data.startsWith(prefix)
      ), 'refused Native Devices must never be advertised');
    },
    async expectGoodbyeBeforeRefusal(name, endpoint) {
      const fullname = `${name}.${serviceType}`;
      let sawGoodbye = false;
      const onResponse = (packet, sender) => {
        if (sender.address === loopback && [...packet.answers, ...packet.additionals].some((r) =>
          r.ttl === 0 && r.type === 'PTR' && r.name === serviceType && r.data === fullname
        )) sawGoodbye = true;
      };
      browser.on('response', onResponse);
      const signal = AbortSignal.timeout(5_000);
      try {
        // Keep a connection attempt in flight through shutdown. Compare the
        // events as the Controller receives them, without a post-goodbye delay.
        for (;;) {
          try {
            await probePort(endpoint, signal);
          } catch (error) {
            // Teardown can reset a connection whose handshake was already in flight.
            if (error.code === 'ECONNRESET') continue;
            assert.equal(error.code, 'ECONNREFUSED', `probing ${fullname}: ${error}`);
            assert.ok(sawGoodbye, `port refused before the goodbye for ${fullname}`);
            return;
          }
        }
      } finally {
        browser.off('response', onResponse);
      }
    },
  };
}

async function connect(t, endpoint) {
  const connection = await TCPConnection.connect({
    ...endpoint, connectSignal: AbortSignal.timeout(5_000),
  });
  const device = new RemoteDevice(connection);
  t.after(() => device.close());
  await connection.wait_for_keepalive(1, AbortSignal.timeout(5_000));
  return device;
}

async function probePort(endpoint, connectSignal) {
  const connection = await TCPConnection.connect({ ...endpoint, connectSignal });
  connection.close();
}

async function simulatorCommand(simulator, command) {
  const response = once(simulator.output, 'line', { signal: AbortSignal.timeout(5_000) });
  simulator.child.stdin.write(`${command}\n`);
  const [line] = await response;
  return line;
}

async function setFrontPanel(simulator, command) {
  assert.equal(await simulatorCommand(simulator, command), 'OK');
}

async function checkIdentity(device, model, mac, name, gatewayName) {
  const manager = device.DeviceManager;
  assert.equal((await manager.GetManufacturer()).Name, 'CODA Audio');
  assert.equal((await manager.GetProduct()).Name, model);
  assert.equal(await manager.GetSerialNumber(), mac);
  assert.equal(await manager.GetDeviceName(), name);
  assert.equal(await manager.GetMessage(), gatewayName);
}

async function checkTree(device) {
  const blocks = (await device.Root.GetMembers()).map((member) => device.resolve_object(member));
  assert.equal(blocks.length, 4);
  const channels = [];
  for (const block of blocks) {
    assert.equal(block.constructor.ClassName, 'OcaBlock');
    channels.push(await block.GetRole());
    const members = (await block.GetMembers()).map((member) => device.resolve_object(member));
    assert.equal(members.length, 2);
    const roles = new Map();
    for (const object of members) roles.set(await object.GetRole(), object);
    const gain = roles.get('Gain');
    const mute = roles.get('Mute');
    assert.equal(gain?.constructor.ClassName, 'OcaGain');
    assert.equal(mute?.constructor.ClassName, 'OcaMute');
    const [, min, max] = await gain.GetGain();
    assert.equal(min, -99.0);
    assert.equal(max, 15.0);
  }
  assert.deepEqual(channels.sort(), ['Channel 1', 'Channel 2', 'Channel 3', 'Channel 4']);
}

test('Controllers read current Gain in dB and Mute after front-panel changes', {
  timeout: 15_000,
}, async (t) => {
  const mac = '02:36:84:51:00:04';
  const config = await mkdtemp(join(target, 'controller-read-test-'));
  t.after(() => rm(config, { recursive: true, force: true }));
  await writeFile(join(config, 'config.yaml'), [
    'proxy_advertise_mdns: false', 'proxy_port_min: 0', 'proxy_port_max: 0', ...sparsePolls, '',
  ].join('\n'));
  const simulator = await start(t, 'coda-legacy-sim',
    ['--bind', '127.0.0.1:0', '--model', 'LINUS14', '--mac', mac, '--stdin-control'],
    'Native Simulator listening on ', { stdin: 'pipe' });
  const gateway = await start(t, 'ocagwd', [
    '--port', '0', '--config-dir', config, '--scan-target', simulator.address,
  ], 'Control API listening on ');
  const ocagw = async (...args) => JSON.parse((await exec(bin('ocagw'),
    ['--address', gateway.address, ...args],
    { env: { ...process.env, OCAGW_TOKEN: '' }, timeout: 5_000 })).stdout);
  assert.equal((await ocagw('scan')).length, 1);
  const { port } = await ocagw('device', 'add', mac);
  const device = await connect(t, { host: loopback, port });
  const block = device.resolve_object((await device.Root.GetMembers())[0]);
  assert.equal(await block.GetRole(), 'Channel 1');
  const objects = new Map();
  for (const member of await block.GetMembers()) {
    const object = device.resolve_object(member);
    objects.set(await object.GetRole(), object);
  }
  const gain = objects.get('Gain');
  const mute = objects.get('Mute');
  await setFrontPanel(simulator, 'gain 1 -98');
  await setFrontPanel(simulator, 'mute 1 1');
  assert.deepEqual([...(await gain.GetGain())], [Math.fround(-9.8), -99, 15]);
  assert.equal((await mute.GetState()).name, 'Muted');
  assert.equal((await ocagw('get', mac, 'Channel 1/Gain')).value, -9.8);
  assert.equal((await ocagw('get', mac, 'Channel 1/Mute')).value, true);

  await setFrontPanel(simulator, 'gain 1 64');
  await setFrontPanel(simulator, 'mute 1 0');
  await ocagw('scan');
  assert.deepEqual([...(await gain.GetGain())], [Math.fround(6.4), -99, 15]);
  assert.equal((await mute.GetState()).name, 'Unmuted');
  await ocagw('scan');
  await setFrontPanel(simulator, 'stray *GAIN=1,0,151');
  await assert.rejects(gain.GetGain(), (error) => error.status?.name === 'DeviceError');
});

async function writeTestGateway(t, replyTimeout = 2_000, twoDevices = false, configLines = sparsePolls) {
  const mac = '02:36:84:51:00:06';
  const otherMac = '02:36:84:51:00:07';
  const config = await mkdtemp(join(target, 'controller-write-test-'));
  t.after(() => rm(config, { recursive: true, force: true }));
  await writeFile(join(config, 'config.yaml'), [
    'proxy_advertise_mdns: false', 'proxy_port_min: 0', 'proxy_port_max: 0',
    `coda_legacy_reply_timeout_ms: ${replyTimeout}`, ...configLines, '',
  ].join('\n'));
  const startSimulator = (mac) => start(t, 'coda-legacy-sim',
    ['--bind', '127.0.0.1:0', '--model', 'LINUS14', '--mac', mac, '--stdin-control', '--log-packets'],
    'Native Simulator listening on ', { stdin: 'pipe', log: true });
  const simulator = await startSimulator(mac);
  const targets = ['--scan-target', simulator.address];
  const otherSimulator = twoDevices ? await startSimulator(otherMac) : null;
  if (otherSimulator) targets.push('--scan-target', otherSimulator.address);
  const gateway = await start(t, 'ocagwd', [
    '--port', '0', '--config-dir', config, ...targets, '--log-native-queue',
  ], 'Control API listening on ', { log: true });
  const ocagw = async (...args) => JSON.parse((await exec(bin('ocagw'),
    ['--address', gateway.address, ...args],
    { env: { ...process.env, OCAGW_TOKEN: '' }, timeout: 5_000 })).stdout);
  assert.equal((await ocagw('scan')).length, twoDevices ? 2 : 1);
  const { port } = await ocagw('device', 'add', mac);
  const getController = async (port) => {
    const device = await connect(t, { host: loopback, port });
    const block = device.resolve_object((await device.Root.GetMembers())[0]);
    const members = (await block.GetMembers()).map((member) => device.resolve_object(member));
    const gain = members.find((object) => object.constructor.ClassName === 'OcaGain');
    const mute = members.find((object) => object.constructor.ClassName === 'OcaMute');
    return { device, gain, mute };
  };
  const other = twoDevices ? await ocagw('device', 'add', otherMac) : null;
  const native = async (request) => (await ocagw('native', 'send', mac, request)).reply;
  return {
    controller: () => getController(port),
    otherController: other && (() => getController(other.port)),
    gateway, native, ocagw, mac, simulator, otherSimulator,
  };
}

test('Controllers confirm Gain and Mute on the Native Simulator', {
  timeout: 15_000,
}, async (t) => {
  const { controller, native } = await writeTestGateway(t);
  const { gain, mute } = await controller();
  await gain.SetGain(-8.5);
  assert.equal(await native('*GET_GAIN=0'), '*GAIN=1,0,-85');
  await mute.SetState(OcaMuteState.Muted);
  assert.equal(await native('*GET_MUTE=1'), '*MUTE=1');
  await mute.SetState(OcaMuteState.Unmuted);
  assert.equal(await native('*GET_MUTE=1'), '*MUTE=0');
  for (const invalid of [-99.01, 15.01, NaN]) {
    await assert.rejects(gain.SetGain(invalid), (error) => error.status?.name === 'ParameterOutOfRange');
  }
  assert.equal(await native('*GET_GAIN=0'), '*GAIN=1,0,-85');
});

test('A Controller locks Gain against another Controller until it unlocks', {
  timeout: 15_000,
}, async (t) => {
  const { controller, native, simulator } = await writeTestGateway(t);
  const [owner, other] = await Promise.all([controller(), controller()]);
  assert.equal(await owner.gain.GetLockable(), true);
  await owner.gain.SetLockNoWrite();
  await owner.gain.SetGain(-3);
  const before = (await simulatorCounts(simulator))['*SET_GAIN'];
  assert.equal(before, 1);

  await assert.rejects(other.gain.SetGain(-6), (error) => error.status?.name === 'Locked');
  assert.equal(await native('*GET_GAIN=0'), '*GAIN=1,0,-30');
  const locked = (await simulatorCounts(simulator))['*SET_GAIN'];
  assert.equal(locked, before, 'a locked-out SET reached the Native Simulator');

  await owner.gain.Unlock();
  await other.gain.SetGain(-6);
  assert.equal(await native('*GET_GAIN=0'), '*GAIN=1,0,-60');
  const unlocked = (await simulatorCounts(simulator))['*SET_GAIN'];
  assert.equal(unlocked, before + 1);
  t.diagnostic(`Native Simulator Gain SET count before, during and after the rejected write: ${before}, ${locked}, ${unlocked}`);
});

test('Controller and CLI Gain writes round decimal halves away from zero', {
  timeout: 15_000,
}, async (t) => {
  const { controller, native, ocagw, mac } = await writeTestGateway(t);
  const { gain } = await controller();
  for (const [requested, confirmed, tenths] of [[1.05, 1.1, 11], [-6.05, -6.1, -61]]) {
    await gain.SetGain(requested);
    assert.equal(await native('*GET_GAIN=0'), `*GAIN=1,0,${tenths}`);
    await gain.SetGain(0);
    assert.equal((await ocagw('set', mac, 'Channel 1/Gain', String(requested))).value, confirmed);
    assert.equal(await native('*GET_GAIN=0'), `*GAIN=1,0,${tenths}`);
  }
});

test('A Controller gets DeviceError if the Native Simulator drops or alters a write', {
  timeout: 15_000,
}, async (t) => {
  const { controller, native, simulator } = await writeTestGateway(t);
  const { gain, mute } = await controller();
  await setFrontPanel(simulator, 'drop-write');
  await assert.rejects(gain.SetGain(-6), (error) => error.status?.name === 'DeviceError');
  assert.equal(await native('*GET_GAIN=0'), '*GAIN=1,0,0');
  await setFrontPanel(simulator, 'alter-write');
  await assert.rejects(mute.SetState(OcaMuteState.Muted), (error) => error.status?.name === 'DeviceError');
  assert.equal(await native('*GET_MUTE=1'), '*MUTE=0');
});

function nativeRequests(simulator) {
  return simulator.logs.lines.map((line) => line.match(/ Received .* "(\*(?:SET|GET)_(?:GAIN|MUTE)=[^"]+)"$/)?.[1])
    .filter(Boolean);
}

function waitForQueuedTransactions(gateway, count) {
  return gateway.logs.waitFor((lines) =>
    lines.filter((line) => line.startsWith('Queued transaction for Native Device')).length === count);
}

test('The first poll seeds Gain and Mute without notifying a subscribed Controller', {
  timeout: 15_000,
}, async (t) => {
  const { controller, simulator } = await writeTestGateway(t, 2_000, false, [
    'active_poll_interval_ms: 300',
  ]);
  await setFrontPanel(simulator, 'gain 1 -98');
  await setFrontPanel(simulator, 'mute 1 1');
  await setFrontPanel(simulator, 'hold');
  const { gain, mute } = await controller();
  await simulator.logs.waitFor(() => nativeRequests(simulator).includes('*GET_GAIN=0'));
  const events = [];
  gain.OnGainChanged.subscribe((value) => events.push(value));
  mute.OnStateChanged.subscribe((state) => events.push(state.name));
  await mute.GetRole();
  await setFrontPanel(simulator, 'release');
  await simulator.logs.waitFor(() => nativeRequests(simulator).includes('*GET_MUTE=4'));
  const [value] = await gain.GetGain();
  assert.equal(value, Math.fround(-9.8));
  assert.equal((await mute.GetState()).name, 'Muted');
  assert.deepEqual(events, []);
});

test('A subscribed Controller sees front-panel changes at the active poll cadence', {
  timeout: 15_000,
}, async (t) => {
  const useDefaultPoll = process.env.OCAGW_TEST_DEFAULT_POLL === '1';
  const pollMs = useDefaultPoll ? 1_000 : 300;
  const pollConfig = useDefaultPoll ? [] : [`active_poll_interval_ms: ${pollMs}`];
  const notificationDeadlineMs = pollMs + 400;
  const { controller, simulator } = await writeTestGateway(t, 2_000, false, pollConfig);
  const { gain, mute } = await controller();
  await simulator.logs.waitFor(() => nativeRequests(simulator).includes('*GET_MUTE=4'));
  const events = [];
  const changes = new EventTarget();
  function record(property, value, change) {
    events.push([property, value, change.name]);
    changes.dispatchEvent(new Event(property));
  }
  gain.OnGainChanged.subscribe((value, change) => record('Gain', value, change));
  mute.OnStateChanged.subscribe((state, change) => record('Mute', state.name, change));
  await mute.GetRole();

  for (const [property, command, expected] of [
    ['Gain', 'gain 1 -98', Math.fround(-9.8)],
    ['Mute', 'mute 1 1', 'Muted'],
  ]) {
    const started = performance.now();
    const notification = once(changes, property, { signal: AbortSignal.timeout(notificationDeadlineMs) })
      .then(() => performance.now() - started);
    const [elapsed] = await Promise.all([notification, setFrontPanel(simulator, command)]);
    t.diagnostic(`Front-panel ${property} PropertyChanged in ${elapsed.toFixed(1)} ms at a ${pollMs} ms poll interval`);
    assert.ok(elapsed <= notificationDeadlineMs, `${property} missed the poll interval plus 400 ms`);
    assert.deepEqual(events.splice(0), [[property, expected, 'CurrentChanged']]);
  }

  const cycles = () => nativeRequests(simulator).filter((request) => request === '*GET_MUTE=4').length;
  const before = cycles();
  await setFrontPanel(simulator, 'gain 1 -98');
  await setFrontPanel(simulator, 'mute 1 1');
  await simulator.logs.waitFor(() => cycles() >= before + 2);
  await mute.GetRole();
  assert.deepEqual(events, []);
});

test('A queued confirmed write and Native command run before queued polls', {
  timeout: 15_000,
}, async (t) => {
  const { controller, gateway, native, simulator } = await writeTestGateway(t, 2_000, false, []);
  await setFrontPanel(simulator, 'hold');
  const { gain } = await controller();
  await simulator.logs.waitFor(() => nativeRequests(simulator).includes('*GET_GAIN=0'));
  await waitForQueuedTransactions(gateway, 7);
  const write = gain.SetGain(-6);
  await waitForQueuedTransactions(gateway, 8);
  const explicit = native('*GET_GAIN=3');
  await waitForQueuedTransactions(gateway, 9);
  assert.deepEqual(nativeRequests(simulator), ['*GET_GAIN=0']);
  await setFrontPanel(simulator, 'release');
  await Promise.all([write, explicit]);
  await simulator.logs.waitFor(() => nativeRequests(simulator).includes('*GET_MUTE=1'));
  const packets = nativeRequests(simulator).slice(0, 5);
  t.diagnostic(`Native Simulator received ${packets.join(' → ')}`);
  assert.deepEqual(packets, [
    '*GET_GAIN=0', '*SET_GAIN=1,0,-60', '*GET_GAIN=0', '*GET_GAIN=3', '*GET_MUTE=1',
  ]);
});

test('Explicit Gets share in-flight and queued polls and bring the queued read forward', {
  timeout: 15_000,
}, async (t) => {
  const { controller, gateway, simulator } = await writeTestGateway(t, 2_000, false, []);
  await setFrontPanel(simulator, 'hold');
  const { device, gain } = await controller();
  const lastBlock = device.resolve_object((await device.Root.GetMembers()).at(-1));
  const mute = (await lastBlock.GetMembers()).map((member) => device.resolve_object(member))
    .find((object) => object.constructor.ClassName === 'OcaMute');
  await simulator.logs.waitFor(() => nativeRequests(simulator).includes('*GET_GAIN=0'));
  await waitForQueuedTransactions(gateway, 7);
  const inFlight = gain.GetGain();
  const queued = mute.GetState();
  await gateway.logs.waitFor((lines) =>
    lines.some((line) => line.startsWith('Joined Gain(1) read')) &&
    lines.some((line) => line.startsWith('Joined Mute(4) read')));
  await setFrontPanel(simulator, 'release');
  const [[gainValue], muteValue] = await Promise.all([inFlight, queued]);
  assert.equal(gainValue, 0);
  assert.equal(muteValue.name, 'Unmuted');
  await simulator.logs.waitFor(() => nativeRequests(simulator).length >= 8);
  const packets = nativeRequests(simulator).slice(0, 8);
  t.diagnostic(`Shared poll packets ${packets.join(' → ')}`);
  assert.deepEqual(packets, [
    '*GET_GAIN=0', '*GET_MUTE=4', '*GET_MUTE=1', '*GET_GAIN=1',
    '*GET_MUTE=2', '*GET_GAIN=2', '*GET_MUTE=3', '*GET_GAIN=3',
  ]);
});

function pollCycleTimes(simulator) {
  const toMilliseconds = { ns: 1e-6, 'µs': 1e-3, ms: 1, s: 1000 };
  return simulator.logs.lines.flatMap((line) => {
    const match = line.match(/^([\d.]+)(ns|µs|ms|s) Received .* "\*GET_MUTE=4"$/);
    return match ? [Number(match[1]) * toMilliseconds[match[2]]] : [];
  });
}

async function simulatorCounts(simulator, command = 'counts') {
  const line = await simulatorCommand(simulator, command);
  assert.match(line, /^OK(?: |$)/);
  return Object.fromEntries(line.split(' ').slice(1).map((count) => {
    const [command, value] = count.split('=');
    return [command, Number(value)];
  }));
}

test('Polling runs ten times faster while any Controller session is open', {
  timeout: 20_000,
}, async (t) => {
  const { controller, simulator } = await writeTestGateway(t, 2_000, false, [
    'active_poll_interval_ms: 300', 'idle_poll_interval_ms: 3000',
  ]);
  const cycles = () => pollCycleTimes(simulator);
  async function nextCycle() {
    const next = cycles().length;
    await simulator.logs.waitFor(() => cycles().length > next);
    return cycles()[next];
  }
  const initial = await simulatorCounts(simulator);
  assert.equal(initial['*GET_GAIN'] ?? 0, 0);
  assert.equal(initial['*GET_MUTE'] ?? 0, 0);
  await nextCycle();
  const [first, second] = await Promise.all([controller(), controller()]);
  const activeStart = await nextCycle();
  const active = await nextCycle() - activeStart;
  first.device.close();
  const stillActiveStart = await nextCycle();
  const stillActive = await nextCycle() - stillActiveStart;
  second.device.close();
  const idleStart = await nextCycle();
  const idle = await nextCycle() - idleStart;
  const counts = await simulatorCounts(simulator);
  t.diagnostic(`Poll intervals active ${active.toFixed(1)} ms, one session left ${stillActive.toFixed(1)} ms, idle ${idle.toFixed(1)} ms, idle/active ${(idle / active).toFixed(2)}×`);
  t.diagnostic(`Native Simulator counts ${JSON.stringify(counts)}`);
  for (const interval of [active, stillActive]) {
    const ratio = idle / interval;
    assert.ok(ratio >= 7 && ratio <= 14, `idle/active ratio was ${ratio.toFixed(2)}×`);
  }
  // Both counts come from a single Simulator snapshot. It may include the
  // beginning of the next cycle, in which Gain precedes its paired Mute.
  const gainReads = counts['*GET_GAIN'];
  const muteReads = counts['*GET_MUTE'];
  assert.ok(muteReads >= 28, `expected at least seven complete cycles, saw ${muteReads} Mute reads`);
  assert.ok(gainReads === muteReads || gainReads === muteReads + 1, JSON.stringify(counts));
});

test('A silent Native Device returns DeviceError within the confirmation deadline', {
  timeout: 15_000,
}, async (t) => {
  const confirmationMs = 200;
  const toleranceMs = 175;
  const { controller, native, simulator } = await writeTestGateway(t, confirmationMs);
  const { gain } = await controller();
  await setFrontPanel(simulator, 'drop-write');
  const since = simulator.logs.lines.length;
  assert.ok(simulator.child.kill('SIGSTOP'));
  try {
    const started = performance.now();
    await assert.rejects(gain.SetGain(-6), (error) => error.status?.name === 'DeviceError');
    const elapsed = performance.now() - started;
    assert.ok(elapsed <= confirmationMs + toleranceMs, `DeviceError arrived after ${elapsed} ms`);
    t.diagnostic(`DeviceError received in ${elapsed.toFixed(1)} ms with a ${confirmationMs} ms deadline`);
  } finally {
    simulator.child.kill('SIGCONT');
  }
  await simulator.logs.waitFor(() => nativeRequests(simulator).includes('*GET_GAIN=0'));
  const received = simulator.logs.lines.slice(since).filter((line) => line.includes(' Received '));
  assert.ok(received[0].endsWith(' "*SET_GAIN=1,0,-60"'), received[0]);
  assert.ok(received[1].endsWith(' "*GET_GAIN=0"'), received[1]);
  assert.equal(await native('*GET_GAIN=0'), '*GAIN=1,0,0');
});

test('A silent in-flight poll does not extend the write confirmation deadline', {
  timeout: 15_000,
}, async (t) => {
  const confirmationMs = 200;
  const { controller, gateway, simulator } = await writeTestGateway(t, confirmationMs, false, [
    'active_poll_interval_ms: 300',
  ]);
  await setFrontPanel(simulator, 'hold');
  const { gain } = await controller();
  await simulator.logs.waitFor(() => nativeRequests(simulator).includes('*GET_GAIN=0'));
  await waitForQueuedTransactions(gateway, 7);
  assert.ok(simulator.child.kill('SIGSTOP'));
  try {
    const started = performance.now();
    const result = assert.rejects(gain.SetGain(-6), (error) => error.status?.name === 'DeviceError');
    await Promise.all([waitForQueuedTransactions(gateway, 8), result]);
    const elapsed = performance.now() - started;
    t.diagnostic(`DeviceError with an in-flight poll in ${elapsed.toFixed(1)} ms`);
    assert.ok(elapsed <= confirmationMs + 175, `DeviceError arrived after ${elapsed} ms`);
  } finally {
    simulator.child.kill('SIGCONT');
  }
});

test('A Controller rejects a late read-back', {
  timeout: 15_000,
}, async (t) => {
  const { controller, native, simulator } = await writeTestGateway(t);
  const writer = await controller();
  await setFrontPanel(simulator, 'hold');
  await assert.rejects(writer.gain.SetGain(-6), (error) => error.status?.name === 'DeviceError');
  await setFrontPanel(simulator, 'release');
  await simulator.logs.waitFor((lines) => lines.some((line) =>
    line.includes(' Sending ') && line.endsWith(' "*GAIN=1,0,-60"')));
  assert.equal(await native('*GET_GAIN=0'), '*GAIN=1,0,-60');
});

test('A slow Native Device only delays its own backed reads that need UDP', {
  timeout: 15_000,
}, async (t) => {
  const slowReplyMs = Number(process.env.OCAGW_TEST_SLOW_REPLY_MS ?? 2_000);
  const normalMs = 200;
  assert.ok(Number.isInteger(slowReplyMs) && slowReplyMs >= 1_000 && slowReplyMs <= 8_000,
    'OCAGW_TEST_SLOW_REPLY_MS must be an integer from 1000 to 8000');
  const { controller, otherController, simulator, otherSimulator } =
    await writeTestGateway(t, slowReplyMs + 2_000, true);
  const [writer, sameProxy, otherProxy] = await Promise.all([controller(), controller(), otherController()]);
  await Promise.all([
    setFrontPanel(simulator, 'mute 1 1'), setFrontPanel(otherSimulator, 'mute 1 1'),
  ]);
  await setFrontPanel(simulator, 'hold');

  async function measure(label, request) {
    const started = performance.now();
    let completed;
    try {
      const value = await request();
      completed = performance.now();
      return { label, value, completed, elapsed: completed - started };
    } finally {
      const duration = (completed ?? performance.now()) - started;
      t.diagnostic(`${label}: ${duration.toFixed(1)} ms`);
    }
  }
  const write = Promise.allSettled([measure('Slow Gain write', () => writer.gain.SetGain(-6))]);
  await simulator.logs.waitFor(() => nativeRequests(simulator).includes('*GET_GAIN=0'));
  t.diagnostic(`Holding the Gain read-back for ${slowReplyMs} ms. Normal read limit ${normalMs} ms.`);
  let released;
  const release = delay(slowReplyMs).then(() => {
    released = performance.now();
    return setFrontPanel(simulator, 'release');
  });
  const results = await Promise.allSettled([
    measure('Same Proxy Device backed Mute', () => sameProxy.mute.GetState()),
    measure('Same Controller static Mute role', () => writer.mute.GetRole()),
    measure('Second Controller static Mute role', () => sameProxy.mute.GetRole()),
    measure('Other Proxy Device backed Mute', () => otherProxy.mute.GetState()),
    measure('Other Proxy Device static Mute role', () => otherProxy.mute.GetRole()),
    release,
  ]);
  const [gainWrite, sameBacking, ...fastReads] = [...await write, ...results].map((result) => {
    if (result.status === 'rejected') throw result.reason;
    return result.value;
  }).slice(0, -1); // The last result is the Simulator's release acknowledgement.
  assert.equal(sameBacking.value.name, 'Muted');
  assert.deepEqual(fastReads.map(({ value }) => value.name ?? value), ['Mute', 'Mute', 'Muted', 'Mute']);

  for (const { label, completed } of [gainWrite, sameBacking]) {
    assert.ok(completed >= released, `${label} completed before the Native Simulator released the reply`);
    assert.ok(completed - released <= normalMs, `${label} missed the ${normalMs} ms limit after release`);
  }
  for (const { label, elapsed, completed } of fastReads) {
    assert.ok(completed < released && elapsed <= normalMs, `${label} missed the ${normalMs} ms limit before release`);
  }
  const packets = simulator.logs.lines;
  const gainReply = packets.findIndex((line) => line.includes(' Sending ') && line.endsWith(' "*GAIN=1,0,-60"'));
  const muteRequest = packets.findIndex((line) => line.includes(' Received ') && line.endsWith(' "*GET_MUTE=1"'));
  assert.ok(gainReply >= 0 && muteRequest > gainReply, 'Mute reached the Native Simulator before the Gain reply');
  await otherSimulator.logs.waitFor(() => nativeRequests(otherSimulator).includes('*GET_MUTE=1'));
});

test('Controllers receive one confirmed change per OCA and CLI write', {
  timeout: 15_000,
}, async (t) => {
  const { controller, native, ocagw, mac } = await writeTestGateway(t);
  const writer = await controller();
  const subscriber = await controller();
  const notifications = [];
  subscriber.gain.OnGainChanged.subscribe((value, change) => notifications.push([value, change.name]));
  // The subscription command and this Get travel in order on the same connection.
  await subscriber.gain.GetRole();

  await writer.gain.SetGain(-6.04);
  assert.equal(await native('*GET_GAIN=0'), '*GAIN=1,0,-60');
  const [ocaGain] = await subscriber.gain.GetGain();
  assert.equal(ocaGain, -6);
  assert.deepEqual(notifications.splice(0), [[-6, 'CurrentChanged']]);

  assert.equal((await ocagw('set', mac, 'Channel 1/Gain', '-8.5')).value, -8.5);
  assert.equal(await native('*GET_GAIN=0'), '*GAIN=1,0,-85');
  const [cliGain] = await subscriber.gain.GetGain();
  assert.equal(cliGain, -8.5);
  assert.deepEqual(notifications.splice(0), [[-8.5, 'CurrentChanged']]);

  await ocagw('set', mac, 'Channel 1/Gain', '-8.5');
  await subscriber.gain.GetGain();
  assert.deepEqual(notifications, []);

  const muteNotifications = [];
  subscriber.mute.OnStateChanged.subscribe((state, change) => muteNotifications.push([state.name, change.name]));
  await subscriber.mute.GetRole();
  assert.equal((await ocagw('set', mac, 'Channel 1/Mute', 'true')).value, true);
  assert.equal((await subscriber.mute.GetState()).name, 'Muted');
  assert.deepEqual(muteNotifications, [['Muted', 'CurrentChanged']]);
});

test('Queued Controller writes keep arrival order and run before queued reads', {
  timeout: 15_000,
}, async (t) => {
  const { controller, gateway, native, simulator } = await writeTestGateway(t, 5_000);
  const first = await controller();
  const second = await controller();
  await setFrontPanel(simulator, 'hold');
  const initialRead = first.gain.GetGain();
  await simulator.logs.waitFor(() => nativeRequests(simulator).includes('*GET_GAIN=0'));
  const queuedRead = second.mute.GetState();
  await waitForQueuedTransactions(gateway, 1);
  const firstWrite = first.gain.SetGain(-8);
  await waitForQueuedTransactions(gateway, 2);
  const secondWrite = second.gain.SetGain(-9);
  await waitForQueuedTransactions(gateway, 3);
  await setFrontPanel(simulator, 'release');
  await Promise.all([initialRead, queuedRead, firstWrite, secondWrite]);
  assert.equal(await native('*GET_GAIN=0'), '*GAIN=1,0,-90');
  await simulator.logs.waitFor(() => nativeRequests(simulator).length >= 7);
  assert.deepEqual(nativeRequests(simulator), [
    '*GET_GAIN=0', '*SET_GAIN=1,0,-80', '*GET_GAIN=0',
    '*SET_GAIN=1,0,-90', '*GET_GAIN=0', '*GET_MUTE=1', '*GET_GAIN=0',
  ]);
});

test('A queued read gets a turn during a burst of Controller writes', {
  timeout: 15_000,
}, async (t) => {
  const { controller, gateway, native, simulator } = await writeTestGateway(t, 5_000);
  const controllers = await Promise.all([controller(), controller()]);
  await setFrontPanel(simulator, 'hold');
  const initialRead = controllers[0].gain.GetGain();
  await simulator.logs.waitFor(() => nativeRequests(simulator).includes('*GET_GAIN=0'));

  const queuedRead = controllers[1].mute.GetState();
  await waitForQueuedTransactions(gateway, 1);
  const writes = [];
  for (const [index, value] of [-1, -2, -3, -4, -5, -6].entries()) {
    writes.push(controllers[index % 2].gain.SetGain(value));
    await waitForQueuedTransactions(gateway, index + 2);
  }
  await setFrontPanel(simulator, 'release');
  await Promise.all([initialRead, queuedRead, ...writes]);
  assert.equal(await native('*GET_GAIN=0'), '*GAIN=1,0,-60');
  await simulator.logs.waitFor(() => nativeRequests(simulator).length >= 15);
  assert.deepEqual(nativeRequests(simulator), [
    '*GET_GAIN=0',
    '*SET_GAIN=1,0,-10', '*GET_GAIN=0',
    '*SET_GAIN=1,0,-20', '*GET_GAIN=0',
    '*SET_GAIN=1,0,-30', '*GET_GAIN=0',
    '*SET_GAIN=1,0,-40', '*GET_GAIN=0',
    '*GET_MUTE=1',
    '*SET_GAIN=1,0,-50', '*GET_GAIN=0',
    '*SET_GAIN=1,0,-60', '*GET_GAIN=0',
    '*GET_GAIN=0',
  ]);
});

test('Forty concurrent cold Controller Gets share one Native property transaction', {
  timeout: 15_000,
}, async (t) => {
  const mac = '02:36:84:51:00:05';
  const config = await mkdtemp(join(target, 'controller-burst-test-'));
  t.after(() => rm(config, { recursive: true, force: true }));
  await writeFile(join(config, 'config.yaml'), [
    'proxy_advertise_mdns: false', 'proxy_port_min: 0', 'proxy_port_max: 0',
    'coda_legacy_reply_timeout_ms: 5000', ...sparsePolls, '',
  ].join('\n'));
  const simulator = await start(t, 'coda-legacy-sim',
    ['--bind', '127.0.0.1:0', '--model', 'LINUS14', '--mac', mac, '--stdin-control', '--log-packets'],
    'Native Simulator listening on ', { stdin: 'pipe', log: true });
  const gateway = await start(t, 'ocagwd', [
    '--port', '0', '--config-dir', config, '--scan-target', simulator.address, '--log-native-queue',
  ], 'Control API listening on ', { log: true });
  const ocagw = async (...args) => JSON.parse((await exec(bin('ocagw'),
    ['--address', gateway.address, ...args],
    { env: { ...process.env, OCAGW_TOKEN: '' }, timeout: 5_000 })).stdout);
  assert.equal((await ocagw('scan')).length, 1);
  const { port } = await ocagw('device', 'add', mac);
  const devices = await Promise.all([0, 1].map(() => connect(t, { host: loopback, port })));
  const channels = await Promise.all(devices.map(async (device) => {
    const blocks = (await device.Root.GetMembers()).map((member) => device.resolve_object(member));
    return Promise.all(blocks.map(async (block) => {
      const members = (await block.GetMembers()).map((member) => device.resolve_object(member));
      const gain = members.find((object) => object.constructor.ClassName === 'OcaGain');
      const mute = members.find((object) => object.constructor.ClassName === 'OcaMute');
      return { gain, mute };
    }));
  }));
  const flushNativeLog = async () => {
    const since = simulator.logs.lines.length;
    await ocagw('native', 'send', mac, '*GETDEVINFO');
    await simulator.logs.waitFor((lines) => lines.slice(since).some((line) =>
      line.includes(' Received ') && line.endsWith(' "*GETDEVINFO"')));
  };
  const nativeReadsSince = (since) => simulator.logs.lines.slice(since)
    .map((line) => line.match(/ Received .* "(\*GET_(?:GAIN|MUTE)=\d)"$/)?.[1])
    .filter(Boolean);

  const burstStart = simulator.logs.lines.length;
  await setFrontPanel(simulator, 'hold');
  const sameProperty = Promise.all(channels.flatMap(([{ gain }]) =>
    Array.from({ length: 20 }, () => gain.GetGain())));
  const allJoined = gateway.logs.waitFor((lines) =>
    lines.filter((line) => line.startsWith('Joined Gain(1)')).length === 39);
  // Keep the Native reply on hold until every Get has joined or a Get fails.
  await Promise.race([allJoined, sameProperty]);
  await simulator.logs.waitFor(() => nativeReadsSince(burstStart).includes('*GET_GAIN=0'));
  await setFrontPanel(simulator, 'release');
  for (const [value] of await sameProperty) assert.equal(value, 0);
  await flushNativeLog();
  assert.deepEqual(nativeReadsSince(burstStart), ['*GET_GAIN=0']);

  // A Scan completes after the cache freshness window, so both Controllers start cold.
  await ocagw('scan');
  const treeStart = simulator.logs.lines.length;
  const joinedStart = gateway.logs.lines.length;
  await setFrontPanel(simulator, 'hold');
  const twoTrees = Promise.allSettled(channels.flatMap((tree) => tree.flatMap(({ gain, mute }) => [
    gain.GetGain().then(([value]) => assert.equal(value, 0)),
    mute.GetState().then((state) => assert.equal(state.name, 'Unmuted')),
  ])));
  await simulator.logs.waitFor(() => nativeReadsSince(treeStart).length > 0);
  await gateway.logs.waitFor((lines) => lines.slice(joinedStart)
    .filter((line) => line.startsWith('Joined ')).length === 8);
  await setFrontPanel(simulator, 'release');
  for (const result of await twoTrees) assert.equal(result.status, 'fulfilled', String(result.reason));
  await flushNativeLog();
  assert.deepEqual(nativeReadsSince(treeStart).sort(), [
    '*GET_GAIN=0', '*GET_GAIN=1', '*GET_GAIN=2', '*GET_GAIN=3',
    '*GET_MUTE=1', '*GET_MUTE=2', '*GET_MUTE=3', '*GET_MUTE=4',
  ]);
});

test('Cold Controller Gets beyond the per-device pending capacity return Busy', {
  timeout: 15_000,
}, async (t) => {
  const { controller, gateway, simulator } = await writeTestGateway(t, 5_000, false, [
    ...sparsePolls, 'proxy_pending_command_capacity: 4',
  ]);
  // Eight backed properties need 16 slots even with a configured floor of four.
  const capacity = 16;
  const [{ gain }, { gain: otherGain }] = await Promise.all([controller(), controller()]);
  await setFrontPanel(simulator, 'hold');
  const admitted = Promise.allSettled(Array.from({ length: capacity }, () => gain.GetGain()));
  await simulator.logs.waitFor(() => nativeRequests(simulator).includes('*GET_GAIN=0'));
  await gateway.logs.waitFor((lines) =>
    lines.filter((line) => line.startsWith('Joined Gain(1)')).length === capacity - 1);

  await Promise.all(Array.from({ length: 4 }, () =>
    assert.rejects(otherGain.GetGain(), (error) => error.status?.name === 'Busy')));
  await setFrontPanel(simulator, 'release');
  for (const result of await admitted) {
    assert.equal(result.status, 'fulfilled', String(result.reason));
    const [value] = result.value;
    assert.equal(value, 0);
  }
});

test('Controllers discover independent Proxy Devices with their identities and trees', {
  timeout: 35_000,
}, async (t) => {
  const nonce = randomBytes(2).toString('hex').toUpperCase();
  const config = await mkdtemp(join(target, 'controller-test-'));
  t.after(() => rm(config, { recursive: true, force: true }));
  const gatewayName = `Test Gateway ${nonce}`;
  await writeFile(join(config, 'config.yaml'), [
    `gateway_name: "${gatewayName}"`, 'proxy_port_min: 0', 'proxy_port_max: 0', '',
  ].join('\n'));

  const firstMac = `02:36:84:51:${nonce.slice(0, 2)}:${nonce.slice(2)}`;
  const secondMac = `02:36:84:52:${nonce.slice(0, 2)}:${nonce.slice(2)}`;
  const unsupported = [
    { model: 'LINUS10', mac: '02:36:84:53:00:01', error: /LINUS10 .*not controllable/ },
    { model: 'LINUS CON', mac: '02:36:84:53:00:02', error: /LINUS CON .*not controllable/ },
    { model: 'UNKNOWN', mac: '02:36:84:53:00:03', error: /no Device Profile for UNKNOWN/ },
  ];
  const targets = [];
  for (const { model, mac } of [
    { model: 'LINUS14', mac: firstMac }, { model: 'LINUS12C', mac: secondMac }, ...unsupported,
  ]) {
    const simulator = await start(t, 'coda-legacy-sim',
      ['--bind', '127.0.0.1:0', '--model', model, '--mac', mac], 'Native Simulator listening on ');
    targets.push('--scan-target', simulator.address);
  }
  const startGateway = () => start(t, 'ocagwd',
    ['--port', '0', '--config-dir', config, ...targets], 'Control API listening on ');
  let gateway = await startGateway();
  const command = (...args) => exec(bin('ocagw'), ['--address', gateway.address, ...args], {
    env: { ...process.env, OCAGW_TOKEN: '' },
    timeout: 10_000,
  });
  const ocagw = async (...args) => JSON.parse((await command(...args)).stdout);
  assert.equal((await ocagw('scan')).length, 5);
  const browser = await browse(t);
  const first = await ocagw('device', 'add', firstMac);
  const firstName = `LINUS14 ${nonce}`;
  assert.equal(first.name, firstName);
  const firstEndpoint = await browser.find(firstName, gatewayName);
  assert.equal(firstEndpoint.port, first.port);
  let firstDevice = await connect(t, firstEndpoint);
  await checkIdentity(firstDevice, 'LINUS14', firstMac, firstName, gatewayName);
  await checkTree(firstDevice);

  const beforeRefusals = browser.packets.length;
  for (const [index, { mac, error }] of unsupported.entries()) {
    const name = `Rejected ${nonce} ${index}`;
    await assert.rejects(command('device', 'add', mac, '--name', name), (result) => {
      assert.equal(result.code, 2);
      assert.match(result.stderr, error);
      assert.equal(result.stdout, '');
      return true;
    });
  }
  assert.deepEqual(await ocagw('device', 'list'), [first]);
  const secondName = `Stage Left Amp ${nonce}`;
  const second = await ocagw('device', 'add', '--name', secondName, secondMac);
  assert.notEqual(second.port, first.port);
  assert.equal(second.name, secondName);
  const secondEndpoint = await browser.find(secondName, gatewayName);
  assert.equal(secondEndpoint.port, second.port);
  const secondDevice = await connect(t, secondEndpoint);
  await checkIdentity(secondDevice, 'LINUS12C', secondMac, secondName, gatewayName);
  assert.equal(await firstDevice.DeviceManager.GetSerialNumber(), firstMac);
  assert.deepEqual(await ocagw('device', 'list'), [first, second]);

  await browser.assertAbsent(`Rejected ${nonce} `, secondName, beforeRefusals);
  const restartGoodbyes = Promise.all([
    browser.expectGoodbyeBeforeRefusal(firstName, firstEndpoint),
    browser.expectGoodbyeBeforeRefusal(secondName, secondEndpoint),
  ]);
  assert.ok(gateway.child.kill('SIGTERM'));
  await restartGoodbyes;
  assert.deepEqual(await gateway.exited, [0, null]);
  const afterShutdown = browser.packets.length;
  gateway = await startGateway();
  assert.deepEqual(await browser.find(firstName, gatewayName, afterShutdown), firstEndpoint);
  assert.deepEqual(await browser.find(secondName, gatewayName, afterShutdown), secondEndpoint);
  firstDevice = await connect(t, firstEndpoint);
  await checkIdentity(firstDevice, 'LINUS14', firstMac, firstName, gatewayName);
  const restoredSecondDevice = await connect(t, secondEndpoint);
  await checkIdentity(restoredSecondDevice, 'LINUS12C', secondMac, secondName, gatewayName);
  await Promise.all([checkTree(firstDevice), checkTree(restoredSecondDevice)]);
  assert.deepEqual(await ocagw('device', 'list'), [first, second]);

  const removeGoodbye = browser.expectGoodbyeBeforeRefusal(secondName, secondEndpoint);
  const [removed] = await Promise.all([ocagw('device', 'remove', secondMac), removeGoodbye]);
  assert.deepEqual(removed, second);
  assert.equal(await firstDevice.DeviceManager.GetSerialNumber(), firstMac);
  assert.deepEqual(await browser.find(firstName, gatewayName, browser.packets.length), firstEndpoint);
  assert.deepEqual(await ocagw('device', 'list'), [first]);
  const shutdownGoodbye = browser.expectGoodbyeBeforeRefusal(firstName, firstEndpoint);
  assert.ok(gateway.child.kill('SIGTERM'));
  await shutdownGoodbye;
  assert.deepEqual(await gateway.exited, [0, null]);
});

const sqReadSpacing = 15;
const sqTrees = {
  '1.5': { properties: 4007, strips: 104, blocks: 1942, profile: 'SQ', firmware: null },
  '1.6': { properties: 4013, strips: 107, blocks: 1945, profile: 'SQ', firmware: '1.6' },
  '2': { properties: 4238, strips: 107, blocks: 2020, profile: 'SQ+', firmware: null },
};
const sqPropertyCount = sqTrees['1.6'].properties;

function sqReadDeadline(properties) {
  // Budget the paced scan plus allowances for native round trips and scheduling.
  return 2 * sqReadSpacing * properties + 10_000;
}

async function startSqGateway(t, {
  simulatorFirmware = '1.6',
  profile = 'SQ',
  firmware = simulatorFirmware,
  defaultConfig = false,
} = {}) {
  const mac = '02:00:00:00:18:02';
  const config = await mkdtemp(join(target, 'controller-sq-test-'));
  t.after(() => rm(config, { recursive: true, force: true }));
  if (!defaultConfig) {
    await writeFile(join(config, 'config.yaml'), [
      'proxy_advertise_mdns: false', 'proxy_port_min: 0', 'proxy_port_max: 0', '',
    ].join('\n'));
  }
  const arp = join(config, 'arp');
  await writeFile(arp, [
    'IP address HW type Flags HW address Mask Device', `127.0.0.1 0x1 0x2 ${mac} * lo`, '',
  ].join('\n'));
  const simulator = await start(t, 'allenheath-sq-sim',
    ['--bind', '127.0.0.1:0', '--firmware', simulatorFirmware, '--stdin-control'], 'Native Simulator listening on ', { stdin: 'pipe' });
  const gateway = await start(t, 'ocagwd', [
    '--port', '0', '--config-dir', config, '--neighbour-table', arp,
  ], 'Control API listening on ');
  const { port } = JSON.parse((await exec(bin('ocagw'), [
    '--address', gateway.address, 'device', 'add', '--adapter', 'allenheath-sq',
    '--endpoint', simulator.address, '--profile', profile,
    '--name', `SQ test ${randomBytes(4).toString('hex')}`,
    ...(firmware === null ? [] : ['--setting', `firmware=${firmware}`]),
  ], { env: { ...process.env, OCAGW_TOKEN: '' }, timeout: 5_000 })).stdout);
  return { gateway, simulator, mac, port };
}

test('A Controller can subscribe to all SQ+ properties and a second Controller can subscribe', {
  timeout: 15_000,
}, async (t) => {
  const { port } = await startSqGateway(t, {
    simulatorFirmware: '2', ...sqTrees['2'], defaultConfig: true,
  });
  const first = await connect(t, { host: loopback, port });
  const second = await connect(t, { host: loopback, port });
  const subscribe = (controller, object) => controller.SubscriptionManager.AddSubscription2(
    object.OnPropertyChanged.GetOcaEvent(),
    OcaNotificationDeliveryMode.Normal,
    new Uint8Array(),
  );
  const properties = await sqMembers(first, sqTrees['2']);
  await Promise.all(properties.map((property) => subscribe(first, property)));
  const last = properties.at(-1);
  await subscribe(second, second.allocate(last.constructor, last.ono));
});

test('Default SQ firmware trees admit concurrent Controller Gets during and after the initial read', {
  timeout: sqReadDeadline(sqTrees['2'].properties) + 15_000,
}, async (t) => {
  await Promise.all(Object.entries(sqTrees).map(async ([simulatorFirmware, tree]) => {
    const options = { simulatorFirmware, ...tree, defaultConfig: true };
    const [cold, warm] = await Promise.all([startSqGateway(t, options), startSqGateway(t, options)]);
    const [coldController, controller] = await Promise.all([cold, warm].map(({ port }) =>
      connect(t, { host: loopback, port })
    ));
    const syncStart = performance.now();
    const [coldProperties, properties] = await Promise.all([
      sqMembers(coldController, tree), sqMembers(controller, tree),
    ]);

    const coldSampled = await simulatorCounts(cold.simulator);
    assert.ok(coldSampled.get > 0 && coldSampled.get < tree.properties, JSON.stringify(coldSampled));
    const coldReads = timedSqGets(coldProperties);
    const fullRead = waitForSqGets(warm.simulator, tree.properties);
    const during = await coldReads;
    const expected = { ok: tree.properties, busy: 0, errors: {} };
    assert.deepEqual({ ...during, ms: 0 }, { ...expected, ms: 0 });

    const cli = await startSqGateway(t, options);
    await waitForSqGets(cli.simulator, 1);
    const coldShow = await timedSqShow(cli, tree);

    await fullRead;
    // The simulator counts a Get when it receives it. Give the last reply one
    // pacing interval to reach the Gateway before testing cache-only reads.
    await delay(sqReadSpacing);
    const syncMs = Math.round(performance.now() - syncStart);
    const before = await simulatorCounts(warm.simulator);
    assert.equal(before.get, tree.properties);
    const after = await timedSqGets(properties);
    assert.deepEqual({ ...after, ms: 0 }, { ...expected, ms: 0 });

    const show = await timedSqShow(warm, tree);
    assert.deepEqual(await simulatorCounts(warm.simulator), before);
    t.diagnostic(JSON.stringify({ firmware: simulatorFirmware, syncMs, coldSampled: coldSampled.get, during, after, show, coldShow }));
    const workers = await sqWorkersByPath(controller, tree);
    await checkSendPushes(warm.simulator, workers, simulatorFirmware);
  }));
});

async function timedSqGets(properties) {
  const started = performance.now();
  const results = await Promise.allSettled(properties.map((property) =>
    sqOperations[property.constructor.ClassName].read(property)
  ));
  const totals = { ms: Math.round(performance.now() - started), ok: 0, busy: 0, errors: {} };
  for (const result of results) {
    if (result.status === 'fulfilled') {
      totals.ok++;
    } else if (result.reason.status?.name === 'Busy') {
      totals.busy++;
    } else {
      const cause = result.reason.status?.name ?? String(result.reason);
      totals.errors[cause] = (totals.errors[cause] ?? 0) + 1;
    }
  }
  return totals;
}

async function timedSqShow({ gateway, mac }, tree) {
  const start = performance.now();
  const { stdout } = await exec(bin('ocagw'), [
    '--address', gateway.address, 'device', 'show', mac, '--json',
  ], { env: { ...process.env, OCAGW_TOKEN: '' }, timeout: 10_000 });
  const ms = Math.round(performance.now() - start);
  const { objects } = JSON.parse(stdout);
  assert.equal(objects.length, tree.properties + tree.blocks + 3);
  assert.equal(objects.filter(({ value }) => value !== null).length, tree.properties);
  assert.ok(objects.every((object) => !object.error));
  return ms;
}

async function checkSendPushes(simulator, workers, firmware) {
  const checks = [
    ['Input 40/Sends/Aux 5/Level', '221C'],
    ['Group 3/Sends/Aux 2/Pan', '2A9D'],
    ['FX Return 2/Sends/FX Send 3/Assign', '370A'],
    ['LR/Sends/Matrix 3/Balance', '2F26'],
  ];
  if (firmware === '2') {
    checks.push(['Group 3/Sends/Matrix 3/Level', '2780'], ['Group 12/Sends/Matrix 6/Assign', '37B9']);
  }
  for (const [path, address] of checks) {
    const object = workers.get(path);
    const { event, raw, changed, read } = sqOperations[object.constructor.ClassName];
    const value = await sqChange(object, event,
      () => setFrontPanel(simulator, `set ${address} ${raw}`), path);
    assert.equal(await simulatorCommand(simulator, `get ${path}`), `OK raw=${raw}`, path);
    assert.deepEqual(value, [changed, 'CurrentChanged'], path);
    assert.equal((await read(object)).item(0), changed, path);
  }

  const level = workers.get('Input 40/Sends/Aux 5/Level');
  await setFrontPanel(simulator, 'drop-write');
  await assert.rejects(level.SetGain(0), (error) => error.status?.name === 'DeviceError');
  await setFrontPanel(simulator, 'drop-read-back');
  await assert.rejects(level.SetGain(0), (error) => error.status?.name === 'DeviceError');
}

const sqOperations = {
  OcaGain: { read: (object) => object.GetGain(), event: 'OnGainChanged', raw: 4630, changed: -89 },
  OcaMute: { read: (object) => object.GetState(), event: 'OnStateChanged', raw: 1, changed: OcaMuteState.Muted },
  OcaPanBalance: { read: (object) => object.GetPosition(), event: 'OnPositionChanged', raw: 16383, changed: 1 },
  OcaSwitch: { read: (object) => object.GetPosition(), event: 'OnPositionChanged', raw: 0, changed: 1 },
};

async function waitForSqGets(simulator, expected, remaining = expected) {
  const until = performance.now() + sqReadDeadline(remaining);
  while ((await simulatorCounts(simulator)).get < expected) {
    assert.ok(performance.now() < until, `SQ did not finish ${expected} gets`);
    await delay(sqReadSpacing);
  }
}

test('SQ+ Controllers read, confirm writes and receive pushes for output masters', {
  timeout: sqReadDeadline(sqTrees['2'].properties) + 15_000,
}, async (t) => {
  const { simulator, port } = await startSqGateway(t, {
    // Keep the daemon defaults for this SQ+ case.
    simulatorFirmware: '2', ...sqTrees['2'], defaultConfig: true,
  });
  const device = await connect(t, { host: loopback, port });
  const objects = await sqWorkersByPath(device, sqTrees['2']);
  await waitForSqGets(simulator, sqTrees['2'].properties);
  for (const [path, address, kind] of [
    ['LR/Fader', '27D0', 'Gain'],
    ['Aux 12/Fader', '27DC', 'Gain'],
    ['FX Send 4/Fader', '27E0', 'Gain'],
    ['Matrix 6/Fader', '27E6', 'Gain'],
    ['DCA 8/Fader', '27EE', 'Gain'],
    ['LR/Balance', '2FD0', 'Position'],
    ['Aux 12/Balance', '2FDC', 'Position'],
    ['Matrix 3/Balance', '2FE3', 'Position'],
  ]) {
    const object = objects.get(path);
    const read = () => object[`Get${kind}`]();
    const [min, max, written, writtenRaw, pushed, pushedRaw] = kind === 'Gain'
      ? [-90, 10, -85, 5105, -40, 10447]
      : [-1, 1, -1, 0, 1, 16383];
    assert.deepEqual([...(await read())], [0, min, max], path);
    await object[`Set${kind}`](written);
    assert.equal(await simulatorCommand(simulator, `get ${address}`), `OK raw=${writtenRaw}`, path);
    assert.deepEqual([...(await read())], [written, min, max], path);

    const events = new EventTarget();
    object[`On${kind}Changed`].subscribe((value, change) => {
      events.dispatchEvent(new CustomEvent('changed', { detail: [value, change.name] }));
    });
    await object.GetRole();
    const change = once(events, 'changed', { signal: AbortSignal.timeout(2_000) });
    const [[event]] = await Promise.all([change, setFrontPanel(simulator, `set ${address} ${pushedRaw}`)]);
    assert.deepEqual(event.detail, [pushed, 'CurrentChanged'], path);
  }
});

test('SQ Controllers confirm writes and receive pushed changes across reconnects', {
  timeout: sqReadDeadline(2 * sqPropertyCount) + 15_000,
}, async (t) => {
  const { simulator, port } = await startSqGateway(t);
  const device = await connect(t, { host: loopback, port });
  const blocks = await device.Root.GetMembers();
  assert.equal(blocks.length, sqTrees['1.6'].strips);
  const channelBlocks = blocks.map((block) => device.resolve_object(block));
  const roles = await Promise.all(channelBlocks.map((block) => block.GetRole()));
  const block = channelBlocks[roles.indexOf('Input 48')];
  assert.equal(await block.GetRole(), 'Input 48');
  const members = (await block.GetMembers()).map((member) => device.resolve_object(member));
  const fader = members.find((member) => member.constructor.ClassName === 'OcaGain');
  const mute = members.find((member) => member.constructor.ClassName === 'OcaMute');
  assert.equal(await fader.GetRole(), 'Fader');

  await waitForSqGets(simulator, sqPropertyCount);
  assert.deepEqual([...(await fader.GetGain())], [0, -90, 10]);
  assert.equal((await mute.GetState()).name, 'Unmuted');
  await fader.SetGain(-89);
  await mute.SetState(OcaMuteState.Muted);
  assert.deepEqual([...(await fader.GetGain())], [-89, -90, 10]);
  assert.equal((await mute.GetState()).name, 'Muted');

  const baseline = await simulatorCounts(simulator);
  await setFrontPanel(simulator, 'drop-write');
  await assert.rejects(mute.SetState(OcaMuteState.Unmuted),
    (error) => error.status?.name === 'DeviceError');
  // The rejected read-back is followed by a liveness probe on the same socket.
  await waitForSqGets(simulator, baseline.get + 2, 2);
  assert.deepEqual(await simulatorCounts(simulator), { get: baseline.get + 2, set: baseline.set + 1 });

  const events = new EventTarget();
  const values = [];
  fader.OnGainChanged.subscribe((value, change) => {
    values.push([value, change.name]);
    events.dispatchEvent(new Event('fader'));
  });
  await fader.GetRole();

  async function pushFader(raw, db, before) {
    const change = once(events, 'fader', { signal: AbortSignal.timeout(2_000) });
    await Promise.all([change, setFrontPanel(simulator, `fader 48 ${raw}`)]);
    assert.deepEqual(values.splice(0), [[db, 'CurrentChanged']]);
    // Cross multiple configured poll intervals with the Controller subscribed.
    await delay(160);
    assert.deepEqual(await simulatorCounts(simulator), before);
  }

  const before = await simulatorCounts(simulator);
  await pushFader(0, -90, before);
  // Only a decoder carrying both the NRPN and running status across TCP
  // connections could assemble a false Input 48 Fader change to -89 dB.
  await setFrontPanel(simulator, 'split-reconnect B06340B0622FB00624 2616');
  await waitForSqGets(simulator, before.get + sqPropertyCount, sqPropertyCount);
  await fader.GetRole();
  assert.deepEqual(values, [], 'an NRPN was assembled across two connections');
  const reconnected = await simulatorCounts(simulator);
  assert.deepEqual(reconnected, { get: before.get + sqPropertyCount, set: before.set });
  await pushFader(15196, 0, reconnected);
});


test('SQ pan, balance and assign use their OCA position ranges and confirmed writes', {
  timeout: sqReadDeadline(sqPropertyCount) + 15_000,
}, async (t) => {
  const { simulator, port } = await startSqGateway(t);
  const device = await connect(t, { host: loopback, port });
  const objects = await sqWorkersByPath(device);
  const pan = objects.get('Input 1/Pan');
  const balance = objects.get('Matrix 3/Balance');
  const assign = objects.get('FX Return 8/LR Assign');
  await waitForSqGets(simulator, sqPropertyCount);

  assert.deepEqual([...(await pan.GetPosition())], [0, -1, 1]);
  assert.deepEqual([...(await balance.GetPosition())], [0, -1, 1]);
  assert.deepEqual([...(await pan.GetMidpointGain())], [0, 0, 0]);
  assert.deepEqual(await assign.GetPositionNames(), ['Off', 'On']);
  assert.deepEqual([...(await assign.GetPosition())], [2, 1, 2]);
  const before = await simulatorCounts(simulator);
  await assert.rejects(pan.SetMidpointGain(-3),
    (error) => ['NotImplemented', 'BadMethod'].includes(error.status?.name));
  await assert.rejects(assign.SetPositionNames(['A', 'B', 'C']),
    (error) => error.status?.name === 'NotImplemented');
  for (const invalid of [0, 3]) {
    await assert.rejects(assign.SetPosition(invalid),
      (error) => error.status?.name === 'ParameterOutOfRange');
  }
  assert.deepEqual(await simulatorCounts(simulator), before);

  assert.deepEqual(
    await sqChange(pan, 'OnPositionChanged', () => pan.SetPosition(0.2), 'Input 1/Pan'),
    [0.199951171875, 'CurrentChanged'],
  );
  assert.deepEqual([...(await pan.GetPosition())], [0.199951171875, -1, 1]);
  await balance.SetPosition(-1);
  assert.deepEqual([...(await balance.GetPosition())], [-1, -1, 1]);
  assert.deepEqual(
    await sqChange(assign, 'OnPositionChanged', () => assign.SetPosition(1), 'FX Return 8/LR Assign'),
    [1, 'CurrentChanged'],
  );
  assert.deepEqual([...(await assign.GetPosition())], [1, 1, 2]);

  await setFrontPanel(simulator, 'drop-write');
  await assert.rejects(pan.SetPosition(0), (error) => error.status?.name === 'DeviceError');
  await setFrontPanel(simulator, 'drop-read-back');
  await assert.rejects(assign.SetPosition(2), (error) => error.status?.name === 'DeviceError');
});

async function sqMembers(device, tree, withPaths = false) {
  const members = await device.Root.GetMembersRecursive();
  assert.equal(members.length, tree.blocks + tree.properties);
  assert.equal(members.filter((member) => member.ContainerObjectNumber === device.Root.ono).length, tree.strips);
  const objects = members.map((member) => device.resolve_object(member));
  const isBlock = (object) => object.constructor.ClassName === 'OcaBlock';
  assert.equal(objects.filter(isBlock).length, tree.blocks);
  const workers = objects.filter((object) => !isBlock(object));
  assert.equal(workers.length, tree.properties);
  if (!withPaths) return workers;

  const roles = await Promise.all(objects.map((object) => object.GetRole()));
  const byOno = new Map(objects.map((object, i) => [
    object.ono, { role: roles[i], parent: members[i].ContainerObjectNumber },
  ]));
  return new Map(workers.map((object) => {
    const path = [];
    let item = byOno.get(object.ono);
    while (item) {
      path.push(item.role);
      item = byOno.get(item.parent);
    }
    return [path.reverse().join('/'), object];
  }));
}

async function sqWorkersByPath(device, tree = sqTrees['1.6']) {
  const workers = await sqMembers(device, tree, true);
  assert.equal(workers.size, tree.properties);
  return workers;
}

test('Default and explicit SQ firmware 1.5 stay connected and deliver surface changes', {
  timeout: sqReadDeadline(sqTrees['1.5'].properties) + 15_000,
}, async (t) => {
  await Promise.all([null, '1.5'].map(async (firmware) => {
    const { gateway, simulator, port } = await startSqGateway(t, { simulatorFirmware: '1.5', firmware });
    const device = await connect(t, { host: loopback, port });
    const tree = sqTrees['1.5'];
    const workers = await sqWorkersByPath(device, tree);
    await waitForSqGets(simulator, tree.properties);
    const initial = await simulatorCounts(simulator);

    const until = performance.now() + 12_500;
    while (performance.now() < until) {
      const response = await fetch(`http://${gateway.address}/proxies`, { signal: AbortSignal.timeout(2_000) });
      assert.equal(response.status, 200);
      const [proxy] = await response.json();
      assert.equal(proxy.reachable, true, firmware ?? 'default');
      await delay(250);
    }
    assert.deepEqual(await simulatorCounts(simulator, 'connections'), { connections: 1 });
    const idle = await simulatorCounts(simulator);
    assert.ok(idle.get >= initial.get + 2 && idle.get <= initial.get + 3, JSON.stringify(idle));
    assert.equal(idle.set, 0);
    const pan = workers.get('Matrix 3/Balance');
    const change = await sqChange(pan, 'OnPositionChanged',
      () => setFrontPanel(simulator, 'set Matrix 3/Balance 16383'), 'Matrix 3/Balance');
    assert.deepEqual(change, [1, 'CurrentChanged']);
    const after = await simulatorCounts(simulator);
    assert.ok(after.get <= idle.get + 1, JSON.stringify(after));
    assert.equal(after.set, 0);
  }));
});

test('An Offline SQ serves the last OCA Get value and rejects an OCA Set', {
  timeout: 15_000,
}, async (t) => {
  const { gateway, simulator, port } = await startSqGateway(t);
  const controller = await connect(t, { host: loopback, port });
  const mute = (await sqWorkersByPath(controller)).get('Input 1/Mute');
  await waitForSqGets(simulator, 20);
  await mute.SetState(OcaMuteState.Muted);
  assert.ok(simulator.child.kill('SIGKILL'));
  await simulator.exited;

  const until = performance.now() + 10_000;
  while (true) {
    const response = await fetch(`http://${gateway.address}/proxies`, { signal: AbortSignal.timeout(2_000) });
    assert.equal(response.status, 200);
    const [proxy] = await response.json();
    if (!proxy.reachable) break;
    assert.ok(performance.now() < until, 'SQ stayed reachable after its process exited');
    await delay(50);
  }
  await assert.rejects(mute.SetState(OcaMuteState.Unmuted),
    (error) => error.status?.name === 'DeviceError');
  assert.equal((await mute.GetState()).name, 'Muted');
});

test('Every phase-one SQ surface change reaches an OCP.1 subscriber without a native Get', {
  timeout: sqReadDeadline(sqPropertyCount) + 20_000,
}, async (t) => {
  const { simulator, port } = await startSqGateway(t);
  const device = await connect(t, { host: loopback, port });
  const workers = await sqWorkersByPath(device);
  await waitForSqGets(simulator, sqPropertyCount);
  const before = await simulatorCounts(simulator);

  for (const [path, object] of workers) {
    if (path.includes('/Sends/')) continue;
    const { event, raw, changed } = sqOperations[object.constructor.ClassName];
    // Exercise both simulator addressing forms. Flat NRPN 0x2800 = vendor 50 00.
    const target = path === 'Input 1/Pan' ? '2800' : path;
    const update = await sqChange(object, event,
      () => setFrontPanel(simulator, `set ${target} ${raw}`), path);
    assert.deepEqual(update, [changed, 'CurrentChanged'], path);
  }
  assert.deepEqual(await simulatorCounts(simulator), before);
});


async function sqChange(object, event, changeValue, path) {
  const updates = new EventTarget();
  const unsubscribe = object[event].subscribe((value, change) => {
    updates.dispatchEvent(new CustomEvent('change', { detail: [value, change.name] }));
  });
  try {
    // A regular OCP.1 call waits for the subscription sent on this connection.
    await object.GetRole();
    const result = once(updates, 'change', { signal: AbortSignal.timeout(2_000) })
      .catch((cause) => { throw new Error(`Waiting for PropertyChanged on ${path}`, { cause }); });
    const [[update]] = await Promise.all([result, changeValue()]);
    return update.detail;
  } finally {
    unsubscribe();
  }
}

test('LINUS6.4 Controllers confirm typed switches and receive native changes', {
  timeout: 15_000,
}, async (t) => {
  const mac = '02:36:84:51:6C:A0';
  const config = await mkdtemp(join(target, 'controller-linus64-test-'));
  t.after(() => rm(config, { recursive: true, force: true }));
  await writeFile(join(config, 'config.yaml'), [
    'proxy_advertise_mdns: false', 'proxy_port_min: 0', 'proxy_port_max: 0',
    'active_poll_interval_ms: 100', 'idle_poll_interval_ms: 60000',
    'coda_linus64_reply_timeout_ms: 500', '',
  ].join('\n'));
  const simulator = await start(t, 'coda-linus64-sim',
    ['--bind', '127.0.0.1:0', '--mac', mac, '--stdin-control'],
    'Native Simulator listening on ', { stdin: 'pipe' });
  const gateway = await start(t, 'ocagwd', ['--port', '0', '--config-dir', config],
    'Control API listening on ');
  const ocagw = async (...args) => JSON.parse((await exec(bin('ocagw'),
    ['--address', gateway.address, ...args],
    { env: { ...process.env, OCAGW_TOKEN: '' }, timeout: 5_000 })).stdout);
  const native = async (command) => JSON.parse((await ocagw('native', 'send', mac,
    JSON.stringify(command))).reply);
  const { port } = await ocagw('device', 'add', '--adapter', 'coda-linus64', '--endpoint', simulator.address);
  const device = await connect(t, { host: loopback, port });
  const objects = new Map();
  for (const rootMember of await device.Root.GetMembers()) {
    const object = device.resolve_object(rootMember);
    const role = await object.GetRole();
    objects.set(role, object);
    if (object.constructor.ClassName === 'OcaBlock') {
      for (const member of await object.GetMembers()) {
        const child = device.resolve_object(member);
        objects.set(`${role}/${await child.GetRole()}`, child);
      }
    }
  }

  for (const [path, name, setRequest, getRequest, getField, initial, changed] of [
    ['Standby', 'Standby', { command: 'set_standby', enable: false },
      { command: 'get_standby' }, 'standby', false, true],
    ['Fallback Enable', 'Enabled', { command: 'set_fall_back_enabled', enable: false },
      { command: 'get_fall_back_enabled' }, 'fall_back_enabled', false, true],
    ['Pilot Source', 'Analog 2', { command: 'set_pilot_source', source: 1 },
      { command: 'get_pilot_source' }, 'pilot_source', 1, 2],
    ['Channel 2/Sine Impedance Measurement', 'Enabled',
      { command: 'set_channel_sine_impedance_measurement_enable', channel: 2, enable: false },
      { command: 'get_channel_sine_impedance_measurement_enable', channel: 2 },
      'impedance_sine_measurement_enable', false, true],
  ]) {
    const object = objects.get(path);
    assert.equal(object.constructor.ClassName, 'OcaSwitch', path);
    const names = await object.GetPositionNames();
    assert.equal(names[1], name, path);
    assert.equal((await object.GetPosition()).item(0), 1, path);
    assert.equal((await native(getRequest))[getField], initial, path);
    assert.deepEqual(await sqChange(object, 'OnPositionChanged', () => object.SetPosition(2), path),
      [2, 'CurrentChanged'], path);
    assert.equal((await native(getRequest))[getField], changed, path);
    assert.equal((await ocagw('get', mac, path)).value.switch, 2, path);
    assert.deepEqual(await sqChange(object, 'OnPositionChanged', () => native(setRequest), path),
      [1, 'CurrentChanged'], path);
    assert.equal((await object.GetPosition()).item(0), 1, path);
  }

  assert.deepEqual((await ocagw('set', mac, 'Pilot Source', 'LiNET 8')).value, { switch: 12 });
  assert.equal((await objects.get('Pilot Source').GetPosition()).item(0), 12);
  assert.equal((await native({ command: 'get_pilot_source' })).pilot_source, 108);

  const standby = objects.get('Standby');
  await setFrontPanel(simulator, 'drop-write');
  await assert.rejects(standby.SetPosition(2), (error) => error.status?.name === 'DeviceError');
  assert.equal((await standby.GetPosition()).item(0), 1);
  assert.equal((await native({ command: 'get_standby' })).standby, false);
});

test('LINUS6.4 OCP.1 exposes settings, repeated actions, snapshots, identity and live telemetry', {
  timeout: 25_000,
}, async (t) => {
  const mac = '02:36:84:51:6C:A0';
  const config = await mkdtemp(join(target, 'controller-linus64-full-'));
  t.after(() => rm(config, { recursive: true, force: true }));
  await writeFile(join(config, 'config.yaml'), [
    'proxy_advertise_mdns: false', 'proxy_port_min: 0', 'proxy_port_max: 0',
    'active_poll_interval_ms: 200', 'idle_poll_interval_ms: 60000',
    'coda_linus64_reply_timeout_ms: 500', '',
  ].join('\n'));
  const simulator = await start(t, 'coda-linus64-sim',
    ['--bind', '127.0.0.1:0', '--mac', mac, '--stdin-control'],
    'Native Simulator listening on ', { stdin: 'pipe' });
  const startGateway = () => start(t, 'ocagwd', ['--port', '0', '--config-dir', config],
    'Control API listening on ');
  let gateway = await startGateway();
  const cli = async (...args) => JSON.parse((await exec(bin('ocagw'),
    ['--address', gateway.address, ...args],
    { env: { ...process.env, OCAGW_TOKEN: '' }, timeout: 5_000 })).stdout);
  const native = async (command) => JSON.parse((await cli('native', 'send', mac,
    JSON.stringify(command))).reply);
  const { port } = await cli('device', 'add', '--adapter', 'coda-linus64', '--endpoint', simulator.address);
  const tree = async () => {
    const device = await connect(t, { host: loopback, port });
    const objects = new Map();
    const walk = async (block, prefix = '') => {
      for (const member of await block.GetMembers()) {
        const object = device.resolve_object(member);
        const path = `${prefix}${await object.GetRole()}`;
        objects.set(path, object);
        if (object.constructor.ClassName === 'OcaBlock') await walk(object, `${path}/`);
      }
    };
    await walk(device.Root);
    return objects;
  };
  let objects = await tree();
  const object = (path, type) => {
    const found = objects.get(path);
    assert.equal(found?.constructor.ClassName, type, path);
    return found;
  };
  const action = (path) => object(path, 'OcaJsonActuator');
  const submit = (actuator, args) => actuator.SetValue(JSON.stringify(args));
  const readJson = async (actuator) => JSON.parse(await actuator.GetValue());
  const reading = (path, kind) => object(path, `Oca${kind}Sensor`).GetReading();
  const deviceError = (error) => error.status?.name === 'DeviceError';

  const stockClasses = [
    ['Identity/Serial Number', 'OcaStringSensor', [1, 1, 2, 1, 12]],
    ['Pilot Detector/Frequency', 'OcaFrequencyActuator', [1, 1, 1, 8]],
  ];
  assert.deepEqual(
    stockClasses.map(([path]) => objects.get(path)?.constructor.ClassName),
    stockClasses.map(([, type]) => type),
  );
  for (const [path, type, classId] of stockClasses) {
    const found = object(path, type);
    const roles = path.split('/');
    const identification = await found.GetClassIdentification();
    assert.equal(identification.ClassID, String.fromCharCode(...classId));
    assert.equal(identification.ClassVersion, 3);
    assert.equal(await found.GetRole(), roles[1]);
    assert.equal(await found.GetOwner(), objects.get(roles[0]).ono);
    if (type === 'OcaStringSensor') assert.equal(await found.GetReading(), 'SIM-LINUS64');
    else assert.equal((await found.GetFrequency()).item(0), 18000);
  }

  for (const [path, expected] of [
    ['MAC Address', mac], ['Model', 'LINUS6.4'], ['Serial Number', 'SIM-LINUS64'],
    ['Software Version', 'V4.20'], ['Hardware Version', 'SIM'],
    ['Device Description', 'LINUS6.4 Native Simulator'],
  ]) assert.equal(await reading(`Identity/${path}`, 'String'), expected, path);

  const gain = object('Channel 1/Gain', 'OcaGain');
  await gain.SetGain(-4);
  const adjust = action('Channel 1/Adjust Gain');
  assert.equal(await readJson(adjust), null);
  const delta = { delta_db: -1.5 };
  assert.deepEqual(await sqChange(gain, 'OnGainChanged', () => submit(adjust, delta), 'Channel 1/Gain'),
    [-5.5, 'CurrentChanged']);
  await submit(adjust, delta);
  assert.equal((await gain.GetGain()).item(0), -7);
  assert.deepEqual(await readJson(adjust), delta);
  await submit(adjust, { delta_db: 2 });
  assert.equal((await gain.GetGain()).item(0), -5);
  await setFrontPanel(simulator, 'drop-write');
  await assert.rejects(submit(adjust, { delta_db: 3 }), deviceError);
  assert.deepEqual(await readJson(adjust), { delta_db: 2 });
  assert.equal((await gain.GetGain()).item(0), -5);

  const mute = object('Channel 1/Mute', 'OcaMute');
  await mute.SetState(OcaMuteState.Muted);
  assert.equal(await reading('All Channel Mute State', 'String'), 'Mixed');
  const allMute = action('Mute All Channels');
  const channelFourMute = object('Channel 4/Mute', 'OcaMute');
  const muteChange = await sqChange(channelFourMute, 'OnStateChanged',
    () => submit(allMute, { enabled: true }), 'Channel 4/Mute');
  assert.equal(muteChange[0].name, 'Muted');
  assert.equal(await reading('All Channel Mute State', 'String'), 'Muted');
  await submit(allMute, { enabled: false });
  assert.equal((await mute.GetState()).name, 'Unmuted');

  for (const [path, type, property, value, request, field, expected] of [
    ['Channel 2/Delay', 'Delay', 'DelayTime', 0.125, { command: 'get_channel_delay', channel: 2 }, 'delay', 125],
    ['Pilot Detector/Frequency', 'FrequencyActuator', 'Frequency', 19300, { command: 'get_pilot_freq' }, 'pilot_freq', 19300],
    ['Pilot Detector/Threshold dBFS', 'Float32Actuator', 'Setting', -18, { command: 'get_pilot_threshold' }, 'pilot_threshold', -18],
    ['Pilot Detector/Off Time', 'Delay', 'DelayTime', 0.5, { command: 'get_pilot_timer_edge_down' }, 'pilot_timer_edge_down', 500],
    ['Pilot Detector/On Time', 'Delay', 'DelayTime', 0.25, { command: 'get_pilot_timer_edge_up' }, 'pilot_timer_edge_up', 250],
  ]) {
    const actuator = object(path, `Oca${type}`);
    assert.deepEqual(await sqChange(actuator, `On${property}Changed`,
      () => actuator[`Set${property}`](value), path), [value, 'CurrentChanged']);
    assert.equal((await actuator[`Get${property}`]()).item(0), value, path);
    assert.equal((await native(request))[field], expected, path);
  }

  for (const [role, property, min, max] of [
    ['Frequency', 'Frequency', 0, 96000],
    ['Threshold dBFS', 'Setting', -144, 12],
    ['On Time', 'DelayTime', 0, Math.fround(65.536)],
    ['Off Time', 'DelayTime', 0, Math.fround(65.536)],
  ]) {
    const path = `Pilot Detector/${role}`;
    const control = objects.get(path);
    const get = () => control[`Get${property}`]();
    const set = (value) => control[`Set${property}`](value);
    const [original, low, high] = await get();
    assert.deepEqual([low, high], [min, max], path);
    for (const bound of [min, max]) {
      assert.deepEqual(await sqChange(control, `On${property}Changed`, () => set(bound), path),
        [bound, 'CurrentChanged'], path);
      assert.equal((await get()).item(0), bound, path);
    }
    for (const invalid of [min - 1, max + 1]) {
      await assert.rejects(set(invalid), (error) => error.status?.name === 'ParameterOutOfRange');
    }
    if (property === 'DelayTime') {
      await set(1.001);
      assert.equal((await get()).item(0), Math.fround(1.001));
      await set(0.9015);
      assert.equal((await get()).item(0), Math.fround(0.901));
    }
    await set(original);
  }

  const channelDelay = object('Channel 2/Delay', 'OcaDelay');
  assert.deepEqual([...(await channelDelay.GetDelayTime())], [0.125, 0, 0.25]);
  const observer = (await tree()).get('Channel 2/Delay');
  assert.deepEqual(await sqChange(observer, 'OnDelayTimeChanged',
    () => channelDelay.SetDelayTime(0.25), 'Channel 2/Delay'), [0.25, 'CurrentChanged']);
  await assert.rejects(channelDelay.SetDelayTime(0.25001),
    (error) => error.status?.name === 'ParameterOutOfRange');
  assert.deepEqual([...(await observer.GetDelayTime())], [0.25, 0, 0.25]);
  assert.deepEqual([...(await channelDelay.GetDelayTime())], [0.25, 0, 0.25]);

  const fallback = object('Fallback Enable', 'OcaSwitch');
  await assert.rejects(submit(action('Select Secondary Source'), {}), deviceError);
  await fallback.SetPosition(2);
  assert.equal(await reading('Fallback Active', 'Boolean'), false);
  assert.equal((await reading('Fallback Time', 'Float32')).item(0), 2);
  const active = object('Fallback Active', 'OcaBooleanSensor');
  assert.deepEqual(await sqChange(active, 'OnReadingChanged',
    () => submit(action('Select Secondary Source'), {}), 'Fallback Active'), [true, 'CurrentChanged']);
  assert.equal(await reading('Telemetry/Active Source', 'String'), 'source_sec');
  await submit(action('Select Primary Source'), {});
  assert.equal(await reading('Fallback Active', 'Boolean'), false);
  await submit(action('Clear Group'), {});
  await submit(action('Clear Group'), {});
  await submit(action('Identify'), { enabled: true, duration_seconds: 3 });
  await submit(action('Identify'), { enabled: false, duration_seconds: 0 });
  assert.equal(await reading('Bridge 1-2 Active', 'Boolean'), false);
  assert.equal(await reading('Bridge 3-4 Active', 'Boolean'), false);
  assert.ok(!objects.has('Bridge 5-6 Active'));
  await assert.rejects(cli('set', mac, 'Bridge 1-2 Active', 'true'),
    (error) => error.code === 2 && error.stderr.includes('read-only'));

  const impedance = action('Channel 2/Impedance Points');
  const points = [{ freq: 60, min: 2, max: 16, level: 1.25 }, { freq: 100, min: 3, max: 14, level: 0.75 }];
  await assert.rejects(submit(impedance, [{ ...points[0], min: 20 }]),
    (error) => error.status?.name === 'BadFormat');
  await submit(impedance, points);
  assert.deepEqual(await readJson(impedance), points);
  assert.deepEqual((await native({ command: 'get_channel_impedance_points_list', channel: 2 })).impedance_points_list, points);
  await cli('set', mac, 'Channel 2/Impedance Points', JSON.stringify(points.slice(0, 1)));
  assert.deepEqual(await readJson(impedance), points.slice(0, 1));
  assert.equal((await object('Channel 2/Sine Impedance Measurement', 'OcaSwitch').GetPosition()).item(0), 1);

  const voltage = object('Channel 1/Telemetry/Output Voltage', 'OcaFloat32Sensor');
  await assert.rejects(voltage.GetReading(), deviceError);
  assert.deepEqual(await sqChange(voltage, 'OnReadingChanged', () => setFrontPanel(simulator,
    'readback {"V1":-24.5,"S8":-50,"DANTELOCK":true,"DANTEFS":"48K","TEMP":33}'), 'Output Voltage'),
    [-24.5, 'CurrentChanged']);
  assert.deepEqual([...(await reading('Telemetry/Temperature', 'Float32'))], [33, -64, 192]);
  assert.equal((await reading('Telemetry/Input 8 Level', 'Float32')).item(0), -50);
  assert.equal(await reading('Telemetry/Dante Sample Rate', 'String'), '48K');
  await submit(action('Pilot Detector/Select Dante Source'), { input: 8 });
  assert.deepEqual([...(await reading('Pilot Detector/Source ID', 'Float32'))], [308, 1, 308]);

  const telemetry = { TEMP: 33, SMPS: 238, SMPS_RAIL: -90, PILOTLEVEL: -50 };
  for (let input = 1; input <= 8; input++) telemetry[`S${input}`] = -50;
  for (let output = 1; output <= 4; output++) {
    for (const [field, value] of Object.entries({
      V: -24.5, I: 0.25, GRRMS: -8, GRPK: -7, GR1DYN: -6, GR2DYN: -5, GRAMP: -4,
      Z: 8, Zf: 20000,
    })) {
      telemetry[`${field}${output}`] = value;
    }
  }
  await setFrontPanel(simulator, `readback ${JSON.stringify(telemetry)}`);
  await delay(450);
  assert.deepEqual([...(await reading('Telemetry/Power Supply Reading', 'Float32'))], [238, -256, 768]);
  const floatSensors = [...objects].filter(([, sensor]) => sensor.constructor.ClassName === 'OcaFloat32Sensor');
  assert.equal(floatSensors.length, 50);
  for (const [path, sensor] of floatSensors) {
    const [value, min, max] = await sensor.GetReading();
    assert.ok(Number.isFinite(value) && min <= value && value <= max, path);
    if (path === 'Pilot Detector/Source ID') continue;
    assert.ok(Number.isInteger(Math.log2(max - min)) && max - min <= 65_536, path);
  }

  await assert.rejects(object('Pilot Source', 'OcaSwitch').GetPosition(), deviceError);
  await setFrontPanel(simulator, 'readback {"V1":-23,"AES2FS":"Unknown"}');
  await delay(450);
  assert.equal((await voltage.GetReading()).item(0), -23);
  await assert.rejects(reading('Telemetry/Input 8 Level', 'Float32'), deviceError);
  assert.equal(await reading('Telemetry/AES Input 2 Sample Rate', 'String'), 'Unknown');

  const catalogue = await readJson(object('Snapshots/Catalogue', 'OcaJsonSensor'));
  const entry = catalogue.folders.find(({ folder }) => folder === '17');
  const path = '17/17 Delay Rack          ';
  assert.deepEqual(entry, { folder: '17', files: [path.slice(3)] });
  assert.ok(catalogue.folders.some(({ folder, files }) => folder === '21' && !files.length));
  const recall = action('Snapshots/Recall');
  await assert.rejects(submit(recall, { path: path.trimEnd() }), deviceError);
  await submit(recall, { path });
  assert.equal(await reading('Snapshots/Last Loaded Path', 'String'), path);
  assert.equal(await reading('Snapshots/Running State Conforms', 'Boolean'), true);
  assert.equal((await gain.GetGain()).item(0), -12);
  assert.equal((await mute.GetState()).name, 'Muted');
  assert.deepEqual(await readJson(impedance), []);
  await submit(adjust, delta);
  assert.equal(await reading('Snapshots/Running State Conforms', 'Boolean'), false);
  assert.equal((await gain.GetGain()).item(0), -13.5);

  const relocation = { address: '127.0.0.41', netmask: '255.255.255.0' };
  const staticIp = action('Apply Static IPv4');
  await submit(staticIp, relocation);
  await submit(staticIp, relocation);
  assert.deepEqual(await readJson(staticIp), relocation);
  assert.equal(await reading('Identity/IPv4 Address', 'String'), relocation.address);
  assert.equal(await reading('Identity/IPv4 Netmask', 'String'), relocation.netmask);

  gateway.child.kill();
  await gateway.exited;
  gateway = await startGateway();
  objects = await tree();
  assert.equal((await cli('device', 'list'))[0].port, port);
  assert.equal((await object('Channel 1/Gain', 'OcaGain').GetGain()).item(0), -13.5);
  assert.equal(await readJson(action('Channel 1/Adjust Gain')), null);
  assert.equal(await readJson(action('Apply Static IPv4')), null);
  assert.equal(await reading('Snapshots/Last Loaded Path', 'String'), path);
});
