use serde_json::{json, Value};

use super::*;

/// The two fields with no default, and nothing else.
fn minimal() -> Value {
    json!({
        "mcp_server_url": "https://localhost:11115/mcp",
        "camera": { "alpaca_url": "https://localhost:11122" }
    })
}

/// The minimal config with `pointer` set to `value`, creating the blocks
/// on the way.
fn with(pointer: &str, value: Value) -> Value {
    let mut config = minimal();
    let mut node = &mut config;
    let keys: Vec<&str> = pointer.trim_start_matches('/').split('/').collect();
    let (last, path) = keys.split_last().unwrap();
    for key in path {
        node = node
            .as_object_mut()
            .unwrap()
            .entry((*key).to_owned())
            .or_insert_with(|| json!({}));
    }
    node.as_object_mut()
        .unwrap()
        .insert((*last).to_owned(), value);
    config
}

fn parse(value: Value) -> std::result::Result<Config, String> {
    serde_json::from_value(value).map_err(|e| e.to_string())
}

/// The load's refusal of `value`, which must name `needle`.
fn refused(value: Value, needle: &str) {
    let err = parse(value).unwrap_err();
    assert!(err.contains(needle), "{needle:?} not in: {err}");
}

#[test]
fn a_minimal_config_takes_the_documented_defaults() {
    let config = parse(minimal()).unwrap();
    assert_eq!(config.server.port, 11134);
    assert_eq!(config.server.bind_address.to_string(), "0.0.0.0");
    assert!(config.server.tls.is_none());
    assert!(config.server.auth.is_none());
    assert_eq!(
        config.mcp_server_url.as_str(),
        "https://localhost:11115/mcp"
    );
    assert!(config.service_auth.is_none());
    assert!(config.ca_cert.is_none());
    assert_eq!(config.camera.alpaca_url.as_str(), "https://localhost:11122");
    assert_eq!(config.camera.device_number, 0);
    assert!(config.camera.auth.is_none());
    assert_eq!(config.night.dusk_offset.get(), jiff::SignedDuration::ZERO);
    assert_eq!(config.night.dawn_offset.get(), jiff::SignedDuration::ZERO);
    assert_eq!(config.capture.interval.get(), Duration::from_secs(60));
    assert_eq!(config.capture.target_mean.get(), 0.2);
    assert_eq!(config.capture.exposure_min.get(), Duration::from_millis(1));
    assert_eq!(config.capture.exposure_max, None);
    assert_eq!(config.capture.gain_min, None);
    assert_eq!(config.capture.gain_max, None);
    assert_eq!(config.capture.gain_step.get(), 30);
    assert_eq!(config.camera_poll.get(), Duration::from_secs(5));
    assert_eq!(config.image.jpeg_quality.get(), 90);
    assert_eq!(config.image.smoothing.get(), 0.2);
    assert_eq!(config.video.fps.get(), 30);
    assert_eq!(config.video.qp.get(), 28);
    assert_eq!(config.retention.frame_nights.get(), 7);
    assert_eq!(config.retention.video_nights.get(), 90);
    assert_eq!(config.min_free_disk.bytes(), 2_000_000_000);
    assert!(config.data_dir.is_none());
}

#[test]
fn an_unset_exposure_max_is_the_interval_less_5s() {
    let config = parse(minimal()).unwrap();
    assert_eq!(config.capture.longest_exposure(), Duration::from_secs(55));
    let config = parse(with("/capture/interval", json!("30s"))).unwrap();
    assert_eq!(config.capture.longest_exposure(), Duration::from_secs(25));
}

#[test]
fn a_set_exposure_max_is_the_longest_exposure() {
    let config = parse(with("/capture/exposure_max", json!("40s"))).unwrap();
    assert_eq!(config.capture.longest_exposure(), Duration::from_secs(40));
}

