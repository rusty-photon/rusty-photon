// nav.js: the browser's history follows the pages
// (docs/services/ui-htmx.md § Navigation and the browser's history), one of
// the BFF's two hand-written scripts, loaded by every page the BFF draws but
// its setup page.
//
// Going down the pages (a tab, Review, Frame…) is a plain link and adds an
// entry. Going up returns to the page a page was opened from: a link that
// carries `data-up`, or an htmx answer whose `HX-Trigger` names `nav-up`
// with the address, dispatched on the page's body so it arrives even when
// the element that asked is gone. It goes back one entry when the entry before is that
// page, and otherwise replaces the current entry with it, so the page left
// is never in the history. An answer naming `nav-replace` opens its address
// in place of the page. Such an answer swaps nothing (`HX-Reswap: none`).
//
// Whether the entry before is that page, the script knows from its own
// record of the tab's history, since a browser tells a page neither: each
// entry keeps, in its history state, its place in the tab as the script
// counts it and the address it was opened from; the tab keeps the entry it
// shows last in its session storage. A new entry is one place after the one
// the tab showed last, opened from its referrer. An entry that replaced
// another, by the script or by a link to the address the page already has
// (which the browser makes a replace), takes the replaced entry's record. A
// reload keeps the entry's state, while WebKit names a reloaded page itself
// as its referrer. A tab's first entry has none before it, so going up from
// it replaces it.
//
// A page whose banner says something once names the address it is at
// without the query that asked for it (`data-nav-address`), and the entry
// takes that address, so going back to it, or reloading it, says nothing.
// An answer htmx swaps in whose root names its address the same way (the
// targets list, drawn as its controls choose) puts it in place of the
// entry's, keeping the entry's record, so a choice adds no entry and Back
// to the page or a reload draws it as chosen.
// A `data-reload` button loads the page again.
//
// Each `<time datetime>` shows the browser's time of day in place of its
// UTC text, and each `data-zone` element the browser's zone, on the page's
// load and in every answer htmx swaps in.
//
// A page shown from the history is drawn afresh: the BFF stores none
// (`Cache-Control: no-store`), and a page the browser restores from its
// back/forward cache loads again, since a page is the rig's state when it
// was drawn. Until it has, it carries `data-nav-stale`, which dims it.
(function () {
  "use strict";

  var SHOWN = "nav-shown";
  var REPLACING = "nav-replacing";

  function recall(key) {
    try {
      return JSON.parse(window.sessionStorage.getItem(key));
    } catch (_) {
      return null;
    }
  }

  function keep(key, value) {
    try {
      if (value === null) {
        window.sessionStorage.removeItem(key);
      } else {
        window.sessionStorage.setItem(key, JSON.stringify(value));
      }
    } catch (_) {
      // A tab without session storage counts every entry as its first.
    }
  }

  var state = window.history.state && typeof window.history.state === "object"
    ? window.history.state : {};
  var entry = state.navEntry;
  if (!entry || typeof entry.index !== "number") {
    var shown = recall(SHOWN);
    var replaced = recall(REPLACING) === window.location.href ||
      (document.referrer !== "" && document.referrer === window.location.href);
    if (replaced && shown && typeof shown.index === "number") {
      entry = shown;
    } else {
      entry = {
        index: shown && typeof shown.index === "number" ? shown.index + 1 : 0,
        from: document.referrer
      };
    }
  }
  keep(REPLACING, null);
  var named = document.querySelector("[data-nav-address]");
  state = Object.assign({}, state, { navEntry: entry });
  if (named) {
    window.history.replaceState(state, "", named.getAttribute("data-nav-address"));
  } else {
    window.history.replaceState(state, "");
  }
  keep(SHOWN, entry);

  var clock = new Intl.DateTimeFormat(undefined, {
    hour: "2-digit", minute: "2-digit", hourCycle: "h23"
  });
  var zone = (new Intl.DateTimeFormat(undefined, { timeZoneName: "short" })
    .formatToParts(new Date())
    .filter(function (part) { return part.type === "timeZoneName"; })[0] || {}).value;

  // The times and the zone under `root` in the browser's.
  function localize(root) {
    root.querySelectorAll("time[datetime]").forEach(function (time) {
      var at = new Date(time.dateTime);
      if (!isNaN(at.getTime())) {
        time.textContent = clock.format(at);
      }
    });
    if (zone) {
      root.querySelectorAll("[data-zone]").forEach(function (element) {
        element.textContent = zone;
      });
    }
  }

  localize(document);

  // htmx dispatches `htmx:load` on each element it swaps in.
  document.addEventListener("htmx:load", function (event) {
    var root = event.target;
    if (!(root instanceof Element)) {
      return;
    }
    localize(root);
    if (root.hasAttribute("data-nav-address")) {
      window.history.replaceState(window.history.state, "",
        root.getAttribute("data-nav-address"));
    }
  });

  window.addEventListener("pageshow", function (event) {
    if (event.persisted) {
      document.documentElement.setAttribute("data-nav-stale", "");
      window.location.reload();
    }
  });

  function replace(href) {
    keep(REPLACING, href);
    window.location.replace(href);
  }

  // Up to `address`: back one entry when the entry was opened from it and
  // is not the tab's first, and in place of this page otherwise.
  function up(address) {
    var to = new URL(address, window.location.href);
    var from = null;
    try {
      from = entry.from ? new URL(entry.from) : null;
    } catch (_) {
      from = null;
    }
    if (entry.index > 0 && from && from.origin === to.origin &&
        from.pathname === to.pathname) {
      window.history.back();
    } else {
      replace(to.href);
    }
  }

  // A plain click on a link up goes up; a click with a modifier key or
  // another button is the browser's, which opens the link where asked.
  document.addEventListener("click", function (event) {
    if (event.defaultPrevented || event.button !== 0 || event.metaKey ||
        event.ctrlKey || event.shiftKey || event.altKey ||
        !(event.target instanceof Element)) {
      return;
    }
    var link = event.target.closest("a[data-up]");
    if (link) {
      event.preventDefault();
      up(link.href);
      return;
    }
    if (event.target.closest("[data-reload]")) {
      window.location.reload();
    }
  });

  // htmx dispatches each key of a JSON `HX-Trigger` whose value is an object
  // on the element its `target` names, the page's body for every navigation
  // answer, with the object as the event's `detail`; the event bubbles here.
  document.addEventListener("nav-up", function (event) {
    up(event.detail.value);
  });
  document.addEventListener("nav-replace", function (event) {
    replace(new URL(event.detail.value, window.location.href).href);
  });
})();
