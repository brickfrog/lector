// Exercise media events without a browser, network, or model.
const { test } = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const { readFileSync } = require("node:fs");
const script = readFileSync(__dirname + "/../src/listen/player.js", "utf8");

function element() {
  return {
    children: [], style: { setProperty() {} }, classList: { add() {}, remove() {} },
    setAttribute(k, v) { this[k] = v; },
    append(child) { this.children.push(child); },
    add(child) { this.append(child); },
    replaceChildren() { this.children.length = 0; },
  };
}

function passage(n) {
  const start = (n - 1) * 10;
  return {
    units: n, total: 3, duration: start + 10,
    chapters: Array.from({ length: n }, (_, i) => ({ start: i * 10, title: String(i) })),
    lines: [[{ start_s: start, end_s: start + 9, text: "Word " + n }]],
  };
}

async function player() {
  const controls = {}, writes = [], timers = [];
  const get = id => controls[id] ??= element();
  const audio = Object.assign(get("audio"), {
    paused: true, currentTime: 0, readyState: 1, playbackRate: 1,
    play() { this.paused = false; this.onplay(); },
    pause() { this.paused = true; this.onpause(); },
    end(t) { this.currentTime = t; this.ended = true; this.pause(); this.onended(); },
    load() { this.currentTime = 0; this.ended = false; this.onloadedmetadata(); },
  });
  vm.runInNewContext(script, {
    window: { addEventListener() {} },
    document: { addEventListener() {}, getElementById: get, createElement: element },
    Option: class {}, performance, requestAnimationFrame() {}, cancelAnimationFrame() {},
    setTimeout(fn) { timers.push(fn); },
    async fetch(path, request) {
      if (request) writes.push(JSON.parse(request.body));
      if (path === "bookmark") return { ok: true, json: () => null };
      if (path === "book.json") return { ok: true, json: () => ({
        ...passage(1), voice: "af_bella", initial_speed: 1.25, encoded_speed: 1,
      }) };
      return { ok: true, json: () => passage(Number(path.split("=")[1]) + 1) };
    },
  });
  await new Promise(resolve => setImmediate(resolve));
  audio.load();
  return { audio, controls, writes, poll: () => timers.shift()() };
}

test("follow new passages without interrupting playback or resetting a temporary end", async () => {
  const { audio, controls, writes, poll } = await player();
  controls.play.onclick();
  await poll();
  assert.equal(audio.src, "audio?units=1");
  assert.equal(controls.chapter.children.length, 2);
  audio.end(10);
  assert.equal(audio.src, "audio?units=2");
  audio.load();
  assert.equal(audio.currentTime, 10);
  assert.equal(audio.paused, false);
  audio.end(20);
  assert.match(controls.render.textContent, /Waiting/);
  await poll();
  assert.equal(audio.src, "audio?units=3");
  audio.load();
  assert.equal(audio.currentTime, 20);
  assert.equal(audio.playbackRate, 1.25);
  assert.equal(audio.paused, false);
  assert.ok(writes.every(write => write.position > 0));
  audio.end(30);
  assert.equal(writes.at(-1).position, 0);
});

test("pausing while caught up cancels autoplay, then a chapter seek loads the latest WAV", async () => {
  const { audio, controls, poll } = await player();
  controls.play.onclick();
  audio.end(10);
  controls.play.onclick();
  await poll();
  assert.equal(audio.paused, true);
  assert.equal(audio.src, "audio?units=1");
  await poll();
  assert.equal(controls["next-chapter"].disabled, false);
  controls["next-chapter"].onclick();
  assert.equal(audio.src, "audio?units=3");
  audio.load();
  assert.equal(audio.currentTime, 20);
  assert.equal(audio.paused, true);
});
