//! Which clipped regions of a frame have the shape of a star.
//!
//! `rp` tells the stars that clip many times over from a target that clips
//! with it: see `docs/services/rp.md` (The target's highlight).
//!
//! Such a star is a flat disc several times as wide as a star, so nothing
//! inside it tells it from a clipped nebula. What does is the light around
//! it, at distances measured in the disc's own radius, or in that of a
//! [`SLIGHT`] one if it is smaller: a star's is the same on all sides, has
//! fallen to a few hundredths of the clip one radius out, and goes on
//! falling as a power of the distance. A nebula's is still bright there, or
//! is so on one side, or is gone altogether.

use std::collections::VecDeque;

use ndarray::{Array2, ArrayView2};

use super::aperture::{coordinate, indices_between};
use super::pixel::Pixel;
use super::region::{Disc, Ellipse};

/// The part of the clip level from which a pixel belongs to a clipped
/// region. Pixels that fill before the converter does each stop at a level
/// of their own: 0.95 to 1 of the clip on a QHY600M's extended full well.
const PLATEAU: f64 = 0.9;

/// The widest clipped disc a star has, in its half-flux radii: one some
/// ten thousand times over the clip level.
const WIDEST: f64 = 10.0;

/// The narrowest judged here, in the same. The light of a narrower one has
/// fallen away as an unclipped star's has.
const NARROWEST: f64 = 1.0;

/// The radius, in the same, under which a region is slight.
///
/// The radius of a slight region does not say how far its star's light
/// reaches: one such radius past the edge an unclipped star is still
/// bright. So the light around it is read as around a region of this radius.
///
/// Nor does a slight region hold back the mask of a star beside it. If it is
/// the tip of something wide, the rest of that is measured around the mask;
/// if it is not, it is most often a star, whose light the other's mixes with.
const SLIGHT: f64 = 2.0;

/// How far a star's edge may lie from its region's centre, in the region's
/// equivalent radius: three stars in a row are at 1.7.
const LONGEST: f64 = 2.0;

/// The directions the light around a region is read in.
const DIRECTIONS: u32 = 32;

/// How many of them must be free of any other clipped region.
const OPEN: usize = 16;

/// How far past a region's edge its light is read, in its equivalent radii
/// or in [`SLIGHT`] ones, whichever is further.
const NEAR: f64 = 1.0;
const FAR: f64 = 2.0;
const BACKGROUND: f64 = 5.0;

/// The light of a star at [`NEAR`], as a part of the clip's height above
/// the background: no more on its brighter sides, no less on its dimmer.
/// Real stars have 0.01 to 0.07, the clipped core of M 42 over 0.3.
const BRIGHTEST_WING: f64 = 0.17;
const DIMMEST_WING: f64 = 0.006;

/// The least of its light at [`NEAR`] that a star still has at [`FAR`]: a
/// power law keeps a tenth, a Gaussian patch as dim at [`NEAR`] less than
/// this.
const LASTING: f64 = 0.06;

/// The step (px) of a walk to a region's edge.
const STEP: f64 = 0.5;

/// A clipped region with the shape of a star, or of a few that touch.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StarLike {
    /// The region's centre along the columns.
    pub x: f64,
    /// The region's centre along the rows.
    pub y: f64,
    /// The radius of a disc as large as the region (px).
    pub radius: f64,
    /// How far from the centre its light is left out (px): two radii past
    /// the edge, those of a slight region if it is one, but short of what is
    /// clipped and no star's.
    pub reach: f64,
    /// Its pixels at or above the clip level.
    pub pixels_at_clip: u64,
}

impl StarLike {
    /// The part of the frame its light is left out of.
    #[must_use]
    pub const fn disc(&self) -> Disc {
        Disc {
            x: self.x,
            y: self.y,
            radius: self.reach,
        }
    }
}

/// A clipped region of a frame, whatever it is of.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Clipped {
    /// The region's centre along the columns.
    pub x: f64,
    /// The region's centre along the rows.
    pub y: f64,
    /// The radius of a disc as large as the region (px).
    pub radius: f64,
    /// Its pixels at or above the clip level.
    pub pixels_at_clip: u64,
}

