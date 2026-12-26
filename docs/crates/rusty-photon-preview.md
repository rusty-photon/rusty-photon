# `rusty-photon-preview` Crate Design

## Overview

A camera frame as a picture: `render_png` turns a frame's `i32` pixels
into an 8-bit grayscale PNG for a UI to show, subsampled to a requested
width and linearly stretched between percentiles, and
`render_png_with_levels` does so between levels another frame's
percentiles gave (`levels`). `render_rgb_png` turns
a frame of three planes into an 8-bit RGB one. Both are presentation
only; nothing measures the pixels they produce.

[`polar-align`](../services/polar-align.md) serves its captured frames
with it at `GET /preview.png`, under the star and target overlay its UI
draws. [`ui-htmx`](../services/ui-htmx.md#the-survey-image) shows a
`sky-survey-camera` frame behind the sky it draws a target's frame on,
with either, as the survey is black and white or in colour.

## Behaviour

`render_png(pixels, native_w, native_h, width)`:

- `pixels` is the frame in row-major order: row 0 first, each row's
  pixels left to right, and row 0 is the PNG's top row. rp writes its
  FITS files top-down, the camera's row 0 first (rp.md § FITS header,
  `ROWORDER`), so `polar-align` hands their rows as they are and its
  overlay's y counts down from the same row. A camera's `ImageArray`,
  a `sky-survey-camera` frame's included, starts at the top row too, so
  its rows are handed as they are.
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

`levels(pixels, native_w, native_h, width)` and
`render_png_with_levels(pixels, native_w, native_h, width, levels)`
split `render_png` in two:

- `levels` gives the `Levels` (`low`, `high`) `render_png` stretches a
  frame between at that width: the two percentiles of the subsampled
  pixels.
- `render_png_with_levels` renders as `render_png` does, but between the
  levels it is handed rather than the frame's own, so a second frame is
  drawn at the first one's stretch: `ui-htmx` draws its [wider survey
  image](../services/ui-htmx.md#the-wider-survey-image) at the survey
  image's levels, the same survey value the same grey in both. Levels
  whose `high` is not above `low` render mid-gray, as a constant frame
  does.
- `render_png` is `levels` followed by `render_png_with_levels`, so the
  two give the same PNG.

`render_rgb_png(pixels, native_w, native_h, width)`:

- `pixels` holds the red plane, then the green, then the blue, each as
  `render_png` takes its one, and the geometry, the width and the
  subsample are the same.
- The values are a picture's, 0 to 255; one outside that range is taken
  as the nearest end. Each channel is lifted by the same fixed curve, a
  gamma of 0.55, which brings the sky and the faint nebulosity of a
  colour sky survey, a few counts above black, up to where a screen
  shows them.
- No percentiles are taken. A colour survey is already balanced for
  display, and a range fitted to an empty field magnifies the steps
  between its photographic plates into patches of false colour. The fixed
  curve also draws two pointings alike.

## Dependencies

`png` (the encoder) and `thiserror`. No image library beyond the
encoder: the stride subsample and the stretch are a few lines each.