/// The example of pier-cam.md § Configuration, nulls and all.
#[test]
fn the_documented_example_loads() {
    let config = parse(json!({
        "server": { "port": 11134, "bind_address": "0.0.0.0" },
        "mcp_server_url": "https://localhost:11115/mcp",
        "service_auth": { "username": "observatory", "password": "secret" },
        "ca_cert": "/etc/rusty-photon/pki/ca.pem",
        "camera": {
            "alpaca_url": "https://localhost:11122",
            "device_number": 0,
            "auth": { "username": "observatory", "password": "secret" }
        },
        "night": { "dusk_offset": "0s", "dawn_offset": "0s" },
        "capture": {
            "interval": "60s",
            "target_mean": 0.2,
            "exposure_min": "1ms",
            "exposure_max": null,
            "gain_min": null,
            "gain_max": null,
            "gain_step": 30
        },
        "camera_poll": "5s",
        "image": { "jpeg_quality": 90, "smoothing": 0.2 },
        "video": { "fps": 30, "qp": 28 },
        "retention": { "frame_nights": 7, "video_nights": 90 },
        "min_free_disk": "2GB",
        "data_dir": null
    }))
    .unwrap();
    assert_eq!(
        config.service_auth.as_ref().unwrap().username,
        "observatory"
    );
    assert_eq!(config.camera.auth.as_ref().unwrap().username, "observatory");
    assert_eq!(
        config.ca_cert_path(),
        Some(Path::new("/etc/rusty-photon/pki/ca.pem"))
    );
    assert_eq!(config.capture, CaptureConfig::default());
    assert_eq!(config.retention, RetentionConfig::default());
}

#[test]
fn mcp_server_url_is_required() {
    refused(
        json!({ "camera": { "alpaca_url": "https://localhost:11122" } }),
        "mcp_server_url",
    );
}

#[test]
fn the_camera_block_and_its_address_are_required() {
    refused(
        json!({ "mcp_server_url": "https://localhost:11115/mcp" }),
        "camera",
    );
    refused(
        json!({ "mcp_server_url": "https://localhost:11115/mcp", "camera": {} }),
        "alpaca_url",
    );
}

#[test]
fn an_address_that_is_not_http_is_refused_naming_its_field() {
    refused(
        with("/mcp_server_url", json!("localhost:11115/mcp")),
        "mcp_server_url must be an http:// or https:// URL",
    );
    refused(
        with("/camera/alpaca_url", json!("ftp://camera")),
        "camera.alpaca_url must be an http:// or https:// URL",
    );
    refused(
        with("/camera/alpaca_url", json!("http://")),
        "camera.alpaca_url must be an http:// or https:// URL",
    );
}

#[test]
fn an_unknown_key_is_refused_naming_it() {
    refused(with("/frame_rate", json!(1)), "frame_rate");
    refused(with("/capture/exposure", json!("1s")), "exposure");
    refused(with("/camera/port", json!(1)), "port");
    refused(with("/night/dusk", json!("0s")), "dusk");
    refused(with("/image/format", json!("png")), "format");
    refused(with("/video/codec", json!("av1")), "codec");
    refused(with("/retention/days", json!(1)), "days");
}

#[test]
fn an_interval_shorter_than_1s_is_refused() {
    refused(
        with("/capture/interval", json!("999ms")),
        "capture.interval must be at least 1s",
    );
}

#[test]
fn an_interval_of_1s_is_accepted_with_an_exposure_max_below_it() {
    let mut value = with("/capture/interval", json!("1s"));
    value["capture"]["exposure_max"] = json!("500ms");
    let config = parse(value).unwrap();
    assert_eq!(config.capture.interval.get(), Duration::from_secs(1));
    assert_eq!(
        config.capture.longest_exposure(),
        Duration::from_millis(500)
    );
}

#[test]
fn an_exposure_max_not_shorter_than_the_interval_is_refused() {
    refused(
        with("/capture/exposure_max", json!("60s")),
        "capture.exposure_max must be shorter than capture.interval (got 1m and 1m)",
    );
}