/// The clipped regions left out as stars, each kind largest first.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LeftOutAsStars {
    /// Those with the shape of a star.
    pub stars: Vec<StarLike>,
    /// The [`SLIGHT`] ones without it, no narrower than a star, that the
    /// reach of one of `stars` covers, whole or in part: what is left in the
    /// open need not show that they are clipped.
    pub covered: Vec<Clipped>,
}

/// The clipped regions of `view` that reach into `region` and are left out
/// as stars.
///
/// `clip_level` is in ADU, `star_radius` the
/// half-flux radius of a star on the frame (px). A region that reaches into
/// `kept` is none.
#[must_use]
pub fn star_like_regions<T: Pixel>(
    view: &ArrayView2<T>,
    region: &Ellipse,
    kept: Option<Ellipse>,
    clip_level: f64,
    star_radius: f64,
) -> LeftOutAsStars {
    let (rows, cols) = view.dim();
    let mut survey = Survey {
        view,
        kept,
        clip_level,
        star_radius,
        marks: Array2::from_elem((rows, cols), Mark::New),
        slight: Vec::new(),
    };
    let mut stars = Vec::new();
    for r in region.rows(rows) {
        for c in region.columns(r, cols) {
            if survey.is_new((r, c)) {
                stars.extend(survey.judge((r, c)));
            }
        }
    }
    for star in &mut stars {
        star.reach = survey.free_reach(star);
    }
    stars.sort_by(|a, b| b.radius.total_cmp(&a.radius));
    let mut covered: Vec<Clipped> = survey
        .slight
        .iter()
        .filter(|places| {
            stars.iter().any(|star| {
                let mask = Ellipse::from(star.disc());
                places.iter().any(|(x, y)| mask.contains(*x, *y))
            })
        })
        .filter_map(|places| survey.region(places))
        .collect();
    covered.sort_by(|a, b| b.radius.total_cmp(&a.radius));
    LeftOutAsStars { stars, covered }
}

/// What is known of a pixel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    /// Not looked at, or not clipped.
    New,
    /// Clipped, and a star's or too slight to hold a star's mask back.
    Passed,
    /// Clipped, and no star's.
    Solid,
}

struct Survey<'a, T: Pixel> {
    view: &'a ArrayView2<'a, T>,
    kept: Option<Ellipse>,
    clip_level: f64,
    star_radius: f64,
    marks: Array2<Mark>,
    /// The places of the slight regions no narrower than a star that are
    /// none, by column and row.
    slight: Vec<Vec<(f64, f64)>>,
}

