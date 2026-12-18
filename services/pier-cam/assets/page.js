// pier-cam's page: the latest frame's panel, fetched again every interval,
// and tonight's flip-book, played from the previews held in memory. Plain
// JavaScript, inlined into the page; every URL is relative to the page.
"use strict";
(() => {
  const latest = document.getElementById("latest");
  const every = Number(latest.dataset.intervalMs);
  let panel = null;
  setInterval(async () => {
    try {
      const answer = await fetch(latest.dataset.src, { cache: "no-store" });
      if (!answer.ok) return;
      const html = await answer.text();
      // The same panel again keeps its image, rather than fetching it anew.
      if (html !== panel) latest.innerHTML = panel = html;
    } catch (_) {
      // Unreachable for now: the next interval asks again.
    }
  }, every);

  const book = document.getElementById("flipbook");
  if (!book) return;
  const night = book.dataset.night;
  const fps = Number(book.dataset.fps);
  const image = book.querySelector("img");
  const slider = book.querySelector(".position");
  const where = book.querySelector(".where");
  const loaded = book.querySelector(".loaded");
  // How many previews are fetched at once.
  const AT_ONCE = 4;
  let frames = [];
  // The previews in memory, as object URLs, by frame.
  const urls = [];
  const fetching = new Set();
  const failed = new Set();
  let at = 0;
  let timer = null;

  const show = () => {
    slider.value = at;
    const frame = frames[at];
    where.textContent = frame
      ? `Frame ${at + 1} of ${frames.length}, ${frame.time.slice(11, 19)} UTC.`
      : "No frame yet tonight.";
    if (urls[at]) image.src = urls[at];
  };
  const count = () => {
    const held = urls.filter(Boolean).length;
    loaded.textContent = frames.length ? `${held} of ${frames.length} loaded.` : "";
  };
  // The first frame not yet in memory from the play head on, then from the
  // start: the previews ahead of the play head come first.
  const next = () => {
    for (let k = 0; k < frames.length; k += 1) {
      const i = (at + k) % frames.length;
      if (!urls[i] && !fetching.has(i) && !failed.has(i)) return i;
    }
    return -1;
  };
  const fetchAhead = () => {
    while (fetching.size < AT_ONCE) {
      const i = next();
      if (i < 0) return;
      fetching.add(i);
      fetch(`api/nights/${night}/previews/${frames[i].file}`)
        .then((answer) => (answer.ok ? answer.blob() : Promise.reject(answer.status)))
        .then((blob) => {
          urls[i] = URL.createObjectURL(blob);
          if (i === at) show();
        })
        .catch(() => failed.add(i))
        .finally(() => {
          fetching.delete(i);
          count();
          fetchAhead();
        });
    }
  };
  const list = async () => {
    try {
      const answer = await fetch(`api/nights/${night}/frames`, { cache: "no-store" });
      if (!answer.ok) return;
      const listed = await answer.json();
      // A night's frames are only ever added to, so each index keeps its frame.
      if (listed.length > frames.length) {
        frames = listed;
        slider.max = frames.length - 1;
      }
    } catch (_) {
      return;
    }
    failed.clear();
    show();
    count();
    fetchAhead();
  };
  const stop = () => {
    clearInterval(timer);
    timer = null;
    book.classList.remove("playing");
  };
  // The next frame once it is in memory: a frame still loading holds the
  // play head, so the night plays at its pace once it has loaded, and one
  // whose preview did not load is passed over.
  const tick = () => {
    if (at + 1 >= frames.length) {
      stop();
    } else if (urls[at + 1] || failed.has(at + 1)) {
      at += 1;
      show();
    }
  };
  book.querySelector(".play").addEventListener("click", () => {
    if (timer || !frames.length) return;
    if (at + 1 >= frames.length) {
      at = 0;
      show();
    }
    timer = setInterval(tick, 1000 / fps);
    book.classList.add("playing");
    fetchAhead();
  });
  book.querySelector(".pause").addEventListener("click", stop);
  slider.addEventListener("input", () => {
    at = Number(slider.value);
    show();
    fetchAhead();
  });
  list();
  setInterval(list, Number(book.dataset.intervalMs));
})();