#[test]
fn an_unset_exposure_max_with_an_interval_of_5s_or_less_is_refused() {
    refused(
        with("/capture/interval", json!("5s")),
        "capture.exposure_max must be set when capture.interval is 5s or shorter",
    );
}

#[test]
fn an_unset_exposure_max_just_over_5s_is_accepted() {
    let config = parse(with("/capture/interval", json!("5s 1ms"))).unwrap();
    assert_eq!(config.capture.longest_exposure(), Duration::from_millis(1));
}

#[test]
fn an_exposure_min_of_zero_is_refused() {
    refused(
        with("/capture/exposure_min", json!("0s")),
        "capture.exposure_min must be longer than zero",
    );
    refused(
        with("/capture/exposure_max", json!("0s")),
        "capture.exposure_max must be longer than zero",
    );
}

#[test]
fn an_exposure_min_above_the_longest_exposure_is_refused() {
    let mut value = with("/capture/exposure_min", json!("10s"));
    value["capture"]["exposure_max"] = json!("5s");
    let err = parse(value).unwrap_err();
    assert!(
        err.contains("capture.exposure_min must be at most the longest exposure"),
        "{err}"
    );
    refused(
        with("/capture/exposure_min", json!("56s")),
        "capture.exposure_min must be at most the longest exposure",
    );
}

#[test]
fn an_exposure_min_equal_to_the_longest_exposure_is_accepted() {
    let config = parse(with("/capture/exposure_min", json!("55s"))).unwrap();
    assert_eq!(config.capture.exposure_min.get(), Duration::from_secs(55));
}

#[test]
fn a_duration_that_does_not_parse_names_its_field() {
    refused(
        with("/capture/interval", json!("soon")),
        "capture.interval is not a duration",
    );
    refused(
        with("/camera_poll", json!("often")),
        "camera_poll is not a duration",
    );
}

#[test]
fn a_camera_poll_of_zero_is_refused() {
    refused(
        with("/camera_poll", json!("0s")),
        "camera_poll must be longer than zero",
    );
}

#[test]
fn a_target_mean_is_above_0_and_at_most_0_8() {
    for refused_mean in [json!(0.0), json!(-0.1), json!(0.81), json!(1.0)] {
        refused(
            with("/capture/target_mean", refused_mean),
            "capture.target_mean must be above 0 and at most 0.8",
        );
    }
    let config = parse(with("/capture/target_mean", json!(0.8))).unwrap();
    assert_eq!(config.capture.target_mean.get(), 0.8);
}

#[test]
fn a_gain_step_is_at_least_1() {
    for step in [json!(0), json!(-30)] {
        refused(
            with("/capture/gain_step", step),
            "capture.gain_step must be a whole number of at least 1",
        );
    }
    let config = parse(with("/capture/gain_step", json!(1))).unwrap();
    assert_eq!(config.capture.gain_step.get(), 1);
}

#[test]
fn a_gain_min_above_the_gain_max_is_refused() {
    let mut value = with("/capture/gain_min", json!(300));
    value["capture"]["gain_max"] = json!(200);
    let err = parse(value).unwrap_err();
    assert!(
        err.contains("capture.gain_min must be at most capture.gain_max (got 300 and 200)"),
        "{err}"
    );
}

#[test]
fn a_gain_range_of_one_value_and_a_one_sided_range_are_accepted() {
    let mut value = with("/capture/gain_min", json!(200));
    value["capture"]["gain_max"] = json!(200);
    let config = parse(value).unwrap();
    assert_eq!(config.capture.gain_min, Some(200));
    assert_eq!(config.capture.gain_max, Some(200));
    let config = parse(with("/capture/gain_max", json!(450))).unwrap();
    assert_eq!(config.capture.gain_min, None);
    assert_eq!(config.capture.gain_max, Some(450));
}

#[test]
fn an_offset_within_6h_either_way_is_accepted() {
    let mut value = with("/night/dusk_offset", json!("-6h"));
    value["night"]["dawn_offset"] = json!("+6h");
    let config = parse(value).unwrap();
    assert_eq!(
        config.night.dusk_offset.get(),
        jiff::SignedDuration::from_hours(-6)
    );
    assert_eq!(
        config.night.dawn_offset.get(),
        jiff::SignedDuration::from_hours(6)
    );
}

