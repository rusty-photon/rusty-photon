# `rusty-photon-preview` Crate Design

## Overview

A camera frame as a picture: `render_png` turns a frame's `i32` pixels
into an 8-bit grayscale PNG for a UI to show, subsampled to a requested
width and linearly stretched between percentiles. It is presentation
only; nothing measures the pixels it produces.

[`polar-align`](../services/polar-align.md) serves its captured frames
with it at `GET /preview.png`, under the star and target overlay its UI
draws. [`ui-htmx`](../services/ui-htmx.md#the-survey-image) is designed
to show a `sky-survey-camera` frame with it behind the sky it draws a
target's frame on (stage F2c of the [target-framing
plan](../plans/target-framing.md)).

## Behaviour

`render_png(pixels, native_w, native_h, width)`:

- `pixels` is the frame in row-major order: row 0 first, each row's
  pixels left to right, and row 0 is the PNG's top row. rp writes its
  FITS files top-down, the camera's row 0 first (rp.md § FITS header,
  `ROWORDER`), so `polar-align` hands their rows as they are and its
  overlay's y counts down from the same row. A frame whose row 0 is its
  south edge, such as a `sky-survey-camera` `ImageArray`, is handed in
  reverse to put north at the top.
- The width is clamped to the frame's native width and to a 64-pixel
  floor, below which a preview has no use. The frame is subsampled by
  the integer stride that brings it to that width, so the overlay a
  caller draws in native pixel coordinates stays exact under the
  bitmap's scale.
- The stretch is linear between the 0.5th and 99.9th percentiles of
  the subsampled pixels: the low cut swallows outlier-dark pixels, the
  high cut keeps star cores from crushing the background to black. The
  arithmetic widens to `i64` before subtracting, so a frame spanning
  the whole `i32` range does not overflow. A constant frame renders
  mid-gray.
- A geometry that does not match the pixel count, or a PNG the encoder
  refuses, is a `RenderError` naming the reason.

## Dependencies

`png` (the encoder) and `thiserror`. No image library beyond the
encoder: the stride subsample and the stretch are a few lines each.