impl<T: Pixel> Survey<'_, T> {
    fn value(&self, at: (usize, usize)) -> Option<f64> {
        self.view.get(at).map(|value| value.to_f64())
    }

    /// Whether the pixel belongs to a clipped region not found yet.
    fn is_new(&self, at: (usize, usize)) -> bool {
        self.value(at)
            .is_some_and(|value| value >= PLATEAU * self.clip_level)
            && self.marks.get(at) == Some(&Mark::New)
    }

    fn mark(&mut self, at: (usize, usize), mark: Mark) {
        if let Some(slot) = self.marks.get_mut(at) {
            *slot = mark;
        }
    }

    /// The region that holds the clipped pixel `first`, if a star's.
    fn judge(&mut self, first: (usize, usize)) -> Option<StarLike> {
        let widest = area(LONGEST * WIDEST * self.star_radius);
        let Some(pixels) = self.collect(first, widest) else {
            // Wider than any star: every pixel of it is marked so already.
            return None;
        };
        let places: Vec<(f64, f64)> = pixels
            .iter()
            .filter_map(|(r, c)| coordinate(*c).zip(coordinate(*r)))
            .collect();
        let count = coordinate(pixels.len())?;
        let is_judged = count >= area(NARROWEST * self.star_radius);
        let found = is_judged.then(|| self.star_like(&places)).flatten();
        let is_slight = count < area(SLIGHT * self.star_radius);
        if found.is_some() || is_slight {
            for at in pixels {
                self.mark(at, Mark::Passed);
            }
        }
        if found.is_none() && is_judged && is_slight {
            self.slight.push(places);
        }
        found
    }

    /// The clipped region of the pixels at `places`.
    fn region(&self, places: &[(f64, f64)]) -> Option<Clipped> {
        let count = coordinate(places.len()).filter(|count| *count > 0.0)?;
        let (rows, cols) = self.view.dim();
        let is_at_clip = |(x, y): &&(f64, f64)| {
            nearest(*y, rows)
                .zip(nearest(*x, cols))
                .and_then(|at| self.value(at))
                .is_some_and(|value| value >= self.clip_level)
        };
        Some(Clipped {
            x: places.iter().map(|(x, _)| x).sum::<f64>() / count,
            y: places.iter().map(|(_, y)| y).sum::<f64>() / count,
            radius: (count / std::f64::consts::PI).sqrt(),
            pixels_at_clip: count_of(places.iter().filter(is_at_clip).count()),
        })
    }

    /// The clipped pixels that touch one another from `first` on, each
    /// marked as no star's; `None` when they are more than `most`.
    fn collect(&mut self, first: (usize, usize), most: f64) -> Option<Vec<(usize, usize)>> {
        let mut pixels = Some(Vec::new());
        let mut edge = VecDeque::from([first]);
        self.mark(first, Mark::Solid);
        while let Some((r, c)) = edge.pop_front() {
            if let Some(kept) = pixels.as_mut() {
                kept.push((r, c));
                if coordinate(kept.len()).is_none_or(|count| count > most) {
                    pixels = None;
                }
            }
            for row in r.saturating_sub(1)..=r.saturating_add(1) {
                for column in c.saturating_sub(1)..=c.saturating_add(1) {
                    if self.is_new((row, column)) {
                        self.mark((row, column), Mark::Solid);
                        edge.push_back((row, column));
                    }
                }
            }
        }
        pixels
    }

    /// The star the clipped pixels at `places` are, if they are one.
    fn star_like(&self, places: &[(f64, f64)]) -> Option<StarLike> {
        if places
            .iter()
            .any(|(x, y)| self.kept.is_some_and(|kept| kept.contains(*x, *y)))
        {
            return None;
        }
        let Clipped {
            x,
            y,
            radius,
            pixels_at_clip,
        } = self.region(places)?;
        let furthest = places
            .iter()
            .map(|(px, py)| (px - x).hypot(py - y))
            .fold(0.0, f64::max);
        if radius > WIDEST * self.star_radius || furthest > LONGEST * radius {
            return None;
        }
        // What the distances past the edge are measured in.
        let unit = radius.max(SLIGHT * self.star_radius);
        let mut edges = edges((x, y), places, furthest);
        // A direction that meets another clipped region says nothing.
        edges.retain(|edge| !self.is_met((x, y), edge, FAR * unit));
        if edges.len() < OPEN {
            return None;
        }
        // The light `past` units off the edge, dimmest side first.
        let light = |past: f64| {
            let mut light: Vec<f64> = edges
                .iter()
                .filter_map(|edge| self.along((x, y), edge, past * unit))
                .collect();
            light.sort_by(f64::total_cmp);
            light
        };
        let background = part(&light(BACKGROUND), 2)?;
        let height = self.clip_level - background;
        let near = light(NEAR);
        let falls_away = part(&near, 3)? - background <= BRIGHTEST_WING * height
            && part(&near, 1)? - background >= DIMMEST_WING * height
            && part(&light(FAR), 2)? - background >= LASTING * (part(&near, 2)? - background);
        falls_away.then(|| StarLike {
            x,
            y,
            radius,
            reach: FAR.mul_add(unit, furthest),
            pixels_at_clip,
        })
    }

    /// The pixel `past` px beyond the `edge` of the region about `(x, y)`.
    fn along(&self, (x, y): (f64, f64), edge: &Edge, past: f64) -> Option<f64> {
        let away = edge.at + past;
        let (rows, cols) = self.view.dim();
        let row = nearest(away.mul_add(edge.sin, y), rows)?;
        let column = nearest(away.mul_add(edge.cos, x), cols)?;
        self.value((row, column))
    }

    /// Whether another clipped region lies within `past` px of the `edge`.
    fn is_met(&self, centre: (f64, f64), edge: &Edge, past: f64) -> bool {
        std::iter::successors(Some(1.0), |at| Some(at + 1.0))
            .take_while(|at| *at <= past)
            .filter_map(|at| self.along(centre, edge, at))
            .any(|value| value >= PLATEAU * self.clip_level)
    }

    /// How far `star`'s light can be left out without a clipped pixel of
    /// what is no star, or anything of what is kept.
    fn free_reach(&self, star: &StarLike) -> f64 {
        let (rows, cols) = self.view.dim();
        let around = Ellipse::from(star.disc());
        let kept = self.kept.map_or(f64::INFINITY, |kept| {
            (kept.x - star.x).hypot(kept.y - star.y) - kept.radius_x.max(kept.radius_y)
        });
        around
            .rows(rows)
            .flat_map(|r| around.columns(r, cols).map(move |c| (r, c)))
            .filter(|at| self.marks.get(*at) == Some(&Mark::Solid))
            .filter_map(|(r, c)| coordinate(c).zip(coordinate(r)))
            .map(|(x, y)| (x - star.x).hypot(y - star.y) - 1.0)
            .fold(star.reach.min(kept), f64::min)
            .max(0.0)
    }
}

