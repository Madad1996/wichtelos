//! Host tests for the rkos `key=value` settings format.

use rkos_config::{
    parse, parse_with_report, to_text, ParseReport, Settings, ThemeName, WobbleStrength, DISK_PATH,
    ETC_PATH, MAX_BYTES, PATHS,
};

fn sample() -> Settings {
    Settings {
        theme: ThemeName::Classic,
        accent: Some(0x11_22_33),
        display_width: 1280,
        display_height: 720,
        utc_offset_minutes: -120,
        clock_24h: false,
        show_seconds: true,
        volume: 55,
        wallpaper: String::from("/etc/wallpapers/berge.png"),
        timezone_label: String::from("CET"),
        wobble: WobbleStrength::Off,
        extra: vec![
            ("custom.alpha".to_string(), "one".to_string()),
            ("custom.beta".to_string(), "two=three".to_string()),
        ],
    }
}

fn value_lines(text: &str) -> Vec<&str> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect()
}

#[test]
fn defaults_for_missing_and_empty_files() {
    let default = Settings::default();
    assert_eq!(default.theme, ThemeName::OrchisDark);
    assert_eq!(default.accent, None);
    assert_eq!(default.display_width, 1024);
    assert_eq!(default.display_height, 768);
    assert_eq!(default.utc_offset_minutes, 60);
    assert!(default.clock_24h);
    assert!(!default.show_seconds);
    assert_eq!(default.volume, 70);
    assert_eq!(default.wallpaper, "none");
    assert_eq!(default.timezone_label, "UTC");
    assert_eq!(default.wobble, WobbleStrength::Strong);
    assert!(default.extra.is_empty());

    assert_eq!(parse(""), default);
    assert_eq!(parse("# only a comment\n\n  \n"), default);
    assert_eq!(parse("theme=orchis-dark\nutc_offset_minutes=60\n"), default);
}

#[test]
fn full_roundtrip_is_stable_and_sorted() {
    let settings = sample();
    let text = to_text(&settings);
    assert!(!text.is_empty());
    let back = parse(&text);
    assert_eq!(back, settings);
    // Second roundtrip is byte-identical.
    assert_eq!(to_text(&back), text);

    let lines = value_lines(&text);
    let keys: Vec<&str> = lines
        .iter()
        .map(|line| line.split_once('=').unwrap().0)
        .collect();
    assert_eq!(
        keys,
        [
            "accent",
            "clock_24h",
            "display_height",
            "display_width",
            "show_seconds",
            "theme",
            "timezone_label",
            "utc_offset_minutes",
            "volume",
            "wallpaper",
            "wobble",
            "custom.alpha",
            "custom.beta",
        ]
    );
    assert_eq!(lines[0], "accent=#112233");
    assert!(lines.contains(&"volume=55"));
    assert_eq!(lines[2], "display_height=720");
    assert_eq!(lines[3], "display_width=1280");
    assert_eq!(lines[7], "utc_offset_minutes=-120");
    assert_eq!(lines[9], "wallpaper=/etc/wallpapers/berge.png");
    assert_eq!(lines[10], "wobble=off");
    assert_eq!(lines[11], "custom.alpha=one");
    assert_eq!(lines[12], "custom.beta=two=three");
}

#[test]
fn unknown_keys_are_preserved() {
    let (settings, report) =
        parse_with_report("theme=classic\nfuture.key = some value\nother=1\n# comment\n");
    assert!(report.is_ok());
    assert_eq!(settings.theme, ThemeName::Classic);
    assert_eq!(settings.extra.len(), 2);
    assert!(settings
        .extra
        .iter()
        .any(|(key, value)| key == "future.key" && value == "some value"));

    let text = to_text(&settings);
    assert!(text.contains("future.key=some value"));
    assert!(text.contains("other=1"));
    assert_eq!(parse(&text), settings);
}

#[test]
fn crlf_and_whitespace_are_accepted() {
    let (settings, report) = parse_with_report(
        "  theme = classic  \r\n\r\n\taccent = 0x00FF00\r\nclock_24h = false\r\n",
    );
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert_eq!(settings.theme, ThemeName::Classic);
    assert_eq!(settings.accent, Some(0x00ff00));
    assert!(!settings.clock_24h);
}

