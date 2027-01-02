//! BDD step definitions for the sky fit and its predictions: the made sky,
//! the frames taken under it, and what the fit found of it.

use cucumber::gherkin::Step;
use cucumber::{given, then, when};
use rp_ephemeris::IcrsCoord;
use serde_json::{json, Value};

use crate::sky::{Field, Mode, Sky};
use crate::steps::characterize_steps::{ensure_mcp_client, result_at};
use crate::world::ExposureModelWorld;

/// The number of a run's first frame: past those of the month's frames and
/// the odd ones, before the later.
const RUN_START: u32 = 19_000;

/// The table's rows, once its header is `header`.
fn rows<'a>(step: &'a Step, header: &[&str]) -> &'a [Vec<String>] {
    let table = step.table.as_ref().expect("step requires a table");
    let (first, rows) = table.rows.split_first().expect("a table has a header");
    assert_eq!(first.as_slice(), header, "table header");
    rows
}

fn number(cell: &str) -> f64 {
    cell.parse().unwrap_or_else(|e| panic!("{cell:?}: {e}"))
}

fn assert_within(what: &str, found: &Value, percent: f64, expected: f64) {
    let found = found
        .as_f64()
        .unwrap_or_else(|| panic!("{what} is not a number: {found}"));
    assert!(
        (found - expected).abs() <= expected * percent / 100.0,
        "{what} is {found}, not within {percent} % of {expected}"
    );
}

const fn sky(world: &ExposureModelWorld) -> &Sky {
    world.sky.as_ref().expect("no sky was made")
}

/// The simulated camera's first mode, as the frames record it.
fn mode(world: &ExposureModelWorld) -> Mode {
    let mode = world.sim().first_mode();
    Mode {
        name: mode.name,
        gain: mode.gain,
        bias_adu: mode.bias_adu,
        e_per_adu: mode.e_per_adu,
    }
}

/// The wheel is in rp's config and no server answers for it: its names are
/// what a train's filters are.
#[given(expr = "the simulated train holds a filter wheel with {string} and {string}, switched off")]
fn train_holds_a_wheel(world: &mut ExposureModelWorld, first: String, second: String) {
    world.filters = vec![first, second];
}

#[given(
    expr = "a sky with an airmass term of {float} and an extinction of {float}, where moonlight adds per nanoLambert:"
)]
fn a_sky(world: &mut ExposureModelWorld, airmass_term: f64, extinction: f64, step: &Step) {
    world.sky = Some(Sky {
        airmass_term,
        extinction,
        scales: rows(step, &["filter", "e_per_s"])
            .iter()
            .map(|row| (row[0].clone(), number(&row[1])))
            .collect(),
        fields: Vec::new(),
        peaks: Vec::new(),
    });
}

#[given("the brightest regions of these targets collect:")]
fn brightest_regions(world: &mut ExposureModelWorld, step: &Step) {
    let sky = world.sky.as_mut().expect("no sky was made");
    sky.peaks = rows(step, &["target", "filter", "e_per_s"])
        .iter()
        .map(|row| (row[0].clone(), row[1].clone(), number(&row[2])))
        .collect();
}

#[given("rp's data directory holds a month of light frames under that sky of these targets:")]
fn a_month_of_frames(world: &mut ExposureModelWorld, step: &Step) {
    let header = [
        "target",
        "ra_hours",
        "dec_degrees",
        "filter",
        "dark_e_per_s",
        "frames",
    ];
    let mode = mode(world);
    let sky = world.sky.as_mut().expect("no sky was made");
    sky.fields = rows(step, &header)
        .iter()
        .map(|row| Field {
            target: row[0].clone(),
            coord: IcrsCoord {
                ra_hours: number(&row[1]),
                dec_degrees: number(&row[2]),
            },
            filter: row[3].clone(),
            dark: number(&row[4]),
            moonlit_only: match row[5].as_str() {
                "all night" => false,
                "with a Moon up" => true,
                other => panic!("frames {other:?}"),
            },
            peak: sky
                .peaks
                .iter()
                .find(|(target, filter, _)| *target == row[0] && *filter == row[3])
                .map(|(_, _, peak)| *peak),
        })
        .collect();
    sky.take_a_month_of_frames(world.data_dir.path(), &mode);
}

