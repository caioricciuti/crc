// Exercise the connection state machine without a browser or a listener.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { stripTypeScriptTypes } from 'node:module';
import { test } from 'node:test';

test('phone drafts survive switches, uncertain delivery and reconnects', async () => {
  const timers = new Map();
  let next = 0;
  let socket;
  globalThis.$state = value => value;
  globalThis.window = {
    setInterval: () => 0,
    setTimeout: fn => { timers.set(++next, fn); return next; },
  };
  globalThis.clearTimeout = id => timers.delete(id);
  globalThis.setTimeout = window.setTimeout;
  globalThis.localStorage = { getItem: () => 'paired', removeItem() {} };
  globalThis.location = { protocol: 'https:', host: 'example.test' };
  globalThis.WebSocket = class {
    sent = [];
    readyState = 1;
    constructor() { socket = this; }
    send(text) { this.sent.push(JSON.parse(text)); }
    receive(message) { this.onmessage({ data: JSON.stringify(message) }); }
    close() { this.readyState = 3; this.onclose(); }
  };
  const source = readFileSync(new URL('./src/lib/link.svelte.ts', import.meta.url), 'utf8');
  const { link } = await import('data:text/javascript,' + encodeURIComponent(stripTypeScriptTypes(source)));
  link.connect();
  socket.receive({ ready: true });
  link.readRuns();
  assert.ok(!socket.sent.some(m => m.op === 'runs'));
  link.look({ id: 'a' });
  link.drafts.a = 'hello';
  link.input('a', 'hello', true);
  const request = socket.sent.at(-1);
  assert.deepEqual(request, { op: 'input', id: 'a', ticket: '1', text: 'hello', enter: true });
  link.look({ id: 'b' });
  link.drafts.b = 'world';
  socket.receive({ ticket: '1', id: 'b', accepted: true });
  assert.equal(link.drafts.a, 'hello');
  socket.receive({ ticket: '1', id: 'a', accepted: true });
  assert.equal(link.drafts.a, undefined);
  assert.equal(link.drafts.b, 'world');
  link.input('b', 'world', true);
  socket.close();
  assert.match(link.warnings.b, /uncertain/);
  link.input('b', 'world', true);
  assert.equal(link.drafts.b, 'world');
  link.connect();
  socket.receive({ ready: true, flows: true });
  assert.ok(!socket.sent.some(m => m.op === 'input'));
  link.readRuns();
  assert.deepEqual(socket.sent.at(-1), { op: 'runs' });
  socket.receive({ runs: [{ id: 'run', title: 'Review' }] });
  link.readRuns('run');
  assert.deepEqual(socket.sent.at(-1), { op: 'runs', id: 'run' });
  socket.receive({ run: { id: 'run', diff: '+example' } });
  assert.equal(link.detail.diff, '+example');
  link.input('b', 'world', true);
  const last = socket.sent.at(-1);
  timers.get(next)();
  socket.receive({ ...last, accepted: true });
  assert.equal(link.drafts.b, 'world');
  assert.match(link.warnings.b, /uncertain/);
  link.forget();
  assert.deepEqual(link.drafts, {});
  assert.equal(link.detail, null);
  assert.deepEqual(link.runs, []);
});