#[test]
fn an_offset_beyond_6h_is_refused_naming_its_field() {
    refused(
        with("/night/dusk_offset", json!("-6h 1s")),
        "night.dusk_offset must lie within ±6h of civil twilight",
    );
    refused(
        with("/night/dawn_offset", json!("7h")),
        "night.dawn_offset must lie within ±6h of civil twilight",
    );
}

#[test]
fn an_offset_that_does_not_parse_names_its_field() {
    refused(
        with("/night/dawn_offset", json!("-later")),
        "night.dawn_offset is not a signed duration",
    );
}

#[test]
fn an_offset_is_written_with_its_sign() {
    assert_eq!(
        String::from(DuskOffset::try_from("-30m".to_owned()).unwrap()),
        "-30m"
    );
    assert_eq!(
        String::from(DawnOffset::try_from("+15m".to_owned()).unwrap()),
        "15m"
    );
    assert_eq!(String::from(DawnOffset::default()), "0s");
}

#[test]
fn a_jpeg_quality_is_from_1_to_100() {
    for quality in [json!(0), json!(101), json!(-1)] {
        refused(
            with("/image/jpeg_quality", quality),
            "image.jpeg_quality must be a whole number from 1 to 100",
        );
    }
    for quality in [1, 100] {
        let config = parse(with("/image/jpeg_quality", json!(quality))).unwrap();
        assert_eq!(i64::from(config.image.jpeg_quality.get()), quality);
    }
}

#[test]
fn a_smoothing_is_above_0_and_at_most_1() {
    for smoothing in [json!(0.0), json!(1.5), json!(-0.2)] {
        refused(
            with("/image/smoothing", smoothing),
            "image.smoothing must be above 0 and at most 1",
        );
    }
    let config = parse(with("/image/smoothing", json!(1.0))).unwrap();
    assert_eq!(config.image.smoothing.get(), 1.0);
}

#[test]
fn a_frame_rate_is_from_1_to_60() {
    for fps in [json!(0), json!(61)] {
        refused(
            with("/video/fps", fps),
            "video.fps must be a whole number from 1 to 60",
        );
    }
    for fps in [1, 60] {
        let config = parse(with("/video/fps", json!(fps))).unwrap();
        assert_eq!(i64::from(config.video.fps.get()), fps);
    }
}

#[test]
fn a_quantiser_is_from_10_to_51() {
    for qp in [json!(9), json!(52)] {
        refused(
            with("/video/qp", qp),
            "video.qp must be a whole number from 10 to 51",
        );
    }
    for qp in [10, 51] {
        let config = parse(with("/video/qp", json!(qp))).unwrap();
        assert_eq!(i64::from(config.video.qp.get()), qp);
    }
}

#[test]
fn the_nights_kept_are_at_least_1() {
    refused(
        with("/retention/frame_nights", json!(0)),
        "retention.frame_nights must be a whole number of at least 1",
    );
    refused(
        with("/retention/video_nights", json!(0)),
        "retention.video_nights must be a whole number of at least 1",
    );
}

#[test]
fn more_frame_nights_than_video_nights_are_refused() {
    refused(
        with("/retention/frame_nights", json!(91)),
        "retention.frame_nights must be at most retention.video_nights (got 91 and 90)",
    );
    let mut value = with("/retention/frame_nights", json!(3));
    value["retention"]["video_nights"] = json!(3);
    let config = parse(value).unwrap();
    assert_eq!(config.retention.frame_nights.get(), 3);
    assert_eq!(config.retention.video_nights.get(), 3);
}

