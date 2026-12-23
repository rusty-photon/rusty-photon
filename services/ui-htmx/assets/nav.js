// nav.js: the browser's history follows the pages
// (docs/services/ui-htmx.md § Navigation and the browser's history), one of
// the BFF's two hand-written scripts, loaded by every page the BFF draws.
//
// Going down the pages (a tab, Review, Frame…) is a plain link and adds an
// entry. Going up returns to the page a page was opened from: a link that
// carries `data-up`, or an htmx answer whose `HX-Trigger` names `nav-up`
// with the address. It goes back one entry when the entry before is that
// page, and otherwise replaces the current entry with it, so the page left
// is never in the history. An answer naming `nav-replace` opens its address
// in place of the page. Such an answer swaps nothing (`HX-Reswap: none`).
//
// Where an entry was opened from is its first load's referrer, which the
// script keeps in the entry's own history state: a reload keeps the state,
// while WebKit names the reloaded page itself as its referrer.
//
// A page shown from the history is drawn afresh: the BFF stores none
// (`Cache-Control: no-store`), and a page the browser restores from its
// back/forward cache loads again, since a page is the rig's state when it
// was drawn. Until it has, it carries `data-nav-stale`, which dims it.
(function () {
  "use strict";

  var state = window.history.state;
  if (!state || typeof state !== "object" || !("navFrom" in state)) {
    var kept = state && typeof state === "object" ? state : {};
    window.history.replaceState(Object.assign({}, kept, { navFrom: document.referrer }), "");
  }

  window.addEventListener("pageshow", function (event) {
    if (event.persisted) {
      document.documentElement.setAttribute("data-nav-stale", "");
      window.location.reload();
    }
  });

  // Up to `address`: back one entry when the entry was opened from it — the
  // address it was opened from has its origin and path — and in place of
  // this page otherwise.
  function up(address) {
    var to = new URL(address, window.location.href);
    var opened = window.history.state && window.history.state.navFrom;
    var from = null;
    try {
      from = opened ? new URL(opened) : null;
    } catch (_) {
      from = null;
    }
    if (from && from.origin === to.origin && from.pathname === to.pathname &&
        window.history.length > 1) {
      window.history.back();
    } else {
      window.location.replace(to.href);
    }
  }

  // A plain click on a link up goes up; a click with a modifier key or
  // another button is the browser's, which opens the link where asked.
  document.addEventListener("click", function (event) {
    if (event.defaultPrevented || event.button !== 0 || event.metaKey ||
        event.ctrlKey || event.shiftKey || event.altKey) {
      return;
    }
    var link = event.target instanceof Element ? event.target.closest("a[data-up]") : null;
    if (link) {
      event.preventDefault();
      up(link.href);
    }
  });

  // htmx dispatches each key of a JSON `HX-Trigger` on the element that asked,
  // its value as the event's `detail.value`, and the event bubbles here.
  document.addEventListener("nav-up", function (event) {
    up(event.detail.value);
  });
  document.addEventListener("nav-replace", function (event) {
    window.location.replace(new URL(event.detail.value, window.location.href).href);
  });
})();