/// Where a region ends in one direction from its centre.
struct Edge {
    sin: f64,
    cos: f64,
    at: f64,
}

/// How far from `(x, y)` a region of these `places` reaches in each
/// direction, none of them past `furthest`.
fn edges((x, y): (f64, f64), places: &[(f64, f64)], furthest: f64) -> Vec<Edge> {
    let holds = |px: f64, py: f64| {
        places
            .iter()
            .any(|(x, y)| (px - x).abs() <= 0.5 && (py - y).abs() <= 0.5)
    };
    (0..DIRECTIONS)
        .map(|direction| {
            let angle = std::f64::consts::TAU * f64::from(direction) / f64::from(DIRECTIONS);
            let (sin, cos) = angle.sin_cos();
            let mut edge = furthest;
            while edge > 0.0 && !holds(edge.mul_add(cos, x), edge.mul_add(sin, y)) {
                edge -= STEP;
            }
            // To the far side of the pixel it ends in.
            Edge {
                sin,
                cos,
                at: edge.max(0.0) + STEP,
            }
        })
        .collect()
}

/// The index, of `len`, nearest to `at`; `None` off the frame.
fn nearest(at: f64, len: usize) -> Option<usize> {
    indices_between(at - 0.5, at + 0.5, len).next()
}

/// The value `quarters` quarters of the way up `sorted`.
fn part(sorted: &[f64], quarters: usize) -> Option<f64> {
    sorted
        .get(sorted.len().saturating_mul(quarters) / 4)
        .copied()
}

fn area(radius: f64) -> f64 {
    std::f64::consts::PI * radius * radius
}