#[test]
fn a_size_reads_its_unit_without_regard_to_case() {
    for (text, bytes) in [
        ("2GB", 2_000_000_000),
        ("500MB", 500_000_000),
        ("1KB", 1_000),
        ("3TB", 3_000_000_000_000),
        ("1GiB", 1_073_741_824),
        ("2 gib", 2_147_483_648),
        ("10mib", 10_485_760),
        ("4KiB", 4_096),
        ("1TiB", 1_099_511_627_776),
        ("0B", 0),
        (" 7 b ", 7),
    ] {
        assert_eq!(
            parse_size("min_free_disk", text),
            Ok(bytes),
            "{text:?} reads as {bytes} bytes"
        );
    }
}

#[test]
fn a_size_without_a_whole_number_and_a_unit_is_refused_naming_its_field() {
    for text in ["2", "GB", "1.5GB", "-1GB", "2PB", "2 G B", ""] {
        let err = parse_size("min_free_disk", text).unwrap_err();
        assert!(
            err.starts_with("min_free_disk must be a whole number and a unit"),
            "{text:?}: {err}"
        );
    }
    refused(
        with("/min_free_disk", json!("lots")),
        "min_free_disk must be a whole number and a unit",
    );
}

#[test]
fn a_size_too_large_for_its_bytes_is_refused() {
    let err = parse_size("min_free_disk", "18446744073709552KB").unwrap_err();
    assert!(err.contains("min_free_disk is too large"), "{err}");
}

#[test]
fn a_size_is_written_in_the_largest_unit_that_divides_it() {
    for (bytes, text) in [
        (2_000_000_000, "2GB"),
        (1_500_000_000, "1500MB"),
        (2_147_483_648, "2GiB"),
        (1_023, "1023B"),
        (0, "0B"),
    ] {
        assert_eq!(size_text(bytes), text);
    }
}

#[test]
fn the_data_directory_is_data_dir_when_set() {
    let config = parse(with("/data_dir", json!("/srv/pier-cam"))).unwrap();
    assert_eq!(config.data_dir().unwrap(), PathBuf::from("/srv/pier-cam"));
}

#[cfg(not(any(windows, target_os = "macos")))]
#[test]
fn the_linux_data_directory_is_the_units_state_directory() {
    let config = parse(minimal()).unwrap();
    assert_eq!(
        config.data_dir().unwrap(),
        PathBuf::from("/var/lib/rusty-photon/pier-cam")
    );
}

#[test]
fn a_config_written_back_reads_the_same_and_holds_no_null() {
    let mut value = with("/capture/gain_max", json!(450));
    value["night"]["dusk_offset"] = json!("-30m");
    value["min_free_disk"] = json!("500MB");
    let config = parse(value).unwrap();
    let written = serde_json::to_value(&config).unwrap();
    assert_eq!(
        rusty_photon_server_config::unset::explicit_nulls(&written),
        Vec::<String>::new(),
        "{written}"
    );
    assert_eq!(written["night"]["dusk_offset"], "-30m");
    assert_eq!(written["min_free_disk"], "500MB");
    assert_eq!(written["capture"]["interval"], "1m");
    assert!(
        written["capture"].get("exposure_max").is_none(),
        "{written}"
    );
    let reread = parse(written).unwrap();
    assert_eq!(reread.capture, config.capture);
    assert_eq!(reread.night, config.night);
    assert_eq!(reread.min_free_disk, config.min_free_disk);
}

#[test]
fn a_missing_file_is_an_error_naming_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pier-cam.json");
    let err = load_config(&path).unwrap_err().to_string();
    assert!(err.contains("does not exist"), "{err}");
    assert!(err.contains("pier-cam.json"), "{err}");
}

#[test]
fn a_file_that_is_not_a_configuration_is_an_error_naming_the_field() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pier-cam.json");
    std::fs::write(&path, with("/video/qp", json!(5)).to_string()).unwrap();
    let err = load_config(&path).unwrap_err().to_string();
    assert!(err.contains("video.qp"), "{err}");
}

#[test]
fn a_file_loads() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pier-cam.json");
    std::fs::write(&path, minimal().to_string()).unwrap();
    let config = load_config(&path).unwrap();
    assert_eq!(config.camera.alpaca_url.as_str(), "https://localhost:11122");
}

