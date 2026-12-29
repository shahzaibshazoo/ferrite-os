//! End-to-end tests for `clock`:
//! 1. World clock search, timezone conversion, and day difference (`Yesterday` / `Today` / `Tomorrow`).
//! 2. Stopwatch laps, fastest/slowest detection, pause, resume, and reset.
//! 3. Timers countdown, validation errors, and desktop notification dispatch on expiry.
//! 4. Alarms weekday repetition, triggering, desktop notification, snooze, and dismiss.
//! 5. Month calendar grid and ISO-8601 week numbers across leap years and year boundaries.
//! 6. Config persistence round-trip.
//! 7. Headless `fe-ui` `TestApp` click/key scripts and Core Light & Core Dark screenshots
//!    at 1280x720, 1024x600, and scale 1.5.

use std::fs;

use clock::{
    AlarmItem, ClockApp, ClockConfig, ClockSource, ClockTab, StopwatchState, TimerItem,
    WorldClockRow, build_calendar_rows, format_duration_hms, format_stopwatch_ms, search_timezones,
};
use fe_abi::input::KEY_SPACE;
use fe_display::Modifiers;
use fe_ui::testing::{InputScript, TestApp, TestConfig};
use fe_ui::{Accent, Theme, ThemeId};
use fe_util::datetime::{Date, DateTime, Weekday};
use fe_util::tz::TimeZone;

#[test]
fn world_clocks_search_and_day_difference() {
    // 2026-12-29 20:15:30 UTC (Tuesday)
    let utc = DateTime::new(2026, 12, 29, 20, 15, 30)
        .unwrap()
        .to_unix_secs();
    let local = TimeZone::utc().to_local(utc);

    let tokyo = WorldClockRow::evaluate("Asia/Tokyo", utc, &local, true).unwrap();
    assert_eq!(tokyo.city, "Tokyo");
    assert_eq!(tokyo.time_hm, "05:15");
    assert_eq!(tokyo.day_diff, "Tomorrow");
    assert_eq!(tokyo.day_delta, 1);
    assert_eq!(tokyo.offset_delta, "+9h");

    let ny = WorldClockRow::evaluate("America/New_York", utc, &local, false).unwrap();
    assert_eq!(ny.city, "New York");
    assert_eq!(ny.time_hm, "03:15");
    assert_eq!(ny.period, "PM");
    assert_eq!(ny.day_diff, "Today");
    assert_eq!(ny.offset_delta, "-5h");

    // Early morning UTC -> Honolulu is Yesterday
    let early_utc = DateTime::new(2026, 12, 29, 3, 0, 0).unwrap().to_unix_secs();
    let local_early = TimeZone::utc().to_local(early_utc);
    let hnl = WorldClockRow::evaluate("Pacific/Honolulu", early_utc, &local_early, true).unwrap();
    assert_eq!(hnl.day_diff, "Yesterday");
    assert_eq!(hnl.day_delta, -1);

    let found = search_timezones("tokyo", utc, 5);
    assert!(found.contains(&"Asia/Tokyo"));
    let found_berlin = search_timezones("berlin", utc, 5);
    assert!(found_berlin.contains(&"Europe/Berlin"));
}

#[test]
fn stopwatch_laps_and_extremes() {
    let mut sw = StopwatchState::default();
    sw.start();
    sw.advance_ms(12_340);
    sw.record_lap();
    sw.advance_ms(8_500);
    sw.record_lap();
    sw.advance_ms(15_200);
    sw.record_lap();
    sw.pause();
    sw.advance_ms(9_999);

    assert_eq!(sw.elapsed_ms, 36_040);
    assert_eq!(format_stopwatch_ms(sw.elapsed_ms), "00:36.04");
    assert_eq!(sw.laps.len(), 3);
    assert_eq!(sw.laps[1].lap_ms, 8_500);
    assert_eq!(sw.extremes(), Some((2, 3)));

    sw.reset();
    assert_eq!(sw.elapsed_ms, 0);
    assert!(sw.laps.is_empty());
}

