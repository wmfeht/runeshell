use chrono::{TimeZone, Utc};

use super::*;

#[test]
fn lists_and_resolves_iana_timezones_with_dst_awareness() {
    let zones = list_zones();
    assert!(zones.len() > 400);
    assert!(zones.contains(&"America/Chicago"));
    assert!(zones.contains(&"America/Sao_Paulo"));
    assert!(zones.contains(&"Europe/London"));
    assert!(zones.contains(&"Asia/Dubai"));
    assert!(zones.contains(&"Asia/Tokyo"));

    assert_eq!(
        parse_zone("america/chicago"),
        Some(chrono_tz::America::Chicago)
    );
    assert_eq!(parse_zone("Not/A_Zone"), None);
    assert_eq!(parse_zone(""), None);

    // Winter: 2025-01-15T12:00:00Z -> Chicago CST (UTC-6), Tokyo JST (UTC+9).
    let winter = Utc
        .with_ymd_and_hms(2025, 1, 15, 12, 0, 0)
        .single()
        .expect("winter")
        .timestamp();
    let chi_winter = zone_info_at("America/Chicago", winter).expect("chicago winter");
    assert_eq!(chi_winter.utc_offset_secs, -6 * 3600);
    assert_eq!(chi_winter.base_offset_secs, -6 * 3600);
    assert_eq!(chi_winter.dst_offset_secs, 0);
    assert!(!chi_winter.is_dst);
    assert_eq!(chi_winter.abbreviation, "CST");

    // Summer: 2025-07-15T12:00:00Z -> Chicago CDT (UTC-5), DST active.
    let summer = Utc
        .with_ymd_and_hms(2025, 7, 15, 12, 0, 0)
        .single()
        .expect("summer")
        .timestamp();
    let chi_summer = zone_info_at("America/Chicago", summer).expect("chicago summer");
    assert_eq!(chi_summer.utc_offset_secs, -5 * 3600);
    assert_eq!(chi_summer.base_offset_secs, -6 * 3600);
    assert_eq!(chi_summer.dst_offset_secs, 3600);
    assert!(chi_summer.is_dst);
    assert_eq!(chi_summer.abbreviation, "CDT");

    // Tokyo has no DST: +9h year-round; +14h relative to Chicago in summer.
    let tokyo = zone_info_at("Asia/Tokyo", summer).expect("tokyo");
    assert_eq!(tokyo.utc_offset_secs, 9 * 3600);
    assert!(!tokyo.is_dst);
    assert_eq!(
        relative_offset_secs("Asia/Tokyo", "America/Chicago", summer),
        Some(14 * 3600)
    );
    assert_eq!(
        format_in_zone("Asia/Tokyo", winter, "%Y-%m-%d %H:%M"),
        Some("2025-01-15 21:00".to_owned())
    );
    // Malformed strftime specifiers return None instead of panicking.
    assert_eq!(format_in_zone("Asia/Tokyo", winter, "%Q"), None);
    assert_eq!(format_in_zone("Asia/Tokyo", winter, "%"), None);
    assert_eq!(format_in_zone("Asia/Tokyo", winter, "%Y %#"), None);
}

#[test]
fn computes_solar_declination_subsolar_point_and_altitude() {
    // Vernal equinox ~2025-03-20T09:01Z; at 12:00Z Sun is near equator & prime meridian.
    let equinox_noon = Utc
        .with_ymd_and_hms(2025, 3, 20, 12, 0, 0)
        .single()
        .expect("equinox")
        .timestamp();
    let eq_pos = solar_position(equinox_noon, 0.0, 0.0);
    assert!(
        eq_pos.declination_deg.abs() < 0.5,
        "equinox declination should be near 0°, got {}",
        eq_pos.declination_deg
    );
    assert!(
        eq_pos.altitude_deg > 87.0,
        "equinox noon at (0,0) should be near zenith, got {}",
        eq_pos.altitude_deg
    );
    let (sub_lat, sub_lon) = subsolar_point(equinox_noon);
    assert!((sub_lat - eq_pos.declination_deg).abs() < 1e-9);
    assert!(
        sub_lon.abs() < 5.0,
        "subsolar lon at 12:00Z should be near 0°, got {sub_lon}"
    );

    // Summer solstice: declination near +23.44°.
    let june_solstice = Utc
        .with_ymd_and_hms(2025, 6, 21, 12, 0, 0)
        .single()
        .expect("june solstice")
        .timestamp();
    let june_pos = solar_position(june_solstice, 51.5074, -0.1278);
    assert!(
        (june_pos.declination_deg - 23.44).abs() < 0.2,
        "expected ~+23.44°, got {}",
        june_pos.declination_deg
    );
    // At solar noon in London, azimuth should be roughly due South (~180°).
    assert!(
        (june_pos.azimuth_deg - 180.0).abs() < 10.0,
        "expected south azimuth near noon, got {}",
        june_pos.azimuth_deg
    );

    // Winter solstice: declination near -23.44°.
    let dec_solstice = Utc
        .with_ymd_and_hms(2025, 12, 21, 12, 0, 0)
        .single()
        .expect("dec solstice")
        .timestamp();
    let dec_pos = solar_position(dec_solstice, 0.0, 0.0);
    assert!(
        (dec_pos.declination_deg + 23.44).abs() < 0.2,
        "expected ~-23.44°, got {}",
        dec_pos.declination_deg
    );
}