#[test]
fn cli_overrides_pin_the_port_and_the_bind_address() {
    let mut config = parse(minimal()).unwrap();
    let overrides = CliOverrides {
        port: Some(12345),
        bind_address: Some("127.0.0.1".parse().unwrap()),
    };
    overrides.apply(&mut config);
    assert_eq!(config.server.socket_addr().to_string(), "127.0.0.1:12345");
}

#[test]
fn no_overrides_leave_the_server_block_alone() {
    let mut config = parse(minimal()).unwrap();
    CliOverrides::default().apply(&mut config);
    assert_eq!(config.server.socket_addr().to_string(), "0.0.0.0:11134");
}

/// What the setup page renders of the configuration's schema: the
/// walker's view of each field the page relies on.
mod setup_schema {
    use rusty_photon_setup::{FieldKind, FieldModel};

    use super::super::Config;

    fn model() -> FieldModel {
        let schema = serde_json::to_value(schemars::schema_for!(Config)).unwrap();
        FieldModel::from_schema(&schema)
    }

    fn kind(name: &str) -> FieldKind {
        model()
            .field(name)
            .unwrap_or_else(|| panic!("the page has no field {name}"))
            .kind()
            .clone()
    }

    #[test]
    fn durations_offsets_sizes_addresses_and_paths_are_text() {
        for name in [
            "capture.interval",
            "capture.exposure_min",
            "camera_poll",
            "night.dusk_offset",
            "night.dawn_offset",
            "min_free_disk",
            "mcp_server_url",
            "camera.alpaca_url",
        ] {
            assert_eq!(kind(name), FieldKind::Str { nullable: false }, "{name}");
        }
        for name in ["capture.exposure_max", "ca_cert", "data_dir"] {
            assert_eq!(kind(name), FieldKind::Str { nullable: true }, "{name}");
        }
    }

    #[test]
    fn the_gain_range_is_numbers_the_page_can_clear() {
        for name in ["capture.gain_min", "capture.gain_max"] {
            assert!(
                matches!(kind(name), FieldKind::Int { nullable: true, .. }),
                "{name}"
            );
        }
    }

    #[test]
    fn a_number_states_the_inclusive_bounds_the_form_checks() {
        assert_eq!(
            kind("image.jpeg_quality"),
            FieldKind::Int {
                nullable: false,
                min: Some(1),
                max: Some(100)
            }
        );
        assert_eq!(
            kind("video.fps"),
            FieldKind::Int {
                nullable: false,
                min: Some(1),
                max: Some(60)
            }
        );
        assert_eq!(
            kind("video.qp"),
            FieldKind::Int {
                nullable: false,
                min: Some(10),
                max: Some(51)
            }
        );
        assert!(matches!(
            kind("capture.gain_step"),
            FieldKind::Int { min: Some(1), .. }
        ));
        assert!(matches!(
            kind("retention.frame_nights"),
            FieldKind::Int { min: Some(1), .. }
        ));
        assert_eq!(
            kind("capture.target_mean"),
            FieldKind::Num {
                nullable: false,
                min: None,
                max: Some(0.8)
            }
        );
        assert_eq!(
            kind("image.smoothing"),
            FieldKind::Num {
                nullable: false,
                min: None,
                max: Some(1.0)
            }
        );
    }

    #[test]
    fn the_credentials_and_the_listeners_tls_are_edited_in_the_file() {
        for name in ["server.tls", "service_auth", "camera.auth"] {
            assert_eq!(kind(name), FieldKind::FileOnly, "{name}");
        }
    }

    #[test]
    fn the_addresses_carry_their_hints() {
        let model = model();
        let hint = |name: &str| model.field(name).and_then(|f| f.hint()).unwrap_or_default();
        assert!(hint("mcp_server_url").contains("/mcp"));
        assert!(hint("camera.alpaca_url").contains("http://"));
        assert!(hint("capture.exposure_max").contains("interval less 5s"));
    }
}