#[test]
fn negative_and_invalid_offsets() {
    let (settings, report) = parse_with_report("utc_offset_minutes=-720\n");
    assert_eq!(settings.utc_offset_minutes, -720);
    assert!(report.is_ok());

    let (settings, report) = parse_with_report("utc_offset_minutes=840\n");
    assert_eq!(settings.utc_offset_minutes, 840);
    assert!(report.is_ok());

    for broken in ["-721", "841", "abc", "", "12.5"] {
        let (settings, report) = parse_with_report(&format!("utc_offset_minutes={broken}\n"));
        assert_eq!(settings.utc_offset_minutes, 60, "value {broken:?}");
        assert_eq!(report.warnings.len(), 1, "value {broken:?}");
    }
}

#[test]
fn accent_formats() {
    for (input, expected) in [
        ("#112233", Some(0x11_22_33)),
        ("0x112233", Some(0x11_22_33)),
        ("0XaBcDeF", Some(0xab_cdef)),
        ("none", None),
        ("", None),
    ] {
        let (settings, report) = parse_with_report(&format!("accent={input}\n"));
        assert_eq!(settings.accent, expected, "input {input:?}");
        assert!(report.is_ok(), "input {input:?}: {:?}", report.warnings);
    }

    for broken in ["112233", "#12345", "#GGGGGG", "0x1234567", "red"] {
        let (settings, report) = parse_with_report(&format!("accent={broken}\n"));
        assert_eq!(settings.accent, None, "input {broken:?}");
        assert_eq!(report.warnings.len(), 1, "input {broken:?}");
    }
}

#[test]
fn theme_metadata_covers_all_variants() {
    assert_eq!(ThemeName::ALL.len(), 5);
    let all = [
        ThemeName::OrchisDark,
        ThemeName::Classic,
        ThemeName::OrchisLight,
        ThemeName::System7,
        ThemeName::Symptom7,
    ];
    for theme in all {
        assert!(ThemeName::ALL.contains(&theme), "ALL missing {theme:?}");
        assert!(!theme.label().is_empty(), "empty label for {theme:?}");
        // Serialisation is the inverse of parsing.
        assert_eq!(ThemeName::parse(theme.as_str()), Some(theme));
    }
    assert_eq!(ThemeName::OrchisDark.label(), "Orchis Dark");
    assert_eq!(ThemeName::Classic.label(), "Classic");
    assert_eq!(ThemeName::OrchisLight.label(), "Orchis Light");
    assert_eq!(ThemeName::System7.label(), "System 7");
    assert_eq!(ThemeName::System7.as_str(), "system7");
    assert_eq!(ThemeName::Symptom7.label(), "Symptom 7");
    assert_eq!(ThemeName::Symptom7.as_str(), "symptom7");

    // Labels are unique, so a settings UI can use them directly.
    let mut labels: Vec<&str> = ThemeName::ALL.iter().map(|theme| theme.label()).collect();
    labels.sort_unstable();
    labels.dedup();
    assert_eq!(labels.len(), ThemeName::ALL.len());
}

#[test]
fn system7_theme_roundtrips_through_the_file() {
    let mut settings = Settings::default();
    settings.theme = ThemeName::System7;
    let text = to_text(&settings);
    assert!(text.contains("theme=system7"), "{text}");
    assert_eq!(parse(&text), settings);
    let (parsed, report) = parse_with_report("theme=System_7\n");
    assert!(report.is_ok(), "{:?}", report.warnings);
    assert_eq!(parsed.theme, ThemeName::System7);
}

#[test]
fn symptom7_theme_roundtrips_through_the_file() {
    let mut settings = Settings::default();
    settings.theme = ThemeName::Symptom7;
    let text = to_text(&settings);
    assert!(text.contains("theme=symptom7"), "{text}");
    assert_eq!(parse(&text), settings);
    let (parsed, report) = parse_with_report("theme=Symptom_7\n");
    assert!(report.is_ok(), "{:?}", report.warnings);
    assert_eq!(parsed.theme, ThemeName::Symptom7);
}

