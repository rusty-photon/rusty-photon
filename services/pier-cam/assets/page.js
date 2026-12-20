// pier-cam's page: the latest frame's panel, fetched again every interval;
// tonight's flip-book, played from the previews held in memory and moved to
// the clock's night when the panel names another; and the nights' videos,
// joined by each one made while the page is open. Each time is shown in the
// browser's time zone, with the zone's name; the markup gives it in UTC.
// Plain JavaScript, inlined into the page; every URL is relative to the page.
"use strict";
(() => {
  const latest = document.getElementById("latest");
  const every = Number(latest.dataset.intervalMs);
  const book = document.getElementById("flipbook");
  const noNight = document.getElementById("no-night");
  const fps = Number(book.dataset.fps);
  const image = book.querySelector("img");
  const slider = book.querySelector(".position");
  const where = book.querySelector(".where");
  const loaded = book.querySelector(".loaded");
  const videos = document.querySelector("#nights .videos");
  const noVideo = document.querySelector("#nights .none");
  const entry = document.getElementById("night-video");
  // How many previews are fetched at once.
  const AT_ONCE = 4;
  let frames = [];
  // The previews in memory, as object URLs, by frame.
  let urls = [];
  const fetching = new Set();
  const failed = new Set();
  let at = 0;
  let timer = null;
  // Each night the flip-book plays is a generation of its own: what a fetch
  // for an earlier night brings back is dropped.
  let generation = 0;
  let panel = null;
  let newest = latest.firstElementChild.dataset.newestVideo;

  // An instant's parts in the browser's time zone, to the second, with the
  // hour from 00 to 23. They are in the page's language, so the zone is named
  // in English whatever language the browser is set to.
  const zoned = new Intl.DateTimeFormat(document.documentElement.lang, {
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
    hourCycle: "h23",
    timeZoneName: "short",
  });
  // The parts of `instant`, an RFC 3339 time in UTC, cut to the second as the
  // markup's UTC text is.
  const parts = (instant) =>
    Object.fromEntries(
      zoned.formatToParts(new Date(`${instant.slice(0, 19)}Z`)).map(({ type, value }) => [type, value]),
    );
  const timeOfDay = (local) => `${local.hour}:${local.minute}:${local.second} ${local.timeZoneName}`;
  // Each time under `root` in the browser's time zone, in place of its UTC.
  const localize = (root) => {
    for (const time of root.querySelectorAll("time[datetime]")) {
      const local = parts(time.dateTime);
      time.textContent = `${local.year}-${local.month}-${local.day} ${timeOfDay(local)}`;
    }
  };

  const show = () => {
    slider.value = at;
    const frame = frames[at];
    where.textContent = frame
      ? `Frame ${at + 1} of ${frames.length}, ${timeOfDay(parts(frame.time))}.`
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
    const mine = generation;
    while (fetching.size < AT_ONCE) {
      const i = next();
      if (i < 0) return;
      fetching.add(i);
      fetch(`api/nights/${book.dataset.night}/previews/${frames[i].file}`)
        .then((answer) => (answer.ok ? answer.blob() : Promise.reject(answer.status)))
        .then((blob) => {
          if (mine !== generation) return;
          urls[i] = URL.createObjectURL(blob);
          if (i === at) show();
        })
        .catch(() => mine === generation && failed.add(i))
        .finally(() => {
          if (mine !== generation) return;
          fetching.delete(i);
          count();
          fetchAhead();
        });
    }
  };
  // The night's frames again: those taken since join the flip-book. A list
  // that does not answer leaves what is held playing, and is asked for again
  // at the next interval.
  const list = async () => {
    const night = book.dataset.night;
    if (!night) return;
    try {
      const answer = await fetch(`api/nights/${night}/frames`, { cache: "no-store" });
      const listed = answer.ok ? await answer.json() : [];
      // A night's frames are only ever added to, so each index keeps its frame.
      if (night === book.dataset.night && listed.length > frames.length) {
        frames = listed;
        slider.max = frames.length - 1;
      }
    } catch (_) {
      // Unreachable for now.
    }
    if (night !== book.dataset.night) return;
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
  // The flip-book of `night`, the clock's, from its first frame; no night
  // hides it.
  const follow = (night) => {
    stop();
    generation += 1;
    urls.forEach((url) => url && URL.revokeObjectURL(url));
    urls = [];
    frames = [];
    fetching.clear();
    failed.clear();
    at = 0;
    slider.max = 0;
    image.removeAttribute("src");
    where.textContent = "";
    loaded.textContent = "";
    book.dataset.night = night;
    book.hidden = !night;
    noNight.hidden = Boolean(night);
    list();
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

  // A video's size as the server writes it: kilobytes below a megabyte.
  const size = (bytes) => {
    const kilobytes = Math.floor((bytes + 500) / 1000);
    return kilobytes < 1000 ? `${kilobytes} kB` : `${Math.floor((bytes + 500000) / 1000000)} MB`;
  };
  // Each night with a video not listed yet, made from the page's template
  // and put in its place, newest first; an entry already listed, and a
  // video playing in it, are left as they are. Whether the nights answered.
  const addVideos = async () => {
    try {
      const answer = await fetch("api/nights", { cache: "no-store" });
      if (!answer.ok) return false;
      let previous = null;
      for (const night of await answer.json()) {
        if (!night.video) continue;
        let item = videos.querySelector(`[data-night="${night.night}"]`);
        if (!item) {
          const holder = document.createElement("div");
          holder.innerHTML = entry.innerHTML
            .replaceAll("{night}", night.night)
            .replaceAll("{size}", size(night.video_bytes));
          item = holder.firstElementChild;
          videos.insertBefore(item, previous ? previous.nextElementSibling : videos.firstElementChild);
        }
        previous = item;
      }
      noVideo.hidden = videos.children.length > 0;
      return true;
    } catch (_) {
      return false;
    }
  };

  setInterval(async () => {
    try {
      const answer = await fetch(latest.dataset.src, { cache: "no-store" });
      const html = answer.ok ? await answer.text() : panel;
      // The same panel again keeps its image, rather than fetching it anew.
      if (html !== panel) {
        latest.innerHTML = panel = html;
        localize(latest);
      }
    } catch (_) {
      // Unreachable for now: the next interval asks again.
    }
    const named = latest.firstElementChild.dataset;
    if (named.night !== book.dataset.night) {
      follow(named.night);
    } else {
      list();
    }
    if (named.newestVideo !== newest && (await addVideos())) newest = named.newestVideo;
  }, every);
  localize(latest);
  list();
})();