#[given("rp's data directory also holds light frames that the fit cannot use:")]
#[given("rp's data directory also holds light frames that show no target:")]
fn odd_frames(world: &mut ExposureModelWorld, step: &Step) {
    let mode = mode(world);
    let table = rows(step, &["target", "filter", "what is wrong", "frames"]);
    // Numbers past the month's frames, a hundred to a row.
    for (row, first) in table.iter().zip((9_000_u32..).step_by(100)) {
        let change = |document: &mut Value| match row[2].as_str() {
            "a sky temperature of -5" => {
                document["observing_conditions"][0]["sky_temperature_c"] = json!(-5.0);
            }
            "a gain of 0" => document["gain"] = json!(0),
            "no background" => document["sections"] = json!({}),
            "trailed stars" => {
                let hfr = &mut document["sections"]["image_analysis"]["hfr"];
                *hfr = json!(10.0 * hfr.as_f64().expect("a frame has stars"));
            }
            "no plate solution" => {
                document["sections"]["frame_solve"] =
                    json!({ "error": "plate_solve: solve_failed: no stars matched" });
            }
            other => panic!("nothing makes a frame wrong by {other:?}"),
        };
        let count: u32 = row[3].parse().expect("a number of frames");
        sky(world).take_odd_frames(
            world.data_dir.path(),
            &mode,
            (&row[0], &row[1]),
            first..first + count,
            change,
        );
    }
}

#[when(
    expr = "a run of {int} light frames of {string} in {string} is taken, where thin cloud makes frames {int} to {int} read {int} percent brighter"
)]
fn a_run_through_thin_cloud(
    world: &mut ExposureModelWorld,
    frames: u32,
    target: String,
    filter: String,
    first: u32,
    last: u32,
    percent: u32,
) {
    let mode = mode(world);
    let factor = |place: u32| {
        let is_under_cloud = (first..=last).contains(&(place + 1));
        1.0 + f64::from(if is_under_cloud { percent } else { 0 }) / 100.0
    };
    world.result_before_the_run = world.last_tool_result.clone();
    sky(world).take_a_run(
        world.data_dir.path(),
        &mode,
        (&target, &filter),
        RUN_START..RUN_START + frames,
        factor,
    );
}

#[when(
    expr = "a run of {int} guided light frames of {string} in {string} is taken, where cloud takes {int} percent of the guide stars' light on frames {int} to {int}"
)]
fn a_guided_run_through_cloud(
    world: &mut ExposureModelWorld,
    frames: u32,
    target: String,
    filter: String,
    percent: u32,
    first: u32,
    last: u32,
) {
    let mode = mode(world);
    let taken = std::cell::Cell::new(0_u32);
    let change = |document: &mut Value| {
        taken.set(taken.get() + 1);
        let is_under_cloud = (first..=last).contains(&taken.get());
        let lost = f64::from(if is_under_cloud { percent } else { 0 }) / 100.0;
        document["airmass"] = json!(1.2);
        document["guiding"] = json!({
            "guided_throughout": true, "relative_flux": 1.0 - lost, "relative_flux_frames": 100,
            "selection": { "epoch": "e1", "selections": 1 }
        });
        document["sections"]["wcs"] = json!({ "ra_center": 56.85, "dec_center": 24.12 });
        document["sections"]["frame_solve"] = json!({ "offset_arcsec": 4.5 });
    };
    sky(world).take_odd_frames(
        world.data_dir.path(),
        &mode,
        (&target, &filter),
        RUN_START..RUN_START + frames,
        change,
    );
}

/// The FITS file of the run's frame `place`, by the number in its name.
fn run_frame(world: &ExposureModelWorld, place: u32) -> std::path::PathBuf {
    let suffix = format!("_{:08x}.fits", RUN_START + place - 1);
    let mut directories = vec![world.data_dir.path().to_path_buf()];
    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(&directory).expect("list a directory") {
            let path = entry.expect("a directory entry").path();
            if path.is_dir() {
                directories.push(path);
            } else if path.to_string_lossy().ends_with(&suffix) {
                return path;
            }
        }
    }
    panic!("no frame {place} of a run");
}