#[test]
fn themes_and_booleans_are_lenient_but_validated() {
    assert_eq!(ThemeName::parse("OrchisDark"), Some(ThemeName::OrchisDark));
    assert_eq!(
        ThemeName::parse("orchis_light"),
        Some(ThemeName::OrchisLight)
    );
    assert_eq!(ThemeName::parse("CLASSIC"), Some(ThemeName::Classic));
    assert_eq!(ThemeName::parse("system7"), Some(ThemeName::System7));
    assert_eq!(ThemeName::parse("SYSTEM_7"), Some(ThemeName::System7));
    assert_eq!(ThemeName::parse("System-7"), Some(ThemeName::System7));
    assert_eq!(ThemeName::parse("neon"), None);

    for value in ["true", "1", "yes", "on"] {
        let settings = parse(&format!("clock_24h={value}\n"));
        assert!(settings.clock_24h, "value {value:?}");
    }
    for value in ["false", "0", "no", "off"] {
        let settings = parse(&format!("clock_24h={value}\n"));
        assert!(!settings.clock_24h, "value {value:?}");
    }
    let (settings, report) = parse_with_report("clock_24h=maybe\nshow_seconds=2\n");
    assert!(settings.clock_24h, "invalid clock keeps default true");
    assert!(!settings.show_seconds);
    assert_eq!(report.warnings.len(), 2);
}

#[test]
fn broken_lines_never_panic_and_are_reported() {
    let (settings, report) =
        parse_with_report("garbage without equals\n=value\n=another\nunknown=ok\ntheme=\n");
    assert_eq!(
        settings,
        Settings {
            extra: vec![("unknown".to_string(), "ok".to_string())],
            ..Settings::default()
        }
    );
    // garbage, empty key, empty key, theme
    assert!(report.warnings.len() >= 3, "{:?}", report.warnings);
}

#[test]
fn display_dimensions_validate_range_and_evenness() {
    // Boundaries are accepted.
    for (width, height) in [(320u16, 200u16), (3840, 2160), (1024, 768)] {
        let (settings, report) =
            parse_with_report(&format!("display_width={width}\ndisplay_height={height}\n"));
        assert!(report.is_ok(), "{width}x{height}: {:?}", report.warnings);
        assert_eq!(settings.display_width, width);
        assert_eq!(settings.display_height, height);
    }

    // Out of range and odd values fall back to the defaults (and warn).
    for width in ["319", "3841", "1025", "abc", "0", "-1024", "100000"] {
        let (settings, report) = parse_with_report(&format!("display_width={width}\n"));
        assert_eq!(settings.display_width, 1024, "width {width:?}");
        assert_eq!(report.warnings.len(), 1, "width {width:?}");
        assert!(report.warnings[0].contains("display_width"));
    }
    for height in ["199", "2161", "769", "abc", "0", "-768", "100000"] {
        let (settings, report) = parse_with_report(&format!("display_height={height}\n"));
        assert_eq!(settings.display_height, 768, "height {height:?}");
        assert_eq!(report.warnings.len(), 1, "height {height:?}");
        assert!(report.warnings[0].contains("display_height"));
    }
}

#[test]
fn display_keys_are_optional_and_unknown_keys_survive() {
    // An existing file without the new keys keeps the defaults and its extras.
    let (settings, report) =
        parse_with_report("theme=classic\nfuture.display=kept\ndisplay_width=1280\n");
    assert!(report.is_ok(), "{:?}", report.warnings);
    assert_eq!(settings.display_width, 1280);
    assert_eq!(settings.display_height, 768);
    assert_eq!(
        settings.extra,
        vec![("future.display".to_string(), "kept".to_string())]
    );
    let text = to_text(&settings);
    assert!(text.contains("display_width=1280"));
    assert!(text.contains("display_height=768"));
    assert!(text.contains("future.display=kept"));
    assert_eq!(parse(&text), settings);
}

#[test]
fn duplicate_known_keys_use_the_last_value() {
    let settings = parse("theme=classic\ntheme=orchis-light\naccent=#000001\naccent=#000002\n");
    assert_eq!(settings.theme, ThemeName::OrchisLight);
    assert_eq!(settings.accent, Some(2));
}