#[test]
fn timers_and_alarms_logic_and_validation() {
    assert!(TimerItem::new(1, String::new(), 0).is_err());
    let mut t = TimerItem::new(1, String::from("Tea"), 5).unwrap();
    assert_eq!(format_duration_hms(t.remaining_display_secs()), "00:05");
    assert!(!t.advance_ms(3_000));
    assert_eq!(t.remaining_display_secs(), 2);
    assert!(t.advance_ms(2_500));
    assert!(t.finished);
    assert!(!t.advance_ms(1_000)); // fires notification once
    t.dismiss();
    assert!(!t.finished);
    assert_eq!(t.remaining_display_secs(), 5);

    assert!(AlarmItem::new(1, 24, 0, String::new(), 0).is_err());
    assert!(AlarmItem::new(1, 12, 60, String::new(), 0).is_err());
    let mut a = AlarmItem::new(1, 7, 30, String::from("Standup"), 0x1F).unwrap();
    assert_eq!(a.repeat_summary(), "Weekdays");
    assert!(!a.check_trigger(1_000_000, 7, 30, Weekday::Saturday));
    assert!(a.check_trigger(1_000_000, 7, 30, Weekday::Tuesday));
    assert!(a.ringing);
    a.snooze(1_000_000, 300);
    assert!(!a.ringing);
    assert!(!a.check_trigger(1_000_299, 7, 34, Weekday::Tuesday));
    assert!(a.check_trigger(1_000_300, 7, 35, Weekday::Tuesday));
    assert!(a.ringing);
    a.dismiss();
    assert!(!a.ringing);
    assert!(a.enabled); // repeating alarm stays enabled
}

#[test]
fn calendar_iso_weeks_and_leap_year() {
    // December 2026 ends in ISO Week 53 (2026-12-29 is Tuesday, W53)
    let rows = build_calendar_rows(2026, 12, true);
    let dec29_row = rows
        .iter()
        .find(|r| {
            r.days
                .iter()
                .any(|c| c.date == Date::new(2026, 12, 29).unwrap())
        })
        .unwrap();
    assert_eq!(dec29_row.iso_week, 53);

    // Leap year February 2024 contains Feb 29
    let feb24 = build_calendar_rows(2024, 2, true);
    assert!(
        feb24
            .iter()
            .flat_map(|r| r.days.iter())
            .any(|c| c.in_month && c.date == Date::new(2024, 2, 29).unwrap())
    );
}

#[test]
fn config_roundtrip() {
    let tmp = std::env::temp_dir().join("ferrite_clock_config_test.conf");
    let cfg = ClockConfig {
        window_width: 1024,
        window_height: 600,
        tab: ClockTab::Calendar,
        use_24h: false,
        show_seconds: false,
        week_starts_monday: false,
        world_zones: vec![String::from("UTC"), String::from("Asia/Tokyo")],
        alarms: vec![AlarmItem::new(1, 8, 15, String::from("Morning"), 0x1F).unwrap()],
    };
    cfg.save_to(tmp.to_str().unwrap()).unwrap();
    let loaded = ClockConfig::load_from(tmp.to_str().unwrap());
    assert_eq!(loaded, cfg);
    let _ = fs::remove_file(tmp);
}