#[when(regex = r"^the FITS file of the run's frame (\d+) is (no longer )?write-protected$")]
fn write_protect(world: &mut ExposureModelWorld, place: u32, no_longer: String) {
    let path = run_frame(world, place);
    let metadata = std::fs::metadata(&path).expect("the frame's metadata");
    let mut permissions = metadata.permissions();
    let is_protected = no_longer.is_empty();
    #[cfg(unix)]
    std::os::unix::fs::PermissionsExt::set_mode(
        &mut permissions,
        if is_protected { 0o444 } else { 0o644 },
    );
    #[cfg(not(unix))]
    permissions.set_readonly(is_protected);
    std::fs::set_permissions(&path, permissions).expect("set the frame's permissions");
}

#[then(expr = "the FITS header of the run's frame {int} should have the verdict {string}")]
fn header_verdict(world: &mut ExposureModelWorld, place: u32, verdict: String) {
    let path = run_frame(world, place);
    let header = std::fs::read_to_string(&path).expect("read the frame");
    let card = header
        .split_once("RPGRADE = '")
        .map(|(_, rest)| rest.split('\'').next().unwrap_or_default().trim_end());
    assert_eq!(card, Some(verdict.as_str()), "{}", path.display());
}

fn without_a_rise(world: &ExposureModelWorld) -> (Option<u64>, Option<u64>) {
    let count = |pointer: &str| result_at(world, pointer).as_u64();
    (count("/without/background_rise"), count("/frames/graded"))
}

#[then("no graded frame should have a background rise")]
fn no_rises(world: &mut ExposureModelWorld) {
    let (without, graded) = without_a_rise(world);
    assert!(graded > Some(0), "no frame was graded");
    assert_eq!(without, graded);
}

#[then("some graded frames should have a background rise")]
fn some_rises(world: &mut ExposureModelWorld) {
    let (without, graded) = without_a_rise(world);
    assert!(without < graded, "{without:?} of {graded:?} have none");
}

#[given(
    expr = "the simulated train holds a filter wheel with {string}, {string} and {string}, switched off"
)]
fn train_holds_a_wheel_of_three(
    world: &mut ExposureModelWorld,
    first: String,
    second: String,
    third: String,
) {
    world.filters = vec![first, second, third];
}

async fn characterize(world: &ExposureModelWorld, readout_mode: &str, gain: i32) {
    let result = world
        .mcp()
        .call_tool(
            "characterize_mode",
            json!({
                "train_id": "main", "readout_mode": readout_mode, "gain": gain, "offset": 30
            }),
        )
        .await
        .unwrap_or_else(|e| panic!("characterize_mode failed: {e}"));
    assert_eq!(result["failed"], json!([]), "{result}");
}

#[given("the MCP client has characterized the simulated camera")]
#[when("the MCP client characterizes the simulated camera")]
async fn camera_is_characterized(world: &mut ExposureModelWorld) {
    let mode = mode(world);
    ensure_mcp_client(world).await;
    characterize(world, &mode.name, mode.gain).await;
}

#[given("the MCP client has characterized the simulated camera in every mode")]
async fn camera_is_characterized_in_every_mode(world: &mut ExposureModelWorld) {
    ensure_mcp_client(world).await;
    for mode in world.sim().modes() {
        characterize(world, &mode.name, mode.gain).await;
    }
}

#[given(regex = r#"^rp's target store holds "([^"]+)" at (\S+) h and (\S+)°$"#)]
async fn target_store_holds(
    world: &mut ExposureModelWorld,
    slug: String,
    ra_hours: f64,
    dec_degrees: f64,
) {
    ensure_mcp_client(world).await;
    let added = world
        .mcp()
        .call_tool(
            "add_target",
            json!({ "display_name": slug, "ra_hours": ra_hours, "dec_degrees": dec_degrees }),
        )
        .await
        .unwrap_or_else(|e| panic!("add_target failed: {e}"));
    assert!(added.to_string().contains(&slug), "{added}");
}

#[then(expr = "the tool result {string} should be within {int} percent of {float}")]
fn result_within(world: &mut ExposureModelWorld, pointer: String, percent: u32, expected: f64) {
    let found = result_at(world, &pointer);
    assert_within(&pointer, &found, f64::from(percent), expected);
}

#[then(expr = "the tool result {string} should be the number {float}")]
fn result_is_number(world: &mut ExposureModelWorld, pointer: String, expected: f64) {
    assert_eq!(result_at(world, &pointer).as_f64(), Some(expected));
}