#[test]
fn output_and_input_are_limited_to_four_kib() {
    // Input limit: more than 4 KiB of unknown keys; only the start is parsed.
    let mut text = String::new();
    for index in 0..300 {
        text.push_str(&format!("future.key.{index}=value-{index}\n"));
    }
    assert!(text.len() > MAX_BYTES);
    let (settings, report) = parse_with_report(&text);
    assert!(!report.warnings.is_empty());
    assert!(report
        .warnings
        .iter()
        .any(|warning| warning.contains("4096")));
    assert!(!settings.extra.is_empty());
    assert!(settings.extra.len() < 300);

    // Output limit: even with many extras, to_text stays <= 4 KiB and parses.
    let text = to_text(&settings);
    assert!(text.len() <= MAX_BYTES, "{} bytes", text.len());
    let back = parse(&text);
    // The 4 KiB cap may drop trailing unknown keys, but everything that was
    // written must parse back identically.
    assert!(back.extra.len() <= settings.extra.len());
    assert_eq!(back.theme, settings.theme);
    assert_eq!(back.accent, settings.accent);
    assert_eq!(to_text(&back), text);

    // A single over-long value is still capped by to_text.
    let settings = Settings {
        timezone_label: "X".repeat(10_000),
        ..Settings::default()
    };
    let text = to_text(&settings);
    assert!(text.len() <= MAX_BYTES);
    let _ = parse(&text);
}

#[test]
fn paths_are_disk_before_etc() {
    assert_eq!(DISK_PATH, "/disk/rkos/settings.conf");
    assert_eq!(ETC_PATH, "/etc/rkos/settings.conf");
    assert_eq!(PATHS, [DISK_PATH, ETC_PATH]);
    let report = ParseReport::default();
    assert!(report.is_ok());
}

#[test]
fn wallpaper_accepts_absolute_paths_and_none() {
    for value in ["none", "NONE", "None"] {
        let (settings, report) = parse_with_report(&format!("wallpaper={value}\n"));
        assert_eq!(settings.wallpaper, "none", "value {value:?}");
        assert!(report.is_ok(), "{value:?}: {:?}", report.warnings);
    }

    let path = "/disk/wallpapers/urlaub 2026.jpeg";
    let (settings, report) = parse_with_report(&format!("wallpaper={path}\n"));
    assert_eq!(settings.wallpaper, path);
    assert!(report.is_ok(), "{:?}", report.warnings);
    assert!(to_text(&settings).contains(&format!("wallpaper={path}\n")));
}

#[test]
fn invalid_wallpaper_falls_back_to_none() {
    for value in ["", "relativ.png", "../etc/passwd", "/etc/a\u{7}b.png"] {
        let (settings, report) = parse_with_report(&format!("wallpaper={value}\n"));
        assert_eq!(settings.wallpaper, "none", "value {value:?}");
        assert_eq!(report.warnings.len(), 1, "value {value:?}");
    }
    let too_long = format!("/{}", "a".repeat(300));
    let (settings, report) = parse_with_report(&format!("wallpaper={too_long}\n"));
    assert_eq!(settings.wallpaper, "none");
    assert_eq!(report.warnings.len(), 1);
}

#[test]
fn wobble_accepts_all_strength_steps() {
    for (value, expected) in [
        ("off", WobbleStrength::Off),
        ("light", WobbleStrength::Light),
        ("normal", WobbleStrength::Normal),
        ("strong", WobbleStrength::Strong),
        ("extreme", WobbleStrength::Extreme),
    ] {
        let (settings, report) = parse_with_report(&format!("wobble={value}\n"));
        assert!(report.is_ok(), "wobble={value}: {:?}", report.warnings);
        assert_eq!(settings.wobble, expected, "wobble={value}");
    }
    // Legacy boolean spellings keep working.
    for (value, expected) in [
        ("true", WobbleStrength::Strong),
        ("on", WobbleStrength::Strong),
        ("false", WobbleStrength::Off),
        ("off", WobbleStrength::Off),
    ] {
        let (settings, report) = parse_with_report(&format!("wobble={value}\n"));
        assert!(report.is_ok());
        assert_eq!(settings.wobble, expected, "wobble={value}");
    }
    // Roundtrip preserves every step and writes the canonical spelling.
    for wobble in WobbleStrength::ALL {
        let settings = Settings {
            wobble,
            ..Settings::default()
        };
        let text = to_text(&settings);
        assert!(text.contains(&format!("wobble={}", wobble.as_str())));
        assert_eq!(parse(&text), settings);
    }
    let (settings, report) = parse_with_report("wobble=perhaps\n");
    assert_eq!(settings.wobble, WobbleStrength::Strong);
    assert_eq!(report.warnings.len(), 1);
}
