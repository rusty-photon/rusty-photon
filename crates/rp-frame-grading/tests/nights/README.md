# rig2's nights

The light frames of four of rig2's nights and of the opening of a fifth,
as `tests/nights.rs` grades them
([rp-frame-grading.md § Testing](../../../../docs/crates/rp-frame-grading.md#testing)).
Each file is one night: a JSON array of the crate's `Frame`, one frame to
a line, in the order taken.

| File | Frames | The night |
|---|---:|---|
| `2026-12-26.json` | 123 | Clear. Seven of its runs have two or three frames |
| `2026-12-27.json` | 213 | Clear. The best night of the California Nebula in L, at a median of 25,988 stars a frame |
| `2026-12-28.json` | 224 | Clear but for cloud in its last forty minutes. At 03:40 UTC the field slips across a frame with no plate solution |
| `2026-12-30.json` | 333 | Thin cloud in passes through much of the night |
| `2026-12-31-opening.json` | 85 | The California Nebula in L from 01:15 to 03:00 UTC: thick cloud for the first half hour, and no guide flux |

What the counts of each night are, and why, is in
[the plan](../../../../docs/plans/frame-grader.md).

## Where the figures come from

Every figure but three is the frame's own, from the document `rp` wrote
beside it on the night, rounded: the airmass to four decimals, the HFR
to three, the background to two, the plate solution's centre to a
millionth of a degree.

- **`document_id`** is the last eight characters of the document's id.
- **`bias_adu`** is the bias of rig2's camera at the frame's readout
  mode and gain, as the `exposure-model` provider's camera table holds
  it: 491.09 ADU for `2CMS-0` at gain 26, 487.15 for `High Gain Mode
  16BIT` at gain 56, 491.12 for `Extend Fullwell 2CMS` at gain 0 and
  491.11 for `PhotoGraphic DSO 16BIT` at gain 30. The table has no entry
  for another setting, and those frames have none.
- **`guide_flux`** is from the guider's log of the night, since these
  documents hold no guide flux. `relative_flux` is the mean `StarMass`,
  the usable guide stars' flux
  ([guider.md § Guide log](../../../../docs/services/guider.md#guide-log)), over
  the rows of the exposure that are not `DROP` rows. It is a flux in
  ADU and not a ratio to a reference; within one selection of guide
  stars the two differ by a constant, which a transparency divides out.
  `selections` counts the log's sections to that row, each begun by
  `Guiding Begins` or by `SET LOCK POSITION`, and `epoch` names the log.
  An exposure whose rows fall in two sections, or that has no row with a
  flux, has no `guide_flux`. The night of 2026-12-31 has none at all.

A file is not made again when the crate changes. A change to what a
figure means changes the counts `tests/nights.rs` expects, and the plan's
with them.