#[test]
fn ui_all_tabs_notifications_and_screenshots() {
    let shots_dir = std::env::var("CLOCK_SHOTS_DIR").ok();
    if let Some(ref dir) = shots_dir {
        let _ = fs::create_dir_all(dir);
    }

    // 2026-12-29 20:15:30 UTC
    let start_unix = DateTime::new(2026, 12, 29, 20, 15, 30)
        .unwrap()
        .to_unix_secs();

    let cfg = ClockConfig {
        window_width: 1280,
        window_height: 720,
        alarms: vec![
            AlarmItem::new(1, 20, 16, String::from("Evening Tea"), 0x7F).unwrap(),
            AlarmItem::new(2, 7, 30, String::from("Weekday Standup"), 0x1F).unwrap(),
        ],
        ..ClockConfig::default()
    };

    let app = ClockApp::new_with_source(cfg, ClockSource::fixed(start_unix, "UTC"), false);
    let mut test_app = TestApp::new(
        app,
        TestConfig::new(1280.0, 720.0).theme_id(ThemeId::CoreLight, Accent::default()),
    )
    .expect("create TestApp");

    // 1. Clock tab (Core Light 1280x720) + search and add Berlin
    test_app
        .run_script(
            &InputScript::new()
                .click_label("Search World Clocks")
                .type_text("Berlin")
                .click_label("+ Add"),
        )
        .unwrap();
    test_app.step();
    assert!(
        test_app
            .app()
            .world_zones()
            .iter()
            .any(|z| z == "Europe/Berlin")
    );
    if let Some(ref dir) = shots_dir {
        test_app
            .save_png(&format!("{dir}/clock_light_1280.png"))
            .unwrap();
    }

    // 2. Stopwatch tab (Core Dark 1024x600): Start, advance, Lap x2
    test_app
        .run_script(
            &InputScript::new()
                .set_theme(Theme::new(ThemeId::CoreDark, Accent::default(), 13))
                .resize(1024.0, 600.0)
                .shortcut("Ctrl+2")
                .press_key(KEY_SPACE, Modifiers::NONE),
        )
        .unwrap();
    test_app.app_mut().advance_fixed_ms(12_340);
    test_app.step();
    test_app.click_label("Lap").unwrap();
    test_app.app_mut().advance_fixed_ms(8_120);
    test_app.step();
    test_app.click_label("Lap").unwrap();
    test_app.app_mut().advance_fixed_ms(4_560);
    test_app.step();
    assert_eq!(test_app.app().stopwatch().laps.len(), 2);
    if let Some(ref dir) = shots_dir {
        test_app
            .save_png(&format!("{dir}/stopwatch_dark_1024.png"))
            .unwrap();
    }

    // 3. Timers tab (Core Light 1280x720): add 1 min preset, advance 60s -> fires notification!
    test_app
        .run_script(
            &InputScript::new()
                .set_theme(Theme::new(ThemeId::CoreLight, Accent::default(), 13))
                .resize(1280.0, 720.0)
                .shortcut("Ctrl+3")
                .click_label("1 min")
                .click_label("5 min"),
        )
        .unwrap();
    test_app.app_mut().advance_fixed_ms(60_500);
    test_app.step();
    assert!(test_app.app().timers().iter().any(|t| t.finished));
    assert!(
        test_app
            .app()
            .notifications_sent()
            .iter()
            .any(|(title, _)| title == "Timer finished")
    );
    if let Some(ref dir) = shots_dir {
        test_app
            .save_png(&format!("{dir}/timers_light_1280.png"))
            .unwrap();
    }

    // 4. Alarms tab (Core Dark 1280x720): advance to 20:16 -> Evening Tea alarm rings!
    test_app
        .run_script(
            &InputScript::new()
                .set_theme(Theme::new(ThemeId::CoreDark, Accent::default(), 13))
                .shortcut("Ctrl+4"),
        )
        .unwrap();
    let ring_unix = DateTime::new(2026, 12, 29, 20, 16, 0)
        .unwrap()
        .to_unix_secs();
    test_app.app_mut().set_fixed_unix_secs(ring_unix);
    test_app.step();
    assert!(test_app.app().alarms().iter().any(|a| a.ringing));
    assert!(
        test_app
            .app()
            .notifications_sent()
            .iter()
            .any(|(title, _)| title == "Alarm")
    );
    if let Some(ref dir) = shots_dir {
        test_app
            .save_png(&format!("{dir}/alarms_dark_1280.png"))
            .unwrap();
    }

    // 5. Calendar tab (Core Light 1280x720 at scale 1.5): click Dec 31 and check ISO week
    test_app
        .run_script(
            &InputScript::new()
                .set_theme(Theme::new(ThemeId::CoreLight, Accent::default(), 13))
                .set_scale(1.5)
                .resize(1280.0, 720.0)
                .shortcut("Ctrl+5")
                .click_label("2026-12-31"),
        )
        .unwrap();
    test_app.step();
    assert_eq!(test_app.app().tab(), ClockTab::Calendar);
    assert_eq!(
        test_app.app().calendar_selected(),
        Date::new(2026, 12, 31).unwrap()
    );
    if let Some(ref dir) = shots_dir {
        test_app
            .save_png(&format!("{dir}/calendar_light_scale15.png"))
            .unwrap();
    }
}

#[test]
fn enter_submits_timer_and_alarm_while_input_focused() {
    use fe_abi::input::KEY_ENTER;
    use fe_ui::Modifiers;
    let source = ClockSource::Fixed {
        unix_secs: 1_760_040_900,
        monotonic_ms: 0,
        local_tz_name: String::from("UTC"),
    };
    let cfg = ClockConfig {
        tab: ClockTab::Timers,
        ..ClockConfig::default()
    };
    let app = ClockApp::new_with_source(cfg, source, false);
    let mut test_app = TestApp::new(app, TestConfig::default()).unwrap();

    // Verify H / M / S / Label inputs do not overlap
    let widgets = test_app.widgets();
    let find_rect = |label: &str| {
        widgets
            .iter()
            .find(|w| w.label == label)
            .unwrap_or_else(|| panic!("widget '{label}' should exist"))
            .rect
    };
    let hrs_rect = find_rect("Timer Hours");
    let min_rect = find_rect("Timer Minutes");
    let sec_rect = find_rect("Timer Seconds");
    let lbl_rect = find_rect("Timer Label");
    assert!(
        hrs_rect.right() <= min_rect.x,
        "Hours ({hrs_rect:?}) and Minutes ({min_rect:?}) fields must not overlap"
    );
    assert!(
        min_rect.right() <= sec_rect.x,
        "Minutes ({min_rect:?}) and Seconds ({sec_rect:?}) fields must not overlap"
    );
    assert!(
        sec_rect.right() <= lbl_rect.x,
        "Seconds ({sec_rect:?}) and Label ({lbl_rect:?}) fields must not overlap"
    );

    let script = InputScript::new()
        .click_label("Timer Label")
        .type_text("Tea")
        .press_key(KEY_ENTER, Modifiers::NONE);
    test_app.run_script(&script).unwrap();
    assert_eq!(test_app.app().timers().len(), 1);
    assert_eq!(test_app.app().timers()[0].label, "Tea");
}
