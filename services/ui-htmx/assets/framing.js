// framing.js: the framing view's drag (docs/services/ui-htmx.md § The
// framing script), the BFF's one hand-written script.
//
// It moves the frame, or a mosaic's panels, under the pointer (mouse,
// finger or pen) or by the arrow keys, and writes the move in the image's
// own pixels into the form's `dx` and `dy`. At the end of each drag and
// after each nudge it asks for the readout (the stage's `hx-get`,
// triggered by `readout`, as a change of mode, grid or overlap triggers
// it too), in which the BFF folds `dx` and `dy` into `east` and `north`
// through the image's projection and answers them at zero. Whatever was
// dragged while that readout was in flight stays in `dx` and `dy`. The
// script holds no astronomy: the only scale it reads,
// `data-arcsec-per-px`, sizes a nudge.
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

  // The arrow keys' directions on the image: x right, y down.
  var ARROWS = {
    ArrowLeft: [-1, 0],
    ArrowRight: [1, 0],
    ArrowUp: [0, -1],
    ArrowDown: [0, 1],
  };

  // The stages made draggable, so none is made so twice.
  var ready = new WeakSet();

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

  // Make `stage`'s frame move under the pointer and by the arrow keys.
  function draggable(stage) {
    // The drag under way: the pointer, where it went down in the image's
    // pixels, the form's `dx` and `dy` then, and whether it has moved.
    var drag = null;
    // The `dx` and `dy` the readout in flight was sent, and the form's just
    // before its answer swapped in.
    var sent = null;
    var held = null;

    function field(name) {
      return stage.querySelector('input[name="' + name + '"]');
    }

    function offset() {
      return {
        dx: Number(field("dx").value) || 0,
        dy: Number(field("dy").value) || 0,
      };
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
    // pixels.
    function imagePoint(event) {
      var drawing = stage.querySelector("#framing-drawing");
      var toScreen = drawing.getScreenCTM();
      return new DOMPoint(event.clientX, event.clientY).matrixTransform(
        toScreen.inverse()
      );
    }

    function readout() {
      htmx.trigger(stage, "readout");
    }

    stage.addEventListener("pointerdown", function (event) {
      if (drag || !event.isPrimary || event.button !== 0) {
        return;
      }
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
      stage.setPointerCapture(event.pointerId);
      stage.focus({ preventScroll: true });
      event.preventDefault();
    });

    stage.addEventListener("pointermove", function (event) {
      if (!drag || event.pointerId !== drag.id) {
        return;
      }
      var at = imagePoint(event);
      drag.moved = true;
      place(drag.dx + at.x - drag.x, drag.dy + at.y - drag.y);
    });

    function endDrag(event) {
      if (!drag || event.pointerId !== drag.id) {
        return;
      }
      var moved = drag.moved;
      drag = null;
      if (moved) {
        readout();
      }
    }

    stage.addEventListener("pointerup", endDrag);
    stage.addEventListener("pointercancel", endDrag);
    stage.addEventListener("lostpointercapture", endDrag);

    stage.addEventListener("keydown", function (event) {
      var arrow = ARROWS[event.key];
      if (!arrow || drag) {
        return;
      }
      event.preventDefault();
      var drawing = stage.querySelector("#framing-drawing");
      var scale = Number(drawing.dataset.arcsecPerPx);
      if (!(scale > 0)) {
        return;
      }
      var step = (event.shiftKey ? SHIFT_NUDGE_ARCSEC : NUDGE_ARCSEC) / scale;
      var now = offset();
      place(now.dx + arrow[0] * step, now.dy + arrow[1] * step);
      readout();
    });

    // The readout folds the `dx` and `dy` it was sent and answers them at
    // zero; what was dragged since it was sent is put back.
    stage.addEventListener("htmx:configRequest", function (event) {
      if (event.target === stage) {
        sent = offset();
        held = null;
      }
    });

    stage.addEventListener("htmx:beforeSwap", function (event) {
      if (sent && event.detail.shouldSwap) {
        held = offset();
      }
    });

    stage.addEventListener("htmx:afterSwap", function () {
      if (!sent || !held) {
        return;
      }
      var restX = held.dx - sent.dx;
      var restY = held.dy - sent.dy;
      if (drag) {
        drag.dx -= sent.dx;
        drag.dy -= sent.dy;
      }
      sent = null;
      held = null;
      place(restX, restY);
    });

    stage.focus({ preventScroll: true });
  }
})();