#[then(expr = "the fitted filters should have these scales within {int} percent:")]
fn fitted_scales(world: &mut ExposureModelWorld, percent: u32, step: &Step) {
    let filters = result_at(world, "/filters");
    for row in rows(step, &["filter", "scale_e_per_s_per_nl"]) {
        let fit = filters
            .as_array()
            .and_then(|filters| filters.iter().find(|fit| fit["filter"] == row[0]))
            .unwrap_or_else(|| panic!("no fit of {}: {filters}", row[0]));
        let found = &fit["scale_e_per_s_per_nl"];
        assert_within(&row[0], found, f64::from(percent), number(&row[1]));
    }
}

#[then(expr = "the fitted targets should have these dark levels within {int} percent:")]
fn fitted_levels(world: &mut ExposureModelWorld, percent: u32, step: &Step) {
    let levels = result_at(world, "/target_dark_levels");
    let table = rows(step, &["target", "filter", "rate_e_per_s"]);
    let list = levels.as_array().expect("a list of dark levels");
    assert_eq!(list.len(), table.len(), "{levels}");
    for row in table {
        let fit = list
            .iter()
            .find(|fit| fit["target"] == row[0] && fit["filter"] == row[1])
            .unwrap_or_else(|| panic!("no dark level of {} in {}: {levels}", row[0], row[1]));
        let what = format!("{} in {}", row[0], row[1]);
        let found = &fit["rate_e_per_s"];
        assert_within(&what, found, f64::from(percent), number(&row[2]));
    }
}

/// The frames left out for a reason that names `reason`.
fn left_out(world: &ExposureModelWorld, reason: &str) -> u64 {
    left_out_of(&result_at(world, "/frames/left_out"), reason)
}

fn left_out_of(entries: &Value, reason: &str) -> u64 {
    entries
        .as_array()
        .expect("a list of reasons")
        .iter()
        .filter(|entry| {
            entry["reason"]
                .as_str()
                .is_some_and(|text| text.contains(reason))
        })
        .filter_map(|entry| entry["frames"].as_u64())
        .sum()
}

/// The made month has frames of its own that read too bright.
#[then(expr = "the fit left {int} more frames out than the one before the run because {string}")]
fn fit_left_out_more(world: &mut ExposureModelWorld, more: u64, reason: String) {
    let before = world.result_before_the_run.as_ref();
    let before = before.expect("no fit was made before the run").as_ref();
    let before = before.expect("the fit before the run failed");
    assert_eq!(
        left_out(world, &reason),
        left_out_of(&before["frames"]["left_out"], &reason) + more,
        "{} after {}",
        result_at(world, "/frames"),
        before["frames"]
    );
}

#[then(expr = "the fit left frames out because {string}")]
fn fit_left_out(world: &mut ExposureModelWorld, reason: String) {
    assert!(
        left_out(world, &reason) > 0,
        "{}",
        result_at(world, "/frames")
    );
}

#[then(expr = "the fit left {int} frames out because {string}")]
#[then(expr = "{int} frames should be left out because {string}")]
fn fit_left_out_count(world: &mut ExposureModelWorld, count: u64, reason: String) {
    assert_eq!(
        left_out(world, &reason),
        count,
        "{}",
        result_at(world, "/frames")
    );
}

/// The made sky at the target, filter and time the prediction names.
#[then(expr = "the predicted sky should be within {int} percent of the made sky")]
fn prediction_matches(world: &mut ExposureModelWorld, percent: u32) {
    let text = |pointer: &str| {
        result_at(world, pointer)
            .as_str()
            .unwrap_or_else(|| panic!("{pointer} is no text"))
            .to_owned()
    };
    let (target, filter) = (text("/target"), text("/filter"));
    let sky = sky(world);
    let field = sky
        .fields
        .iter()
        .find(|field| field.target == target && field.filter == filter)
        .unwrap_or_else(|| panic!("no field {target} in {filter}"));
    let time = text("/time").parse().expect("a time");
    let made = sky.rate(field.coord, &filter, field.dark, time);
    let found = result_at(world, "/sky_e_per_s");
    assert_within("the predicted sky", &found, f64::from(percent), made);
}
