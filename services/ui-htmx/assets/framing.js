// framing.js: the framing view's drag, zoom and handles
// (docs/services/ui-htmx.md § The framing script), the BFF's one
// hand-written script.
//
// One pointer (mouse, finger or pen) moves the frame, or a mosaic's panels,
// as the arrow keys do, and the script writes the move in the image's own
// pixels into the form's `dx` and `dy`. At the end of each drag and after
// each nudge it asks for the readout (the stage's `hx-get`, triggered by
// `readout`, as a change of a mosaic's overlap triggers it too), in which
// the BFF folds `dx` and `dy` into `east` and `north` through the image's
// projection and answers them at zero. Whatever was dragged while that
// readout was in flight stays in `dx` and `dy`.
//
// The frame, or a mosaic's grid, carries a + on each side and a − where a
// column or row can go. A press of one, by its click or by Enter or Space,
// is no drag: the script adds it to the form's `handles` and asks for the
// readout, in which the BFF folds it into the grid and the move and draws
// the new framing. Whatever was pressed while that readout was in flight
// stays in `handles`.
//
// Two pointers zoom the drawing. A second pointer puts the frame back where
// the drag found it, and the two pinch the drawing's `viewBox` round their
// midpoint; the bar's −, + and Fit, and the `-`, `+` and `=` keys, zoom it
// round its centre. A zoom is a rectangle of the image's drawing, within the
// widest view (`data-widest`), which reaches past the image, and no narrower
// than `data-min-width`, as the BFF makes it; Fit returns to the framing's
// own view (`data-fit`). The script writes it into the form's `zoom` (blank
// for the framing's own view), outside the drawing the readout answers, asks
// for the readout, which draws the compass and the scale bar for it, and
// shows it again in each drawing a readout answers.
//
// The script holds no astronomy: the only scale it reads,
// `data-arcsec-per-px`, sizes a nudge, and the drawing's own screen
// transform turns the pointer into the image's pixels at any zoom.
//
// The drawing arrives after the page: htmx swaps the view in for its
// placeholder, and again for each Retry. So the script looks over each
// piece of content htmx loads, the page itself first, and makes each
// drawing's stage draggable once.
(function () {
  "use strict";

  // A nudge, in arcseconds: 1′ a press, 5′ with Shift.
  var NUDGE_ARCSEC = 60;
  var SHIFT_NUDGE_ARCSEC = 300;

  // A press of −, + or a zoom key: the view twice as wide, or half.
  var ZOOM_STEP = 2;

  // The arrow keys' directions on the image: x right, y down.
  var ARROWS = {
    ArrowLeft: [-1, 0],
    ArrowRight: [1, 0],
    ArrowUp: [0, -1],
    ArrowDown: [0, 1],
  };

  // What each zoom key does to the view's width.
  var ZOOM_KEYS = {
    "+": 1 / ZOOM_STEP,
    "=": 1 / ZOOM_STEP,
    "-": ZOOM_STEP,
  };

  // The stages made draggable, so none is made so twice.
  var ready = new WeakSet();

  // The handle `target` is part of, or `null`.
  function handleOf(target) {
    return target && target.closest ? target.closest("[data-handle]") : null;
  }

  htmx.onLoad(function (content) {
    var stage =
      content.id === "framing-stage"
        ? content
        : content.querySelector("#framing-stage");
    if (stage && !ready.has(stage)) {
      ready.add(stage);
      draggable(stage);
    }
  });

  // The rectangle a `viewBox` names; `null` for one that names none.
  function rectangle(text) {
    var numbers = String(text || "")
      .trim()
      .split(/[\s,]+/)
      .map(Number);
    if (
      numbers.length !== 4 ||
      !numbers.every(isFinite) ||
      !(numbers[2] > 0) ||
      !(numbers[3] > 0)
    ) {
      return null;
    }
    return {
      x: numbers[0],
      y: numbers[1],
      width: numbers[2],
      height: numbers[3],
    };
  }

  // A rectangle as a `viewBox`, to a hundredth of a pixel, as the BFF
  // writes one.
  function viewBox(view) {
    return [view.x, view.y, view.width, view.height]
      .map(function (n) {
        return n.toFixed(2);
      })
      .join(" ");
  }

  // Make `stage`'s frame move under one pointer and by the arrow keys, and
  // its drawing zoom under two and by the bar's buttons and the zoom keys.
  function draggable(stage) {
    var form = stage.closest("form") || document;
    // The pointers down on the drawing, by id, each with its kind and its
    // last place on the screen.
    var pointers = new Map();
    // The drag under way: the pointer, where it went down in the image's
    // pixels, the form's `dx` and `dy` then, and whether it has moved.
    var drag = null;
    // The pinch under way: its two pointers, the view when it began, and
    // the point of the image under their midpoint then.
    var pinch = null;
    // Whether the pointer still down is left over from a pinch: it drags
    // nothing until every pointer has lifted, and a second pointer landing
    // beside it begins a new pinch.
    var spent = false;
    // Whether the gesture under way has pinched: a handle's click it ends
    // in is no press.
    var pinched = false;
    // The `dx`, `dy` and `handles` the readout in flight was sent, and the
    // form's just before its answer swapped in.
    var sent = null;
    var held = null;
    // The handle that had the focus as the answer swapped in, by its press.
    var focused = null;

    function field(name) {
      return form.querySelector('input[name="' + name + '"]');
    }

    function drawing() {
      return stage.querySelector("#framing-drawing");
    }

    function offset() {
      return {
        dx: Number(field("dx").value) || 0,
        dy: Number(field("dy").value) || 0,
      };
    }

    // The move and the presses the form holds, not yet folded.
    function pending() {
      var now = offset();
      var presses = field("handles");
      now.presses = presses ? presses.value : "";
      return now;
    }

    // Write a drag of `dx`, `dy` image pixels into the form and move the
    // frame by it.
    function place(dx, dy) {
      field("dx").value = String(dx);
      field("dy").value = String(dy);
      var frame = stage.querySelector("#frame-movable");
      if (frame) {
        frame.setAttribute("transform", "translate(" + dx + " " + dy + ")");
      }
    }

    // Where the pointer is in the drawing's own coordinates: the image's
    // pixels, through the zoom the drawing shows.
    function imagePoint(event) {
      var toScreen = drawing().getScreenCTM();
      return new DOMPoint(event.clientX, event.clientY).matrixTransform(
        toScreen.inverse()
      );
    }

    function readout() {
      htmx.trigger(stage, "readout");
    }

    // A press of `handle`: added to the presses the readout folds.
    function press(handle) {
      var presses = field("handles");
      if (!presses || drag || pinch) {
        return;
      }
      var word = handle.getAttribute("data-handle");
      presses.value = presses.value ? presses.value + " " + word : word;
      readout();
    }

    // Capture a pointer on the stage; one that has already lifted, whose
    // lifting the stage hears, cannot be.
    function capture(id) {
      try {
        stage.setPointerCapture(id);
      } catch (lifted) {
        // Its pointerup lifts it.
      }
    }

    // --- the zoom --------------------------------------------------------

    // The part of the image the drawing shows, the framing's own view, and
    // the widest view, within which every zoom lies.
    function shown() {
      return rectangle(drawing().getAttribute("viewBox"));
    }

    function whole() {
      return rectangle(drawing().getAttribute("data-fit"));
    }

    function widest() {
      return rectangle(drawing().getAttribute("data-widest"));
    }

    // Whether two views are the same view, to the hundredth of a pixel a
    // `viewBox` is written to.
    function same(a, b) {
      return (
        Math.abs(a.x - b.x) < 0.01 &&
        Math.abs(a.y - b.y) < 0.01 &&
        Math.abs(a.width - b.width) < 0.01 &&
        Math.abs(a.height - b.height) < 0.01
      );
    }

    // `asked` made a zoom, as the BFF makes one: as wide, within the widest
    // view and `data-min-width`, at its proportions, centred where `asked`
    // is and moved back inside it.
    function within(asked) {
      var bounds = widest();
      if (!bounds) {
        return null;
      }
      var narrowest = Number(drawing().getAttribute("data-min-width")) || 0;
      var width = Math.min(Math.max(asked.width, narrowest), bounds.width);
      var height = (width * bounds.height) / bounds.width;
      var left = asked.x + asked.width / 2 - width / 2 - bounds.x;
      var top = asked.y + asked.height / 2 - height / 2 - bounds.y;
      return {
        x: bounds.x + Math.min(Math.max(left, 0), bounds.width - width),
        y: bounds.y + Math.min(Math.max(top, 0), bounds.height - height),
        width: width,
        height: height,
      };
    }

    // Show the zoom of `asked` in the drawing; the zoom shown.
    function show(asked) {
      var zoom = within(asked);
      if (zoom) {
        drawing().setAttribute("viewBox", viewBox(zoom));
      }
      return zoom;
    }

    // Write `zoom` into the form: blank for the framing's own view.
    function keep(zoom) {
      var fit = whole();
      field("zoom").value = zoom && !(fit && same(zoom, fit)) ? viewBox(zoom) : "";
    }

    // Zoom round the centre of the drawing's view, its width times
    // `factor`, and ask for the readout to draw for it.
    function zoomBy(factor) {
      var now = shown();
      if (!now || drag || pinch) {
        return;
      }
      var width = now.width * factor;
      var height = now.height * factor;
      var zoom = show({
        x: now.x + (now.width - width) / 2,
        y: now.y + (now.height - height) / 2,
        width: width,
        height: height,
      });
      if (zoom && viewBox(zoom) !== viewBox(now)) {
        keep(zoom);
        readout();
      }
    }

    // Back to the framing's own view.
    function fitWhole() {
      var view = whole();
      if (!view || drag || pinch) {
        return;
      }
      drawing().setAttribute("viewBox", viewBox(view));
      keep(null);
      readout();
    }

    // The midpoint of the pinch's pointers on the screen, and how far
    // apart they are.
    function spread() {
      var a = pointers.get(pinch.a);
      var b = pointers.get(pinch.b);
      return {
        x: (a.x + b.x) / 2,
        y: (a.y + b.y) / 2,
        apart: Math.max(Math.hypot(b.x - a.x, b.y - a.y), 1),
      };
    }

    // Begin a pinch with the first two pointers down. Through it the
    // drawing's content keeps its place on the screen, its view scaled
    // uniformly: so the view's top-left corner stays where it is, and a
    // view `w` wide shows an image pixel over `scale * start.width / w`
    // screen pixels.
    function beginPinch() {
      var ids = Array.from(pointers.keys());
      var start = shown();
      var toScreen = drawing().getScreenCTM();
      if (!start || !toScreen || !(toScreen.a > 0)) {
        return;
      }
      pinch = { a: ids[0], b: ids[1] };
      var at = spread();
      pinch.start = start;
      pinch.zoom = start;
      pinch.apart = at.apart;
      pinch.scale = toScreen.a;
      pinch.left = toScreen.e + start.x * toScreen.a;
      pinch.top = toScreen.f + start.y * toScreen.a;
      pinch.x = (at.x - toScreen.e) / toScreen.a;
      pinch.y = (at.y - toScreen.f) / toScreen.a;
    }

    // Zoom by how much the pointers' spread grew, keeping the point of the
    // image that was under their midpoint under it.
    function pinchTo() {
      var bounds = widest();
      if (!bounds) {
        return;
      }
      var at = spread();
      var narrowest = Number(drawing().getAttribute("data-min-width")) || 0;
      var width = Math.min(
        Math.max((pinch.start.width * pinch.apart) / at.apart, narrowest),
        bounds.width
      );
      var scale = (pinch.scale * pinch.start.width) / width;
      var zoom = show({
        x: pinch.x - (at.x - pinch.left) / scale,
        y: pinch.y - (at.y - pinch.top) / scale,
        width: width,
        height: (width * bounds.height) / bounds.width,
      });
      if (zoom) {
        pinch.zoom = zoom;
      }
    }

    // --- the pointers ----------------------------------------------------

    stage.addEventListener("pointerdown", function (event) {
      var known = pointers.get(event.pointerId);
      // A pointer on a handle is uncaptured, so it may have lifted off the
      // stage unseen; a mouse comes back down under the same id.
      if (known && known.handle) {
        lift({ pointerId: event.pointerId });
        known = null;
      }
      if (event.button !== 0 || known) {
        return;
      }
      var handle = handleOf(event.target);
      if (pointers.size === 0) {
        pinched = false;
      }
      if (event.isPrimary) {
        // A pointer is primary only while no other of its kind is down, so
        // any of its kind still kept never reported lifting.
        Array.from(pointers.keys()).forEach(function (id) {
          if (pointers.get(id).kind === event.pointerType) {
            lift({ pointerId: id });
          }
        });
      }
      pointers.set(event.pointerId, {
        kind: event.pointerType,
        x: event.clientX,
        y: event.clientY,
        handle: Boolean(handle),
      });
      if (handle) {
        // A pointer on a handle drags nothing: uncaptured, it presses the
        // handle by the click of letting go over it.
        if (pointers.size === 2) {
          pinched = true;
          pointers.forEach(function (down, id) {
            capture(id);
          });
          if (drag) {
            place(drag.dx, drag.dy);
            drag = null;
          }
          beginPinch();
        }
        return;
      }
      capture(event.pointerId);
      stage.focus({ preventScroll: true });
      event.preventDefault();
      if (pointers.size === 1 && !spent) {
        var at = imagePoint(event);
        var start = offset();
        drag = {
          id: event.pointerId,
          x: at.x,
          y: at.y,
          dx: start.dx,
          dy: start.dy,
          moved: false,
        };
      } else if (pointers.size === 2) {
        // A second pointer ends the drag where it began: a pinch never
        // moves the frame. One left down on a handle is captured now, so
        // its letting go clicks no handle.
        pinched = true;
        pointers.forEach(function (down, id) {
          if (down.handle) {
            capture(id);
          }
        });
        if (drag) {
          place(drag.dx, drag.dy);
          drag = null;
        }
        beginPinch();
      }
    });

    stage.addEventListener("pointermove", function (event) {
      var down = pointers.get(event.pointerId);
      if (!down) {
        return;
      }
      down.x = event.clientX;
      down.y = event.clientY;
      if (drag && event.pointerId === drag.id) {
        var at = imagePoint(event);
        drag.moved = true;
        place(drag.dx + at.x - drag.x, drag.dy + at.y - drag.y);
      } else if (
        pinch &&
        (event.pointerId === pinch.a || event.pointerId === pinch.b)
      ) {
        pinchTo();
      }
    });

    function lift(event) {
      if (!pointers.delete(event.pointerId)) {
        return;
      }
      if (drag && event.pointerId === drag.id) {
        var moved = drag.moved;
        drag = null;
        if (moved) {
          readout();
        }
      } else if (
        pinch &&
        (event.pointerId === pinch.a || event.pointerId === pinch.b)
      ) {
        var zoom = pinch.zoom;
        var changed = viewBox(zoom) !== viewBox(pinch.start);
        pinch = null;
        spent = true;
        if (changed) {
          keep(zoom);
          readout();
        }
      }
      if (pointers.size === 0) {
        spent = false;
      }
    }

    stage.addEventListener("pointerup", lift);
    stage.addEventListener("pointercancel", lift);
    stage.addEventListener("lostpointercapture", lift);

    // --- the keys and the bar's buttons ----------------------------------

    // A handle's click presses it, unless the gesture it ends pinched.
    stage.addEventListener("click", function (event) {
      var handle = handleOf(event.target);
      if (!handle) {
        return;
      }
      if (pinched) {
        pinched = false;
        return;
      }
      press(handle);
    });

    stage.addEventListener("keydown", function (event) {
      var handle = handleOf(event.target);
      if (handle && (event.key === "Enter" || event.key === " ")) {
        event.preventDefault();
        press(handle);
        return;
      }
      var factor = ZOOM_KEYS[event.key];
      if (factor) {
        // Ctrl, Alt and Meta with these keys are the browser's own zoom.
        if (!(event.ctrlKey || event.altKey || event.metaKey)) {
          event.preventDefault();
          zoomBy(factor);
        }
        return;
      }
      var arrow = ARROWS[event.key];
      if (!arrow || drag) {
        return;
      }
      event.preventDefault();
      var scale = Number(drawing().dataset.arcsecPerPx);
      if (!(scale > 0)) {
        return;
      }
      var step = (event.shiftKey ? SHIFT_NUDGE_ARCSEC : NUDGE_ARCSEC) / scale;
      var now = offset();
      place(now.dx + arrow[0] * step, now.dy + arrow[1] * step);
      readout();
    });

    form.addEventListener("click", function (event) {
      var button = event.target.closest("button[data-zoom]");
      if (!button) {
        return;
      }
      var zoom = button.getAttribute("data-zoom");
      if (zoom === "in") {
        zoomBy(1 / ZOOM_STEP);
      } else if (zoom === "out") {
        zoomBy(ZOOM_STEP);
      } else if (zoom === "fit") {
        fitWhole();
      }
      // The keys zoom and nudge the drawing, so it keeps the focus a click
      // on the bar would take.
      stage.focus({ preventScroll: true });
    });

    // --- the readout -----------------------------------------------------

    // The readout folds the `dx`, `dy` and `handles` it was sent and
    // answers them at zero and empty; what was dragged or pressed since it
    // was sent is put back. It draws the zoom it was sent; the zoom the form
    // holds now, which differs when it changed while the readout was in
    // flight or the answer to a press that made or unmade a mosaic wrote it,
    // is shown in its drawing. A handle that had the focus gives it to the
    // same handle in the new drawing, or to the drawing when it has none.
    stage.addEventListener("htmx:configRequest", function (event) {
      if (event.target === stage) {
        sent = pending();
        held = null;
      }
    });

    stage.addEventListener("htmx:beforeSwap", function (event) {
      if (!event.detail.shouldSwap) {
        return;
      }
      if (sent) {
        held = pending();
      }
      var active = handleOf(document.activeElement);
      focused =
        active && stage.contains(active)
          ? active.getAttribute("data-handle")
          : null;
    });

    stage.addEventListener("htmx:afterSwap", function () {
      var asked = pinch ? pinch.zoom : rectangle(field("zoom").value);
      if (asked) {
        var zoom = show(asked);
        if (!pinch) {
          keep(zoom);
        }
      } else if (whole()) {
        drawing().setAttribute("viewBox", viewBox(whole()));
      }
      if (focused !== null) {
        var again = stage.querySelector('[data-handle="' + focused + '"]');
        (again || stage).focus({ preventScroll: true });
        focused = null;
      }
      if (!sent || !held) {
        return;
      }
      var restX = held.dx - sent.dx;
      var restY = held.dy - sent.dy;
      var restPresses =
        held.presses.indexOf(sent.presses) === 0
          ? held.presses.slice(sent.presses.length).trim()
          : held.presses;
      if (drag) {
        drag.dx -= sent.dx;
        drag.dy -= sent.dy;
      }
      sent = null;
      held = null;
      place(restX, restY);
      var presses = field("handles");
      if (presses) {
        presses.value = restPresses;
      }
    });

    stage.focus({ preventScroll: true });
  }
})();