fn count_of(pixels: usize) -> u64 {
    u64::try_from(pixels).unwrap_or(u64::MAX)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    const CLIP: f64 = 60_000.0;
    const STAR: f64 = 2.0;
    const WHOLE: Ellipse = Ellipse {
        x: 100.0,
        y: 100.0,
        radius_x: 95.0,
        radius_y: 95.0,
    };

    /// A frame of `light` ADU at each distance from `(100, 100)` over 1000,
    /// clipped.
    fn frame_of(light: impl Fn(f64, f64) -> f64) -> Array2<u16> {
        Array2::from_shape_fn((200, 200), |(r, c)| {
            let light = light(c as f64 - 100.0, r as f64 - 100.0);
            (1000.0 + light).round().min(CLIP) as u16
        })
    }

    /// A star of 2 px half-flux radius, `over` times the clip level.
    fn star(over: f64) -> impl Fn(f64, f64) -> f64 {
        move |x, y| over * CLIP * (0.587 * x.mul_add(x, y * y) / 4.0 + 1.0).powf(-2.5)
    }

    fn found(frame: &Array2<u16>, kept: Option<Ellipse>) -> Vec<StarLike> {
        left_out(frame, kept).stars
    }

    fn left_out(frame: &Array2<u16>, kept: Option<Ellipse>) -> LeftOutAsStars {
        star_like_regions(&frame.view(), &WHOLE, kept, CLIP, STAR)
    }

    #[test]
    fn a_star_s_disc_is_found_with_its_place_and_size() {
        let frame = frame_of(star(100.0));
        let [found] = found(&frame, None)[..] else {
            panic!("not one star");
        };
        assert!((found.x - 100.0).abs() < 0.01, "{found:?}");
        assert!((found.y - 100.0).abs() < 0.01, "{found:?}");
        assert!((found.radius - 6.4).abs() < 0.3, "{found:?}");
        // Two radii past the edge.
        assert!((found.reach - 3.0 * found.radius).abs() < 1.0, "{found:?}");
        let clipped = frame.iter().filter(|value| **value == 60_000).count() as u64;
        assert_eq!(found.pixels_at_clip, clipped);
    }

    #[test]
    fn a_plateau_of_uneven_pixels_is_one_region() {
        let mut frame = frame_of(star(100.0));
        for ((r, c), value) in frame.indexed_iter_mut() {
            if *value == 60_000 && (r * 7 + c * 3) % 5 > 0 {
                *value = 55_000 + ((r * 31 + c * 17) % 5000) as u16;
            }
        }
        let found = found(&frame, None);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!((found[0].radius - 6.4).abs() < 0.3, "{found:?}");
    }

    #[test]
    fn stars_are_listed_largest_first() {
        let (small, large) = (star(20.0), star(300.0));
        let frame = frame_of(|x, y| small(x + 40.0, y) + large(x - 30.0, y));
        let places: Vec<f64> = found(&frame, None).iter().map(|star| star.x).collect();
        assert_eq!(places.len(), 2);
        assert!((places[0] - 130.0).abs() < 0.5, "{places:?}");
        assert!((places[1] - 60.0).abs() < 0.5, "{places:?}");
    }

    #[test]
    fn light_that_stays_or_ends_beside_a_clipped_disc_is_no_star_s() {
        let disc = |x: f64, y: f64| x.hypot(y) <= 8.0;
        let ended = frame_of(|x, y| if disc(x, y) { CLIP } else { 0.0 });
        assert_eq!(found(&ended, None), []);
        // As bright all round as 3 parts in 10 of the clip, falling away.
        let stays = frame_of(|x, y| {
            if disc(x, y) {
                CLIP
            } else {
                1.2 * CLIP * (-x.hypot(y) / 11.0).exp()
            }
        });
        assert_eq!(found(&stays, None), []);
    }

    #[test]
    fn light_that_stays_on_one_side_is_no_star_s() {
        let star = star(100.0);
        let frame = frame_of(|x, y| {
            let beside = if x > 5.0 { 0.5 * CLIP } else { 0.0 };
            star(x, y).max(beside)
        });
        assert_eq!(found(&frame, None), []);
    }

    #[test]
    fn a_long_region_is_no_star_s() {
        // The wings of a star along a bar twelve times as long as wide.
        let star = star(20.0);
        let frame = frame_of(|x, y| star((x.abs() - 40.0).max(0.0), y));
        assert_eq!(found(&frame, None), []);
    }

    #[test]
    fn a_region_wider_than_any_star_is_none() {
        for radius in [22.0, 60.0] {
            // A star's own light around it, but for its size.
            let frame = frame_of(|x, y| {
                let past = (x.hypot(y) / radius).max(1.0);
                CLIP * past.powf(-4.0)
            });
            assert_eq!(found(&frame, None), [], "{radius}");
        }
    }

    #[test]
    fn a_region_narrower_than_a_star_is_not_judged() {
        let mut frame = frame_of(|_, _| 0.0);
        frame[[100, 100]] = 60_000;
        assert_eq!(found(&frame, None), []);
    }

    #[test]
    fn a_region_that_reaches_into_what_is_kept_is_no_star_s() {
        let frame = frame_of(star(100.0));
        let kept = |x| {
            Some(Ellipse {
                x,
                y: 100.0,
                radius_x: 4.0,
                radius_y: 4.0,
            })
        };
        assert_eq!(found(&frame, kept(109.0)), []);
        // Beside it, the star's light is left out up to there.
        let beside = found(&frame, kept(118.0));
        assert!((beside[0].reach - 14.0).abs() < 0.1, "{beside:?}");
    }

    #[test]
    fn a_star_s_reach_stops_at_what_is_clipped_and_no_star_s() {
        let star = star(100.0);
        // An edge of clipped light 14 px to one side of the star.
        let frame = frame_of(|x, y| if x >= 14.0 { CLIP } else { star(x, y) });
        let found = found(&frame, None);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!((found[0].reach - 13.0).abs() < 0.1, "{found:?}");
    }

    /// Its disc is hardly wider than a star, so that one radius past the
    /// edge is still on the star's slope.
    #[test]
    fn a_star_clipped_a_few_times_over_is_found_wherever_it_lies() {
        for over in [4.0, 5.0, 7.0] {
            let star = star(over);
            for (dx, dy) in [(0.0, 0.0), (0.5, 0.0), (0.5, 0.5), (0.3, -0.2)] {
                let frame = frame_of(|x, y| star(x - dx, y - dy));
                let found = found(&frame, None);
                assert_eq!(found.len(), 1, "{over} {dx} {dy}: {found:?}");
                // Past the edge two radii of a slight region, not of its own.
                let edge = found[0].reach - 2.0 * SLIGHT * STAR;
                assert!((2.0..4.5).contains(&edge), "{over} {dx} {dy}: {found:?}");
            }
        }
    }

    #[test]
    fn a_bright_star_s_reach_does_not_stop_at_a_slight_companion() {
        let bright = star(100.0);
        let alone = found(&frame_of(&bright), None)[0].reach;
        for over in [1.5, 2.0, 3.0, 4.0, 6.0] {
            let companion = star(over);
            for apart in [12.0, 13.0, 14.0, 15.0, 16.0, 18.0] {
                let frame = frame_of(|x, y| {
                    bright(x, y) + companion(0.8_f64.mul_add(-apart, x), 0.6_f64.mul_add(apart, y))
                });
                let found = found(&frame, None);
                assert!(
                    found[0].reach > 0.98 * alone,
                    "{over} {apart}: {found:?}, alone {alone}"
                );
            }
        }
    }

    #[test]
    fn a_star_s_reach_does_not_stop_at_a_slight_region_that_is_no_star_s() {
        let star = star(100.0);
        // Light that ends at the edge of a square, 5 px or 9 px wide.
        let reach = |half: f64| {
            let frame = frame_of(|x, y| {
                if (x - 14.0).abs() <= half && y.abs() <= half {
                    CLIP
                } else {
                    star(x, y)
                }
            });
            let found = found(&frame, None);
            assert_eq!(found.len(), 1, "{half}: {found:?}");
            (found[0].reach, 3.0 * found[0].radius)
        };
        let (slight, whole) = reach(2.0);
        assert!((slight - whole).abs() < 1.0, "{slight} of {whole}");
        let (wide, _) = reach(4.0);
        assert!((wide - 9.0).abs() < 0.1, "{wide}");
    }

    #[test]
    fn a_slight_region_a_star_covers_is_told() {
        let star = star(100.0);
        // Light that ends at the edge of a square, `1 + 2 half` px wide.
        let covered = |at: f64, half: f64| {
            let frame = frame_of(|x, y| {
                if (x - at).abs() <= half && y.abs() <= half {
                    CLIP
                } else {
                    star(x, y)
                }
            });
            let left_out = left_out(&frame, None);
            assert_eq!(left_out.stars.len(), 1, "{at} {half}: {left_out:?}");
            left_out.covered
        };
        // Covered whole, and in part.
        for at in [14.0, 18.0, 20.0] {
            let [slight] = covered(at, 2.0)[..] else {
                panic!("not one region at {at}");
            };
            assert_eq!((slight.x, slight.y), (100.0 + at, 100.0));
            assert_eq!(slight.pixels_at_clip, 25);
            assert!((slight.radius - 2.82).abs() < 0.01, "{slight:?}");
        }
        // One narrower than a star, one the star's reach ends at, and one
        // past it.
        for (at, half) in [(14.0, 1.0), (14.0, 4.0), (30.0, 2.0)] {
            assert_eq!(covered(at, half), [], "{at} {half}");
        }
    }

    #[test]
    fn a_region_closed_in_by_others_is_no_star_s() {
        let star = star(100.0);
        let frame = frame_of(|x, y| if x.hypot(y) >= 14.0 { CLIP } else { star(x, y) });
        assert_eq!(found(&frame, None), []);
    }

    #[test]
    fn a_star_at_the_frame_s_edge_is_told_by_the_light_on_it() {
        let star = star(100.0);
        let frame = frame_of(|x, y| star(x + 91.0, y));
        let found = found(&frame, None);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!((found[0].x - 9.0).abs() < 0.1, "{found:?}");
    }
}
