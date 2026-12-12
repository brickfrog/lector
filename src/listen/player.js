"use strict";

const el = id => document.getElementById(id);
const audio = el("audio");

function fail(message) {
  el("error").hidden = false;
  el("error").textContent = message;
}

function clock(seconds) {
  const t = Math.floor(seconds);
  const pad = n => String(n).padStart(2, "0");
  const minutes = Math.floor(t / 60);
  const prefix = minutes >= 60 ? Math.floor(minutes / 60) + ":" + pad(minutes % 60) : minutes;
  return prefix + ":" + pad(t % 60);
}

// The active item is the last one whose start is at or before the media clock.
function locate(items, start, time) {
  let lo = 0, hi = items.length;
  while (lo < hi) {
    const mid = Math.floor((lo + hi) / 2);
    // Browsers can round a seek down to the nearest microsecond.
    if (start(items[mid]) <= time + 0.000001) lo = mid + 1;
    else hi = mid;
  }
  return Math.max(0, lo - 1);
}

function setup(book, saved) {
  const { chapters, lines, encoded_speed: encoded } = book;
  const chapter = el("chapter"), seek = el("seek"), current = el("current");
  const duration = () => Number.isFinite(audio.duration) ? audio.duration : book.duration;
  let speed = saved?.speed ?? book.initial_speed;
  let resume = saved?.position ?? 0;
  let lineIndex = -1, chapterIndex = -1, active = null, frame;
  document.title = book.title + " · Lector";
  el("title").textContent = book.title;
  el("author").textContent = book.author;
  const voice = book.voice.replace(/^[a-z][fm]_/, "").replaceAll("_", " ");
  el("voice").textContent = voice.charAt(0).toUpperCase() + voice.slice(1);
  chapters.forEach((c, i) => {
    const label = chapters.length > 1 ? (i + 1) + " · " + c.title : c.title;
    chapter.add(new Option(label, i));
  });

  const status = el("status"), restart = el("restart");
  let ready = false, lastSent = 0, revision = 0, last = saved;
  async function save() {
    if (!ready || audio.error || !audio.readyState) return;
    // Browser and container durations can differ slightly due to codec padding.
    const finished = audio.ended || audio.currentTime >= duration();
    const position = finished ? 0 : Math.min(audio.currentTime, Math.max(0, book.duration - 0.001));
    if (last?.position === position && last.speed === speed) return;
    lastSent = performance.now();
    revision = Math.max(Date.now(), revision + 1);
    const update = { position, speed, revision };
    last = update;
    try {
      const response = await fetch("bookmark", {
        method: "PUT", keepalive: true,
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(update),
      });
      if (!response.ok) throw new Error();
      if (last !== update) return;
      restart.hidden = position === 0;
      const message = finished ? "Book finished. Your next listen starts at the beginning." : "Saved on this device.";
      if (status.textContent !== message) status.textContent = message;
    } catch {
      if (last !== update) return;
      last = null; // Retry on the next playback event.
      status.textContent = "Couldn’t save your place. Check the Lector terminal.";
    }
  }

  function jump(time) {
    resume = 0;
    audio.currentTime = Math.max(0, Math.min(duration(), time));
    update();
  }
  restart.onclick = () => { jump(0); save(); };

  async function play() {
    try {
      await audio.play();
      el("error").hidden = true;
    } catch (error) {
      if (error.name === "NotAllowedError") fail("Press Play to start listening.");
      else if (!audio.error && error.name !== "AbortError") fail(error.message);
    }
  }

  function showLine(index) {
    lineIndex = index;
    const text = line => line?.map(w => w.text).join(" ") || "";
    el("previous").textContent = text(lines[index - 1]?.slice(-8));
    el("next").textContent = text(lines[index + 1]);
    current.replaceChildren();
    for (const word of lines[index]) {
      const button = document.createElement("button");
      button.textContent = word.text;
      button.onclick = () => { jump(word.start_s); play(); };
      current.append(button, " ");
    }
  }

  function update() {
    const t = audio.currentTime;
    const ch = locate(chapters, c => c.start, t);
    if (chapterIndex !== ch) {
      chapterIndex = ch;
      chapter.selectedIndex = ch;
      el("prev-chapter").disabled = ch === 0;
      el("next-chapter").disabled = ch === chapters.length - 1;
    }
    let index = locate(lines, line => line[0].start_s, t);
    // A chapter can start with silence before its first spoken word.
    if (lines[index][0].start_s < chapters[ch].start && index + 1 < lines.length) index++;
    if (lineIndex !== index) showLine(index);
    const word = locate(lines[index], w => w.start_s, t);
    const inSilence = !audio.paused && t >= lines[index][word].end_s;
    const button = inSilence ? null : current.children[word];
    if (active !== button) {
      active?.classList.remove("active");
      button?.classList.add("active");
      active = button;
    }
    const fraction = Math.min(1, t / duration());
    seek.value = fraction * seek.max;
    seek.style.setProperty("--played", fraction * 100 + "%");
    const elapsed = clock(t / audio.playbackRate);
    const total = clock(duration() / audio.playbackRate);
    if (el("elapsed").textContent !== elapsed || el("duration").textContent !== total) {
      el("elapsed").textContent = elapsed;
      el("duration").textContent = total;
      seek.setAttribute("aria-valuetext", elapsed + " of " + total);
    }
  }

  function changeSpeed(value) {
    speed = value;
    // Timings already refer to this recording. Only adjust its playback rate.
    audio.defaultPlaybackRate = audio.playbackRate = speed / encoded;
    for (const button of el("speeds").children) {
      button.setAttribute("aria-pressed", Number(button.value) === speed);
    }
    update();
  }
  const speeds = new Set([1, 1.25, 1.5, 2, book.initial_speed, speed]);
  for (const value of [...speeds].sort((a, b) => a - b)) {
    if (value / encoded < 0.25 || value / encoded > 4) continue;
    const button = document.createElement("button");
    button.value = value;
    button.textContent = value + "×";
    button.onclick = () => { changeSpeed(value); save(); };
    el("speeds").append(button);
  }

  const toggle = () => audio.paused ? play() : audio.pause();
  const skip = seconds => jump(audio.currentTime + seconds * audio.playbackRate);
  chapter.onchange = () => jump(chapters[chapter.selectedIndex].start);
  el("prev-chapter").onclick = () => jump(chapters[chapterIndex - 1].start);
  el("next-chapter").onclick = () => jump(chapters[chapterIndex + 1].start);
  el("back").onclick = () => skip(-15);
  el("forward").onclick = () => skip(15);
  el("play").onclick = toggle;
  seek.oninput = () => jump(seek.value / seek.max * duration());
  document.addEventListener("keydown", event => {
    if (event.ctrlKey || event.altKey || event.metaKey || event.target.matches("select,input")) return;
    if (event.key === " " && !event.target.matches("button")) toggle();
    else if (event.key === "ArrowLeft") skip(-15);
    else if (event.key === "ArrowRight") skip(15);
    else return;
    event.preventDefault();
  });

  function tick() {
    update();
    if (!audio.paused) frame = requestAnimationFrame(tick);
  }
  audio.onplay = audio.onpause = () => {
    const name = audio.paused ? "Play" : "Pause";
    el("play").setAttribute("aria-label", name);
    el("play").title = name + " (space)";
    el("symbol").setAttribute("d", audio.paused ? "M6 4 20 12 6 20Z" : "M6 5h3v14H6Z M15 5h3v14h-3Z");
    cancelAnimationFrame(frame);
    tick();
    if (audio.paused) save();
    else lastSent = performance.now();
  };
  audio.onseeking = audio.ondurationchange = update;
  audio.ontimeupdate = () => {
    update();
    if (!audio.paused && !audio.seeking && performance.now() - lastSent >= 5000) save();
  };
  audio.onseeked = audio.onended = save;
  document.addEventListener("visibilitychange", () => { if (document.hidden) save(); });
  window.addEventListener("pagehide", save);
  audio.onloadedmetadata = () => {
    changeSpeed(speed);
    if (resume > 0 && resume < duration()) {
      jump(resume);
      status.textContent = "Resumed at " + clock(audio.currentTime / audio.playbackRate) + ".";
      restart.hidden = false;
    }
    // Opening an idle tab must not overwrite another tab's progress.
    last = { position: audio.currentTime, speed };
    ready = true;
  };
  audio.onerror = () => fail("Could not play this recording. Check that Lector is still running or try the completed checkpoint for WAV playback.");
  audio.preservesPitch = true;
  audio.src = "audio";
  changeSpeed(speed);
  el("player").hidden = false;
}

async function getJSON(path) {
  const response = await fetch(path);
  if (!response.ok) throw new Error("Could not load book timings.");
  return response.json();
}

Promise.all([
  getJSON("book.json"),
  getJSON("bookmark").catch(() => {
    el("status").textContent = "Couldn’t load your bookmark. Check the Lector terminal.";
    return null;
  }),
])
  .then(([book, saved]) => setup(book, saved))
  .catch(error => {
    el("title").textContent = "Could not open book";
    fail(error.message);
  });