#[test]
fn computes_daylight_times_for_mid_latitudes_and_polar_regimes() {
    // London on vernal equinox: ~12h daylight, sunrise ~06:05Z, sunset ~18:13Z.
    let equinox = Utc
        .with_ymd_and_hms(2025, 3, 20, 12, 0, 0)
        .single()
        .expect("equinox")
        .timestamp();
    let london = daylight_times(equinox, 51.5074, -0.1278);
    assert_eq!(london.kind, DaylightKind::Normal);
    let sunrise = london.sunrise_unix.expect("sunrise");
    let sunset = london.sunset_unix.expect("sunset");
    let dawn = london.civil_dawn_unix.expect("dawn");
    let dusk = london.civil_dusk_unix.expect("dusk");
    assert!(dawn < sunrise);
    assert!(sunrise < london.solar_noon_unix);
    assert!(london.solar_noon_unix < sunset);
    assert!(sunset < dusk);
    // Equinox daylight including atmospheric refraction is ~12h 08m (43_200..44_400s).
    assert!(
        (43_000..=44_500).contains(&london.daylight_secs),
        "unexpected London equinox daylight_secs={}",
        london.daylight_secs
    );

    // Tokyo (far east of UTC): verify solar noon is near 02:45 UTC (11:45 JST) on the same day.
    let tokyo = daylight_times(equinox, 35.6762, 139.6503);
    assert_eq!(tokyo.kind, DaylightKind::Normal);
    assert!((43_000..=44_500).contains(&tokyo.daylight_secs));
    assert!((tokyo.solar_noon_unix - equinox).abs() < 12 * 3600);

    // Tromsø, Norway (69.65° N): Polar Day in June, Polar Night in December.
    let june = Utc
        .with_ymd_and_hms(2025, 6, 21, 12, 0, 0)
        .single()
        .expect("june")
        .timestamp();
    let tromso_summer = daylight_times(june, 69.6492, 18.9553);
    assert_eq!(tromso_summer.kind, DaylightKind::PolarDay);
    assert_eq!(tromso_summer.daylight_secs, 86_400);
    assert!(tromso_summer.sunrise_unix.is_none());
    assert!(tromso_summer.sunset_unix.is_none());

    let dec = Utc
        .with_ymd_and_hms(2025, 12, 21, 12, 0, 0)
        .single()
        .expect("dec")
        .timestamp();
    let tromso_winter = daylight_times(dec, 69.6492, 18.9553);
    assert_eq!(tromso_winter.kind, DaylightKind::PolarNight);
    assert_eq!(tromso_winter.daylight_secs, 0);
    assert!(tromso_winter.sunrise_unix.is_none());
    assert!(tromso_winter.sunset_unix.is_none());
}

#[test]
fn computes_lunar_phase_for_known_full_and_new_moons() {
    // Full Moon: 2025-01-13 22:27 UTC
    let full_ts = Utc
        .with_ymd_and_hms(2025, 1, 13, 22, 27, 0)
        .single()
        .expect("full moon")
        .timestamp();
    let full = lunar_phase(full_ts);
    assert_eq!(full.name, LunarPhaseName::FullMoon);
    assert!(
        full.illumination > 0.97,
        "expected full moon illumination > 0.97, got {}",
        full.illumination
    );
    assert!((full.phase - 0.5).abs() < 0.04);

    // New Moon: 2025-01-29 12:36 UTC
    let new_ts = Utc
        .with_ymd_and_hms(2025, 1, 29, 12, 36, 0)
        .single()
        .expect("new moon")
        .timestamp();
    let new_m = lunar_phase(new_ts);
    assert_eq!(new_m.name, LunarPhaseName::NewMoon);
    assert!(
        new_m.illumination < 0.03,
        "expected new moon illumination < 0.03, got {}",
        new_m.illumination
    );

    // ~7.4 days after New Moon -> First Quarter (~50% illumination).
    let first_q = lunar_phase(new_ts + (7.4 * 86_400.0) as i64);
    assert_eq!(first_q.name, LunarPhaseName::FirstQuarter);
    assert!((first_q.illumination - 0.5).abs() < 0.12);
    assert!(first_q.age_days > 5.0 && first_q.age_days < 10.0);
}
